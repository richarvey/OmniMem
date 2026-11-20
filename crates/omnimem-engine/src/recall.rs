//! The recall pipeline (`memory/recall.py`): abandoned fast-path, vector
//! search, scoring, fact collapse, the relevance floor, and recall logging.
//!
//! Query expansion searches and scores each variant the same way, and the
//! dedupe keeps every key's best score.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use omnimem_core::Namespace;
use omnimem_store::{Fields, MemoryFilter, SearchFilter, SearchHit};
use serde_json::{Value, json};
use tracing::{debug, info};

use crate::classification::{effective_licence, effective_provenance};
use crate::config::GraveyardScope;
use crate::lifecycle::{MIN_TOPIC_CHARS, check_reinstate_eligibility};
use crate::pyfmt::{now_secs, py_float, py_json, take_chars};
use crate::temporal::{parse_query_date, temporal_boost};
use crate::trust;
use crate::validity::AsOf;
use crate::{Engine, Result};

pub const NAMESPACES: [&str; 4] = ["episodic", "project", "knowledge", "preference"];

/// Abandoned warnings a recall result carries at most. They are advisory
/// and never displace the memories the caller asked for.
pub(crate) const MAX_ABANDONED_WARNINGS: usize = 3;
const RECALL_LOG_TTL: Duration = Duration::from_secs((30) * 86_400);

/// Does `haystack` mention `needle` as whole words? Both are expected
/// lowercased. A substring match would let a short topic such as "e" hit
/// nearly every memory, so the occurrence must be bounded by non-alphanumeric
/// characters or the ends of the text. A blank needle mentions nothing.
pub(crate) fn mentions(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bounded = |text: &str, at: usize, before: bool| {
        let neighbour = if before {
            text[..at].chars().next_back()
        } else {
            text[at..].chars().next()
        };
        neighbour.is_none_or(|c| !c.is_alphanumeric())
    };
    haystack.match_indices(needle).any(|(start, found)| {
        bounded(haystack, start, true) && bounded(haystack, start + found.len(), false)
    })
}

/// Warnings never decay below this, however old. A dead end that goes quiet
/// with age is how a later session walks straight back into it.
const WARNING_FLOOR: f64 = 0.6;

/// Weight the steady decline reaches at `cliff` days, where the original
/// steeper rule takes over. The two pieces meet here, so the curve is
/// continuous and simply gets steeper.
const DECAY_AT_CLIFF: f64 = 0.9;
/// The original post-cliff rate, unchanged: 0.05 per thirty days.
const DECAY_POST_RATE: f64 = 0.05;
/// Old memories fade; they never become unreachable.
const DECAY_FLOOR: f64 = 0.3;

/// Recency weight: a steady, slow decline to `cliff` days, then the original
/// cliff.
///
/// The previous rule was flat until `cliff` and only then stepped down, so a
/// memory written yesterday and one written on the eighty-ninth day scored
/// identically. Now the first stretch declines gently (0.033 per thirty days,
/// reaching 0.9 at the cliff) and the original rule continues from there at
/// its own steeper 0.05 per thirty days.
///
/// Everything past the cliff therefore sits 0.1 below the old values. The
/// alternative was a discontinuity where weight jumped back up to 1.0 at the
/// cliff before falling, which would be perverse.
fn decay(age_days: f64, cliff: f64) -> f64 {
    if cliff <= 0.0 || age_days <= 0.0 {
        return 1.0;
    }
    if age_days <= cliff {
        return 1.0 - (1.0 - DECAY_AT_CLIFF) * (age_days / cliff);
    }
    let excess = (age_days - cliff) / 30.0;
    (DECAY_AT_CLIFF - DECAY_POST_RATE * excess).max(DECAY_FLOOR)
}

/// Runs of separators collapsed to one space, so that `tollgate-rs`,
/// `tollgate rs` and `tollgate_rs` compare equal.
///
/// Without this, `warn_if_abandoned` is a literal lookup: an approach stored
/// as `tollgate-rs` warns for `tollgate-rs` and `tollgate`, but not for
/// `Tollgate RS`, because neither string contains the other on a word
/// boundary. An agent that names a crate slightly differently from however it
/// was recorded walks straight back into the dead end. Word boundaries are
/// still enforced by `mentions`, so a one-letter name cannot match everything.
pub(crate) fn normalise_name(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut sep = false;
    for ch in text.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            if sep && !out.is_empty() {
                out.push(' ');
            }
            sep = false;
            out.push(ch);
        } else {
            sep = true;
        }
    }
    out
}

impl AbandonedEntry {
    /// The project this dead end was recorded on when that is not one of
    /// `current`. None when there is no current project, the dead end has no
    /// project (it counts as everyone's) or it belongs to one of them.
    pub(crate) fn elsewhere(&self, current: &[String]) -> Option<&str> {
        let own = self.scope_project.as_deref()?;
        (!current.is_empty() && !current.iter().any(|p| p == own)).then_some(own)
    }
}

/// A query mentions an abandoned name, or the name mentions the query.
fn cross_mentions(query: &str, name: &str) -> bool {
    mentions(query, name) || mentions(name, query)
}

#[derive(Debug, Clone)]
pub(crate) struct AbandonedEntry {
    pub memory_key: String,
    pub name_lower: String,
    pub abandoned_name: String,
    pub reason: String,
    pub effort_score: Option<i64>,
    pub project: Option<String>,
    /// The project the memory belongs to as recall reads it: `project`, else
    /// `project_name`. `project` above stays the raw field so
    /// `warn_if_abandoned` reports what it always did.
    pub scope_project: Option<String>,
    /// What worked instead. A warning that says only "not that" leaves the
    /// agent to go and find the answer, which is the re-derivation the
    /// graveyard exists to save.
    pub breakthrough: Option<String>,
    pub lesson: Option<String>,
    /// When it was abandoned, so age can be ranked on and stated.
    pub created_at: Option<f64>,
    /// The memory's text, the approach's name and its reason, lowercased:
    /// what a suppressed topic is matched against (#32).
    pub haystack: String,
    /// The memory's trust. A rejected memory never gets here (#33); any
    /// other that isn't `accepted` is named in the warning.
    pub trust: String,
}

/// The sentence a dead end gets when it surfaces, in recall or at a hook.
///
/// One function so the two can never drift: a warning shown when the agent
/// asks and a warning shown when the agent acts must say the same thing.
/// `age_days` is how long ago it was abandoned, where that is known.
/// `current` is the projects the caller is working in: a dead end recorded
/// on some other project says so, since the sentence would otherwise read
/// as though it happened here. Empty means no project, so nothing to add.
pub(crate) fn warning_text(
    warning: &AbandonedEntry,
    age_days: Option<f64>,
    current: &[String],
) -> String {
    let mut text = format!(
        "Abandoned approach: {} — {}",
        warning.abandoned_name, warning.reason
    );
    // Trailing punctuation is stripped before joining, or a
    // breakthrough that ends in a full stop produces ".. Lesson".
    // Trim the accumulator, not just the value: the reason
    // ends in a full stop of its own, and appending ". Lesson"
    // to it produced "no global state.. Lesson:".
    fn tidy(text: &mut String) {
        while text.ends_with('.') || text.ends_with(' ') {
            text.pop();
        }
    }
    let mut append = |label: &str, value: &Option<String>| {
        if let Some(v) = value {
            let v = v.trim().trim_end_matches(['.', ' ']);
            if !v.is_empty() {
                tidy(&mut text);
                text.push_str(&format!(". {label}: {v}"));
            }
        }
    };
    append("What worked instead", &warning.breakthrough);
    append("Lesson", &warning.lesson);
    // A dead end from a memory OmniMem doesn't fully believe still warns,
    // but says so, so the agent can weigh it (#33).
    if warning.trust != trust::ACCEPTED && !warning.trust.is_empty() {
        tidy(&mut text);
        text.push_str(&format!(". The memory it comes from is {}", warning.trust));
    }
    // How firmly to put it, scaled by what it actually cost to
    // learn. Claiming an approach is settled when it was barely
    // tried is how the whole graveyard gets discounted, so the
    // language tracks effort_score rather than being uniform.
    tidy(&mut text);
    text.push_str(match warning.effort_score {
        Some(4..=i64::MAX) => {
            ". Abandoned after significant effort: treat this as \
                 settled unless you cannot find another way forward"
        }
        Some(3) => {
            ". Abandoned after several attempts: revisit only with \
                 a specific reason"
        }
        Some(_) => ". Tried and set aside: may be worth another look",
        None => "",
    });
    if let Some(elsewhere) = warning.elsewhere(current) {
        text.push_str(&format!(". Recorded on project {elsewhere}"));
    }
    // Stated once it means something, and never silently
    // suppressed: an old dead end may no longer be one, and the
    // agent is better placed to judge that than a decay curve
    // is. Below a day it says nothing useful, so it says
    // nothing. created_at is written on every memory, so
    // without this guard every fresh warning would carry
    // "abandoned 0 days ago".
    if let Some(days) = age_days
        .map(|age| age.round() as i64)
        .filter(|days| *days >= 1)
    {
        let unit = if days == 1 { "day" } else { "days" };
        text.push_str(&format!(". Abandoned {days} {unit} ago"));
    }

    text
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecallResult {
    pub key: String,
    pub namespace: String,
    pub content: String,
    /// Raw similarity: what the relevance floor reads.
    pub score: f64,
    pub adjusted_score: f64,
    pub state: String,
    pub project: Option<String>,
    pub source_url: Option<String>,
    pub published_at: Option<String>,
    pub reinstate_candidate: bool,
    pub tags: Value,
    pub deprioritised_reason: Option<String>,
    pub effort_score: Option<i64>,
    pub outcome: Option<String>,
    pub experience_weight: f64,
    /// `memory`, `knowledge` or `abandoned_warning`.
    pub result_type: &'static str,
    pub weak_match: bool,
    pub breakthrough: Option<String>,
    pub lesson: Option<String>,
    pub contradictions: Vec<Value>,
    /// The memory that replaced this one, when a person resolved a
    /// contradiction in its favour.
    pub superseded_by: Option<String>,
    pub event_date: Option<f64>,
    pub enriched_from: Option<String>,
    /// For a fact or preference extracted from another memory: the day its
    /// source was written (`YYYY-MM-DD`), since the fact reads as if it
    /// were true now.
    pub as_of: Option<String>,
    pub licence: Option<String>,
    pub licence_note: Option<String>,
    pub provenance: Option<String>,
    /// Whether OmniMem believes it (#23): `accepted`, `candidate`,
    /// `disputed` or, for a superseded memory whose winner is gone,
    /// `superseded`. Every hit carries it, so an agent can see why
    /// something ranked lower.
    pub trust: String,
    /// The multiplier `trust` put on `adjusted_score` (1.0 when accepted).
    pub trust_weight: f64,
    /// Memories this one superseded that the same query matched, folded in
    /// rather than listed as hits of their own (#24): key and content.
    pub replaces: Vec<Value>,
    /// What to bear in mind about this hit: set for something daydream
    /// suggested that no person has accepted.
    pub caveat: Option<&'static str>,
    /// When it became true, where that isn't when it was recorded (#28).
    pub valid_from: Option<f64>,
    /// When it stopped being true, if it has.
    pub valid_to: Option<f64>,
    /// When OmniMem stopped believing it, if it has: under `known_at`, what
    /// happened to it after the time asked about.
    pub retired_at: Option<f64>,
}

/// Effort multiplies success; it never amplifies an abandoned outcome.
///
/// An abandoned outcome is **neutral**, not penalised. It used to weigh 0.1,
/// which multiplied into `adjusted_score` and buried the record: a memory that
/// scored 0.60 on raw similarity ranked at 0.06, below almost anything else,
/// so the one thing that could stop a later session repeating the dead end was
/// the hardest thing to retrieve. The graveyard only has value if you are told
/// about it, and the memory carries both the reason and what worked instead.
///
/// Effort still never amplifies a failure: the early return below skips the
/// multiplier, so a hard abandonment cannot outrank a success.
pub fn compute_experience_weight(effort_score: i64, outcome: &str) -> f64 {
    let base = match outcome {
        "pivoted" => 0.7,
        "abandoned" => 1.0,
        _ => 1.0,
    };
    let multiplier = match effort_score {
        2 => 1.1,
        3 => 1.25,
        4 => 1.5,
        5 => 1.8,
        _ => 1.0,
    };
    if outcome == "abandoned" {
        return base;
    }
    (base * multiplier).min(2.0)
}

/// KNN candidates per namespace: enough for `top_k`, and more under a
/// project filter so it still has matches left after discarding.
fn candidate_k(top_k: i64, projects: &[String]) -> usize {
    let mut k = top_k.max(20);
    if !projects.is_empty() {
        k = k.max((50 + 10 * (projects.len() as i64 - 1)).min(100));
    }
    k as usize
}

fn text<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    fields
        .get(name)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

fn number(fields: &Fields, name: &str, default: f64) -> f64 {
    fields
        .get(name)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(default)
}

fn integer(fields: &Fields, name: &str) -> Option<i64> {
    fields
        .get(name)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|v| v as i64)
}

fn parse_tags(raw: Option<&str>) -> Value {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return json!([]);
    };
    serde_json::from_str(raw).unwrap_or_else(|_| {
        Value::from(
            raw.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>(),
        )
    })
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
    }
}

pub(crate) fn tags_truthy(tags: &Value) -> bool {
    is_truthy(tags)
}

/// What one recall searches, shared by the query and its expansion variants.
struct Scope<'a> {
    namespaces: &'a [String],
    projects: &'a [String],
    per_ns_k: usize,
    suppressed: &'a [String],
    query_date: Option<chrono::NaiveDateTime>,
    now: f64,
    as_of: AsOf,
}

impl Engine {
    /// Every abandoned approach across episodic memories, cached.
    pub(crate) fn abandoned_entries(&self) -> Result<Arc<Vec<AbandonedEntry>>> {
        let ttl = self.config.abandoned_cache_ttl;
        {
            let cache = self
                .abandoned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, entries)) = cache.as_ref()
                && !ttl.is_zero()
                && at.elapsed() < ttl
            {
                return Ok(entries.clone());
            }
        }
        // Only memories that logged an abandoned approach can contribute, so
        // the presence test runs in SQL and the rest of the namespace is
        // never read. There is no cap on keys: one counted the oldest
        // episodic memories first, so past the cap new dead ends never warned.
        //
        // No state filter either, on purpose: archiving hides a memory from
        // recall, but the lesson in its dead ends still holds. A rejected
        // memory is one a person said was wrong, so its dead ends are
        // suspect too and never warn (#33); every other trust still does.
        let filter = MemoryFilter {
            present_any: vec!["abandoned_approaches".to_owned()],
            trusts: [
                trust::ACCEPTED,
                trust::CANDIDATE,
                trust::DISPUTED,
                trust::SUPERSEDED,
            ]
            .map(str::to_owned)
            .to_vec(),
            ..MemoryFilter::default()
        };
        let rows = self.store.list_memories(
            Namespace::Episodic,
            &filter,
            &[
                "abandoned_approaches",
                "effort_score",
                "project",
                "project_name",
                "breakthrough",
                "lesson",
                "created_at",
                "content",
                "trust",
                "enriched_from",
                "origin",
                "trust_prior",
            ],
        )?;
        let mut entries = Vec::new();
        for (key, row) in &rows {
            let Some(approaches) = row
                .get("abandoned_approaches")
                .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
            else {
                continue;
            };
            let effort = integer(row, "effort_score");
            let memory_trust = omnimem_store::trust_of(row).to_owned();
            if memory_trust == trust::REJECTED {
                continue;
            }
            // What daydream suggested is nobody's decision yet: its dead
            // ends warn, and the guard acts on them, only once a person has
            // accepted it.
            if crate::propose::unaccepted_suggestion(row) {
                continue;
            }
            let scope_project = text(row, "project")
                .or_else(|| text(row, "project_name"))
                .map(str::to_owned);
            for approach in approaches {
                // Names stored before they were validated may be blank or a
                // letter or two; those would match everything, so they never
                // take part in matching.
                let Some(name) = approach
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| n.chars().count() >= MIN_TOPIC_CHARS)
                else {
                    continue;
                };
                let reason = approach
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let haystack = format!(
                    "{}\n{name}\n{reason}",
                    row.get("content").map_or("", String::as_str)
                )
                .to_lowercase();
                entries.push(AbandonedEntry {
                    memory_key: key.clone(),
                    name_lower: normalise_name(name),
                    abandoned_name: name.to_owned(),
                    reason,
                    effort_score: effort,
                    project: row.get("project").cloned(),
                    scope_project: scope_project.clone(),
                    breakthrough: row.get("breakthrough").cloned().filter(|v| !v.is_empty()),
                    lesson: row.get("lesson").cloned().filter(|v| !v.is_empty()),
                    created_at: row.get("created_at").and_then(|v| v.parse::<f64>().ok()),
                    haystack,
                    trust: memory_trust.clone(),
                });
            }
        }
        let entries = Arc::new(entries);
        *self
            .abandoned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((Instant::now(), entries.clone()));
        Ok(entries)
    }

    /// The suppressed topics, trimmed and lowercased. Topics stored before
    /// suppression was validated may be too short to match anything but
    /// noise; they are skipped rather than honoured.
    pub(crate) fn suppressed_lower(&self) -> Result<Vec<String>> {
        Ok(self
            .suppressed_topics()?
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| t.chars().count() >= MIN_TOPIC_CHARS)
            .collect())
    }

    /// Abandoned approaches whose name the query mentions, or which mention
    /// it, on word boundaries. A blank query matches nothing.
    ///
    /// A dead end on a suppressed topic (its memory, name or reason mentions
    /// one) never matches (#32): suppression is the person saying "stop
    /// bringing this up", and that covers recall's warnings, the hook's
    /// refusals and `warn_if_abandoned` alike.
    ///
    /// `projects` is where the caller is working. Under `GRAVEYARD_SCOPE=project`
    /// (the default) only dead ends from those projects, or with no project,
    /// match; with no projects, or under `all`, every dead end can.
    pub(crate) fn abandoned_matches(
        &self,
        query: &str,
        projects: &[String],
    ) -> Result<Vec<AbandonedEntry>> {
        let query = normalise_name(query);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let entries = self.abandoned_entries()?;
        let suppressed = self.suppressed_lower()?;
        let scoped = self.config.graveyard_scope == GraveyardScope::Project;
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        let mut matches = Vec::new();
        for entry in entries.iter() {
            if scoped && entry.elsewhere(projects).is_some() {
                continue;
            }
            // The name test first: it compares two short strings, where the
            // suppression test searches the memory's whole text once per
            // suppressed topic, and almost every entry fails the name.
            let name = &entry.name_lower;
            if !cross_mentions(&query, name) {
                continue;
            }
            if suppressed.iter().any(|t| mentions(&entry.haystack, t)) {
                continue;
            }
            if seen.insert((entry.memory_key.as_str(), name.as_str())) {
                matches.push(entry.clone());
            }
        }
        Ok(matches)
    }

    /// The full pipeline. `projects` empty means unscoped. `min_score`
    /// overrides the relevance floor for this call; 0 switches it off.
    pub fn recall_results(
        &self,
        query: &str,
        namespaces: Option<&[String]>,
        top_k: Option<i64>,
        projects: &[String],
        min_score: Option<f64>,
        expand_queries: Option<bool>,
    ) -> Result<Vec<RecallResult>> {
        self.recall_results_at(
            query,
            namespaces,
            top_k,
            projects,
            min_score,
            expand_queries,
            AsOf::default(),
        )
    }

    /// [`Engine::recall_results`] at a point in valid time, record time or
    /// both (#28). The dead-end warnings ignore `as_of`: a dead end is
    /// experience, not a claim about the world.
    #[allow(clippy::too_many_arguments)]
    pub fn recall_results_at(
        &self,
        query: &str,
        namespaces: Option<&[String]>,
        top_k: Option<i64>,
        projects: &[String],
        min_score: Option<f64>,
        expand_queries: Option<bool>,
        as_of: AsOf,
    ) -> Result<Vec<RecallResult>> {
        let top_k = top_k.unwrap_or(self.config.recall_top_k).clamp(1, 50);
        let namespaces: Vec<String> = match namespaces {
            Some(ns) if !ns.is_empty() => ns.to_vec(),
            _ => NAMESPACES.iter().map(|s| (*s).to_owned()).collect(),
        };

        let mut results: Vec<RecallResult> = Vec::new();
        let now = now_secs();
        for warning in self
            .abandoned_matches(query, projects)?
            .into_iter()
            .take(MAX_ABANDONED_WARNINGS)
        {
            let warning_age_days = warning
                .created_at
                .map(|at| ((now - at) / 86_400.0).max(0.0));
            let warning_recency = warning_age_days
                .map_or(1.0, |age| decay(age, self.config.recency_decay_days))
                .max(WARNING_FLOOR);
            // Built before the struct literal, which moves warning's fields.
            let content = warning_text(&warning, warning_age_days, projects);
            results.push(RecallResult {
                key: warning.memory_key,
                namespace: "episodic".into(),
                content,
                score: 1.0,
                // Warnings decay with age so a recent dead end outranks a stale
                // one, but never below WARNING_FLOOR: a graveyard that goes quiet
                // is how you walk back into the hole.
                adjusted_score: warning_recency,
                state: "active".into(),
                project: warning.project,
                source_url: None,
                published_at: None,
                reinstate_candidate: false,
                tags: json!([]),
                deprioritised_reason: None,
                effort_score: warning.effort_score,
                outcome: None,
                experience_weight: 1.0,
                result_type: "abandoned_warning",
                weak_match: false,
                breakthrough: None,
                lesson: None,
                contradictions: Vec::new(),
                superseded_by: None,
                event_date: None,
                enriched_from: None,
                as_of: None,
                licence: None,
                licence_note: None,
                provenance: None,
                trust: trust::ACCEPTED.to_owned(),
                trust_weight: 1.0,
                replaces: Vec::new(),
                caveat: None,
                valid_from: None,
                valid_to: None,
                retired_at: None,
            });
        }

        let vector = self.embed_query(query)?;
        let now = now_secs();
        let suppressed = self.suppressed_lower()?;
        let scope = Scope {
            namespaces: &namespaces,
            projects,
            per_ns_k: candidate_k(top_k, projects),
            suppressed: &suppressed,
            query_date: parse_query_date(query),
            now,
            as_of,
        };
        results.extend(self.score_hits(&vector, Some(query), &scope)?);

        // Query expansion: each variant is searched and scored the same way,
        // and the dedupe below keeps every key's best score.
        if expand_queries.unwrap_or(self.config.expand_queries) {
            let variants = self.expand_query(query);
            for variant in variants
                .iter()
                .filter(|v| !v.is_empty() && v.as_str() != query)
            {
                let vector = self.embed_query(variant)?;
                results.extend(self.score_hits(&vector, None, &scope)?);
            }
            if !variants.is_empty() {
                debug!(
                    variants = variants.len(),
                    "query expansion produced variants"
                );
            }
        }

        // Dedupe on (key, result type), keeping the best adjusted score in
        // the position the key first appeared.
        let mut deduped: Vec<RecallResult> = Vec::new();
        let mut index: HashMap<(String, &'static str), usize> = HashMap::new();
        for r in results {
            if let Some(&i) = index.get(&(r.key.clone(), r.result_type)) {
                if r.adjusted_score > deduped[i].adjusted_score {
                    deduped[i] = r;
                }
            } else {
                index.insert((r.key.clone(), r.result_type), deduped.len());
                deduped.push(r);
            }
        }
        let mut results = deduped;

        // An extracted fact and its verbatim source both matched: keep the
        // source, promoted to the fact's scores when the fact ranked higher.
        let memory_by_key: HashMap<String, usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.result_type != "abandoned_warning")
            .map(|(i, r)| (r.key.clone(), i))
            .collect();
        let mut dropped = vec![false; results.len()];
        for i in 0..results.len() {
            if results[i].result_type == "abandoned_warning" {
                continue;
            }
            let Some(source) = results[i]
                .enriched_from
                .as_deref()
                .filter(|s| !s.is_empty())
                .and_then(|s| memory_by_key.get(s).copied())
            else {
                continue;
            };
            // The fact only shows where its source is relevant, so the
            // source takes the fact's score as if it were believed: its own
            // trust, not the fact's, decides how it ranks.
            let fact_adjusted = if results[i].trust_weight > 0.0 {
                results[i].adjusted_score / results[i].trust_weight * results[source].trust_weight
            } else {
                results[i].adjusted_score
            };
            let fact_score = results[i].score;
            if fact_adjusted > results[source].adjusted_score {
                results[source].adjusted_score = fact_adjusted;
                results[source].score = results[source].score.max(fact_score);
            }
            dropped[i] = true;
        }
        let results: Vec<RecallResult> = results
            .into_iter()
            .zip(dropped)
            .filter(|(_, d)| !d)
            .map(|(r, _)| r)
            .collect();
        let mut results = self.fold_superseded(results, as_of)?;
        results.sort_by(|a, b| {
            b.adjusted_score
                .partial_cmp(&a.adjusted_score)
                .unwrap_or(Ordering::Equal)
        });

        let exempt =
            |r: &RecallResult| r.result_type == "abandoned_warning" || r.reinstate_candidate;
        let floor = min_score.map_or(self.config.recall_min_score, |m| m.max(0.0));
        if floor > 0.0 {
            let before = results.len();
            results.retain(|r| r.score >= floor || exempt(r));
            if results.len() < before {
                debug!(
                    floor,
                    dropped = before - results.len(),
                    "relevance floor applied"
                );
            }
        }
        let weak = self.config.recall_weak_score;
        if weak > 0.0 {
            for r in &mut results {
                if r.score < weak && !exempt(r) {
                    r.weak_match = true;
                }
            }
        }
        // Warnings lead the list and sit outside the top_k budget, so a few
        // graveyard entries can never crowd out the memories asked for.
        let (warnings, memories): (Vec<RecallResult>, Vec<RecallResult>) = results
            .into_iter()
            .partition(|r| r.result_type == "abandoned_warning");
        let mut results = warnings;
        results.extend(memories.into_iter().take(top_k as usize));
        // Counts only, never the query or the content. This is the line that
        // separates "recall ran and found nothing" from "recall never ran",
        // which the logs previously could not tell apart at all.
        let warnings = results
            .iter()
            .filter(|r| r.result_type == "abandoned_warning")
            .count();
        info!(
            results = results.len(),
            warnings,
            top_score = results.first().map_or(0.0, |r| r.adjusted_score),
            "recall served"
        );
        self.log_recall_event(query, &results);
        Ok(results)
    }

    /// #24: a superseded memory is not a hit of its own. When its winner is
    /// among the results it is folded into the winner (listed under
    /// `replaces`, and the winner takes its score if that was higher, as a
    /// fact's source does); when the winner exists but this query didn't
    /// find it, it is dropped. When the winner is gone, archived or rejected,
    /// the superseded memory comes back, still saying what replaced it,
    /// rather than losing both.
    ///
    /// Asked about a time (`valid_at`), a superseded memory that was true
    /// then is a hit of its own unless its winner was true then as well:
    /// what replaced it hadn't happened yet.
    fn fold_superseded(
        &self,
        results: Vec<RecallResult>,
        as_of: AsOf,
    ) -> Result<Vec<RecallResult>> {
        let (superseded, mut kept): (Vec<RecallResult>, Vec<RecallResult>) = results
            .into_iter()
            .partition(|r| r.result_type != "abandoned_warning" && r.trust == trust::SUPERSEDED);
        for old in superseded {
            let winner = old.superseded_by.clone().unwrap_or_default();
            if let Some(hit) = kept
                .iter_mut()
                .find(|r| r.result_type != "abandoned_warning" && r.key == winner)
            {
                if old.adjusted_score > hit.adjusted_score {
                    hit.adjusted_score = old.adjusted_score;
                    hit.score = hit.score.max(old.score);
                }
                hit.replaces
                    .push(json!({"key": old.key, "content": take_chars(&old.content, 200)}));
                continue;
            }
            if as_of.valid_at.is_some() {
                kept.push(old);
                continue;
            }
            let winner_stands = !winner.is_empty()
                && self.store.get(&winner)?.is_some_and(|row| {
                    !row.is_empty()
                        && !matches!(
                            row.get("state").map(String::as_str),
                            Some("archived" | "deleted")
                        )
                        && omnimem_store::trust_of(&row) != trust::REJECTED
                });
            if !winner_stands {
                kept.push(old);
            }
        }
        Ok(kept)
    }

    /// Search every namespace for one query vector and score the hits.
    /// `reinstate_query` is the original query, which reinstate candidates
    /// match on; expansion variants pass `None`, as 6.x's `_search_variant`
    /// never flagged one.
    fn score_hits(
        &self,
        vector: &[f32],
        reinstate_query: Option<&str>,
        scope: &Scope<'_>,
    ) -> Result<Vec<RecallResult>> {
        // A rejected memory is wrong, so it never comes back (#24); a
        // superseded one is fetched so it can be folded into its winner.
        // Asked what was believed at a time, every trust is read, since a
        // memory rejected later was believed then; `known_at` drops the
        // ones already retired by that time.
        let as_of = scope.as_of;
        let trusts = if as_of.known_at.is_some() {
            Vec::new()
        } else {
            [
                trust::ACCEPTED,
                trust::CANDIDATE,
                trust::DISPUTED,
                trust::SUPERSEDED,
            ]
            .map(str::to_owned)
            .to_vec()
        };
        let filter = SearchFilter {
            states: vec!["active".into(), "deprioritised".into()],
            projects: scope.projects.to_vec(),
            trusts,
            valid_at: as_of.valid_at,
            known_at: as_of.known_at,
        };
        let mut results = Vec::new();
        for ns in scope.namespaces {
            let Ok(namespace) = ns.parse::<Namespace>() else {
                continue;
            };
            for hit in self
                .store
                .search(namespace, vector, scope.per_ns_k, &filter, None)?
            {
                let SearchHit {
                    key,
                    distance,
                    fields,
                } = hit;
                let doc = &fields;
                let state = doc.get("state").map_or("active", String::as_str);
                if matches!(state, "archived" | "deleted") {
                    continue;
                }
                // The time conditions again, exactly: the store's are a
                // superset when both times are given.
                if let Some(known) = as_of.known_at
                    && !omnimem_store::known_at(doc, known)
                {
                    continue;
                }
                if let Some(valid) = as_of.valid_at
                    && !omnimem_store::valid_at_as_known(doc, valid, as_of.known_at)
                {
                    continue;
                }
                let trust = match as_of.known_at {
                    Some(known) => omnimem_store::trust_at(doc, known),
                    None => omnimem_store::trust_of(doc).to_owned(),
                };
                if trust == trust::REJECTED {
                    continue;
                }
                let content = doc.get("content").cloned().unwrap_or_default();
                if !scope.suppressed.is_empty() {
                    let lower = content.to_lowercase();
                    if scope.suppressed.iter().any(|t| mentions(&lower, t)) {
                        continue;
                    }
                }
                let doc_project = text(doc, "project").or_else(|| text(doc, "project_name"));
                if !scope.projects.is_empty()
                    && !doc_project.is_some_and(|p| scope.projects.iter().any(|q| q == p))
                {
                    continue;
                }

                let raw_score = (1.0 - f64::from(distance)).max(0.0);
                let surface = number(doc, "surface_score", 1.0);
                let created_at = number(doc, "created_at", scope.now);
                let age_days = (scope.now - created_at) / 86_400.0;
                let recency = decay(age_days, self.config.recency_decay_days);
                let exp_weight = number(doc, "experience_weight", 1.0);
                let event_date = doc
                    .get("event_date")
                    .filter(|v| !v.is_empty())
                    .and_then(|v| v.trim().parse::<f64>().ok());
                let temporal = match (scope.query_date, event_date) {
                    (Some(q), Some(e)) => temporal_boost(q, e),
                    _ => 1.0,
                };
                let span = self.config.recall_experience_span;
                let mut adjusted = if span > 0.0 {
                    (raw_score * surface * recency * temporal + (exp_weight - 1.0) * span).max(0.0)
                } else {
                    raw_score * surface * recency * exp_weight * temporal
                };
                // Belief ranks a memory down without hiding it (#24). An
                // accepted memory is untouched, so a store with no candidates
                // and no confirmed disputes scores exactly as before.
                let trust_weight = match trust.as_str() {
                    trust::DISPUTED => self.config.trust_disputed_weight,
                    trust::CANDIDATE => self.config.trust_candidate_weight,
                    _ => 1.0,
                };
                adjusted *= trust_weight;
                // A memory that has stopped being true still comes back in
                // an ordinary recall, ranked lower and carrying its
                // `valid_to` (#29). A superseded one is left to the fold.
                // A store where nothing has a `valid_to` scores as before.
                if as_of.is_now()
                    && trust != trust::SUPERSEDED
                    && omnimem_store::valid_to_of(doc).is_some_and(|to| to <= scope.now)
                {
                    adjusted *= self.config.validity_expired_weight;
                }

                let mut reinstate = false;
                if state == "deprioritised"
                    && let Some(query) = reinstate_query
                    && check_reinstate_eligibility(doc, query)
                {
                    reinstate = true;
                    adjusted = 0.6;
                }
                let contradictions = doc
                    .get("contradictions")
                    .filter(|v| !v.is_empty())
                    .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
                    .unwrap_or_default();
                let provenance = effective_provenance(doc, ns, Some(&key)).to_owned();

                results.push(RecallResult {
                    key,
                    namespace: ns.clone(),
                    content,
                    score: raw_score,
                    adjusted_score: adjusted,
                    state: state.to_owned(),
                    project: doc_project.map(str::to_owned),
                    source_url: doc.get("source_url").cloned(),
                    published_at: doc.get("published_at").cloned(),
                    reinstate_candidate: reinstate,
                    tags: parse_tags(doc.get("tags").map(String::as_str)),
                    deprioritised_reason: doc.get("deprioritised_reason").cloned(),
                    effort_score: integer(doc, "effort_score"),
                    outcome: doc.get("outcome").cloned(),
                    experience_weight: exp_weight,
                    result_type: if ns == "knowledge" {
                        "knowledge"
                    } else {
                        "memory"
                    },
                    weak_match: false,
                    breakthrough: doc.get("breakthrough").cloned(),
                    lesson: doc.get("lesson").cloned(),
                    contradictions,
                    superseded_by: doc.get("superseded_by").filter(|v| !v.is_empty()).cloned(),
                    event_date,
                    enriched_from: doc.get("enriched_from").cloned(),
                    as_of: doc
                        .get("enriched_from")
                        .filter(|v| !v.is_empty())
                        .and_then(|_| {
                            doc.get("as_of")
                                .filter(|v| !v.is_empty())
                                .or_else(|| doc.get("created_at"))
                        })
                        .and_then(|v| v.trim().parse::<f64>().ok())
                        .and_then(day_of),
                    licence: Some(effective_licence(doc, ns).to_owned()),
                    licence_note: doc.get("licence_note").cloned(),
                    provenance: Some(provenance),
                    trust,
                    trust_weight,
                    replaces: Vec::new(),
                    caveat: crate::propose::caveat(doc),
                    valid_from: omnimem_store::time_of(doc, crate::validity::VALID_FROM),
                    valid_to: omnimem_store::valid_to_of(doc),
                    retired_at: omnimem_store::retired_at_of(doc),
                });
            }
        }
        Ok(results)
    }

    /// A `log:recall:*` entry with a 30-day expiry, and the per-memory
    /// recall counters. Failures are logged, never raised.
    fn log_recall_event(&self, query: &str, results: &[RecallResult]) {
        let timestamp = py_float(now_secs());
        let top: Vec<&RecallResult> = results.iter().take(10).collect();
        let keys: Vec<String> = top.iter().map(|r| r.key.clone()).collect();
        let scores: Vec<String> = top.iter().map(|r| py_float(r.adjusted_score)).collect();
        let log_key = format!("log:recall:{timestamp}");
        let fields = Fields::from([
            ("query".to_owned(), take_chars(query, 2000)),
            ("timestamp".to_owned(), timestamp.clone()),
            ("result_keys".to_owned(), py_json(&json!(keys))),
            ("result_scores".to_owned(), py_json(&json!(scores))),
        ]);
        let outcome = self
            .store
            .hash_set_expiring(&log_key, &fields, RECALL_LOG_TTL)
            .and_then(|()| self.store.bump_recall_counts(&keys, &timestamp));
        if let Err(e) = outcome {
            tracing::warn!(error = %e, "failed to log recall event");
        }
    }
}

/// The UTC day of a Unix timestamp, as `YYYY-MM-DD`.
fn day_of(timestamp: f64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp as i64, 0).map(|d| d.format("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recency_prefers_recent_memories_from_day_one() {
        let cliff = 90.0;
        // The point of the change: under the old rule both of these returned
        // 1.0, because decay was flat until the ninetieth day and only then
        // stepped down. A memory from yesterday must outrank one from three
        // months ago.
        assert!(decay(1.0, cliff) > decay(89.0, cliff));
        assert!(decay(89.0, cliff) > decay(365.0, cliff));
        // Steady and slow to the cliff, then the original rule from there.
        assert!((decay(cliff, cliff) - DECAY_AT_CLIFF).abs() < 1e-9);
        assert!((decay(45.0, cliff) - 0.95).abs() < 1e-9);
        // Continuous at the join: no jump in either direction.
        let just_before = decay(cliff - 0.001, cliff);
        let just_after = decay(cliff + 0.001, cliff);
        assert!((just_before - just_after).abs() < 1e-4);
        // And steeper after it than before it.
        let before_rate = decay(30.0, cliff) - decay(60.0, cliff);
        let after_rate = decay(120.0, cliff) - decay(150.0, cliff);
        assert!(after_rate > before_rate);
        // Fresh is unweighted, and nothing old becomes unreachable.
        assert_eq!(decay(0.0, cliff), 1.0);
        assert_eq!(decay(36_500.0, cliff), DECAY_FLOOR);
        // A disabled knob must not divide by zero.
        assert_eq!(decay(10.0, 0.0), 1.0);
    }

    #[test]
    fn experience_weights() {
        assert_eq!(compute_experience_weight(3, "succeeded"), 1.25);
        // Neutral, not buried: effort is ignored for abandonment, but the
        // record still ranks on its own similarity.
        assert_eq!(compute_experience_weight(5, "abandoned"), 1.0);
        assert_eq!(compute_experience_weight(1, "abandoned"), 1.0);
        assert!((compute_experience_weight(2, "pivoted") - 0.77).abs() < 1e-9);
        assert_eq!(compute_experience_weight(9, "whatever"), 1.0);
    }

    #[test]
    fn candidate_budget() {
        assert_eq!(candidate_k(5, &[]), 20);
        assert_eq!(candidate_k(30, &[]), 30);
        assert_eq!(candidate_k(5, &["a".into()]), 50);
        assert_eq!(candidate_k(5, &vec!["p".to_owned(); 9]), 100);
    }

    #[test]
    fn tags_parse_json_or_commas() {
        assert_eq!(parse_tags(Some(r#"["a","b"]"#)), json!(["a", "b"]));
        assert_eq!(parse_tags(Some("a, b,")), json!(["a", "b"]));
        assert_eq!(parse_tags(None), json!([]));
    }

    #[test]
    fn mentions_match_whole_words_only() {
        assert!(mentions("should we use alpine", "alpine"));
        assert!(mentions("alpine", "alpine"));
        assert!(mentions("use alpine-linux here", "alpine"));
        assert!(mentions("try redis queue now", "redis queue"));
        assert!(!mentions("the celery worker", "e"));
        assert!(!mentions("alpinelinux", "alpine"));
        assert!(!mentions("nothing", ""));
        assert!(!mentions("", "x"));
        assert!(mentions("café au lait", "café"));
        assert!(
            !mentions("cafés", "café"),
            "accented letters are word characters"
        );
        assert!(cross_mentions("celery", "celery worker pool"));
        assert!(!cross_mentions("cel", "celery"));
    }
}
