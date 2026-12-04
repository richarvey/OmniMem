//! Tool arguments: names, types and defaults as the 6.x signatures had them.

use omnimem_engine::DomainFilter;
use rmcp::schemars::JsonSchema;
use serde::Deserialize;

fn episodic() -> String {
    "episodic".to_owned()
}

fn paragraphs() -> String {
    "paragraphs".to_owned()
}

fn five() -> i64 {
    5
}

fn ten() -> i64 {
    10
}

fn snippet() -> i64 {
    150
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
#[schemars(crate = "rmcp::schemars")]
pub struct NoArgs {}

/// One domain (a comma-separated string works too) or a list of them.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(untagged)]
pub enum DomainArg {
    List(Vec<String>),
    One(String),
}

impl From<DomainArg> for DomainFilter {
    fn from(arg: DomainArg) -> Self {
        match arg {
            DomainArg::List(v) => Self::Many(v),
            DomainArg::One(s) => Self::One(s),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Remember {
    /// The memory: one focused fact, decision, bug or preference.
    pub content: String,
    /// Project it belongs to.
    #[serde(default)]
    pub project: Option<String>,
    /// Short labels, e.g. rust, decision, gotcha.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// episodic (default), knowledge, preference or project.
    #[serde(default = "episodic")]
    pub namespace: String,
    /// Store even if a near-duplicate exists.
    #[serde(default)]
    pub force: bool,
    /// full (default) also extracts facts; raw stores it verbatim.
    #[serde(default)]
    pub mode: Option<String>,
    /// own, open, restricted, unknown, or an identifier such as cc-by-4.0.
    #[serde(default)]
    pub licence: Option<String>,
    /// asserted (the person said it), concluded (your inference) or retrieved
    /// (copied).
    #[serde(default)]
    pub provenance: Option<String>,
    /// When it became true, if not now: a date, timestamp or phrase.
    #[serde(default)]
    pub valid_from: Option<String>,
    /// When it stopped being true, if it has.
    #[serde(default)]
    pub valid_to: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RememberDocument {
    /// The whole document.
    pub content: String,
    /// paragraphs (default), sentences, turn_pairs or fixed_tokens.
    #[serde(default = "paragraphs")]
    pub chunk_strategy: String,
    /// Project every chunk belongs to.
    #[serde(default)]
    pub project: Option<String>,
    /// Labels for every chunk.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// episodic (default), knowledge, preference or project.
    #[serde(default = "episodic")]
    pub namespace: String,
    /// Words per chunk for fixed_tokens (default 200).
    #[serde(default)]
    pub chunk_size: Option<i64>,
    /// As remember()'s mode.
    #[serde(default)]
    pub mode: Option<String>,
    /// As remember()'s licence.
    #[serde(default)]
    pub licence: Option<String>,
    /// As remember()'s provenance.
    #[serde(default)]
    pub provenance: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Recall {
    /// What you want to know, in plain words; matched by meaning.
    pub query: String,
    /// Most results to return; weak matches are dropped.
    #[serde(default = "five")]
    pub top_k: i64,
    /// Any of episodic, project, knowledge, preference. Default: all.
    #[serde(default)]
    pub namespaces: Option<Vec<String>>,
    /// Only this project's memories (exact name).
    #[serde(default)]
    pub project_filter: Option<String>,
    /// Also search rephrasings by Claude (needs an API key).
    #[serde(default)]
    pub expand_queries: Option<bool>,
    /// Search every project declaring this kind of work, e.g. python.
    #[serde(default)]
    pub domain_filter: Option<DomainArg>,
    /// Only what was true at this time: a date, timestamp or phrase.
    #[serde(default)]
    pub valid_at: Option<String>,
    /// Only what OmniMem believed at this time.
    #[serde(default)]
    pub known_at: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecallIndex {
    /// What you want to know, in plain words; matched by meaning.
    pub query: String,
    /// Most results to return; weak matches are dropped.
    #[serde(default = "ten")]
    pub top_k: i64,
    /// Any of episodic, project, knowledge, preference. Default: all.
    #[serde(default)]
    pub namespaces: Option<Vec<String>>,
    /// Only this project's memories (exact name).
    #[serde(default)]
    pub project_filter: Option<String>,
    /// Characters of each memory to show.
    #[serde(default = "snippet")]
    pub snippet_length: i64,
    /// Also search rephrasings by Claude (needs an API key).
    #[serde(default)]
    pub expand_queries: Option<bool>,
    /// Search every project declaring this kind of work, e.g. python.
    #[serde(default)]
    pub domain_filter: Option<DomainArg>,
    /// Only what was true at this time: a date, timestamp or phrase.
    #[serde(default)]
    pub valid_at: Option<String>,
    /// Only what OmniMem believed at this time.
    #[serde(default)]
    pub known_at: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecallDetail {
    /// Memory keys, from recall_index().
    pub keys: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Deprioritise {
    /// A memory key (mem:...), or words matching it near-exactly.
    pub key_or_query: String,
    /// Why; kept with the memory.
    pub reason: String,
    /// Words that, in a later query, offer it back.
    #[serde(default)]
    pub reinstate_hints: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Archive {
    /// A memory key (mem:...), or words matching it near-exactly.
    pub key_or_query: String,
    /// Why; kept with the memory.
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct EndValidity {
    /// Memory key, e.g. mem:episodic:01ABC.
    pub key: String,
    /// When it stopped being true (default now).
    #[serde(default)]
    pub valid_to: Option<String>,
    /// Why; kept with the memory.
    #[serde(default)]
    pub reason: Option<String>,
}

/// One turn of a reported session.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SessionTurn {
    /// user, assistant, system or tool.
    pub role: String,
    /// What was said.
    #[serde(default)]
    pub text: String,
    /// The tool this turn used, if any.
    #[serde(default)]
    pub tool: Option<String>,
    /// What the tool was asked: the command, path or query.
    #[serde(default)]
    pub input: Option<String>,
    /// What came back, or its first part.
    #[serde(default)]
    pub output: Option<String>,
    /// ok or error.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Exit status, for a command.
    #[serde(default)]
    pub exit_code: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SubmitSessionLog {
    /// The client's id: claude-ai, claude-desktop, le-chat, lumo, gitlab-duo,
    /// open-design, hermes.
    pub client: String,
    /// The session's turns, in order.
    pub turns: Vec<SessionTurn>,
    /// The model that ran it.
    #[serde(default)]
    pub model: Option<String>,
    /// Project the session worked on.
    #[serde(default)]
    pub project: Option<String>,
    /// The client's own session id, if any.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct KeyOrQuery {
    /// A memory key (mem:...), or words matching inactive memories.
    pub key_or_query: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Retag {
    /// Memory key, e.g. mem:episodic:01ABC.
    pub key: String,
    /// The complete new list; [] clears. Not with add or remove.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Tags to add.
    #[serde(default)]
    pub add: Option<Vec<String>>,
    /// Tags to remove.
    #[serde(default)]
    pub remove: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Forget {
    /// A memory key (mem:...), or words matching it near-exactly.
    pub key_or_query: String,
    /// true deletes; false (default) only previews.
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SuppressTopic {
    /// Word or phrase to hide (3-200 characters); matches any memory containing
    /// it.
    pub topic: String,
    /// Why; shown by list_suppressions().
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Topic {
    /// The topic as list_suppressions() shows it.
    pub topic: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct FindDuplicates {
    /// episodic (default), project, knowledge or preference.
    #[serde(default = "episodic")]
    pub namespace: String,
    /// Similarity from 0 to 1 that counts as duplicate (default 0.92).
    #[serde(default)]
    pub threshold: Option<f64>,
    /// Only this project's memories (exact name).
    #[serde(default)]
    pub project_filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DumpToFile {
    /// File name ending .json. Default: memory_backup_<date>_<time>.json.
    #[serde(default)]
    pub filename: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RestoreFromFile {
    /// A backup's name, from list_backups().
    pub filename: String,
    /// true (default) previews; false restores.
    #[serde(default = "yes")]
    pub dry_run: bool,
}

fn one() -> i64 {
    1
}

fn seven() -> i64 {
    7
}

fn twenty() -> i64 {
    20
}

fn hundred() -> i64 {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecordExperience {
    /// The memory this work is recorded on.
    pub key: String,
    /// 1 to 5: 1 worked first time, 5 nearly abandoned.
    pub effort_score: i64,
    /// succeeded, pivoted or abandoned.
    pub outcome: String,
    /// Number of attempts.
    #[serde(default = "one")]
    pub iterations: i64,
    /// Each {name, type, reason}; type is library, approach, tool, pattern or
    /// service.
    #[serde(default)]
    pub abandoned_approaches: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// What finally worked.
    #[serde(default)]
    pub breakthrough: Option<String>,
    /// Caveats for next time.
    #[serde(default)]
    pub gotchas: Option<String>,
    /// The rule that holds beyond this incident, if any.
    #[serde(default)]
    pub lesson: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct LogAbandoned {
    /// An existing memory for the work in hand.
    pub key: String,
    /// What was abandoned, as someone would name it.
    pub name: String,
    /// library, approach, tool, pattern or service.
    #[serde(rename = "type")]
    pub kind: String,
    /// Why; a later session is told this.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Key {
    /// Memory key, e.g. mem:episodic:01ABC.
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct OptionalProject {
    /// Only this project. Default: all.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Query {
    /// The library, tool or approach you are about to suggest.
    pub query: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MentionQuery {
    /// The topic that surfaced, or the query you ran.
    pub query: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetProjectContext {
    /// The project's name; the same name updates it.
    pub project_name: String,
    /// What the project is.
    pub description: String,
    /// Languages, frameworks, services.
    pub stack: String,
    /// What it is trying to achieve.
    pub goals: String,
    /// Where the work stands.
    pub current_state: String,
    /// Anything else; omit to keep the stored notes.
    #[serde(default)]
    pub notes: Option<String>,
    /// Kinds of work, e.g. python, docker. Omit to keep them; [] clears.
    #[serde(default)]
    pub domains: Option<DomainArg>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ProjectName {
    /// The project's exact name.
    pub project_name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListProjects {
    /// Only projects declaring this kind of work.
    #[serde(default)]
    pub domain: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CompileProject {
    /// The project's exact name.
    pub project_name: String,
    /// true stores the draft; false (default) only returns it.
    #[serde(default)]
    pub auto_save: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UpdateProjectState {
    /// The project's exact name.
    pub project_name: String,
    /// Where the work stands now.
    pub current_state: String,
    /// New notes; omit to keep the stored ones.
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct BulkProject {
    /// The project's exact name.
    pub project_name: String,
    /// true does it; false (default) only previews.
    #[serde(default)]
    pub confirm: bool,
    /// Also the project's own context entry.
    #[serde(default)]
    pub include_context: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DeprioritiseProject {
    /// The project's exact name.
    pub project_name: String,
    /// true does it; false (default) only previews.
    #[serde(default)]
    pub confirm: bool,
    /// Why; kept with each memory.
    #[serde(default)]
    pub reason: Option<String>,
    /// Also the project's own context entry.
    #[serde(default)]
    pub include_context: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MemoryAudit {
    /// Only this project.
    #[serde(default)]
    pub project: Option<String>,
    /// One namespace; default all four.
    #[serde(default)]
    pub namespace: Option<String>,
    /// List archived memories too.
    #[serde(default)]
    pub include_archived: bool,
    /// Entries per page (max 500).
    #[serde(default = "hundred")]
    pub limit: i64,
    /// Entries to skip.
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Reindex {
    /// One namespace; default all.
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetLicence {
    /// own, open, restricted, unknown, or an identifier such as cc-by-4.0.
    pub licence: String,
    /// Memories to classify (max 200), or use feed_name.
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    /// Every article from this RSS feed.
    #[serde(default)]
    pub feed_name: Option<String>,
    /// Where the classification comes from.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetProvenance {
    /// asserted, concluded or retrieved.
    pub provenance: String,
    /// Memories to reclassify (max 200).
    pub keys: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CheckContradictions {
    /// Scan only memories about this.
    #[serde(default)]
    pub query: Option<String>,
    /// episodic (default), project, knowledge or preference.
    #[serde(default = "episodic")]
    pub namespace: String,
    /// Only this project's memories (exact name).
    #[serde(default)]
    pub project_filter: Option<String>,
    /// Verify pairs with Claude (needs an API key).
    #[serde(default)]
    pub use_api: bool,
    /// resolve records a decision on a pair; default is the scan.
    #[serde(default)]
    pub mode: Option<String>,
    /// resolve: one memory of the pair.
    #[serde(default)]
    pub key_a: Option<String>,
    /// resolve: the other.
    #[serde(default)]
    pub key_b: Option<String>,
    /// supersedes, both_valid, both_wrong, false_positive or reopened.
    #[serde(default)]
    pub outcome: Option<String>,
    /// For supersedes: the key that is current.
    #[serde(default)]
    pub winner: Option<String>,
    /// resolve: why.
    #[serde(default)]
    pub reason: Option<String>,
    /// true or deprioritise hides the loser; archive retires it.
    #[serde(default)]
    pub retire_loser: Option<RetireArg>,
}

/// `retire_loser` as a flag or a word.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(untagged)]
pub enum RetireArg {
    Flag(bool),
    Mode(String),
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Briefing {
    /// The project this session works on.
    #[serde(default)]
    pub project: Option<String>,
    /// Include recent articles.
    #[serde(default = "yes")]
    pub include_knowledge: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecentKnowledge {
    /// How far back (1-365).
    #[serde(default = "seven")]
    pub days: i64,
    /// Only this feed.
    #[serde(default)]
    pub feed_name: Option<String>,
    /// Only articles with one of these topics.
    #[serde(default)]
    pub topics: Option<Vec<String>>,
    /// Most articles (max 50).
    #[serde(default = "twenty")]
    pub limit: i64,
    /// Only this class: own, open, restricted or unknown.
    #[serde(default)]
    pub licence: Option<String>,
}

fn propose() -> String {
    "propose".to_owned()
}

fn two() -> i64 {
    2
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CompileSkill {
    /// Kind of work in kebab-case, e.g. python, code-review.
    pub domain: String,
    /// propose (default) drafts; write asks a person to accept the draft.
    #[serde(default = "propose")]
    pub mode: String,
    /// Memories a lesson must recur in to become a rule.
    #[serde(default = "two")]
    pub min_reinforcement: i64,
    /// Include abandoned approaches as what to avoid.
    #[serde(default = "yes")]
    pub include_graveyard: bool,
    /// Also write SKILL.md here, under the export folder.
    #[serde(default)]
    pub export_path: Option<String>,
    /// One-line description to use for the skill.
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct FindSkills {
    /// A domain (python) or a description of the work.
    pub query_or_domain: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetSkill {
    /// The skill's key, name or domain.
    pub skill_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct Bless {
    /// An episodic memory key (mem:episodic:...).
    pub memory_key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct PromoteKnowledge {
    /// A knowledge key, e.g. mem:knowledge:01ABC.
    pub key: String,
    /// Skill domain to make it eligible for.
    #[serde(default)]
    pub domain: Option<String>,
    /// With domain: remove that eligibility.
    #[serde(default)]
    pub demote: bool,
    /// With domain: [{kind, text}], kind do, watch, dont or note (max 20).
    #[serde(default)]
    pub rules: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
}
