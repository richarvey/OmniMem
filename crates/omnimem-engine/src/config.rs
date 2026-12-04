//! Tunables, with 6.x's environment variables and defaults.

use std::path::PathBuf;
use std::time::Duration;

use omnimem_store::AuditLevel;
use tracing::warn;

/// Whose dead ends may warn a recall or a hook (`GRAVEYARD_SCOPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraveyardScope {
    /// Only dead ends recorded in the projects the caller is working in (and
    /// those with no project at all). A caller with no project sees everything.
    #[default]
    Project,
    /// Every dead end, whichever project recorded it, as 6.x did.
    All,
}

impl GraveyardScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::All => "all",
        }
    }

    /// `project` or `all`, in any case. Anything else is not a scope.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Some(Self::Project),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Who has to say yes before an agent's change takes effect (`HUMAN_APPROVAL`).
/// Read by every gate that has one: skill writes today, contradiction
/// resolution next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HumanApproval {
    /// A person accepts it: through the client (MCP elicitation) or the
    /// settings panel. The agent's say-so is never enough.
    #[default]
    Human,
    /// The agent's call is the approval, as 6.x behaved.
    Agent,
}

impl HumanApproval {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }

    /// `human` or `agent`, in any case. Anything else is not a mode.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human" => Some(Self::Human),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// `TRUST_ENRICHMENT`: the trust a fact or preference the enrichment worker
/// extracts starts with. `candidate` (the default) waits for a person to
/// confirm it; `accepted` is that person deciding once, as a standing
/// policy, that extractions are believed from the start. Only new
/// extractions follow it: what is already stored keeps its trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnrichmentTrust {
    #[default]
    Candidate,
    Accepted,
}

impl EnrichmentTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Accepted => "accepted",
        }
    }

    /// `candidate` or `accepted`, in any case. Anything else isn't a value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "candidate" => Some(Self::Candidate),
            "accepted" => Some(Self::Accepted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    /// `HUMAN_APPROVAL`: `human` (the default) makes an agent's skill write
    /// and contradiction resolution wait for a person; `agent` lets the call
    /// commit, as 6.x did. Each gate can be set apart (#38).
    pub human_approval: HumanApproval,
    /// `HUMAN_APPROVAL_SKILLS`: the skill gate's own setting. `None` follows
    /// `human_approval`. Read through [`EngineConfig::skill_approval`].
    pub human_approval_skills: Option<HumanApproval>,
    /// `HUMAN_APPROVAL_CONTRADICTIONS`: the contradiction gate's own
    /// setting. `None` follows `human_approval`. Read through
    /// [`EngineConfig::contradiction_approval`].
    pub human_approval_contradictions: Option<HumanApproval>,
    /// `TRUST_ENRICHMENT`: what an extracted fact or preference starts as.
    pub trust_enrichment: EnrichmentTrust,
    /// `FACT_EXTRACTION_MODEL`
    pub fact_extraction_model: String,
    /// `QUERY_EXPANSION_MODEL`
    pub query_expansion_model: String,
    /// `CONTRADICTION_MODEL`: tier 2 of the contradiction check, which 6.x
    /// hard-coded.
    pub contradiction_model: String,
    /// `RECALL_EXPAND_COUNT`: variants per expanded query, 1 to 10.
    pub recall_expand_count: i64,
    /// `MEMORY_RECALL_TOP_K`
    pub recall_top_k: i64,
    /// `RECALL_MIN_SCORE`: floor on raw similarity; 0 disables.
    pub recall_min_score: f64,
    /// `RECALL_WEAK_SCORE`: below this a kept result is `weak_match`; 0 disables.
    pub recall_weak_score: f64,
    /// `RECALL_EXPERIENCE_SPAN`: 0 multiplies by the experience weight, as
    /// 6.x did; above 0 the weight adds `(weight - 1) * span` instead.
    pub recall_experience_span: f64,
    /// `RECENCY_DECAY_DAYS`
    pub recency_decay_days: f64,
    /// `ABANDONED_CACHE_TTL_SECONDS`; zero disables the cache.
    pub abandoned_cache_ttl: Duration,
    /// `GRAVEYARD_SCOPE`: `project` keeps a scoped recall's and the hook's
    /// dead-end warnings to their own projects; `all` crosses projects.
    pub graveyard_scope: GraveyardScope,
    /// `AUDIT_LOG`: how much of each change is written to the audit log.
    /// `full` is the only level that keeps memory text.
    pub audit_log: AuditLevel,
    /// `AUDIT_RETENTION_DAYS`: audit rows older than this are pruned by the
    /// maintenance pass; 0, the default since 7.0.11, keeps them for ever,
    /// since `known_at` reads history only as far back as the log goes.
    pub audit_retention_days: u32,
    /// `TRANSCRIPT_RETENTION`: how many days a session log's scrubbed turns
    /// are kept, so the detectors can run over them again. `None`, the
    /// default (`none`), keeps no turn text at all; `scrubbed:<days>` is the
    /// only other value.
    pub transcript_retention_days: Option<u32>,
    /// `DAYDREAM`: whether session logs are read at all, and when.
    pub daydream: DaydreamMode,
    /// `DAYDREAM_SOURCES`: the clients whose logs are read, by id. `None`,
    /// the default, is every client an adapter finds.
    pub daydream_sources: Option<Vec<String>>,
    /// `DAYDREAM_MIN_SESSIONS`: how many sessions a pattern has to turn up
    /// in before it is suggested. A session the agent reported itself
    /// counts half.
    pub daydream_min_sessions: u32,
    /// `DAYDREAM_LLM`: let the configured model reword a suggestion that has
    /// already been made, from its scrubbed text. Off by default.
    pub daydream_llm: bool,
    /// `DEPRIORITISED_WEIGHT`
    pub deprioritised_weight: f64,
    /// `TRUST_DISPUTED_WEIGHT`: how much a memory in a confirmed, unresolved
    /// contradiction counts against an accepted one (#24). A multiplier on
    /// the final score, like the recency decay; the relevance floor reads raw
    /// similarity, so it doesn't move.
    pub trust_disputed_weight: f64,
    /// `TRUST_CANDIDATE_WEIGHT`: the same for an extracted fact or preference
    /// no person has confirmed. 0.9 is about what 90 days of recency costs.
    pub trust_candidate_weight: f64,
    /// `VALIDITY_EXPIRED_WEIGHT`: how much a memory whose `valid_to` has
    /// passed counts in an ordinary recall (#29). It still comes back,
    /// carrying its `valid_to`, so it can't read as true today.
    pub validity_expired_weight: f64,
    /// `DEDUP_SIMILARITY_THRESHOLD`
    pub dedup_threshold: f64,
    /// `CONTRADICTION_SIMILARITY_THRESHOLD`
    pub contradiction_threshold: f64,
    /// `INGEST_MODE`: `full` or `raw`.
    pub ingest_mode: String,
    /// `ENRICHMENT_BATCH_MODE`
    pub enrichment_batch_mode: bool,
    /// `PROJECT_DOMAIN_CACHE_TTL_SECONDS`; zero disables the cache.
    pub domain_cache_ttl: Duration,
    /// `BACKUP_DIR`
    pub backup_dir: PathBuf,
    /// The reading list (`FEEDS_CONFIG_PATH`, or `feeds.yml` beside the
    /// database), which backups can carry and restores merge into. Set by
    /// whoever opens the engine; without it backups hold memories only.
    pub feeds_path: Option<PathBuf>,
    /// `RECALL_EXPAND_QUERIES`: the default for `expand_queries`.
    pub expand_queries: bool,
    /// `STALE_MEMORY_DAYS`: briefing lists active memories untouched this long.
    pub stale_memory_days: i64,
    /// `AUTO_MAINTENANCE_INTERVAL`: briefings per project between maintenance runs; 0 disables.
    pub auto_maintenance_interval: i64,
    /// `OMNIMEM_USER`: the user segment of generated skill keys.
    pub skill_user: String,
    /// `SKILL_MIN_SCORE`: relevance floor for `find_skills`; 0 disables.
    pub skill_min_score: f64,
    /// `SKILL_CLUSTER_THRESHOLD`: similarity that makes two lessons one rule.
    pub skill_cluster_threshold: f64,
    /// `SKILL_DOMAIN_SUGGEST_THRESHOLD`: the did-you-mean guard.
    pub skill_domain_suggest_threshold: f64,
    /// `SKILL_PROPOSAL_TTL_SECONDS`
    pub skill_proposal_ttl: Duration,
    /// `SKILL_EXPORT_DIR`: where `compile_skill(export_path=...)` writes.
    pub skill_export_dir: PathBuf,
    /// `SKILL_FEED_MAX_ARTICLES`: cap on the Feed watch section; 0 disables it.
    pub skill_feed_max_articles: i64,
    /// `SKILL_KNOWLEDGE_WATCH_DAYS`; 0 disables the watch.
    pub skill_knowledge_watch_days: i64,
    /// `SKILL_KNOWLEDGE_WATCH_THRESHOLD`
    pub skill_knowledge_watch_threshold: f64,
    /// `SKILL_SUGGEST_MIN_SIMILARITY`
    pub skill_suggest_min_similarity: f64,
    /// `SKILL_SCAN_INTERVAL_HOURS`; 0 disables the auto scan.
    pub skill_scan_interval_hours: f64,
    /// `SKILL_SCAN_MAX_PROPOSALS`
    pub skill_scan_max_proposals: i64,
    /// `SKILL_SCAN_MIN_POOL`
    pub skill_scan_min_pool: i64,
    /// `SKILL_SCAN_CROSS_PROJECT`
    pub skill_scan_cross_project: bool,
    /// `UPDATE_CHECK`: whether the briefing says a newer release is out.
    pub update_check: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            human_approval: HumanApproval::Human,
            human_approval_skills: None,
            human_approval_contradictions: None,
            trust_enrichment: EnrichmentTrust::Candidate,
            fact_extraction_model: "claude-haiku-5-5".to_owned(),
            query_expansion_model: "claude-haiku-5-5".to_owned(),
            contradiction_model: "claude-haiku-5-5".to_owned(),
            recall_expand_count: 3,
            recall_top_k: 5,
            recall_min_score: 0.15,
            recall_weak_score: 0.40,
            recall_experience_span: 0.0,
            recency_decay_days: 90.0,
            abandoned_cache_ttl: Duration::from_secs(60),
            graveyard_scope: GraveyardScope::Project,
            audit_log: AuditLevel::Lifecycle,
            audit_retention_days: 0,
            transcript_retention_days: None,
            daydream: DaydreamMode::Manual,
            daydream_sources: None,
            daydream_min_sessions: 2,
            daydream_llm: false,
            deprioritised_weight: 0.2,
            trust_disputed_weight: 0.8,
            trust_candidate_weight: 0.9,
            validity_expired_weight: 0.8,
            dedup_threshold: 0.92,
            contradiction_threshold: 0.7,
            ingest_mode: "full".to_owned(),
            enrichment_batch_mode: false,
            domain_cache_ttl: Duration::from_secs(60),
            backup_dir: PathBuf::from("backups"),
            feeds_path: None,
            expand_queries: false,
            stale_memory_days: 30,
            auto_maintenance_interval: 10,
            skill_user: "local".to_owned(),
            skill_min_score: 0.25,
            skill_cluster_threshold: 0.80,
            skill_domain_suggest_threshold: 0.60,
            skill_proposal_ttl: Duration::from_secs(86_400),
            skill_export_dir: PathBuf::from("backups/skills"),
            skill_feed_max_articles: 25,
            skill_knowledge_watch_days: 14,
            skill_knowledge_watch_threshold: 0.35,
            skill_suggest_min_similarity: 0.30,
            skill_scan_interval_hours: 24.0,
            skill_scan_max_proposals: 3,
            skill_scan_min_pool: 3,
            skill_scan_cross_project: true,
            update_check: true,
        }
    }
}

fn text(name: &str) -> Option<String> {
    omnimem_core::env::var(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
    match text(name) {
        None => default,
        Some(raw) => raw.parse().unwrap_or_else(|_| {
            warn!("{name}={raw:?} is not a number; using the default");
            default
        }),
    }
}

/// A float setting clamped into `range`. `NaN` and the infinities parse
/// as floats but poison every comparison they take part in (a `NaN`
/// threshold would let everything or nothing through), so they fall back
/// to the default like a non-number would.
fn float(name: &str, default: f64, range: std::ops::RangeInclusive<f64>) -> f64 {
    let value = number(name, default);
    let value = if value.is_finite() {
        value
    } else {
        warn!("{name}={value} is not a finite number; using the default");
        default
    };
    let clamped = value.clamp(*range.start(), *range.end());
    if clamped != value {
        warn!("{name}={value} is outside {range:?}; using {clamped}");
    }
    clamped
}

const UNIT: std::ops::RangeInclusive<f64> = 0.0..=1.0;
const NON_NEGATIVE: std::ops::RangeInclusive<f64> = 0.0..=f64::MAX;

/// `GRAVEYARD_SCOPE`, falling back to the default (with a warning) on a value
/// that is neither `project` nor `all`, like the numeric settings do.
/// `DAYDREAM`: when session logs are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaydreamMode {
    /// Never. The import commands refuse, and hooks hand nothing over.
    Off,
    /// When a person imports a log or presses Daydream now. The default.
    #[default]
    Manual,
    /// As `manual`, and also after each session a hook reports the end of.
    Hooks,
}

impl DaydreamMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Manual => "manual",
            Self::Hooks => "hooks",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "manual" => Some(Self::Manual),
            "hooks" => Some(Self::Hooks),
            _ => None,
        }
    }
}

fn daydream_mode(default: DaydreamMode) -> DaydreamMode {
    match text("DAYDREAM") {
        None => default,
        Some(raw) => DaydreamMode::parse(&raw).unwrap_or_else(|| {
            warn!("DAYDREAM={raw:?} is not off, manual or hooks; using the default");
            default
        }),
    }
}

/// `TRANSCRIPT_RETENTION` read: `Some(None)` for `none` (or nothing),
/// `Some(Some(days))` for `scrubbed:<days>` with at least one day, and `None`
/// when it is neither.
pub fn parse_transcript_retention(raw: &str) -> Option<Option<u32>> {
    let raw = raw.trim().to_ascii_lowercase();
    if raw.is_empty() || raw == "none" {
        return Some(None);
    }
    raw.strip_prefix("scrubbed:")
        .and_then(|days| days.trim().parse::<u32>().ok())
        .filter(|&days| days >= 1)
        .map(Some)
}

/// What isn't a value keeps nothing, which is the safe way to be wrong.
pub fn transcript_retention_from_env() -> Option<u32> {
    let raw = text("TRANSCRIPT_RETENTION")?;
    parse_transcript_retention(&raw).unwrap_or_else(|| {
        warn!("TRANSCRIPT_RETENTION={raw:?} is not none or scrubbed:<days>; keeping no turn text");
        None
    })
}

fn graveyard_scope(default: GraveyardScope) -> GraveyardScope {
    match text("GRAVEYARD_SCOPE") {
        None => default,
        Some(raw) => GraveyardScope::parse(&raw).unwrap_or_else(|| {
            warn!("GRAVEYARD_SCOPE={raw:?} is not project or all; using the default");
            default
        }),
    }
}

/// `HUMAN_APPROVAL`, falling back to the default (`human`, the safe side)
/// with a warning on a value that is neither `human` nor `agent`.
fn human_approval(default: HumanApproval) -> HumanApproval {
    match text("HUMAN_APPROVAL") {
        None => default,
        Some(raw) => HumanApproval::parse(&raw).unwrap_or_else(|| {
            warn!("HUMAN_APPROVAL={raw:?} is not human or agent; using the default");
            default
        }),
    }
}

/// One gate's own setting: `None` when unset, so it follows
/// `HUMAN_APPROVAL`, and `human` (the safe side) on a value that is neither,
/// with a warning. A typo never opens a gate.
fn gate_approval(name: &str) -> Option<HumanApproval> {
    let raw = text(name)?;
    Some(HumanApproval::parse(&raw).unwrap_or_else(|| {
        warn!("{name}={raw:?} is not human or agent; asking a person");
        HumanApproval::Human
    }))
}

impl EngineConfig {
    /// Who approves an agent's skill write: `HUMAN_APPROVAL_SKILLS`, else
    /// `HUMAN_APPROVAL`.
    pub fn skill_approval(&self) -> HumanApproval {
        self.human_approval_skills.unwrap_or(self.human_approval)
    }

    /// Who approves an agent's contradiction resolution:
    /// `HUMAN_APPROVAL_CONTRADICTIONS`, else `HUMAN_APPROVAL`.
    pub fn contradiction_approval(&self) -> HumanApproval {
        self.human_approval_contradictions
            .unwrap_or(self.human_approval)
    }
}

/// `TRUST_ENRICHMENT`, falling back to the default (`candidate`, the side
/// that asks a person) with a warning on a value that isn't one.
fn trust_enrichment(default: EnrichmentTrust) -> EnrichmentTrust {
    match text("TRUST_ENRICHMENT") {
        None => default,
        Some(raw) => EnrichmentTrust::parse(&raw).unwrap_or_else(|| {
            warn!("TRUST_ENRICHMENT={raw:?} is not candidate or accepted; using candidate");
            default
        }),
    }
}

/// `AUDIT_LOG`, falling back to the default (with a warning) on a value that
/// is not a level. The default is `lifecycle` (#18): state changes and
/// deletes, never memory text, so a typo never stops a log. `off` is still
/// there for anyone who wants nothing kept.
pub fn audit_level_from_env() -> AuditLevel {
    match text("AUDIT_LOG") {
        None => AuditLevel::Lifecycle,
        Some(raw) => AuditLevel::parse(&raw).unwrap_or_else(|| {
            warn!("AUDIT_LOG={raw:?} is not off, lifecycle, writes or full; using lifecycle");
            AuditLevel::Lifecycle
        }),
    }
}

fn flag(name: &str) -> bool {
    text(name).is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

impl EngineConfig {
    /// Read the environment. `default_backup_dir` is used when `BACKUP_DIR`
    /// is unset (the server puts backups beside the database).
    pub fn from_env(default_backup_dir: PathBuf) -> Self {
        let d = Self::default();
        let backup_dir = text("BACKUP_DIR").map_or(default_backup_dir, PathBuf::from);
        let skill_user = text("OMNIMEM_USER")
            .map(|u| crate::domains::normalise_domain(&u))
            .filter(|u| crate::domains::is_valid_domain(u))
            .unwrap_or(d.skill_user);
        Self {
            human_approval: human_approval(d.human_approval),
            human_approval_skills: gate_approval("HUMAN_APPROVAL_SKILLS"),
            human_approval_contradictions: gate_approval("HUMAN_APPROVAL_CONTRADICTIONS"),
            trust_enrichment: trust_enrichment(d.trust_enrichment),
            fact_extraction_model: text("FACT_EXTRACTION_MODEL").unwrap_or(d.fact_extraction_model),
            query_expansion_model: text("QUERY_EXPANSION_MODEL").unwrap_or(d.query_expansion_model),
            contradiction_model: text("CONTRADICTION_MODEL").unwrap_or(d.contradiction_model),
            recall_expand_count: number("RECALL_EXPAND_COUNT", d.recall_expand_count).clamp(1, 10),
            recall_top_k: number("MEMORY_RECALL_TOP_K", d.recall_top_k).clamp(1, 50),
            recall_min_score: float("RECALL_MIN_SCORE", d.recall_min_score, UNIT),
            recall_weak_score: float("RECALL_WEAK_SCORE", d.recall_weak_score, UNIT),
            recall_experience_span: float("RECALL_EXPERIENCE_SPAN", d.recall_experience_span, UNIT),
            recency_decay_days: float("RECENCY_DECAY_DAYS", d.recency_decay_days, NON_NEGATIVE),
            abandoned_cache_ttl: Duration::from_secs(number("ABANDONED_CACHE_TTL_SECONDS", 60)),
            graveyard_scope: graveyard_scope(d.graveyard_scope),
            audit_log: audit_level_from_env(),
            audit_retention_days: number("AUDIT_RETENTION_DAYS", d.audit_retention_days),
            daydream_min_sessions: number("DAYDREAM_MIN_SESSIONS", d.daydream_min_sessions).max(1),
            daydream_llm: text("DAYDREAM_LLM").is_some_and(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "on" | "true" | "1" | "yes")
            }),
            transcript_retention_days: transcript_retention_from_env(),
            daydream: daydream_mode(d.daydream),
            daydream_sources: text("DAYDREAM_SOURCES").map(|raw| {
                raw.split(',')
                    .map(|c| c.trim().to_ascii_lowercase())
                    .filter(|c| !c.is_empty())
                    .collect()
            }),
            deprioritised_weight: float("DEPRIORITISED_WEIGHT", d.deprioritised_weight, UNIT),
            trust_disputed_weight: float("TRUST_DISPUTED_WEIGHT", d.trust_disputed_weight, UNIT),
            trust_candidate_weight: float("TRUST_CANDIDATE_WEIGHT", d.trust_candidate_weight, UNIT),
            validity_expired_weight: float(
                "VALIDITY_EXPIRED_WEIGHT",
                d.validity_expired_weight,
                UNIT,
            ),
            dedup_threshold: float("DEDUP_SIMILARITY_THRESHOLD", d.dedup_threshold, UNIT),
            contradiction_threshold: float(
                "CONTRADICTION_SIMILARITY_THRESHOLD",
                d.contradiction_threshold,
                UNIT,
            ),
            ingest_mode: text("INGEST_MODE")
                .map(|m| m.to_ascii_lowercase())
                .unwrap_or(d.ingest_mode),
            enrichment_batch_mode: flag("ENRICHMENT_BATCH_MODE"),
            domain_cache_ttl: Duration::from_secs(number("PROJECT_DOMAIN_CACHE_TTL_SECONDS", 60)),
            skill_export_dir: text("SKILL_EXPORT_DIR")
                .map_or_else(|| backup_dir.join("skills"), PathBuf::from),
            backup_dir,
            feeds_path: None,
            expand_queries: flag("RECALL_EXPAND_QUERIES"),
            stale_memory_days: number("STALE_MEMORY_DAYS", d.stale_memory_days).max(0),
            auto_maintenance_interval: number(
                "AUTO_MAINTENANCE_INTERVAL",
                d.auto_maintenance_interval,
            )
            .max(0),
            skill_user,
            skill_min_score: float("SKILL_MIN_SCORE", d.skill_min_score, UNIT),
            skill_cluster_threshold: float(
                "SKILL_CLUSTER_THRESHOLD",
                d.skill_cluster_threshold,
                UNIT,
            ),
            skill_domain_suggest_threshold: float(
                "SKILL_DOMAIN_SUGGEST_THRESHOLD",
                d.skill_domain_suggest_threshold,
                UNIT,
            ),
            skill_proposal_ttl: Duration::from_secs(number("SKILL_PROPOSAL_TTL_SECONDS", 86_400)),
            skill_feed_max_articles: number("SKILL_FEED_MAX_ARTICLES", d.skill_feed_max_articles)
                .max(0),
            skill_knowledge_watch_days: number(
                "SKILL_KNOWLEDGE_WATCH_DAYS",
                d.skill_knowledge_watch_days,
            )
            .max(0),
            skill_knowledge_watch_threshold: float(
                "SKILL_KNOWLEDGE_WATCH_THRESHOLD",
                d.skill_knowledge_watch_threshold,
                UNIT,
            ),
            skill_suggest_min_similarity: float(
                "SKILL_SUGGEST_MIN_SIMILARITY",
                d.skill_suggest_min_similarity,
                UNIT,
            ),
            skill_scan_interval_hours: float(
                "SKILL_SCAN_INTERVAL_HOURS",
                d.skill_scan_interval_hours,
                NON_NEGATIVE,
            ),
            skill_scan_max_proposals: number(
                "SKILL_SCAN_MAX_PROPOSALS",
                d.skill_scan_max_proposals,
            )
            .max(0),
            skill_scan_min_pool: number("SKILL_SCAN_MIN_POOL", d.skill_scan_min_pool).max(1),
            skill_scan_cross_project: text("SKILL_SCAN_CROSS_PROJECT")
                .is_none_or(|v| !matches!(v.to_ascii_lowercase().as_str(), "false" | "0" | "no")),
            update_check: crate::release::update_check_enabled(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by whichever test is setting process variables, so tests that
    /// share a name don't run over each other: two of them set and removed
    /// `HUMAN_APPROVAL` in parallel, and one read the other's value.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    std::thread_local! {
        /// How deep this thread's `with_var` calls are nested, so only the
        /// outermost takes the lock.
        static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// The env reader goes through `omnimem_core::env`, so the tests set
    /// real process variables, one test at a time.
    fn with_var<T>(name: &str, value: &str, body: impl FnOnce() -> T) -> T {
        /// Puts the variable back as it was, and the depth with it, when
        /// dropped: after `body` returns or while a failing test unwinds,
        /// so one failure can't leak its setting into the next test.
        struct Restore<'a> {
            name: &'a str,
            before: Option<std::ffi::OsString>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                // SAFETY: dropped before the lock guard below it (locals drop
                // in reverse order), so ENV_LOCK is still held.
                unsafe {
                    match &self.before {
                        Some(value) => std::env::set_var(self.name, value),
                        None => std::env::remove_var(self.name),
                    }
                }
                DEPTH.set(DEPTH.get() - 1);
            }
        }

        let _lock = (DEPTH.get() == 0).then(|| {
            ENV_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        DEPTH.set(DEPTH.get() + 1);
        let _restore = Restore {
            name,
            before: std::env::var_os(name),
        };
        // SAFETY: every test here that sets a variable does so through this
        // function under ENV_LOCK, and the engine reads them only through
        // `from_env`, called inside `body`.
        unsafe { std::env::set_var(name, value) };
        body()
    }

    #[test]
    fn float_settings_reject_nan_and_clamp() {
        let d = EngineConfig::default();
        assert_eq!(
            with_var("OMNIMEM_TEST_NAN", "NaN", || float(
                "OMNIMEM_TEST_NAN",
                0.5,
                UNIT
            )),
            0.5
        );
        assert_eq!(
            with_var("OMNIMEM_TEST_INF", "inf", || float(
                "OMNIMEM_TEST_INF",
                0.5,
                UNIT
            )),
            0.5
        );
        assert_eq!(
            with_var("OMNIMEM_TEST_NEG", "-3", || float(
                "OMNIMEM_TEST_NEG",
                0.5,
                UNIT
            )),
            0.0
        );
        assert_eq!(
            with_var("OMNIMEM_TEST_BIG", "7", || float(
                "OMNIMEM_TEST_BIG",
                0.5,
                UNIT
            )),
            1.0
        );
        assert_eq!(
            with_var("OMNIMEM_TEST_DAYS", "-90", || float(
                "OMNIMEM_TEST_DAYS",
                d.recency_decay_days,
                NON_NEGATIVE
            )),
            0.0
        );
        assert_eq!(float("OMNIMEM_TEST_UNSET", 0.25, UNIT), 0.25);
    }

    #[test]
    fn transcript_retention_keeps_nothing_unless_asked_properly() {
        assert_eq!(EngineConfig::default().transcript_retention_days, None);
        assert_eq!(parse_transcript_retention("none"), Some(None));
        assert_eq!(parse_transcript_retention(""), Some(None));
        assert_eq!(parse_transcript_retention("scrubbed:30"), Some(Some(30)));
        assert_eq!(parse_transcript_retention(" Scrubbed: 7 "), Some(Some(7)));
        for wrong in [
            "scrubbed",
            "scrubbed:0",
            "scrubbed:-1",
            "raw:30",
            "30",
            "yes",
        ] {
            assert_eq!(parse_transcript_retention(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn graveyard_scope_parses_and_refuses_the_rest() {
        assert_eq!(
            EngineConfig::default().graveyard_scope,
            GraveyardScope::Project
        );
        assert_eq!(
            GraveyardScope::parse("project"),
            Some(GraveyardScope::Project)
        );
        assert_eq!(GraveyardScope::parse(" ALL "), Some(GraveyardScope::All));
        assert_eq!(GraveyardScope::parse("global"), None);
        assert_eq!(GraveyardScope::parse(""), None);

        // Through the environment: a good value is taken, a bad one falls
        // back to the default rather than guessing, and unset is the default.
        let read = |value: &str| {
            with_var("GRAVEYARD_SCOPE", value, || {
                EngineConfig::from_env(PathBuf::from("backups")).graveyard_scope
            })
        };
        assert_eq!(read("all"), GraveyardScope::All);
        assert_eq!(read("Project"), GraveyardScope::Project);
        assert_eq!(read("everywhere"), GraveyardScope::Project);
        assert_eq!(
            EngineConfig::from_env(PathBuf::from("backups")).graveyard_scope,
            GraveyardScope::Project
        );
    }

    #[test]
    fn audit_settings_parse_and_a_bad_level_keeps_the_lifecycle_log() {
        let d = EngineConfig::default();
        assert_eq!(d.audit_log, AuditLevel::Lifecycle);
        assert_eq!(d.audit_retention_days, 0);

        let level = |value: &str| {
            with_var("AUDIT_LOG", value, || {
                EngineConfig::from_env(PathBuf::from("backups")).audit_log
            })
        };
        assert_eq!(level("lifecycle"), AuditLevel::Lifecycle);
        assert_eq!(level("Writes"), AuditLevel::Writes);
        assert_eq!(level(" FULL "), AuditLevel::Full);
        assert_eq!(level("off"), AuditLevel::Off);
        // A typo never stops the log, and never starts one with text in it:
        // it gets the default, lifecycle, as unset does.
        assert_eq!(level("everything"), AuditLevel::Lifecycle);
        assert_eq!(level("true"), AuditLevel::Lifecycle);
        assert_eq!(
            EngineConfig::from_env(PathBuf::from("backups")).audit_log,
            AuditLevel::Lifecycle
        );

        let days = |value: &str| {
            with_var("AUDIT_RETENTION_DAYS", value, || {
                EngineConfig::from_env(PathBuf::from("backups")).audit_retention_days
            })
        };
        assert_eq!(days("30"), 30);
        assert_eq!(days("0"), 0);
        assert_eq!(days("-5"), 0, "not a count of days, so the default");
        assert_eq!(days("soon"), 0);
    }

    #[test]
    fn trust_enrichment_parses_and_a_bad_value_asks_a_person() {
        assert_eq!(
            EngineConfig::default().trust_enrichment,
            EnrichmentTrust::Candidate
        );
        let value = |raw: &str| {
            with_var("TRUST_ENRICHMENT", raw, || {
                EngineConfig::from_env(PathBuf::from("backups")).trust_enrichment
            })
        };
        assert_eq!(value("accepted"), EnrichmentTrust::Accepted);
        assert_eq!(value(" Accepted "), EnrichmentTrust::Accepted);
        assert_eq!(value("candidate"), EnrichmentTrust::Candidate);
        assert_eq!(value("yes"), EnrichmentTrust::Candidate);
    }

    #[test]
    fn human_approval_parses_and_refuses_the_rest() {
        assert_eq!(EngineConfig::default().human_approval, HumanApproval::Human);
        assert_eq!(HumanApproval::parse(" AGENT "), Some(HumanApproval::Agent));
        assert_eq!(HumanApproval::parse("human"), Some(HumanApproval::Human));
        assert_eq!(HumanApproval::parse("nobody"), None);
        assert_eq!(HumanApproval::parse(""), None);

        // A bad value falls back to the safe side, not to the agent.
        let read = |value: &str| {
            with_var("HUMAN_APPROVAL", value, || {
                EngineConfig::from_env(PathBuf::from("backups")).human_approval
            })
        };
        assert_eq!(read("agent"), HumanApproval::Agent);
        assert_eq!(read("Human"), HumanApproval::Human);
        assert_eq!(read("robot"), HumanApproval::Human);
    }

    /// #38: each gate follows HUMAN_APPROVAL unless set on its own, and a
    /// bad value for one gate asks a person rather than opening it.
    #[test]
    fn each_gate_defaults_to_human_approval_and_can_be_set_apart() {
        let d = EngineConfig::default();
        assert_eq!(
            (d.skill_approval(), d.contradiction_approval()),
            (HumanApproval::Human, HumanApproval::Human)
        );
        let read = |vars: &[(&str, &str)]| {
            fn nest(vars: &[(&str, &str)]) -> EngineConfig {
                match vars.split_first() {
                    None => EngineConfig::from_env(PathBuf::from("backups")),
                    Some(((name, value), rest)) => with_var(name, value, || nest(rest)),
                }
            }
            let c = nest(vars);
            (c.skill_approval(), c.contradiction_approval())
        };
        use HumanApproval::{Agent, Human};
        assert_eq!(read(&[("HUMAN_APPROVAL", "agent")]), (Agent, Agent));
        assert_eq!(
            read(&[
                ("HUMAN_APPROVAL", "agent"),
                ("HUMAN_APPROVAL_SKILLS", "human")
            ]),
            (Human, Agent)
        );
        assert_eq!(
            read(&[("HUMAN_APPROVAL_CONTRADICTIONS", "agent")]),
            (Human, Agent)
        );
        assert_eq!(read(&[("HUMAN_APPROVAL_SKILLS", "agent")]), (Agent, Human));
        assert_eq!(
            read(&[
                ("HUMAN_APPROVAL", "agent"),
                ("HUMAN_APPROVAL_CONTRADICTIONS", "maybe")
            ]),
            (Agent, Human)
        );
    }

    /// `from_env` with every one of `vars` set for the read. None of the
    /// tests below sets `GRAVEYARD_SCOPE` or `AUDIT_LOG`, which the tests
    /// above also read with the lock released.
    fn read(vars: &[(&str, &str)]) -> EngineConfig {
        match vars.split_first() {
            None => EngineConfig::from_env(PathBuf::from("data/backups")),
            Some(((name, value), rest)) => with_var(name, value, || read(rest)),
        }
    }

    #[test]
    fn every_mode_is_spelt_as_its_setting_spells_it() {
        for scope in [GraveyardScope::Project, GraveyardScope::All] {
            assert_eq!(GraveyardScope::parse(scope.as_str()), Some(scope));
        }
        assert_eq!(GraveyardScope::Project.as_str(), "project");
        assert_eq!(GraveyardScope::All.as_str(), "all");

        for approval in [HumanApproval::Human, HumanApproval::Agent] {
            assert_eq!(HumanApproval::parse(approval.as_str()), Some(approval));
        }
        assert_eq!(HumanApproval::Human.as_str(), "human");
        assert_eq!(HumanApproval::Agent.as_str(), "agent");

        for trust in [EnrichmentTrust::Candidate, EnrichmentTrust::Accepted] {
            assert_eq!(EnrichmentTrust::parse(trust.as_str()), Some(trust));
        }
        assert_eq!(EnrichmentTrust::Candidate.as_str(), "candidate");
        assert_eq!(EnrichmentTrust::Accepted.as_str(), "accepted");
        assert_eq!(EnrichmentTrust::parse("trusted"), None);

        for mode in [DaydreamMode::Off, DaydreamMode::Manual, DaydreamMode::Hooks] {
            assert_eq!(DaydreamMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(DaydreamMode::Off.as_str(), "off");
        assert_eq!(DaydreamMode::Manual.as_str(), "manual");
        assert_eq!(DaydreamMode::Hooks.as_str(), "hooks");
        assert_eq!(DaydreamMode::parse(" HOOKS "), Some(DaydreamMode::Hooks));
        assert_eq!(DaydreamMode::parse("always"), None);
        assert_eq!(DaydreamMode::parse(""), None);
        assert_eq!(DaydreamMode::default(), DaydreamMode::Manual);
    }

    #[test]
    fn daydream_settings_parse_and_a_bad_mode_stays_manual() {
        let d = EngineConfig::default();
        assert_eq!(d.daydream, DaydreamMode::Manual);
        assert_eq!(d.daydream_sources, None);
        assert_eq!(d.daydream_min_sessions, 2);
        assert!(!d.daydream_llm);

        let mode = |value: &str| read(&[("DAYDREAM", value)]).daydream;
        assert_eq!(mode("off"), DaydreamMode::Off);
        assert_eq!(mode(" Hooks "), DaydreamMode::Hooks);
        assert_eq!(mode("manual"), DaydreamMode::Manual);
        assert_eq!(
            mode("on"),
            DaydreamMode::Manual,
            "not a mode, so the default"
        );

        let sources = |value: &str| read(&[("DAYDREAM_SOURCES", value)]).daydream_sources;
        assert_eq!(
            sources(" Claude-Code, ,CURSOR,"),
            Some(vec!["claude-code".to_owned(), "cursor".to_owned()])
        );
        assert_eq!(sources(","), Some(Vec::new()), "set, and naming no client");
        assert_eq!(sources("   "), None, "blank is unset: every client");

        let sessions =
            |value: &str| read(&[("DAYDREAM_MIN_SESSIONS", value)]).daydream_min_sessions;
        assert_eq!(sessions("5"), 5);
        assert_eq!(sessions("0"), 1, "a pattern has to turn up at least once");
        assert_eq!(sessions("-3"), 2, "not a count, so the default");
        assert_eq!(sessions("several"), 2);

        let llm = |value: &str| read(&[("DAYDREAM_LLM", value)]).daydream_llm;
        for on in ["on", "TRUE", "1", "Yes"] {
            assert!(llm(on), "{on}");
        }
        for off in ["off", "0", "enabled", "no"] {
            assert!(!llm(off), "{off}");
        }
    }

    #[test]
    fn transcript_retention_from_the_environment_keeps_nothing_on_a_bad_value() {
        let days =
            |value: &str| with_var("TRANSCRIPT_RETENTION", value, transcript_retention_from_env);
        assert_eq!(days("scrubbed:30"), Some(30));
        assert_eq!(days(" SCRUBBED:7 "), Some(7));
        assert_eq!(days("none"), None);
        assert_eq!(days("scrubbed:0"), None);
        assert_eq!(days("forever"), None);
        assert_eq!(days("raw:30"), None);
        assert_eq!(
            read(&[("TRANSCRIPT_RETENTION", "scrubbed:14")]).transcript_retention_days,
            Some(14)
        );
        assert_eq!(
            read(&[("TRANSCRIPT_RETENTION", "everything")]).transcript_retention_days,
            None
        );
    }

    #[test]
    fn whole_number_settings_are_held_inside_their_ranges() {
        let c = read(&[
            ("RECALL_EXPAND_COUNT", "0"),
            ("MEMORY_RECALL_TOP_K", "500"),
            ("STALE_MEMORY_DAYS", "-5"),
            ("AUTO_MAINTENANCE_INTERVAL", "-1"),
            ("SKILL_FEED_MAX_ARTICLES", "-3"),
            ("SKILL_KNOWLEDGE_WATCH_DAYS", "-1"),
            ("SKILL_SCAN_MAX_PROPOSALS", "-1"),
            ("SKILL_SCAN_MIN_POOL", "0"),
        ]);
        assert_eq!(c.recall_expand_count, 1);
        assert_eq!(c.recall_top_k, 50);
        assert_eq!(c.stale_memory_days, 0);
        assert_eq!(c.auto_maintenance_interval, 0);
        assert_eq!(c.skill_feed_max_articles, 0);
        assert_eq!(c.skill_knowledge_watch_days, 0);
        assert_eq!(c.skill_scan_max_proposals, 0);
        assert_eq!(c.skill_scan_min_pool, 1);

        let c = read(&[
            ("RECALL_EXPAND_COUNT", "99"),
            ("MEMORY_RECALL_TOP_K", "0"),
            ("STALE_MEMORY_DAYS", "45"),
            ("AUTO_MAINTENANCE_INTERVAL", "25"),
            ("SKILL_FEED_MAX_ARTICLES", "5"),
            ("SKILL_KNOWLEDGE_WATCH_DAYS", "30"),
            ("SKILL_SCAN_MAX_PROPOSALS", "8"),
            ("SKILL_SCAN_MIN_POOL", "6"),
        ]);
        assert_eq!(c.recall_expand_count, 10);
        assert_eq!(c.recall_top_k, 1);
        assert_eq!(c.stale_memory_days, 45);
        assert_eq!(c.auto_maintenance_interval, 25);
        assert_eq!(c.skill_feed_max_articles, 5);
        assert_eq!(c.skill_knowledge_watch_days, 30);
        assert_eq!(c.skill_scan_max_proposals, 8);
        assert_eq!(c.skill_scan_min_pool, 6);

        // What isn't a number at all is the default, not zero.
        let d = EngineConfig::default();
        let c = read(&[
            ("RECALL_EXPAND_COUNT", "three"),
            ("MEMORY_RECALL_TOP_K", "5.5"),
            ("STALE_MEMORY_DAYS", "a month"),
            ("SKILL_SCAN_MIN_POOL", ""),
        ]);
        assert_eq!(c.recall_expand_count, d.recall_expand_count);
        assert_eq!(c.recall_top_k, d.recall_top_k);
        assert_eq!(c.stale_memory_days, d.stale_memory_days);
        assert_eq!(c.skill_scan_min_pool, d.skill_scan_min_pool);
    }

    #[test]
    fn durations_are_whole_seconds_and_zero_switches_a_cache_off() {
        let c = read(&[
            ("ABANDONED_CACHE_TTL_SECONDS", "0"),
            ("PROJECT_DOMAIN_CACHE_TTL_SECONDS", "5"),
            ("SKILL_PROPOSAL_TTL_SECONDS", "120"),
        ]);
        assert_eq!(c.abandoned_cache_ttl, Duration::ZERO);
        assert_eq!(c.domain_cache_ttl, Duration::from_secs(5));
        assert_eq!(c.skill_proposal_ttl, Duration::from_secs(120));

        let c = read(&[
            ("ABANDONED_CACHE_TTL_SECONDS", "-1"),
            ("PROJECT_DOMAIN_CACHE_TTL_SECONDS", "soon"),
            ("SKILL_PROPOSAL_TTL_SECONDS", "1.5"),
        ]);
        let d = EngineConfig::default();
        assert_eq!(c.abandoned_cache_ttl, d.abandoned_cache_ttl);
        assert_eq!(c.domain_cache_ttl, d.domain_cache_ttl);
        assert_eq!(c.skill_proposal_ttl, d.skill_proposal_ttl);
    }

    #[test]
    fn every_score_and_weight_is_clamped_to_nought_to_one() {
        const UNIT_SETTINGS: [&str; 13] = [
            "RECALL_MIN_SCORE",
            "RECALL_WEAK_SCORE",
            "RECALL_EXPERIENCE_SPAN",
            "DEPRIORITISED_WEIGHT",
            "TRUST_DISPUTED_WEIGHT",
            "TRUST_CANDIDATE_WEIGHT",
            "VALIDITY_EXPIRED_WEIGHT",
            "DEDUP_SIMILARITY_THRESHOLD",
            "CONTRADICTION_SIMILARITY_THRESHOLD",
            "SKILL_MIN_SCORE",
            "SKILL_CLUSTER_THRESHOLD",
            "SKILL_DOMAIN_SUGGEST_THRESHOLD",
            "SKILL_KNOWLEDGE_WATCH_THRESHOLD",
        ];
        let values = |c: &EngineConfig| {
            [
                c.recall_min_score,
                c.recall_weak_score,
                c.recall_experience_span,
                c.deprioritised_weight,
                c.trust_disputed_weight,
                c.trust_candidate_weight,
                c.validity_expired_weight,
                c.dedup_threshold,
                c.contradiction_threshold,
                c.skill_min_score,
                c.skill_cluster_threshold,
                c.skill_domain_suggest_threshold,
                c.skill_knowledge_watch_threshold,
            ]
        };
        let all = |value: &'static str| {
            let vars: Vec<(&str, &str)> = UNIT_SETTINGS.iter().map(|n| (*n, value)).collect();
            values(&read(&vars))
        };
        assert_eq!(all("0.33"), [0.33; 13]);
        assert_eq!(all("7"), [1.0; 13]);
        assert_eq!(all("-0.5"), [0.0; 13]);
        let defaults = values(&EngineConfig::default());
        assert_eq!(all("NaN"), defaults);
        assert_eq!(all("-inf"), defaults);
        assert_eq!(all("high"), defaults);

        assert_eq!(
            read(&[("SKILL_SUGGEST_MIN_SIMILARITY", "1.5")]).skill_suggest_min_similarity,
            1.0
        );
        assert_eq!(
            read(&[("SKILL_SUGGEST_MIN_SIMILARITY", "0.45")]).skill_suggest_min_similarity,
            0.45
        );
    }

    #[test]
    fn day_and_hour_settings_may_be_large_but_never_negative() {
        let c = read(&[
            ("RECENCY_DECAY_DAYS", "3650"),
            ("SKILL_SCAN_INTERVAL_HOURS", "0.5"),
        ]);
        assert_eq!(c.recency_decay_days, 3650.0);
        assert_eq!(c.skill_scan_interval_hours, 0.5);

        let c = read(&[
            ("RECENCY_DECAY_DAYS", "-90"),
            ("SKILL_SCAN_INTERVAL_HOURS", "-4"),
        ]);
        assert_eq!(c.recency_decay_days, 0.0);
        assert_eq!(
            c.skill_scan_interval_hours, 0.0,
            "which switches the scan off"
        );

        let c = read(&[
            ("RECENCY_DECAY_DAYS", "inf"),
            ("SKILL_SCAN_INTERVAL_HOURS", "daily"),
        ]);
        let d = EngineConfig::default();
        assert_eq!(c.recency_decay_days, d.recency_decay_days);
        assert_eq!(c.skill_scan_interval_hours, d.skill_scan_interval_hours);
    }

    #[test]
    fn switches_read_true_one_and_yes_and_nothing_else() {
        for on in ["true", "TRUE", "1", "Yes"] {
            let c = read(&[("ENRICHMENT_BATCH_MODE", on), ("RECALL_EXPAND_QUERIES", on)]);
            assert!(c.enrichment_batch_mode && c.expand_queries, "{on}");
        }
        for off in ["false", "0", "on", "enabled", " "] {
            let c = read(&[
                ("ENRICHMENT_BATCH_MODE", off),
                ("RECALL_EXPAND_QUERIES", off),
            ]);
            assert!(!c.enrichment_batch_mode && !c.expand_queries, "{off:?}");
        }

        // The cross-project scan is on unless it is plainly switched off.
        let cross =
            |value: &str| read(&[("SKILL_SCAN_CROSS_PROJECT", value)]).skill_scan_cross_project;
        for off in ["false", "FALSE", "0", "No"] {
            assert!(!cross(off), "{off}");
        }
        for on in ["true", "1", "off", "never", " "] {
            assert!(cross(on), "{on:?}");
        }
    }

    #[test]
    fn text_settings_are_trimmed_and_a_blank_one_is_unset() {
        let d = EngineConfig::default();
        let c = read(&[
            ("FACT_EXTRACTION_MODEL", " claude-facts "),
            ("QUERY_EXPANSION_MODEL", "claude-queries"),
            ("CONTRADICTION_MODEL", "   "),
            ("INGEST_MODE", " RAW "),
        ]);
        assert_eq!(c.fact_extraction_model, "claude-facts");
        assert_eq!(c.query_expansion_model, "claude-queries");
        assert_eq!(c.contradiction_model, d.contradiction_model);
        assert_eq!(c.ingest_mode, "raw");
        assert_eq!(
            read(&[("CONTRADICTION_MODEL", "claude-judge")]).contradiction_model,
            "claude-judge"
        );
        // Not checked here: `remember` refuses a mode it doesn't know.
        assert_eq!(
            read(&[("INGEST_MODE", "Sometimes")]).ingest_mode,
            "sometimes"
        );

        let user = |value: &str| read(&[("OMNIMEM_USER", value)]).skill_user;
        assert_eq!(user("ric"), "ric");
        assert_eq!(user(" Ric Harvey "), "ric-harvey");
        assert_eq!(
            user("ric/../root"),
            "local",
            "not a key segment, so the default"
        );
        assert_eq!(user("   "), "local");
    }

    #[test]
    fn skills_are_exported_beside_the_backups_unless_told_otherwise() {
        let c = read(&[("OMNIMEM_TEST_HOLDS_THE_LOCK", "1")]);
        assert_eq!(c.backup_dir, PathBuf::from("data/backups"));
        assert_eq!(c.skill_export_dir, PathBuf::from("data/backups/skills"));
        assert_eq!(c.feeds_path, None, "whoever opens the engine sets it");

        let c = read(&[("BACKUP_DIR", "/srv/omnimem/backups")]);
        assert_eq!(c.backup_dir, PathBuf::from("/srv/omnimem/backups"));
        assert_eq!(
            c.skill_export_dir,
            PathBuf::from("/srv/omnimem/backups/skills")
        );

        let c = read(&[
            ("BACKUP_DIR", "/srv/omnimem/backups"),
            ("SKILL_EXPORT_DIR", "/srv/skills"),
        ]);
        assert_eq!(c.backup_dir, PathBuf::from("/srv/omnimem/backups"));
        assert_eq!(c.skill_export_dir, PathBuf::from("/srv/skills"));
    }

    #[test]
    fn a_config_shows_and_compares_every_setting() {
        let d = EngineConfig::default();
        assert_eq!(d, d.clone());
        let shown = format!("{d:?}");
        for part in [
            "human_approval: Human",
            "trust_enrichment: Candidate",
            "graveyard_scope: Project",
            "audit_log: Lifecycle",
            "transcript_retention_days: None",
            "daydream: Manual",
            "ingest_mode: \"full\"",
            "skill_user: \"local\"",
            "update_check: true",
        ] {
            assert!(shown.contains(part), "{part} not in {shown}");
        }
        let changed = [
            EngineConfig {
                recall_top_k: 6,
                ..d.clone()
            },
            EngineConfig {
                daydream_sources: Some(vec!["cursor".to_owned()]),
                ..d.clone()
            },
            EngineConfig {
                update_check: false,
                ..d.clone()
            },
            EngineConfig {
                feeds_path: Some(PathBuf::from("feeds.yml")),
                ..d.clone()
            },
        ];
        for other in &changed {
            assert_ne!(*other, d);
        }
    }
}
