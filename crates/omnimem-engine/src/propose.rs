//! From signals to suggestions: the reinforcement gate, and what gets past it.
//!
//! One failure in one session is an accident. The same failure in several is
//! something worth remembering, and that is the whole of the gate: a pattern
//! is suggested once it has turned up in `DAYDREAM_MIN_SESSIONS` distinct
//! sessions, counted over everything ever read, not the latest batch. A
//! session the agent reported itself counts half, since the model chose what
//! to say.
//!
//! Three kinds of thing get past it:
//!
//! - a failure that was put right becomes an **experience**: what failed, and
//!   what was said once it worked
//! - a failure nothing ever put right becomes a **dead end**, which feeds the
//!   graveyard once it is accepted
//! - corrections on one topic become a **preference**, in the person's own
//!   words
//!
//! Each lands as a memory with `trust = candidate`, `provenance = concluded`
//! and `origin = daydream`, written that way in one transaction. It is a
//! suggestion: a person confirms or rejects it in the settings panel or with
//! `omnimem trust`, and no MCP tool can. Until then a suggested dead end warns
//! nobody and the guard doesn't act on it (`abandoned_entries`). A pattern is
//! suggested once: rejecting the memory, or forgetting it, doesn't bring it
//! back.
//!
//! All of this is deterministic. The same signals give the same suggestions,
//! with the same words. A model is only ever asked to reword one that has
//! already been made, from its scrubbed text, and only under `DAYDREAM_LLM`.

use std::collections::{BTreeMap, BTreeSet};

use omnimem_scrub::{CleanText, RawText, Scrubber};
use omnimem_store::{DaydreamSignal, Fields, Op, Origin, op};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::daydream::{self, RECOVERY, TOOL_ERROR, USER_CORRECTION};
use crate::logs::{ImportOptions, LogImport};
use crate::options::RememberOptions;
use crate::trust::CANDIDATE;
use crate::{Engine, Result};

/// The `origin` of a memory daydream suggested.
pub const ORIGIN: &str = "daydream";

/// The kv hash of what has been suggested: a pattern's id to the memory it
/// became. It is `meta:`, so it travels in a backup with the memories.
const PROPOSED: &str = "meta:daydream:proposed";

/// How alike two corrections have to be to be about the same thing.
const SAME_TOPIC: f32 = 0.6;

/// The separator `daydream::detect` puts between a command and its error.
const ARROW: &str = " → ";

/// One suggestion daydream made.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// The memory it became.
    pub key: String,
    /// `experience`, `dead_end` or `preference`.
    pub kind: &'static str,
    pub project: String,
    /// How many sessions it was seen in.
    pub sessions: usize,
    /// The clients it was seen in. One means it is filed under that client.
    pub clients: Vec<String>,
}

/// What a daydream did.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Daydream {
    /// What was read first, when logs were read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported: Option<LogImport>,
    /// Sessions the detectors ran over again from their digests.
    pub sessions_daydreamed: usize,
    pub signals: usize,
    pub suggestions: Vec<Suggestion>,
    /// Patterns past the gate that had been suggested before.
    pub already_suggested: usize,
    /// Patterns past the gate that a memory already says.
    pub already_known: usize,
    /// Patterns seen, and not yet in enough sessions.
    pub waiting: usize,
    /// Suggestions that couldn't be written, and will be tried again.
    #[serde(skip_serializing_if = "is_zero")]
    pub failed: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A memory daydream suggested, and where it stands (`Engine::daydream_suggested`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggested {
    pub key: String,
    pub namespace: &'static str,
    pub project: String,
    /// `waiting` for a person, `confirmed` or `rejected` by one.
    pub standing: &'static str,
    /// The sessions it was seen in: each client's id and the session's.
    pub sessions: Vec<(String, String)>,
}

/// What the detectors have found, counted (`Engine::daydream_noticed`).
#[derive(Debug, Default, Serialize)]
pub struct Noticed {
    /// Sessions read, held ones included.
    pub sessions: usize,
    pub sessions_with_signals: usize,
    /// Patterns suggested so far, whatever became of the suggestion.
    pub suggested: usize,
    /// Suggestions no person has confirmed or rejected yet.
    pub waiting: usize,
    pub rows: Vec<NoticedRow>,
}

/// One kind of signal: how many, and in how many sessions.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct NoticedRow {
    pub detector: String,
    /// Why the call failed; empty for a signal that isn't about a call.
    pub error_class: String,
    /// `log` when the client recorded the failure, `output` when the client
    /// had the call down as having worked and its output said otherwise.
    pub read_from: &'static str,
    pub signals: usize,
    pub sessions: usize,
}

/// Everything seen of one pattern.
#[derive(Default)]
struct Seen<'a> {
    /// Each session once, with what it counts for.
    sessions: BTreeMap<(&'a str, &'a str), f64>,
    clients: BTreeSet<&'a str>,
    models: BTreeSet<&'a str>,
    signals: Vec<&'a DaydreamSignal>,
}

impl<'a> Seen<'a> {
    fn add(&mut self, signal: &'a DaydreamSignal) {
        let weight = if signal.origin == Origin::AgentReported {
            0.5
        } else {
            1.0
        };
        // A subagent's log is part of the session that started it: the same
        // piece of work mustn't count twice.
        self.sessions
            .insert((&signal.client, root_session(&signal.session_id)), weight);
        self.clients.insert(&signal.client);
        self.models.extend(signal.models.iter().map(String::as_str));
        self.signals.push(signal);
    }

    fn weight(&self) -> f64 {
        self.sessions.values().sum()
    }
}

/// The session a session belongs to: itself, or for a subagent's log (Claude
/// Code's are `<session>/agent-<id>`) the session that started it.
fn root_session(id: &str) -> &str {
    id.split_once("/agent-").map_or(id, |(root, _)| root)
}

/// The failure a signal is about: the last part of its key.
fn failure_of(signal: &DaydreamSignal) -> &str {
    signal.signal_key.rsplit(':').next().unwrap_or_default()
}

/// A count and its noun: `1 session`, `3 sessions`.
fn counted(text: &mut CleanText, count: usize, one: &'static str, many: &'static str) {
    text.push_number(count as u64);
    text.push_static(if count == 1 { one } else { many });
}

/// `text` up to and after the arrow `daydream::detect` put in it, both clean
/// since they are cut from clean text.
fn split_arrow(text: &CleanText) -> (CleanText, CleanText) {
    match text.as_str().find(ARROW) {
        Some(at) => {
            let before = text.as_str()[..at].chars().count();
            let arrow = ARROW.chars().count();
            (text.truncated(before), text.skip_chars(before + arrow))
        }
        None => (text.clone(), CleanText::default()),
    }
}

impl Engine {
    /// Run the detectors over every session that hasn't had them since it
    /// was last read, from its stored digest. An import already does this
    /// for what it reads; this is for sessions restored from a backup, or
    /// released from quarantine, or marked to be done again.
    pub fn daydream_sessions(&self) -> Result<(usize, usize)> {
        let pending = self.store.transcript_sessions_to_daydream()?;
        if pending.is_empty() {
            return Ok((0, 0));
        }
        let gate = self.scrub_gate()?;
        let words = daydream::Words::default();
        let mut sessions = 0;
        let mut signals = 0;
        for session in &pending {
            if let Some(count) = self.store.daydream_pending_signals(session.id, |json| {
                daydream::detect(&daydream::parse_digest(json), &words, &gate)
            })? {
                sessions += 1;
                signals += count;
            }
        }
        Ok((sessions, signals))
    }

    /// The reinforcement gate: suggest every pattern that has now been seen
    /// in enough sessions and hasn't been suggested before.
    pub fn daydream_suggest(&self) -> Result<Daydream> {
        let gate = self.scrub_gate()?;
        let signals = self.store.daydream_signals()?;
        let needed = f64::from(self.config.daydream_min_sessions.max(1));
        let mut suggested = self.store.hash_get_all(PROPOSED)?.unwrap_or_default();
        let mut out = Daydream::default();

        // Failures, by project and by what failed. A failure that was put
        // right anywhere in the project is an experience; one that never
        // was is a dead end.
        let mut recovered: BTreeMap<(&str, &str), Seen<'_>> = BTreeMap::new();
        let mut failed: BTreeMap<(&str, &str), Seen<'_>> = BTreeMap::new();
        let mut corrections: BTreeMap<&str, Vec<&DaydreamSignal>> = BTreeMap::new();
        for signal in &signals {
            let project = signal.project.as_str();
            match signal.detector.as_str() {
                RECOVERY => recovered
                    .entry((project, failure_of(signal)))
                    .or_default()
                    .add(signal),
                TOOL_ERROR => failed
                    .entry((project, failure_of(signal)))
                    .or_default()
                    .add(signal),
                USER_CORRECTION => corrections.entry(project).or_default().push(signal),
                _ => {}
            }
        }
        failed.retain(|pattern, _| !recovered.contains_key(pattern));

        let patterns = recovered
            .iter()
            .map(|(pattern, seen)| ("experience", pattern, seen))
            .chain(
                failed
                    .iter()
                    .map(|(pattern, seen)| ("dead_end", pattern, seen)),
            );
        for (kind, (project, failure), seen) in patterns {
            if seen.weight() < needed {
                out.waiting += 1;
                continue;
            }
            let id = format!("{kind}:{project}:{failure}");
            if suggested.contains_key(&id) {
                out.already_suggested += 1;
                continue;
            }
            // The words come from the first session that still has them.
            let Some((signal, excerpt)) = seen
                .signals
                .iter()
                .map(|s| (*s, gate.scan(&s.excerpt).0))
                .find(|(_, excerpt)| !excerpt.is_empty())
            else {
                continue;
            };
            let (what, how) = split_arrow(&excerpt);
            let sessions = seen.sessions.len();
            // A run that failed isn't the failure of the call that said so.
            let run = signal.error_class == "ci_failure";
            let mut content = CleanText::from_static("Seen in ");
            counted(&mut content, sessions, " session", " sessions");
            if run {
                content.push_static(": CI failed");
                if !how.is_empty() {
                    content.push_static(" at `");
                    content.push(&how);
                    content.push_static("`");
                }
                content.push_static(", as `");
                content.push(&what);
                content.push_static("` reported.");
            } else {
                content.push_static(": `");
                content.push(&what);
                content.push_static("` failed");
                if !how.is_empty() {
                    content.push_static(" with `");
                    content.push(&how);
                    content.push_static("`");
                }
                content.push_static(".");
                // Worth knowing in itself: the agent couldn't have seen it
                // fail from how the command ended.
                if seen.signals.iter().all(|s| s.detail.get("quiet").is_some()) {
                    content.push_static(
                        " The log has it down as having worked each time: the command's exit status was hidden, and the failure was read from what it printed.",
                    );
                }
            }
            let then = signal
                .detail
                .get("then")
                .and_then(Value::as_str)
                .map(|t| gate.scan(&RawText::from(t)).0);
            let edits = signal
                .detail
                .get("edits")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            if kind == "experience" {
                content.push_static(" It was put right");
                if edits > 0 {
                    content.push_static(" after ");
                    counted(&mut content, edits, " edit", " edits");
                }
                content.push_static(", and then it passed.");
                if let Some(then) = then.as_ref().filter(|t| !t.is_empty()) {
                    content.push_static(" What was said once it worked: ");
                    content.push(then);
                }
            } else {
                content.push_static(" Nothing in those sessions put it right.");
            }
            let content = self.reworded(content, &gate);
            let extra = self.origin_fields(seen, &id);
            let experience = if kind == "experience" {
                Some(Experience {
                    outcome: "succeeded",
                    breakthrough: then.filter(|t| !t.is_empty()).map(CleanText::into_string),
                    approach: None,
                })
            } else if run {
                // Nothing was tried and given up: the tool that reported the
                // run is no dead end, and mustn't warn as one.
                None
            } else {
                // What failed is the approach; why is the error it gave.
                Some(Experience {
                    outcome: "abandoned",
                    breakthrough: None,
                    approach: Some((one_line(what.as_str()), one_line(how.as_str()))),
                })
            };
            self.land(
                if run && kind == "dead_end" {
                    "ci_failure"
                } else {
                    kind
                },
                "episodic",
                project,
                &content,
                seen,
                &[id],
                extra,
                experience,
                &mut suggested,
                &mut out,
            )
            .unwrap_or_else(|error| could_not_land(&error, &mut out));
        }

        // Corrections, by what they are about. Two are about the same thing
        // when their words are close enough; each joins the first topic it
        // is close to, in the store's fixed order, so the topics come out
        // the same every time.
        for (project, said) in corrections {
            let mut topics: Vec<(Vec<f32>, CleanText, Seen<'_>)> = Vec::new();
            for signal in said {
                let text = gate.scan(&signal.excerpt).0;
                if text.is_empty() {
                    continue;
                }
                let vector = self.embed(text.as_str())?;
                match topics
                    .iter_mut()
                    .find(|(centre, _, _)| cosine(centre, &vector) >= SAME_TOPIC)
                {
                    Some((_, _, seen)) => seen.add(signal),
                    None => {
                        let mut seen = Seen::default();
                        seen.add(signal);
                        topics.push((vector, text, seen));
                    }
                }
            }
            for (_, text, seen) in &topics {
                if seen.weight() < needed {
                    out.waiting += 1;
                    continue;
                }
                // Known by any of the corrections in it, so a topic that
                // gains one isn't suggested again.
                let ids: Vec<String> = seen
                    .signals
                    .iter()
                    .map(|s| format!("preference:{project}:{}", failure_of(s)))
                    .collect();
                if let Some(key) = ids.iter().find_map(|id| suggested.get(id).cloned()) {
                    // A correction that joined a topic already suggested is
                    // noted under the same memory.
                    out.already_suggested += 1;
                    let newcomers: Fields = ids
                        .iter()
                        .filter(|id| !suggested.contains_key(*id))
                        .map(|id| (id.clone(), key.clone()))
                        .collect();
                    if !newcomers.is_empty() {
                        self.store.hash_set(PROPOSED, &newcomers)?;
                        suggested.extend(newcomers);
                    }
                    continue;
                }
                let mut content = CleanText::from_static("Corrected in ");
                counted(&mut content, seen.sessions.len(), " session", " sessions");
                content.push_static(", in these words: ");
                content.push(text);
                let content = self.reworded(content, &gate);
                let extra = self.origin_fields(seen, &ids[0]);
                self.land(
                    "preference",
                    "preference",
                    project,
                    &content,
                    seen,
                    &ids,
                    extra,
                    None,
                    &mut suggested,
                    &mut out,
                )
                .unwrap_or_else(|error| could_not_land(&error, &mut out));
            }
        }
        Ok(out)
    }

    /// The fields that say where a suggestion came from.
    fn origin_fields(&self, seen: &Seen<'_>, id: &str) -> Fields {
        let refs: Vec<Value> = seen
            .signals
            .iter()
            .map(|s| {
                json!({
                    "client": s.client, "session": s.session_id, "turn": s.turn_index,
                    "detector": s.detector, "signal_key": s.signal_key,
                })
            })
            .collect();
        let mut fields = Fields::from([
            ("trust".to_owned(), CANDIDATE.to_owned()),
            ("origin".to_owned(), ORIGIN.to_owned()),
            ("source_refs".to_owned(), Value::Array(refs).to_string()),
            // Kept for readers of the earlier, single-key format.
            (
                "signal_key".to_owned(),
                seen.signals
                    .first()
                    .map(|s| s.signal_key.clone())
                    .unwrap_or_default(),
            ),
            ("daydream_id".to_owned(), id.to_owned()),
        ]);
        // How much of it is an agent's own account of a session, which an
        // agent can make up: `all` or `some`, and nothing when none is.
        let reported = seen
            .sessions
            .values()
            .filter(|weight| **weight < 1.0)
            .count();
        if reported > 0 {
            let how = if reported == seen.sessions.len() {
                "all"
            } else {
                "some"
            };
            fields.insert("origin_reported".to_owned(), how.to_owned());
        }
        // Seen in one client, it is that client's; in several, the project's.
        if seen.clients.len() == 1 {
            fields.insert(
                "origin_client".to_owned(),
                seen.clients
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
        if !seen.models.is_empty() {
            fields.insert(
                "origin_model".to_owned(),
                seen.models.iter().copied().collect::<Vec<_>>().join(", "),
            );
        }
        fields
    }

    /// Write a suggestion as a candidate memory, and note it was made.
    #[allow(clippy::too_many_arguments)]
    fn land(
        &self,
        kind: &'static str,
        namespace: &str,
        project: &str,
        content: &CleanText,
        seen: &Seen<'_>,
        ids: &[String],
        extra: Fields,
        experience: Option<Experience>,
        suggested: &mut Fields,
        out: &mut Daydream,
    ) -> Result<()> {
        // A session's project is whatever its folder was called, and a
        // memory's has to be a name OmniMem can file under.
        let filed = filed_project(project);
        let project = filed.as_str();
        let clients: Vec<String> = seen.clients.iter().map(|c| (*c).to_owned()).collect();
        let mut tags = vec!["daydream".to_owned(), kind.replace('_', "-")];
        if let [only] = clients.as_slice() {
            tags.push(format!("client:{only}"));
        }
        let _audit =
            op(Op::new("daydream_suggest").detail(json!({"sessions": seen.sessions.len()})));
        // Not "full": a suggestion isn't sent off for fact extraction. The
        // only model that may read one is the rewording, when it is asked for.
        let written = self.remember_with(
            content.as_str(),
            &RememberOptions {
                project: Some(project).filter(|p| !p.is_empty()),
                tags: Some(&tags),
                namespace,
                mode: Some("raw"),
                provenance: Some("concluded"),
                ..RememberOptions::default()
            },
            &extra,
        )?;
        let key = match written.get("existing_key").and_then(Value::as_str) {
            // A memory already says this. The pattern is noted as dealt
            // with, against that memory, and nothing new is suggested.
            Some(existing) => {
                out.already_known += 1;
                existing.to_owned()
            }
            None => {
                let key = written["key"].as_str().unwrap_or_default().to_owned();
                out.suggestions.push(Suggestion {
                    key: key.clone(),
                    kind,
                    project: project.to_owned(),
                    sessions: seen.sessions.len(),
                    clients,
                });
                if let Some(experience) = experience {
                    let approaches = experience
                        .approach
                        .filter(|(name, _)| {
                            name.chars().count() >= crate::lifecycle::MIN_TOPIC_CHARS
                        })
                        .map(|(name, reason)| {
                            let reason = if reason.is_empty() {
                                "it kept failing".to_owned()
                            } else {
                                reason
                            };
                            vec![Map::from_iter([
                                ("name".to_owned(), Value::String(name)),
                                ("type".to_owned(), Value::String("approach".to_owned())),
                                ("reason".to_owned(), Value::String(reason)),
                            ])]
                        });
                    let sessions = seen.sessions.len();
                    self.record_experience(
                        &key,
                        if sessions >= 4 { 4 } else { 3 },
                        experience.outcome,
                        i64::try_from(sessions).unwrap_or(1),
                        approaches,
                        experience.breakthrough.as_deref(),
                        None,
                        None,
                    )?;
                }
                self.invalidate_abandoned_cache();
                key
            }
        };
        let noted: Fields = ids.iter().map(|id| (id.clone(), key.clone())).collect();
        self.store.hash_set(PROPOSED, &noted)?;
        suggested.extend(noted);
        Ok(())
    }

    /// A suggestion's words, put better by the model when `DAYDREAM_LLM` is
    /// on and a model is configured. The model sees scrubbed text and
    /// nothing else, and what it writes goes through the gate before it is
    /// used. Anything short of a usable answer leaves the words as they were.
    fn reworded(&self, content: CleanText, gate: &Scrubber) -> CleanText {
        if !self.config.daydream_llm {
            return content;
        }
        let Some(llm) = self.llm_for(&self.config.fact_extraction_model) else {
            return content;
        };
        let prompt = format!(
            "Rewrite this note so it reads as one or two plain sentences a developer would write to remember \
             what happened. Keep every command, error message and placeholder such as [redacted:...] exactly \
             as it is. Add nothing that isn't in it. Reply with the rewritten note only.\n\n{}",
            content.as_str()
        );
        match llm.complete(&self.config.fact_extraction_model, &prompt, 400) {
            Ok(reply) => {
                let reply = gate.scan(&RawText::new(reply.trim().to_owned())).0;
                let length = reply.as_str().chars().count();
                if (20..=crate::tools::MAX_SHORT_TEXT).contains(&length) {
                    reply
                } else {
                    content
                }
            }
            Err(_) => content,
        }
    }

    /// Daydream now: read what is new in every client's logs (when `read`
    /// is set), run the detectors over any session still waiting for them,
    /// and suggest what has now been seen often enough. A person asks for
    /// this; nothing calls it on a timer.
    pub fn daydream_now(&self, read: bool) -> Result<Daydream> {
        let imported = if read {
            Some(self.import_all_logs(&ImportOptions::new(Origin::Disk))?)
        } else {
            None
        };
        let (sessions_daydreamed, signals) = self.daydream_sessions()?;
        let mut done = self.daydream_suggest()?;
        done.signals = signals + imported.as_ref().map_or(0, |i| i.signals);
        done.sessions_daydreamed = sessions_daydreamed;
        done.imported = imported;
        Ok(done)
    }

    /// What the detectors have found so far, as counts: which detector, why
    /// the call failed, and whether the client's log recorded the failure or
    /// it was read from the call's own output. For seeing what a rule is
    /// worth over real sessions. Nothing here comes from a session's words,
    /// and held sessions aren't counted.
    pub fn daydream_noticed(&self) -> Result<Noticed> {
        let signals = self.store.daydream_signals()?;
        // A session, by its client and its id.
        type Sessions<'a> = BTreeSet<(&'a str, &'a str)>;
        let mut rows: BTreeMap<(&str, &str, bool), (usize, Sessions<'_>)> = BTreeMap::new();
        let mut with_signals: Sessions<'_> = BTreeSet::new();
        for signal in &signals {
            let session = (signal.client.as_str(), signal.session_id.as_str());
            with_signals.insert(session);
            let quiet = signal.detail.get("quiet").is_some();
            let row = rows
                .entry((signal.detector.as_str(), signal.error_class.as_str(), quiet))
                .or_default();
            row.0 += 1;
            row.1.insert(session);
        }
        Ok(Noticed {
            sessions: self.store.transcript_session_count()?,
            sessions_with_signals: with_signals.len(),
            suggested: self
                .store
                .hash_get_all(PROPOSED)?
                .map_or(0, |all| all.len()),
            waiting: self.daydream_waiting()?,
            rows: rows
                .into_iter()
                .map(|((detector, class, quiet), (count, sessions))| NoticedRow {
                    detector: detector.to_owned(),
                    error_class: class.to_owned(),
                    read_from: if quiet { "output" } else { "log" },
                    signals: count,
                    sessions: sessions.len(),
                })
                .collect(),
        })
    }

    /// Every memory daydream suggested, whatever became of it, newest first:
    /// what a person has confirmed, rejected and not yet looked at. For the
    /// panel, which is where a person reads them; the sessions each was seen
    /// in are named by client and id, never quoted.
    pub fn daydream_suggested(&self) -> Result<Vec<Suggested>> {
        use omnimem_core::Namespace;
        use omnimem_store::MemoryFilter;
        let filter = MemoryFilter {
            present_any: vec!["daydream_id".to_owned()],
            ..MemoryFilter::default()
        };
        let fields = [
            "origin",
            "trust",
            "trust_prior",
            "source_refs",
            "project",
            "state",
        ];
        let mut out = Vec::new();
        for namespace in [Namespace::Episodic, Namespace::Preference] {
            for (key, row) in self.store.list_memories(namespace, &filter, &fields)? {
                if row.get("origin").map(String::as_str) != Some(ORIGIN) {
                    continue;
                }
                let mut sessions: BTreeSet<(String, String)> = BTreeSet::new();
                let refs = row
                    .get("source_refs")
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                for seen in refs
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let (Some(client), Some(session)) =
                        (seen["client"].as_str(), seen["session"].as_str())
                    {
                        sessions.insert((client.to_owned(), session.to_owned()));
                    }
                }
                let trust = omnimem_store::trust_of(&row);
                out.push(Suggested {
                    standing: if unaccepted_suggestion(&row) {
                        "waiting"
                    } else if trust == crate::trust::REJECTED {
                        "rejected"
                    } else {
                        "confirmed"
                    },
                    namespace: namespace.as_str(),
                    project: row.get("project").cloned().unwrap_or_default(),
                    sessions: sessions.into_iter().collect(),
                    key,
                });
            }
        }
        // Keys are ULIDs, so key order is time order.
        out.sort_by(|a, b| b.key.rsplit(':').next().cmp(&a.key.rsplit(':').next()));
        Ok(out)
    }

    /// How many suggestions are waiting for a person, for the dashboard.
    pub fn daydream_waiting(&self) -> Result<usize> {
        Ok(self
            .unconfirmed_with(None, usize::MAX, &["origin"])?
            .iter()
            .filter(|(_, row)| row.get("origin").map(String::as_str) == Some(ORIGIN))
            .count())
    }
}

/// Whether a memory is something daydream suggested that no person has
/// accepted: still a candidate, or disputed from being one (a contradiction
/// a model confirmed disputes both sides, whoever wrote them). Its dead ends
/// don't warn, the guard doesn't act on them, and it isn't drafted into a
/// project's context.
pub(crate) fn unaccepted_suggestion(row: &Fields) -> bool {
    use crate::trust::{CANDIDATE, DISPUTED};
    let trust = omnimem_store::trust_of(row);
    row.get("origin").map(String::as_str) == Some(ORIGIN)
        && (trust == CANDIDATE
            || (trust == DISPUTED && row.get("trust_prior").map(String::as_str) == Some(CANDIDATE)))
}

/// What a recall says beside something daydream suggested that nobody has
/// accepted, so an agent that is handed it knows what it is: a lead and not
/// a memory. `None` for anything else, an accepted suggestion included.
pub(crate) fn caveat(row: &Fields) -> Option<&'static str> {
    if !unaccepted_suggestion(row) {
        return None;
    }
    Some(match row.get("origin_reported").map(String::as_str) {
        Some("all") => CAVEAT_REPORTED,
        _ => CAVEAT,
    })
}

/// The caveat on a suggestion drawn from logs OmniMem read itself.
pub const CAVEAT: &str = concat!(
    "Suggested by daydream from session logs, and not yet confirmed by a person. ",
    "A lead to check, not something established."
);
/// And on one resting only on sessions an agent reported.
pub const CAVEAT_REPORTED: &str = concat!(
    "Suggested by daydream from sessions an agent reported itself, which OmniMem could not ",
    "check against a log, and not yet confirmed by a person. Verify it before acting on it."
);

/// One suggestion couldn't be written. It is counted and the rest go on: a
/// pattern that fails every time must not stand in front of every other.
/// Nothing of the suggestion is logged, only why.
fn could_not_land(error: &crate::EngineError, out: &mut Daydream) {
    tracing::warn!(%error, "daydream couldn't write a suggestion");
    out.failed += 1;
}

/// A session's project as a memory's: the characters a project name may
/// have, with a hyphen for each that it may not, and no longer than one may
/// be. A folder can be called anything (`c++`, `café`, `app (copy)`), and one
/// that couldn't be filed would stop everything after it being suggested.
fn filed_project(project: &str) -> String {
    let mapped: String = project
        .trim()
        .chars()
        .take(200)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ') {
                c
            } else {
                '-'
            }
        })
        .collect();
    mapped.trim().to_owned()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let scale = norm(a) * norm(b);
    if scale > 0.0 { dot / scale } else { 0.0 }
}

/// The experience a suggestion records, beside its words.
struct Experience {
    outcome: &'static str,
    breakthrough: Option<String>,
    /// A dead end's name and the reason it was one.
    approach: Option<(String, String)>,
}

/// Text on one line and no longer than a name may be: an approach's name is
/// matched against what an agent proposes, and can't hold a line break.
fn one_line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(crate::lifecycle::MAX_TOPIC_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subagents_session_is_its_parents() {
        assert_eq!(root_session("dba0082e/agent-a1b2"), "dba0082e");
        assert_eq!(root_session("dba0082e"), "dba0082e");
    }

    #[test]
    fn an_approach_name_is_one_line() {
        assert_eq!(
            one_line("cargo test \\\n  -p x\t--release"),
            "cargo test \\ -p x --release"
        );
        assert_eq!(one_line("a\u{7}b"), "ab");
    }

    #[test]
    fn an_excerpt_splits_at_its_arrow() {
        let gate = omnimem_scrub::Scrubber::builder().build().unwrap();
        let text = gate
            .scan(&RawText::from(
                "cargo test → error[E0308]: mismatched types",
            ))
            .0;
        let (what, how) = split_arrow(&text);
        assert_eq!(
            (what.as_str(), how.as_str()),
            ("cargo test", "error[E0308]: mismatched types")
        );
        let plain = gate.scan(&RawText::from("just a command")).0;
        assert_eq!(split_arrow(&plain).1.as_str(), "");
    }
}
