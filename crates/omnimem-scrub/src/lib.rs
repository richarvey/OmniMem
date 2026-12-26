//! The scrub gate: every transcript passes through here before anything else
//! sees it.
//!
//! A session log is where credentials surface: a command that printed a
//! token, a pasted `.env`, a URL with a password in it. Daydream reads those
//! logs, and anything that got past this gate would land in the store, the
//! embedder, a model's context and the audit log, and recall would helpfully
//! hand it back to a later session. So the gate runs first, it is
//! deterministic (no model, no network: the same rules and input always give
//! the same output) and it fails closed: a rule file that doesn't load stops
//! everything, it doesn't fall back to fewer rules.
//!
//! The types carry the rule. Adapters produce [`RawText`], which can't be
//! printed, serialised or read back out, and the only way to a [`CleanText`]
//! is [`ScanSession::scan`]. Everything downstream accepts `CleanText` only,
//! so a missed scan is a compile error rather than a leak.
//!
//! Rules are gitleaks' format (`rules/builtin.toml`), in five layers: known
//! token formats, credentials in structure (URLs, headers, `.env`, flags),
//! keyword plus entropy, secrets the person registered (by salted hash, see
//! [`KnownSecrets`]) and, only when asked for, personal data.
//!
//! A hit replaces the secret with `[redacted:<rule>#<4 hex>]`. The suffix is a
//! keyed hash of the value, so one secret reads as the same placeholder all
//! through a session ("the key that failed" still makes sense to a detector)
//! and the value can't be recovered from it. Scanning repeats until a pass
//! finds nothing, so what comes out has no span any rule matches, and a
//! second scan of it changes nothing. A rule with `blockAt` drops the
//! whole segment instead, and a session with too many dropped segments is
//! quarantined for a person to look at. A [`Report`] counts what was found,
//! where (segment and character offset) and by which rule, never the value or
//! the text around it.

#![deny(clippy::disallowed_macros)]

mod fingerprint;
mod rules;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

use regex::{Regex, RegexSet, RegexSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use fingerprint::{Fingerprint, KnownSecrets, MAX_KNOWN_LEN, MIN_KNOWN_LEN};

use rules::{Allowlist, Rule};

const BUILTIN_RULES: &str = include_str!("../rules/builtin.toml");
const PII_RULES: &str = include_str!("../rules/pii.toml");

/// The rule id a registered secret's placeholder carries.
pub const KNOWN_SECRET_RULE: &str = "known-secret";

/// Dropped segments in one session before it is held for review.
pub const DEFAULT_QUARANTINE_BLOCKS: u32 = 3;

/// Findings kept per session with their position. Counts stay exact past it;
/// a log with more than this many secrets in it says what it needs to.
pub const MAX_FINDINGS: usize = 10_000;

/// The rule id of a segment dropped because scanning it didn't settle.
pub const OVERFLOW_RULE: &str = "scrub-overflow";

/// Passes over one segment before it is dropped instead. Redacting a secret
/// changes what is next to its neighbours, so a later pass can find something
/// an earlier one couldn't; in practice the second pass finds nothing.
const MAX_PASSES: usize = 6;

/// The most memory the combined rule set may compile to.
const SET_SIZE_LIMIT: usize = 1 << 26;

/// Settings whose values are registered as known secrets by
/// [`Scrubber::from_settings`]: the configuration catalogue's secret kind.
pub const SECRET_SETTINGS: &[&str] = &[
    "MCP_AUTH_TOKEN",
    "OAUTH_ADMIN_PASSWORD",
    "ANTHROPIC_API_KEY",
    "MISTRAL_API_KEY",
    "HF_TOKEN",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{file}: not a valid rule file: {message}")]
    Toml { file: String, message: String },
    #[error("{file}: rule {rule}: the regex doesn't compile: {message}")]
    Regex {
        file: String,
        rule: String,
        message: String,
    },
    #[error("{file}: rule {rule} has no regex (and no path, which would make it a file rule)")]
    MissingRegex { file: String, rule: String },
    #[error("{file}: a rule has no id")]
    MissingId { file: String },
    #[error("{file}: rule {rule}: secretGroup {group} is not a group in its regex")]
    SecretGroup {
        file: String,
        rule: String,
        group: usize,
    },
    #[error("unknown personal-data class {0:?}: use email, phone, ip or tailnet")]
    UnknownPii(String),
    #[error("{setting}: {message}")]
    Setting {
        setting: &'static str,
        message: String,
    },
    #[error("the combined rules don't compile together: {0}")]
    Set(String),
    #[error("{file}: rule id {rule:?} is longer than 64 characters")]
    LongId { file: String, rule: String },
    #[error("no placeholder key: give the builder one (this build can't draw one from the OS)")]
    NoKey,
}

/// Text straight from a transcript, before the gate.
///
/// It has no `Display`, no `Serialize` and no way to read it back out, and its
/// `Debug` says only how long it is, so it can't reach a log line, a store
/// write or a request body by accident. [`ScanSession::scan`] is the only
/// thing that reads it. It can be deserialised (text arriving is raw until
/// scanned) but never serialised.
///
/// ```compile_fail
/// let raw = omnimem_scrub::RawText::from("x");
/// println!("{raw}"); // no Display
/// ```
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>(_: &T) {}
/// needs_serialize(&omnimem_scrub::RawText::from("x"));
/// ```
#[derive(Default, Deserialize)]
#[serde(transparent)]
pub struct RawText(String);

impl RawText {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for RawText {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for RawText {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl fmt::Debug for RawText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawText(<unscanned, {} bytes>)", self.0.len())
    }
}

/// Text that has been through the gate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct CleanText(String);

impl CleanText {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The first `max` characters. Cutting clean text leaves clean text,
    /// though it may cut a placeholder short.
    pub fn truncated(&self, max: usize) -> Self {
        Self(self.0.chars().take(max).collect())
    }

    /// Everything after the first `count` characters: clean text cut from
    /// the other end.
    pub fn skip_chars(&self, count: usize) -> Self {
        Self(self.0.chars().skip(count).collect())
    }

    /// Text written in OmniMem's own source, which no transcript supplied.
    pub fn from_static(text: &'static str) -> Self {
        Self(text.to_owned())
    }

    /// Append more clean text.
    pub fn push(&mut self, more: &CleanText) {
        self.0.push_str(&more.0);
    }

    /// Append a number, which is nobody's secret.
    pub fn push_number(&mut self, number: u64) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{number}");
    }

    /// Append text written in OmniMem's own source.
    pub fn push_static(&mut self, more: &'static str) {
        self.0.push_str(more);
    }
}

impl fmt::Display for CleanText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for CleanText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A class of personal data, scrubbed only when `SCRUB_PII` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PiiClass {
    Email,
    Phone,
    Ip,
    Tailnet,
}

impl PiiClass {
    pub const ALL: [Self; 4] = [Self::Email, Self::Phone, Self::Ip, Self::Tailnet];

    pub fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
            Self::Ip => "ip",
            Self::Tailnet => "tailnet",
        }
    }

    /// `SCRUB_PII`'s value: `off` (or empty) for none, else a comma list.
    pub fn parse_list(text: &str) -> Result<BTreeSet<Self>, Error> {
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("off") {
            return Ok(BTreeSet::new());
        }
        text.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect()
    }
}

impl FromStr for PiiClass {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|c| c.name().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| Error::UnknownPii(s.to_owned()))
    }
}

/// One thing the gate took out: which rule, in which segment, and where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub rule: String,
    pub segment: u64,
    /// Characters, not bytes, from the start of the segment.
    pub offset: u64,
}

/// What a scan found, safe to store, log and show: no values, no context.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Segments (turns, tool outputs) scanned.
    pub segments: u64,
    /// Hits per rule id.
    pub counts: BTreeMap<String, u64>,
    pub findings: Vec<Finding>,
    /// More hits than [`MAX_FINDINGS`]: `counts` has them all, `findings`
    /// only the first.
    pub findings_truncated: bool,
    /// Segments dropped whole by a `blockAt` rule.
    pub dropped_segments: u64,
    /// Held for a person: too many dropped segments to trust the rest.
    pub quarantined: bool,
}

impl Report {
    pub fn total(&self) -> u64 {
        self.counts.values().sum()
    }
}

/// Builds a [`Scrubber`]: the built-in rules, any rule files, personal data
/// classes, registered secrets.
pub struct ScrubberBuilder {
    builtin: bool,
    files: Vec<(String, String)>,
    pii: BTreeSet<PiiClass>,
    known: KnownSecrets,
    key: Option<[u8; 32]>,
    quarantine_blocks: u32,
    allow: Vec<(Option<String>, Allow)>,
}

/// An allowlist entry a person added beside the rule files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Allow {
    /// A value matching this regex is not a secret.
    Regex(String),
    /// A value containing this word (in any case) is not a secret.
    Stopword(String),
}

impl Default for ScrubberBuilder {
    fn default() -> Self {
        Self {
            builtin: true,
            files: Vec::new(),
            pii: BTreeSet::new(),
            known: KnownSecrets::default(),
            key: None,
            quarantine_blocks: DEFAULT_QUARANTINE_BLOCKS,
            allow: Vec::new(),
        }
    }
}

impl ScrubberBuilder {
    /// Leave the built-in rules out (tests, or a gitleaks file meant to
    /// replace them).
    pub fn without_builtin(mut self) -> Self {
        self.builtin = false;
        self
    }

    /// Add a gitleaks-format rule file. A rule with a built-in rule's id
    /// replaces it; `name` is what errors call the file.
    pub fn rules_toml(mut self, name: impl Into<String>, text: impl Into<String>) -> Self {
        self.files.push((name.into(), text.into()));
        self
    }

    pub fn pii(mut self, class: PiiClass) -> Self {
        self.pii.insert(class);
        self
    }

    pub fn pii_classes(mut self, classes: impl IntoIterator<Item = PiiClass>) -> Self {
        self.pii.extend(classes);
        self
    }

    pub fn known_secrets(mut self, known: KnownSecrets) -> Self {
        self.known = known;
        self
    }

    /// The key placeholders' suffixes are hashed with. Keep it stable (the
    /// store keeps one) and the same secret reads the same in every session;
    /// leave it out and a random one is drawn.
    pub fn placeholder_key(mut self, key: [u8; 32]) -> Self {
        self.key = Some(key);
        self
    }

    pub fn quarantine_blocks(mut self, blocks: u32) -> Self {
        self.quarantine_blocks = blocks;
        self
    }

    /// Let a value through: for one rule (by id), or for every rule with
    /// `None`. An entry for a rule the gate doesn't have does nothing, which
    /// errs towards redacting.
    pub fn allow(mut self, rule: Option<&str>, entry: Allow) -> Self {
        self.allow.push((rule.map(str::to_lowercase), entry));
        self
    }

    /// Apply what the settings say. `get` reads a setting (pass
    /// `omnimem_core::env::var`): `SCRUB_RULES_FILE`, `SCRUB_PII` and
    /// `SCRUB_QUARANTINE_BLOCKS`, plus the values of OmniMem's own secret
    /// settings ([`SECRET_SETTINGS`]), registered as known secrets with the
    /// salt the builder already has. Each problem is an error, never a
    /// quietly smaller gate.
    pub fn with_settings(mut self, get: &dyn Fn(&str) -> Option<String>) -> Result<Self, Error> {
        if let Some(path) = get("SCRUB_RULES_FILE").filter(|p| !p.trim().is_empty()) {
            let text = std::fs::read_to_string(path.trim()).map_err(|e| Error::Setting {
                setting: "SCRUB_RULES_FILE",
                message: format!("can't read {}: {e}", path.trim()),
            })?;
            self = self.rules_toml(path.trim().to_owned(), text);
        }
        if let Some(pii) = get("SCRUB_PII") {
            self = self.pii_classes(PiiClass::parse_list(&pii)?);
        }
        if let Some(blocks) = get("SCRUB_QUARANTINE_BLOCKS").filter(|b| !b.trim().is_empty()) {
            let blocks = blocks.trim().parse().map_err(|_| Error::Setting {
                setting: "SCRUB_QUARANTINE_BLOCKS",
                message: format!("{:?} is not a whole number", blocks.trim()),
            })?;
            self = self.quarantine_blocks(blocks);
        }
        for name in SECRET_SETTINGS {
            if let Some(value) = get(name) {
                self.known.add(name, &value);
            }
        }
        Ok(self)
    }

    pub fn build(self) -> Result<Scrubber, Error> {
        let mut rules: Vec<Rule> = Vec::new();
        let mut allowlists: Vec<Allowlist> = Vec::new();
        let mut skipped = 0;
        // OmniMem's own packs: a later rule with an earlier one's id
        // replaces it, and a pack's global allowlists apply to every rule.
        let mut merge = |compiled: rules::Compiled, keep: &dyn Fn(&Rule) -> bool| {
            skipped += compiled.skipped;
            allowlists.extend(compiled.allowlists);
            for rule in compiled.rules.into_iter().filter(|r| keep(r)) {
                match rules.iter_mut().find(|r| r.id == rule.id) {
                    Some(existing) => *existing = rule,
                    None => rules.push(rule),
                }
            }
        };
        if self.builtin {
            merge(rules::parse(BUILTIN_RULES, "builtin.toml")?, &|_| true);
        }
        if !self.pii.is_empty() {
            let wanted: BTreeSet<&str> = self.pii.iter().map(|c| c.name()).collect();
            merge(rules::parse(PII_RULES, "pii.toml")?, &|r| {
                r.pii.as_deref().is_some_and(|c| wanted.contains(c))
            });
        }
        // A person's files only ever add. A rule with a built-in's id runs
        // beside the built-in, never in its place, and a file's own global
        // allowlists apply to that file's rules and no others: gitleaks'
        // own config has a `private-key` rule and a global allowlist, and
        // dropping it in must not take OmniMem's away. What exempts
        // something from a built-in rule is an allowlist entry, which is
        // listed as one.
        for (name, text) in &self.files {
            let compiled = rules::parse(text, name)?;
            skipped += compiled.skipped;
            for mut rule in compiled.rules {
                rule.allowlists.extend(compiled.allowlists.iter().cloned());
                rules.push(rule);
            }
        }
        for (rule, entry) in &self.allow {
            let list = Allowlist::from_entry(entry)?;
            match rule {
                None => allowlists.push(list),
                Some(id) => {
                    for rule in rules.iter_mut().filter(|r| &r.id == id) {
                        rule.allowlists.push(list.clone());
                    }
                }
            }
        }
        // Each id once in what recognises a placeholder, however many rules
        // share it.
        let rule_ids: BTreeSet<&str> = rules.iter().map(|r| r.id.as_str()).collect();
        // One pass over the text that says which rules can match at all. A
        // very large rule file (gitleaks' own 220 rules) makes a set too big
        // to build; then each rule's keywords and regex decide on their own,
        // which finds exactly the same things.
        let set = RegexSetBuilder::new(rules.iter().map(|r| rules::from_go(&r.source)))
            .size_limit(SET_SIZE_LIMIT)
            .dfa_size_limit(SET_SIZE_LIMIT)
            .build()
            .ok();
        let key = match self.key {
            Some(key) => key,
            None => random_key()?,
        };
        let ids = rule_ids
            .iter()
            .map(|id| regex::escape(id))
            .chain([KNOWN_SECRET_RULE.to_owned(), OVERFLOW_RULE.to_owned()])
            .collect::<Vec<_>>()
            .join("|");
        let placeholder = Regex::new(&format!(
            r"\[redacted:(?:{ids})(?:#[0-9a-f]{{4}}|:segment)\]"
        ))
        .map_err(|e| Error::Set(e.to_string()))?;
        Ok(Scrubber {
            rules,
            set,
            allowlists,
            known: self.known,
            key,
            quarantine_blocks: self.quarantine_blocks,
            skipped,
            placeholder,
        })
    }
}

#[cfg(feature = "os-random")]
fn random_key() -> Result<[u8; 32], Error> {
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).expect("the OS random source");
    Ok(key)
}

#[cfg(not(feature = "os-random"))]
fn random_key() -> Result<[u8; 32], Error> {
    Err(Error::NoKey)
}

/// The compiled gate. Build it once and share it: compiling the rules is the
/// expensive part, scanning is cheap.
pub struct Scrubber {
    rules: Vec<Rule>,
    set: Option<RegexSet>,
    allowlists: Vec<Allowlist>,
    known: KnownSecrets,
    key: [u8; 32],
    quarantine_blocks: u32,
    skipped: usize,
    /// A placeholder this gate could have written: a rule id it knows and
    /// either four hex digits or `:segment`. Nothing else is taken for one,
    /// so text can't hide a secret by dressing it up as already redacted.
    placeholder: Regex,
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrubber")
            .field("rules", &self.rules.len())
            .field("known_secrets", &self.known.fingerprints().len())
            .finish_non_exhaustive()
    }
}

/// A rule as the Logs page lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuleInfo {
    pub id: String,
    pub description: String,
    pub blocks: bool,
}

struct Hit {
    start: usize,
    end: usize,
    /// Index into `rules`, or `None` for a registered secret.
    rule: Option<usize>,
}

impl Scrubber {
    pub fn builder() -> ScrubberBuilder {
        ScrubberBuilder::default()
    }

    /// The built-in rules alone, with no personal data and no registered
    /// secrets, shared by everything in the process that wants exactly that.
    #[cfg(feature = "os-random")]
    pub fn builtin() -> &'static Scrubber {
        static BUILTIN: OnceLock<Scrubber> = OnceLock::new();
        BUILTIN.get_or_init(|| {
            Scrubber::builder()
                .build()
                .expect("the built-in rules compile (a test checks)")
        })
    }

    /// The gate as the settings configure it, with nothing from a store:
    /// [`ScrubberBuilder::with_settings`] on an empty builder, the secrets
    /// hashed with a salt that lasts as long as the process.
    #[cfg(feature = "os-random")]
    pub fn from_settings(get: &dyn Fn(&str) -> Option<String>) -> Result<Scrubber, Error> {
        Scrubber::builder()
            .known_secrets(KnownSecrets::with_random_salt())
            .with_settings(get)?
            .build()
    }

    /// The rules in force, in the order they run.
    pub fn rules(&self) -> Vec<RuleInfo> {
        self.rules
            .iter()
            .map(|r| RuleInfo {
                id: r.id.clone(),
                description: r.description.clone(),
                blocks: r.block_at.is_some(),
            })
            .collect()
    }

    /// Rules in the loaded files that match on paths alone, and so never run.
    pub fn skipped_rules(&self) -> usize {
        self.skipped
    }

    /// Whether this many dropped segments since the last review require a hold.
    pub fn should_quarantine(&self, dropped_segments: u64) -> bool {
        self.quarantine_blocks > 0 && dropped_segments >= u64::from(self.quarantine_blocks)
    }

    /// A session: segments scanned through it share a report and a
    /// quarantine count.
    pub fn session(&self) -> ScanSession<'_> {
        ScanSession {
            scrubber: self,
            report: Report::default(),
        }
    }

    /// Carry on a session from the report it had reached, for a caller that
    /// can't hold a [`ScanSession`] between segments.
    pub fn resume(&self, report: Report) -> ScanSession<'_> {
        ScanSession {
            scrubber: self,
            report,
        }
    }

    /// One piece of text on its own, as a one-segment session.
    pub fn scan(&self, raw: &RawText) -> (CleanText, Report) {
        let mut session = self.session();
        let clean = session.scan(raw);
        (clean, session.finish())
    }

    /// A short keyed hash of some raw text: equal for equal text, and no use
    /// for getting the text back without this gate's key. It lets "the same
    /// file content again" be noticed without the content being kept.
    pub fn keyed_hash(&self, raw: &RawText) -> String {
        use std::fmt::Write as _;
        let mut hasher = Sha256::new();
        hasher.update(self.key);
        hasher.update(b"omnimem-scrub keyed hash\0");
        hasher.update(raw.0.as_bytes());
        let digest = hasher.finalize();
        let mut out = String::with_capacity(16);
        for byte in &digest[..8] {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    fn rule_id(&self, rule: Option<usize>) -> &str {
        rule.map_or(KNOWN_SECRET_RULE, |i| self.rules[i].id.as_str())
    }

    fn placeholder(&self, rule: &str, secret: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.key);
        hasher.update(secret.as_bytes());
        let digest = hasher.finalize();
        format!("[redacted:{rule}#{:02x}{:02x}]", digest[0], digest[1])
    }

    /// `text` with every hit replaced by its placeholder. Overlapping hits
    /// merge, so no part of any match survives; the placeholder names the
    /// rule that found the earliest, longest one.
    fn redact(&self, text: &str, merged: &[Hit]) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for hit in merged {
            out.push_str(&text[at..hit.start]);
            out.push_str(&self.placeholder(self.rule_id(hit.rule), &text[hit.start..hit.end]));
            at = hit.end;
        }
        out.push_str(&text[at..]);
        out
    }

    /// The ids of the rules that match somewhere in `raw`, whether or not
    /// another rule's match covers theirs: what a rule's test box shows, and
    /// what gitleaks' own test cases are checked against. A registered
    /// secret counts as [`KNOWN_SECRET_RULE`].
    pub fn matching_rules(&self, raw: &RawText) -> BTreeSet<String> {
        self.find(&raw.0)
            .iter()
            .map(|hit| self.rule_id(hit.rule).to_owned())
            .collect()
    }

    /// Every secret in `text`, as byte ranges and the rule that found it.
    ///
    /// A placeholder this gate wrote is never a secret, and a match that
    /// reaches into one is cut back to the text outside it.
    fn find(&self, text: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        let placeholders: Vec<(usize, usize)> = self
            .placeholder
            .find_iter(text)
            .map(|m| (m.start(), m.end()))
            .collect();
        let mut push = |start: usize, end: usize, rule: Option<usize>| {
            let mut at = start;
            for &(p_start, p_end) in &placeholders {
                if p_end <= at {
                    continue;
                }
                if p_start >= end {
                    break;
                }
                if p_start > at {
                    hits.push(Hit {
                        start: at,
                        end: p_start,
                        rule,
                    });
                }
                at = at.max(p_end);
            }
            if at < end {
                hits.push(Hit {
                    start: at,
                    end,
                    rule,
                });
            }
        };
        let lower = OnceLock::<String>::new();
        let candidates = self.set.as_ref().map(|set| set.matches(text));
        for (index, rule) in self.rules.iter().enumerate() {
            if candidates.as_ref().is_some_and(|c| !c.matched(index)) {
                continue;
            }
            if !rule.keywords.is_empty() {
                let lower = lower.get_or_init(|| text.to_lowercase());
                if !rule.keywords.iter().any(|k| lower.contains(k.as_str())) {
                    continue;
                }
            }
            for caps in rule.regex.captures_iter(text) {
                let whole = caps.get(0).expect("group 0 always matches");
                let secret = match rule.secret_group {
                    Some(group) => caps.get(group),
                    None => (1..caps.len()).find_map(|g| caps.get(g)).or(Some(whole)),
                };
                let Some(secret) = secret.filter(|m| !m.is_empty()) else {
                    continue;
                };
                if let Some(threshold) = rule.entropy
                    && rules::shannon_entropy(secret.as_str()) <= threshold
                {
                    continue;
                }
                let line = line_around(text, whole.start(), whole.end());
                if rule
                    .allowlists
                    .iter()
                    .chain(&self.allowlists)
                    .any(|a| a.allows(secret.as_str(), whole.as_str(), line))
                {
                    continue;
                }
                push(secret.start(), secret.end(), Some(index));
            }
        }
        for (start, end) in self.known.find(text) {
            push(start, end, None);
        }
        hits.sort_by(|a, b| {
            a.start
                .cmp(&b.start)
                .then(b.end.cmp(&a.end))
                .then(a.rule.cmp(&b.rule))
        });
        hits
    }
}

/// Overlapping hits as one each, so no part of any match survives; each
/// keeps the rule that found the earliest, longest of the hits it covers.
fn merge(hits: &[Hit]) -> Vec<Hit> {
    let mut merged: Vec<Hit> = Vec::new();
    for hit in hits {
        match merged.last_mut() {
            Some(last) if hit.start < last.end => last.end = last.end.max(hit.end),
            _ => merged.push(Hit {
                start: hit.start,
                end: hit.end,
                rule: hit.rule,
            }),
        }
    }
    merged
}

fn line_around(text: &str, start: usize, end: usize) -> &str {
    let from = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let to = text[end..].find('\n').map_or(text.len(), |i| end + i);
    &text[from..to]
}

/// Segments of one session going through the gate together.
pub struct ScanSession<'a> {
    scrubber: &'a Scrubber,
    report: Report,
}

/// `text` without what can't be seen and gets between a rule and a secret:
/// terminal colour and cursor sequences, and zero-width characters. A token
/// printed in colour has `ESC [ 0 m` hard against its first letter, which
/// is a letter where the rule expects the token to start; a zero-width
/// space inside a token cuts it in two for every rule. Neither is part of
/// what was said, so they are taken out before anything is matched, and the
/// text that goes on is without them.
fn without_invisibles(text: &str) -> std::borrow::Cow<'_, str> {
    const ZERO_WIDTH: [char; 5] = ['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'];
    if !text.contains(['\u{1b}', '\u{9b}']) && !text.contains(ZERO_WIDTH) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // CSI: ESC [ (or the single character), parameters, a final byte.
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                skip_csi(&mut chars);
            }
            '\u{9b}' => skip_csi(&mut chars),
            // OSC: ESC ] ... ended by BEL or ESC \ (a window title, a link).
            '\u{1b}' if chars.peek() == Some(&']') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        chars.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            // A lone escape, or one before a single character.
            '\u{1b}' => {}
            c if ZERO_WIDTH.contains(&c) => {}
            c => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// The rest of a control sequence: its parameters and intermediates, up to
/// and including its final byte.
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(next) = chars.next_if(|c| ('\u{20}'..='\u{3f}').contains(c)) {
        let _ = next;
    }
    chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c));
}

impl ScanSession<'_> {
    /// Scan one segment (a turn, a tool output) and hand back what may go on.
    pub fn scan(&mut self, raw: &RawText) -> CleanText {
        let scrubber = self.scrubber;
        let segment = self.report.segments;
        self.report.segments += 1;
        let mut text = without_invisibles(raw.0.as_str());
        for _ in 0..MAX_PASSES {
            let hits = scrubber.find(&text);
            if hits.is_empty() {
                return CleanText(text.into_owned());
            }
            let merged = merge(&hits);
            if let Some(index) = self.record(&text, &hits, &merged, segment) {
                let rule = scrubber.rules[index].id.clone();
                return self.drop_segment(&rule);
            }
            text = std::borrow::Cow::Owned(scrubber.redact(&text, &merged));
        }
        // Still finding things after this many passes: don't guess, drop it.
        *self
            .report
            .counts
            .entry(OVERFLOW_RULE.to_owned())
            .or_default() += 1;
        self.drop_segment(OVERFLOW_RULE)
    }

    /// Count and locate what a pass takes out, and return the rule that says
    /// to drop the segment, if one does.
    ///
    /// One finding for each redaction: two rules matching the same token
    /// take one thing out, not two, and it is counted for the rule its
    /// placeholder names. A blocking rule's own count is of its matches,
    /// though, since "five secret-looking lines" means five.
    ///
    /// Offsets are characters into the text the pass saw: the segment as it
    /// arrived for the first pass, which is where nearly every hit is found.
    fn record(&mut self, text: &str, hits: &[Hit], merged: &[Hit], segment: u64) -> Option<usize> {
        let scrubber = self.scrubber;
        let (mut byte, mut chars) = (0usize, 0u64);
        for hit in merged {
            chars += text[byte..hit.start].chars().count() as u64;
            byte = hit.start;
            let id = scrubber.rule_id(hit.rule).to_owned();
            if self.report.findings.len() < MAX_FINDINGS {
                self.report.findings.push(Finding {
                    rule: id.clone(),
                    segment,
                    offset: chars,
                });
            } else {
                self.report.findings_truncated = true;
            }
            *self.report.counts.entry(id).or_default() += 1;
        }
        let mut per_rule: BTreeMap<usize, usize> = BTreeMap::new();
        for index in hits.iter().filter_map(|hit| hit.rule) {
            *per_rule.entry(index).or_default() += 1;
        }
        per_rule
            .into_iter()
            .find(|&(index, count)| scrubber.rules[index].block_at.is_some_and(|at| count >= at))
            .map(|(index, _)| index)
    }

    fn drop_segment(&mut self, rule: &str) -> CleanText {
        self.report.dropped_segments += 1;
        if self
            .scrubber
            .should_quarantine(self.report.dropped_segments)
        {
            self.report.quarantined = true;
        }
        CleanText(format!("[redacted:{rule}:segment]"))
    }

    pub fn report(&self) -> &Report {
        &self.report
    }

    pub fn quarantined(&self) -> bool {
        self.report.quarantined
    }

    pub fn finish(self) -> Report {
        self.report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrubber() -> Scrubber {
        Scrubber::builder()
            .placeholder_key([7; 32])
            .build()
            .unwrap()
    }

    fn clean(text: &str) -> String {
        scrubber().scan(&RawText::from(text)).0.into_string()
    }

    #[test]
    fn the_builtin_rules_compile() {
        let s = scrubber();
        assert!(s.rules().len() > 25);
        assert_eq!(s.skipped_rules(), 0);
        let with_pii = Scrubber::builder()
            .pii_classes(PiiClass::ALL)
            .build()
            .unwrap();
        assert_eq!(with_pii.rules().len(), s.rules().len() + 4);
    }

    #[test]
    fn rule_ids_are_kebab_case_and_unique() {
        let rules = Scrubber::builder()
            .pii_classes(PiiClass::ALL)
            .build()
            .unwrap()
            .rules();
        let ids: BTreeSet<&str> = rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), rules.len());
        for id in ids {
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{id}"
            );
        }
    }

    #[test]
    fn only_the_secret_goes_and_its_name_stays() {
        let out = clean("password: hunter2correcthorse and then the login failed");
        assert!(
            out.starts_with("password: [redacted:password-assignment#"),
            "{out}"
        );
        assert!(out.ends_with(" and then the login failed"), "{out}");
    }

    #[test]
    fn one_secret_reads_as_one_placeholder() {
        let key = "ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let other = "ghp_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let out = clean(&format!("{key} failed, retried {key}, then {other}"));
        let s = scrubber();
        let placeholders: Vec<&str> = s.placeholder.find_iter(&out).map(|m| m.as_str()).collect();
        assert_eq!(placeholders.len(), 3);
        assert_eq!(placeholders[0], placeholders[1]);
        assert_ne!(placeholders[0], placeholders[2]);
    }

    #[test]
    fn a_private_key_drops_the_segment() {
        // Written in two pieces so the repository's own secret scan doesn't
        // take this file for a leak.
        let pem = concat!(
            "here it is\n-----BEGIN OPENSSH PRIVATE",
            " KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\n"
        );
        let s = scrubber();
        let (out, report) = s.scan(&RawText::from(pem));
        assert_eq!(out.as_str(), "[redacted:private-key:segment]");
        assert_eq!(report.dropped_segments, 1);
        assert_eq!(report.counts.get("private-key"), Some(&1));
    }

    #[test]
    fn a_truncated_private_key_still_goes() {
        let out = clean(concat!(
            "-----BEGIN RSA PRIVATE",
            " KEY-----\nMIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn"
        ));
        assert_eq!(out, "[redacted:private-key:segment]");
    }

    #[test]
    fn a_dotenv_dump_drops_the_segment_and_one_line_does_not() {
        let one = clean("API_TOKEN=aaaa-bbbb-cccc\n");
        assert!(one.starts_with("API_TOKEN=[redacted:"), "{one}");
        let dump = "DB_PASSWORD=a1\nAPI_TOKEN=b2b2\nSTRIPE_SECRET=c3c3\nACCESS_KEY=d4d4\nAWS_SECRET=e5e5\nPORT=8080\n";
        assert_eq!(clean(dump), "[redacted:env-secret:segment]");
    }

    #[test]
    fn enough_dropped_segments_quarantine_the_session() {
        let s = Scrubber::builder().quarantine_blocks(2).build().unwrap();
        let mut session = s.session();
        let pem = RawText::from("-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----");
        session.scan(&pem);
        assert!(!session.quarantined());
        session.scan(&pem);
        assert!(session.quarantined());
    }

    #[test]
    fn the_report_holds_no_value_and_no_context() {
        let s = scrubber();
        let (_, report) = s.scan(&RawText::from(
            "é token: ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("ghp_A"), "{json}");
        assert!(!json.contains("token:"), "{json}");
        assert_eq!(report.findings[0].offset, 9, "characters, not bytes");
    }

    #[test]
    fn registered_secrets_are_redacted_without_a_pattern() {
        let mut known = KnownSecrets::new(b"salt".to_vec());
        known.add("db", "plainlowercasewords").unwrap();
        let s = Scrubber::builder().known_secrets(known).build().unwrap();
        let (out, report) = s.scan(&RawText::from("psql with plainlowercasewords worked"));
        assert!(
            out.as_str()
                .starts_with("psql with [redacted:known-secret#"),
            "{out}"
        );
        assert_eq!(report.counts.get(KNOWN_SECRET_RULE), Some(&1));
    }

    #[test]
    fn a_persons_allowlist_entry_lets_a_value_through() {
        let text = "password: hunter2correcthorse";
        let per_rule = Scrubber::builder()
            .allow(
                Some("password-assignment"),
                Allow::Stopword("Hunter2".into()),
            )
            .build()
            .unwrap();
        assert_eq!(per_rule.scan(&RawText::from(text)).0.as_str(), text);
        let global = Scrubber::builder()
            .allow(None, Allow::Regex("^hunter2".into()))
            .build()
            .unwrap();
        assert_eq!(global.scan(&RawText::from(text)).0.as_str(), text);
        let other_rule = Scrubber::builder()
            .allow(Some("no-such-rule"), Allow::Stopword("hunter2".into()))
            .build()
            .unwrap();
        assert_ne!(other_rule.scan(&RawText::from(text)).0.as_str(), text);
        assert!(
            Scrubber::builder()
                .allow(None, Allow::Regex("(".into()))
                .build()
                .is_err()
        );
    }

    #[test]
    fn two_rules_on_one_secret_are_one_finding() {
        let s = scrubber();
        let raw = RawText::from("GITHUB_TOKEN=ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert!(
            s.matching_rules(&raw).len() >= 2,
            "{:?}",
            s.matching_rules(&raw)
        );
        let (_, report) = s.scan(&raw);
        assert_eq!(report.total(), 1);
        assert_eq!(report.findings.len(), 1);
    }

    #[test]
    fn a_forged_placeholder_hides_nothing() {
        // Lowercase and digits only, so it could pass for a rule id.
        let out = clean("token=[redacted:9f8e7d6c5b4a39281706f5e4d3c2b1a0]");
        assert!(!out.contains("9f8e7d6c5b4a"), "{out}");
        // A real one is left exactly as it is.
        let once = clean("token: ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(clean(&once), once);
    }

    #[test]
    fn the_settings_secrets_are_registered() {
        let s = Scrubber::from_settings(&|name| {
            (name == "MCP_AUTH_TOKEN").then(|| "omm-house-token-123".to_owned())
        })
        .unwrap();
        let (out, _) = s.scan(&RawText::from("curl -H x omm-house-token-123"));
        assert!(!out.as_str().contains("omm-house-token-123"));
    }

    #[test]
    fn a_missing_rules_file_fails_closed() {
        let err = Scrubber::from_settings(&|name| {
            (name == "SCRUB_RULES_FILE").then(|| "/nonexistent/rules.toml".to_owned())
        })
        .unwrap_err();
        assert!(matches!(
            err,
            Error::Setting {
                setting: "SCRUB_RULES_FILE",
                ..
            }
        ));
    }

    #[test]
    fn colour_codes_and_zero_width_characters_hide_nothing() {
        let key = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");
        // Printed in colour: the reset's `m` is hard against the token.
        let coloured = format!("\u{1b}[1;32mtoken:\u{1b}[0m \u{1b}[33m{key}\u{1b}[0m done");
        let out = clean(&coloured);
        assert!(!out.contains(key), "{out}");
        assert!(out.starts_with("token: [redacted:github-token#"), "{out}");
        assert!(!out.contains('\u{1b}'));
        // Cut in two by a zero-width space, or a joiner, or a BOM.
        for hidden in ['\u{200b}', '\u{200d}', '\u{feff}', '\u{2060}'] {
            let split = format!("key {}{hidden}{}", &key[..12], &key[12..]);
            let out = clean(&split);
            assert!(!out.contains(&key[12..]), "{out}");
            assert!(out.contains("[redacted:github-token#"), "{out}");
        }
        // A window title and a hyperlink go the same way, and text with
        // none of this in it is not touched.
        assert_eq!(clean("\u{1b}]0;my title\u{7}plain"), "plain");
        assert_eq!(
            clean("\u{1b}]8;;https://example.org\u{1b}\\link\u{1b}]8;;\u{1b}\\"),
            "link"
        );
        assert_eq!(
            clean("nothing to see: café, 日本語, a\tb"),
            "nothing to see: café, 日本語, a\tb"
        );
        // Scanning what came out changes nothing.
        let once = clean(&coloured);
        assert_eq!(clean(&once), once);
    }

    #[test]
    fn a_persons_rules_add_and_never_take_a_built_in_away() {
        let jwt = concat!(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            ".eyJzdWIiOiIxMjM0NTY3ODkwIn0",
            ".dBjftJeZ4CVP"
        );
        let key = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");
        let house = "[[rules]]\nid = \"house-token\"\nregex = 'HOUSE-[0-9]{6}'\n";
        // A rule with a built-in's id that matches nothing, as gitleaks' own
        // config would bring a `jwt` and a `private-key` of its own; and a
        // global allowlist that would let everything through.
        let s = Scrubber::builder()
            .rules_toml(
                "mine.toml",
                format!(
                    "[allowlist]\nregexes = ['.']\n\n[[rules]]\nid = \"jwt\"\nregex = 'NEVERMATCHES'\n\n{house}"
                ),
            )
            .build()
            .unwrap();
        // The built-in rules still find what they found.
        let out = s
            .scan(&RawText::new(format!("{jwt} and {key}")))
            .0
            .into_string();
        assert!(!out.contains(jwt) && !out.contains(key), "{out}");
        assert!(
            out.contains("[redacted:jwt#") && out.contains("[redacted:github-token#"),
            "{out}"
        );
        // The file's allowlist is its own rules' and nobody else's: here it
        // allows everything its own rule finds.
        assert_eq!(
            s.scan(&RawText::from("HOUSE-123456")).0.as_str(),
            "HOUSE-123456"
        );
        // Without it, the file's rule works.
        let s = Scrubber::builder()
            .rules_toml("mine.toml", house)
            .build()
            .unwrap();
        assert!(
            s.scan(&RawText::from("HOUSE-123456"))
                .0
                .as_str()
                .starts_with("[redacted:house-token#")
        );
        // What exempts a value from a built-in rule is an allowlist entry,
        // which says so by being one.
        let s = Scrubber::builder()
            .allow(Some("jwt"), Allow::Stopword(jwt.to_owned()))
            .build()
            .unwrap();
        assert_eq!(s.scan(&RawText::from(jwt)).0.as_str(), jwt);
    }

    #[test]
    fn personal_data_is_left_alone_unless_asked_for() {
        let text = "mail ric@example.org from 192.168.1.20";
        assert_eq!(clean(text), text);
        let s = Scrubber::builder().pii(PiiClass::Email).build().unwrap();
        let out = s.scan(&RawText::from(text)).0.into_string();
        assert!(out.starts_with("mail [redacted:pii-email#"), "{out}");
        assert!(out.ends_with("from 192.168.1.20"), "{out}");
    }

    #[test]
    fn pii_setting_parses() {
        assert!(PiiClass::parse_list("off").unwrap().is_empty());
        assert_eq!(PiiClass::parse_list("email, ip").unwrap().len(), 2);
        assert!(PiiClass::parse_list("emails").is_err());
    }

    #[test]
    fn raw_text_does_not_print() {
        let raw = RawText::from("sk-ant-api03-SECRETSECRETSECRET");
        assert_eq!(format!("{raw:?}"), "RawText(<unscanned, 31 bytes>)");
    }
}
