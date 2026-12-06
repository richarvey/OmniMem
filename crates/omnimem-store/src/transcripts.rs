//! Session logs and what daydream found in them (schema 7).
//!
//! What is kept is an index, not the conversation: which sources there are
//! and how far each was read, one row per session with the scrub gate's
//! report, and the signals the detectors found. A turn's text is stored only
//! when `TRANSCRIPT_RETENTION` asks for it, already scrubbed, and it goes
//! when its time is up.
//!
//! Text only gets in as [`CleanText`], so nothing reaches these tables that
//! hasn't been through the gate. Text read back out comes as [`RawText`]: the
//! caller scans it again, which changes nothing in text the gate wrote and
//! catches anything a newer rule would. That is also why a backup's daydream
//! section is restored through [`Store::restore_daydream`], which takes the
//! gate: a backup is a file, and a file can be edited.

use std::collections::BTreeMap;

use omnimem_scrub::{
    Allow, CleanText, Fingerprint, KnownSecrets, RawText, Report, ScanSession, Scrubber,
    ScrubberBuilder,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::AuditLevel;
use crate::time::now;
use crate::{Result, Store, StoreError};

/// The audit log's key for a session: `transcript:<client>:<session id>`.
pub const TRANSCRIPT_KEY_PREFIX: &str = "transcript:";

/// How a session reached OmniMem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Read from the client's own files.
    Disk,
    /// Uploaded through the settings panel.
    Upload,
    /// Handed over by a session-end hook.
    Hook,
    /// Sent by the agent itself through `submit_session_log`: the model
    /// chose what to report, so it counts half.
    AgentReported,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disk => "disk",
            Self::Upload => "upload",
            Self::Hook => "hook",
            Self::AgentReported => "agent_reported",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Disk, Self::Upload, Self::Hook, Self::AgentReported]
            .into_iter()
            .find(|o| o.as_str() == raw)
    }
}

/// Whether a source is a client's folder or one log file in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Root,
    File,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::File => "file",
        }
    }

    fn parse(raw: &str) -> Self {
        if raw == "root" {
            Self::Root
        } else {
            Self::File
        }
    }
}

/// What discovery last found at a source's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Found,
    Missing,
    Unreadable,
}

impl SourceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "missing" => Self::Missing,
            "unreadable" => Self::Unreadable,
            _ => Self::Found,
        }
    }
}

/// Where logs are, and how far one was read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptSource {
    pub id: i64,
    pub client: String,
    pub path: String,
    pub kind: SourceKind,
    pub state: SourceState,
    pub enabled: bool,
    /// How many bytes of an append-only log have been read.
    pub byte_offset: u64,
    /// The file's size when it was last read.
    pub size: u64,
    /// SHA-256 of the bytes before `byte_offset`: if the file no longer
    /// starts with them it was rewritten, and is read from the start.
    pub prefix_sha256: String,
    pub last_import_at: Option<f64>,
    pub created_at: f64,
}

/// A tool call in a retained turn, going in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredToolCall {
    pub name: CleanText,
    pub input_summary: CleanText,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error_class: String,
}

/// A retained turn, going in: scrubbed text only.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredTurn {
    pub index: u32,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<f64>,
    pub text: CleanText,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<StoredToolCall>,
}

/// A tool call in a retained turn, coming back: scan it again before use.
#[derive(Debug, Deserialize)]
pub struct RetainedToolCall {
    pub name: RawText,
    pub input_summary: RawText,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub error_class: String,
}

/// A retained turn, coming back: scan it again before use.
#[derive(Debug, Deserialize)]
pub struct RetainedTurn {
    pub index: u32,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub ts: Option<f64>,
    pub text: RawText,
    #[serde(default)]
    pub tool_calls: Vec<RetainedToolCall>,
}

/// A session to record. Everything a transcript supplied is [`CleanText`].
#[derive(Debug, Clone, Copy)]
pub struct NewSession<'a> {
    /// The adapter's own id for the client (`claude-code`, `codex`...).
    pub client: &'a str,
    pub session_id: &'a CleanText,
    pub client_version: &'a CleanText,
    pub models: &'a [CleanText],
    pub project: &'a CleanText,
    pub origin: Origin,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    /// The file it was read from, or the name of the upload. Empty for an
    /// agent's own report.
    pub source_path: &'a str,
    /// SHA-256 of the bytes the session was read from.
    pub source_sha256: &'a str,
    pub byte_start: u64,
    pub byte_end: u64,
    pub turn_count: u32,
    /// What the gate found while scanning it.
    pub report: &'a Report,
    /// The gate that scanned this read, for its threshold across appends.
    pub gate: &'a Scrubber,
    /// Scrubbed turns to keep, and until when (`TRANSCRIPT_RETENTION`).
    pub retain: Option<(&'a [StoredTurn], f64)>,
    /// What the detectors need of these turns, with no words in it: a JSON
    /// array, one entry a turn, of roles, tool names, outcomes and hashes.
    /// The engine writes it and reads it back; the store only keeps it.
    pub digest: &'a CleanText,
    /// These turns carry on a session already recorded (more of an
    /// append-only log) rather than being the whole of it. The row's turn
    /// count, digest, findings and kept turns are added to, and the signals
    /// already found stay until the detectors run over the whole again.
    pub append: bool,
}

/// What recording a session did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// Not seen before.
    New(i64),
    /// Seen before from different bytes: the row is replaced and its
    /// signals dropped, to be found again.
    Updated(i64),
    /// More turns of a session already recorded were added to it.
    Appended(i64),
    /// The same session from the same bytes: nothing changed.
    Unchanged(i64),
}

impl Recorded {
    pub fn id(self) -> i64 {
        match self {
            Self::New(id) | Self::Updated(id) | Self::Appended(id) | Self::Unchanged(id) => id,
        }
    }
}

/// A session as recorded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptSession {
    pub id: i64,
    pub client: String,
    pub session_id: String,
    pub client_version: String,
    pub models: Vec<String>,
    pub project: String,
    pub origin: Origin,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub source_path: String,
    pub source_sha256: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub turn_count: u32,
    /// The gate's report: counts and positions, never a value.
    pub findings: Value,
    pub quarantined: bool,
    pub imported_at: f64,
    pub daydreamed_at: Option<f64>,
    /// Whether scrubbed turns are kept for it.
    pub retained: bool,
}

impl TranscriptSession {
    /// Its key in the audit log.
    pub fn audit_key(&self) -> String {
        audit_key(&self.client, &self.session_id)
    }
}

fn audit_key(client: &str, session_id: &str) -> String {
    format!("{TRANSCRIPT_KEY_PREFIX}{client}:{session_id}")
}

/// Which sessions to list. Every condition set must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFilter {
    /// Only this client's, by its id.
    pub client: Option<String>,
    /// Only this project's. An empty name is the sessions with no project.
    pub project: Option<String>,
    /// Only sessions held for a person to look at.
    pub held: bool,
    /// Only sessions a detector found something in.
    pub with_signals: bool,
}

/// One row of a count: a client, a project, a detector or an error class,
/// with the sessions and the signals counted under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub name: String,
    pub sessions: usize,
    pub signals: usize,
}

/// What has been read and found, counted ([`Store::daydream_tallies`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DaydreamTallies {
    /// Sessions read, held ones included.
    pub sessions: usize,
    pub held: usize,
    pub sessions_with_signals: usize,
    pub signals: usize,
    /// When a session was last read.
    pub last_read: Option<f64>,
    /// Most sessions first.
    pub by_client: Vec<Tally>,
    pub by_project: Vec<Tally>,
    /// Most signals first.
    pub by_detector: Vec<Tally>,
    /// Why calls failed: `tool_error` signals by class, most first.
    pub by_error_class: Vec<Tally>,
    /// (sessions, signals) for each week asked for, oldest first.
    pub weekly: Vec<(usize, usize)>,
}

/// A value in a signal's detail: a number, or text that has been scrubbed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Detail {
    Number(i64),
    Text(CleanText),
}

/// Something a detector found in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSignal {
    pub detector: &'static str,
    pub turn_index: u32,
    pub tool: CleanText,
    pub error_class: &'static str,
    /// What makes two signals the same pattern, for counting across
    /// sessions. A detector builds it from names and hashes, not from text.
    pub signal_key: String,
    pub excerpt: CleanText,
    pub detail: BTreeMap<&'static str, Detail>,
}

/// A signal as recorded, with what the reinforcement gate needs to know of
/// its session. `excerpt` and `tool` come back raw: scan them before use.
#[derive(Debug)]
pub struct DaydreamSignal {
    pub id: i64,
    pub session: i64,
    pub client: String,
    pub session_id: String,
    pub origin: Origin,
    pub project: String,
    pub models: Vec<String>,
    pub detector: String,
    pub turn_index: u32,
    pub tool: RawText,
    pub error_class: String,
    pub signal_key: String,
    pub excerpt: RawText,
    pub detail: Value,
}

/// What a row of `scrub_rules` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrubRuleKind {
    /// A rule file in gitleaks' format; `rule` is its label.
    Rules,
    /// A regex a value may match to be let through; `rule` is the rule id it
    /// applies to, or empty for every rule.
    AllowRegex,
    /// A word a value may contain to be let through.
    AllowStopword,
}

impl ScrubRuleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::AllowRegex => "allow_regex",
            Self::AllowStopword => "allow_stopword",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [Self::Rules, Self::AllowRegex, Self::AllowStopword]
            .into_iter()
            .find(|k| k.as_str() == raw)
    }
}

/// A person's own rule file or allowlist entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScrubRule {
    pub id: i64,
    pub kind: ScrubRuleKind,
    pub rule: String,
    pub body: String,
    pub enabled: bool,
    pub created_at: f64,
}

/// A registered secret as the store keeps it: never the value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScrubFingerprint {
    pub id: i64,
    pub label: String,
    pub len: usize,
    pub created_at: f64,
}

/// What restoring a backup's daydream section did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DaydreamRestore {
    pub sources: usize,
    pub sessions: usize,
    pub sessions_already_present: usize,
    pub signals: usize,
    pub scrub_rules: usize,
    pub fingerprints: usize,
    /// Rules and allowlist entries that came in switched off, as every one
    /// from a backup does: a person looks them over and switches them on.
    pub scrub_rules_switched_off: usize,
    /// Fingerprints hashed with another store's salt, which this store can't
    /// match against: register those secrets again.
    pub fingerprints_other_salt: usize,
    pub skipped_invalid: usize,
}

/// The longest things a backup may bring in: what the settings panel allows
/// of each when a person types it.
const MAX_RESTORED_RULES: usize = 400_000;
const MAX_RESTORED_ENTRY: usize = 500;
const MAX_RESTORED_LABEL: usize = 100;
const MAX_RESTORED_PATH: usize = 4_096;

/// Whether `text` could be a name OmniMem made itself: a client's id, a
/// role, a status, an error class. Lower-case letters, digits, `-` and `_`.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 40
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A name from a backup, or nothing when it isn't one.
fn named(text: String) -> String {
    if is_name(&text) { text } else { String::new() }
}

/// Whether `text` could be a hash as OmniMem writes one: it is only ever
/// compared with another, so what matters is that it is nothing else.
fn is_hash(text: &str) -> bool {
    text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// A random 32 bytes kept in `store_meta` under `name`, made on first use.
fn store_secret(conn: &Connection, name: &str) -> Result<[u8; 32]> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE name = ?1",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    let read = |value: &str| -> Result<[u8; 32]> {
        unhex(value)
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            // Not made again: a new salt would stop every secret a person
            // registered being recognised, and say nothing about it.
            .ok_or_else(|| {
                StoreError::InvalidField(format!("store_meta.{name} isn't 32 bytes of hex"))
            })
    };
    if let Some(existing) = existing {
        return read(&existing);
    }
    let mut bytes = [0u8; 32];
    // The OS random source failing is not something to limp on from.
    getrandom::fill(&mut bytes).expect("the OS random source");
    // Two processes can meet here at first use (the server, and a hook):
    // whichever wrote first keeps its value, and both read that one.
    conn.execute(
        "INSERT INTO store_meta (name, value) VALUES (?1, ?2) ON CONFLICT (name) DO NOTHING",
        params![name, hex(&bytes)],
    )?;
    let kept: String = conn.query_row(
        "SELECT value FROM store_meta WHERE name = ?1",
        [name],
        |r| r.get(0),
    )?;
    read(&kept)
}

fn models_of(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

const SESSION_COLUMNS: &str = "id, client, session_id, client_version, models, project, origin, started_at, ended_at,
     source_path, source_sha256, byte_start, byte_end, turn_count, findings, quarantined, imported_at,
     daydreamed_at, turns IS NOT NULL";

fn session_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptSession> {
    Ok(TranscriptSession {
        id: row.get(0)?,
        client: row.get(1)?,
        session_id: row.get(2)?,
        client_version: row.get(3)?,
        models: models_of(&row.get::<_, String>(4)?),
        project: row.get(5)?,
        origin: Origin::parse(&row.get::<_, String>(6)?).unwrap_or(Origin::Disk),
        started_at: row.get(7)?,
        ended_at: row.get(8)?,
        source_path: row.get(9)?,
        source_sha256: row.get(10)?,
        byte_start: row.get::<_, i64>(11)?.max(0) as u64,
        byte_end: row.get::<_, i64>(12)?.max(0) as u64,
        turn_count: row.get::<_, i64>(13)?.max(0) as u32,
        findings: serde_json::from_str(&row.get::<_, String>(14)?).unwrap_or(Value::Null),
        quarantined: row.get(15)?,
        imported_at: row.get(16)?,
        daydreamed_at: row.get(17)?,
        retained: row.get(18)?,
    })
}

fn source_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptSource> {
    Ok(TranscriptSource {
        id: row.get(0)?,
        client: row.get(1)?,
        path: row.get(2)?,
        kind: SourceKind::parse(&row.get::<_, String>(3)?),
        state: SourceState::parse(&row.get::<_, String>(4)?),
        enabled: row.get(5)?,
        byte_offset: row.get::<_, i64>(6)?.max(0) as u64,
        size: row.get::<_, i64>(7)?.max(0) as u64,
        prefix_sha256: row.get(8)?,
        last_import_at: row.get(9)?,
        created_at: row.get(10)?,
    })
}

const SOURCE_COLUMNS: &str = "id, client, path, kind, state, enabled, byte_offset, size, prefix_sha256, last_import_at, created_at";

/// Blank the text of the signals behind memories about to be forgotten.
///
/// Follow the source references, not a pattern key shared by other sessions.
/// Older suggestions named the session and turn but kept only the first
/// signal key. That key identifies a failure; for corrections there is one
/// `user_correction` per turn, and its words (and key) can vary across turns.
/// Without a source location we cannot safely identify an excerpt to erase.
pub(crate) fn scrub_signals_of(conn: &Connection, memory_keys: &[&str]) -> Result<usize> {
    if memory_keys.is_empty() {
        return Ok(0);
    }
    let marks = std::iter::repeat_n("?", memory_keys.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT fields ->> '$.source_refs', fields ->> '$.signal_key' FROM memories
          WHERE key IN ({marks}) AND fields ->> '$.origin' = 'daydream'
            AND fields ->> '$.source_refs' IS NOT NULL"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(memory_keys), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut clear = conn.prepare(
        "UPDATE daydream_signals SET excerpt = '', detail = '{}'
          WHERE session = (SELECT id FROM transcript_sessions WHERE client = ?1 AND session_id = ?2)
            AND turn_index = ?3 AND detector = ?4 AND (?5 IS NULL OR signal_key = ?5)
            AND (excerpt != '' OR detail != '{}')",
    )?;
    let mut scrubbed = 0;
    for row in rows {
        let (raw, first_key) = row?;
        let Ok(refs) = serde_json::from_str::<Vec<Value>>(&raw) else {
            continue;
        };
        for source in refs {
            let (Some(client), Some(session), Some(turn)) = (
                source["client"].as_str(),
                source["session"].as_str(),
                source["turn"].as_u64().and_then(|n| u32::try_from(n).ok()),
            ) else {
                continue;
            };
            let (detector, key) = match (source.get("detector"), source.get("signal_key")) {
                (Some(Value::String(detector)), Some(Value::String(key))) => {
                    (detector.as_str(), Some(key.as_str()))
                }
                (None, None) => {
                    let Some(key) = first_key.as_deref() else {
                        continue;
                    };
                    let Some((detector, _)) = key.split_once(':') else {
                        continue;
                    };
                    (detector, (detector != "user_correction").then_some(key))
                }
                _ => continue,
            };
            scrubbed += clear.execute(params![client, session, turn, detector, key])?;
        }
    }
    Ok(scrubbed)
}

impl Store {
    // ── sources ────────────────────────────────────────────────────────────

    /// Record a place logs are read from, or what discovery now finds there.
    /// A source already known keeps its offset and its enabled switch.
    pub fn transcript_source_upsert(
        &self,
        client: &str,
        path: &str,
        kind: SourceKind,
        state: SourceState,
    ) -> Result<TranscriptSource> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO transcript_sources (client, path, kind, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (client, path) DO UPDATE SET state = excluded.state, kind = excluded.kind",
            params![client, path, kind.as_str(), state.as_str(), now()],
        )?;
        Ok(conn.query_row(
            &format!(
                "SELECT {SOURCE_COLUMNS} FROM transcript_sources WHERE client = ?1 AND path = ?2"
            ),
            params![client, path],
            source_of,
        )?)
    }

    /// Every source, by client then path.
    pub fn transcript_sources(&self) -> Result<Vec<TranscriptSource>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SOURCE_COLUMNS} FROM transcript_sources ORDER BY client, path"
        ))?;
        let rows = stmt.query_map([], source_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn transcript_source(&self, client: &str, path: &str) -> Result<Option<TranscriptSource>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                &format!("SELECT {SOURCE_COLUMNS} FROM transcript_sources WHERE client = ?1 AND path = ?2"),
                params![client, path],
                source_of,
            )
            .optional()?)
    }

    pub fn transcript_source_set_enabled(&self, id: i64, enabled: bool) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE transcript_sources SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )? == 1)
    }

    /// How far a log has now been read.
    pub fn transcript_source_progress(
        &self,
        id: i64,
        byte_offset: u64,
        size: u64,
        prefix_sha256: &str,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE transcript_sources SET byte_offset = ?2, size = ?3, prefix_sha256 = ?4, last_import_at = ?5, state = 'found'
              WHERE id = ?1",
            params![id, byte_offset as i64, size as i64, prefix_sha256, now()],
        )?;
        Ok(())
    }

    /// Note that a source was read just now.
    pub fn transcript_source_touch(&self, id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE transcript_sources SET last_import_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// Forget a source. The sessions read from it stay.
    pub fn transcript_source_delete(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM transcript_sources WHERE id = ?1", [id])?
            == 1)
    }

    // ── sessions ───────────────────────────────────────────────────────────

    /// Older generated report ids were public hashes. Keep such a row, its
    /// audit trail and memory source references under their original name,
    /// but give the caller only the store-keyed handle. The indirection is
    /// needed only for these older rows. Its value is an AUTOINCREMENT row
    /// number: deleting the session cannot transfer its handle to another.
    fn legacy_report_for_handle(
        conn: &Connection,
        client: &str,
        handle: &str,
        legacy: Option<(&str, &str)>,
    ) -> Result<Option<String>> {
        let key = format!("report_alias:{client}:{handle}");
        if let Some((old_id, content_hash)) = legacy {
            conn.execute(
                "INSERT INTO store_meta (name, value)
                 SELECT ?1, CAST(id AS TEXT) FROM transcript_sessions
                  WHERE client = ?2 AND session_id = ?3 AND source_sha256 = ?4
                    AND origin = 'agent_reported'
                    AND NOT EXISTS (SELECT 1 FROM transcript_sessions WHERE client = ?2 AND session_id = ?5)
                 ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                params![key, client, old_id, content_hash, handle],
            )?;
        }
        Ok(conn.query_row(
            "SELECT s.session_id FROM store_meta m JOIN transcript_sessions s ON s.id = CAST(m.value AS INTEGER)
              WHERE m.name = ?1 AND s.client = ?2
                AND NOT EXISTS (SELECT 1 FROM transcript_sessions WHERE client = ?2 AND session_id = ?3)",
            params![key, client, handle], |r| r.get(0),
        ).optional()?)
    }

    /// Record a session that has been through the gate.
    ///
    /// A session is the same session when its client and id match. From the
    /// same bytes it is left alone; from different ones (a log that grew) its
    /// row is replaced and its signals dropped, so the detectors run over the
    /// whole of it again.
    pub fn transcript_session_put(&self, session: &NewSession<'_>) -> Result<Recorded> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let recorded = self.put_session(&tx, session, None)?;
        tx.commit()?;
        Ok(recorded)
    }

    /// Commit the row and its signals together. On a retry of an older
    /// interrupted import, finish detection even if the row already exists.
    /// The detector only reads the supplied digest, never the store.
    pub fn transcript_session_put_detecting(
        &self,
        session: &NewSession<'_>,
        previous: Option<&TranscriptSession>,
        legacy_report: Option<(&str, &str)>,
        detect: impl FnOnce(&str) -> Vec<NewSignal>,
    ) -> Result<(Recorded, usize)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut session = *session;
        let old_id;
        if session.origin == Origin::AgentReported
            && session.session_id.as_str().starts_with("reported-")
            && let Some(old) = Self::legacy_report_for_handle(
                &tx,
                session.client,
                session.session_id.as_str(),
                legacy_report,
            )?
        {
            old_id = session.gate.scan(&RawText::new(old.clone())).0;
            if old_id.as_str() != old {
                return Err(StoreError::InvalidField(
                    "the older report id is no longer accepted by the scrub gate".to_owned(),
                ));
            }
            session.session_id = &old_id;
        }
        let recorded = self.put_session(&tx, &session, previous)?;
        let pending: Option<String> = tx
            .query_row(
                "SELECT digest FROM transcript_sessions
              WHERE id = ?1 AND source_sha256 = ?2 AND daydreamed_at IS NULL",
                params![recorded.id(), session.source_sha256],
                |row| row.get(0),
            )
            .optional()?;
        let count = match pending {
            Some(digest) => Self::put_signals(&tx, recorded.id(), &detect(&digest))?,
            None => 0,
        };
        tx.commit()?;
        Ok((recorded, count))
    }

    fn put_session(
        &self,
        tx: &Connection,
        session: &NewSession<'_>,
        previous: Option<&TranscriptSession>,
    ) -> Result<Recorded> {
        let models = serde_json::to_string(&session.models).unwrap_or_else(|_| "[]".to_owned());
        let findings = serde_json::to_string(session.report).unwrap_or_else(|_| "{}".to_owned());
        let (turns, retain_until) = match session.retain {
            Some((turns, until)) => (
                Some(serde_json::to_string(turns).unwrap_or_else(|_| "[]".to_owned())),
                Some(until),
            ),
            None => (None, None),
        };
        let existing = tx
            .query_row(
                &format!("SELECT {SESSION_COLUMNS} FROM transcript_sessions WHERE client = ?1 AND session_id = ?2"),
                params![session.client, session.session_id.as_str()],
                session_of,
            )
            .optional()?;
        if let Some(row) = &existing {
            if session.origin == Origin::AgentReported
                && (row.origin != Origin::AgentReported || row.quarantined)
            {
                return Err(StoreError::InvalidField(
                    "a session with that id is already recorded and isn't the agent's to replace; leave session_id out".to_owned(),
                ));
            }
            if session.client == "cursor"
                && row.source_path.ends_with("state.vscdb")
                && !session.source_path.ends_with("state.vscdb")
            {
                return Ok(Recorded::Unchanged(row.id));
            }
            // A person's copy also takes precedence over an identical agent
            // report. Otherwise the agent would still be able to replace it.
            if row.source_sha256 == session.source_sha256
                && !row.source_sha256.is_empty()
                && (row.origin != Origin::AgentReported || session.origin == Origin::AgentReported)
                && (!session.append
                    || (matches!(row.origin, Origin::Disk | Origin::Hook)
                        && row.source_path == session.source_path
                        && row.byte_start == 0
                        && row.byte_end == session.byte_end))
            {
                return Ok(Recorded::Unchanged(row.id));
            }
        }
        if session.append
            && !existing.as_ref().is_some_and(|row| {
                row.source_path == session.source_path
                    && matches!(row.origin, Origin::Disk | Origin::Hook)
                    && row.byte_start == 0
                    && row.byte_end == session.byte_start
                    && session.byte_start < session.byte_end
                    && previous.is_none_or(|p| {
                        row.id == p.id
                            && row.turn_count == p.turn_count
                            && row.source_sha256 == p.source_sha256
                    })
            })
        {
            return Err(StoreError::InvalidField(
                "the log changed before it could be appended; retry the import".to_owned(),
            ));
        }
        let mut quarantined = session.report.quarantined;
        let at = now();
        let recorded = if let (Some(row), true) = (&existing, session.append) {
            let id = row.id;
            let (old_digest, old_turns): (String, Option<String>) = tx.query_row(
                "SELECT digest, turns FROM transcript_sessions WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut merged = serde_json::from_value::<ReportIn>(row.findings.clone())
                .map(ReportIn::into_report)
                .unwrap_or_default();
            // A release starts a new count without losing the history. Older
            // released rows have only a historical hold in their findings.
            let unreviewed = row.findings["drops_since_release"]
                .as_u64()
                .or_else(|| (merged.quarantined && !row.quarantined).then_some(0))
                .map(|n| n.saturating_add(session.report.dropped_segments));
            merge_reports(&mut merged, session.report);
            quarantined |= row.quarantined
                || session
                    .gate
                    .should_quarantine(unreviewed.unwrap_or(merged.dropped_segments));
            merged.quarantined |= quarantined;
            let mut findings = json!(merged);
            if let Some(drops) = unreviewed {
                findings["drops_since_release"] = json!(drops);
            }
            let digest = concat_arrays(&old_digest, session.digest.as_str());
            // Kept turns are added to only while retention is still on.
            let (turns, retain_until) = match (session.retain, old_turns) {
                (Some((more, until)), old) => {
                    let more = serde_json::to_string(more).unwrap_or_else(|_| "[]".to_owned());
                    (
                        Some(concat_arrays(old.as_deref().unwrap_or("[]"), &more)),
                        Some(until),
                    )
                }
                (None, _) => (None, None),
            };
            let mut all_models = row.models.clone();
            for model in session.models {
                if !all_models.iter().any(|m| m == model.as_str()) {
                    all_models.push(model.as_str().to_owned());
                }
            }
            tx.execute(
                "UPDATE transcript_sessions SET models = ?2, ended_at = max(coalesce(ended_at, ?3), coalesce(?3, ended_at)),
                        source_sha256 = ?4, byte_end = ?5, turn_count = turn_count + ?6, findings = ?7,
                        quarantined = ?8, imported_at = ?9, daydreamed_at = NULL, turns = ?10,
                        retain_until = ?11, digest = ?12
                  WHERE id = ?1",
                params![
                    id,
                    serde_json::to_string(&all_models).unwrap_or_else(|_| "[]".to_owned()),
                    session.ended_at,
                    session.source_sha256,
                    session.byte_end as i64,
                    session.turn_count,
                    findings.to_string(),
                    quarantined,
                    at,
                    turns,
                    retain_until,
                    digest,
                ],
            )?;
            Recorded::Appended(id)
        } else if let Some(row) = existing {
            let id = row.id;
            tx.execute("DELETE FROM daydream_signals WHERE session = ?1", [id])?;
            tx.execute(
                "UPDATE transcript_sessions SET client_version = ?2, models = ?3, project = ?4, origin = ?5,
                        started_at = ?6, ended_at = ?7, source_path = ?8, source_sha256 = ?9, byte_start = ?10,
                        byte_end = ?11, turn_count = ?12, findings = ?13, quarantined = ?14, imported_at = ?15,
                        daydreamed_at = NULL, turns = ?16, retain_until = ?17, digest = ?18
                  WHERE id = ?1",
                params![
                    id,
                    session.client_version.as_str(),
                    models,
                    session.project.as_str(),
                    session.origin.as_str(),
                    session.started_at,
                    session.ended_at,
                    session.source_path,
                    session.source_sha256,
                    session.byte_start as i64,
                    session.byte_end as i64,
                    session.turn_count,
                    findings,
                    session.report.quarantined,
                    at,
                    turns,
                    retain_until,
                    session.digest.as_str(),
                ],
            )?;
            Recorded::Updated(id)
        } else {
            tx.execute(
                "INSERT INTO transcript_sessions (client, session_id, client_version, models, project, origin,
                        started_at, ended_at, source_path, source_sha256, byte_start, byte_end, turn_count,
                        findings, quarantined, imported_at, turns, retain_until, digest)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    session.client,
                    session.session_id.as_str(),
                    session.client_version.as_str(),
                    models,
                    session.project.as_str(),
                    session.origin.as_str(),
                    session.started_at,
                    session.ended_at,
                    session.source_path,
                    session.source_sha256,
                    session.byte_start as i64,
                    session.byte_end as i64,
                    session.turn_count,
                    findings,
                    session.report.quarantined,
                    at,
                    turns,
                    retain_until,
                    session.digest.as_str(),
                ],
            )?;
            Recorded::New(tx.last_insert_rowid())
        };
        // Counts only: a report has no values in it, and neither does this.
        let detail = Map::from_iter([
            ("client".to_owned(), json!(session.client)),
            ("origin".to_owned(), json!(session.origin.as_str())),
            ("turns".to_owned(), json!(session.turn_count)),
            ("findings".to_owned(), json!(session.report.total())),
            (
                "dropped_segments".to_owned(),
                json!(session.report.dropped_segments),
            ),
            ("quarantined".to_owned(), json!(quarantined)),
        ]);
        self.recorder().event(
            tx,
            "log_import",
            AuditLevel::Writes,
            &audit_key(session.client, session.session_id.as_str()),
            detail,
        )?;
        Ok(recorded)
    }

    pub fn transcript_session(&self, id: i64) -> Result<Option<TranscriptSession>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                &format!("SELECT {SESSION_COLUMNS} FROM transcript_sessions WHERE id = ?1"),
                [id],
                session_of,
            )
            .optional()?)
    }

    /// The session a client knows by this id, if it has been recorded.
    pub fn transcript_session_lookup(
        &self,
        client: &str,
        session_id: &str,
    ) -> Result<Option<TranscriptSession>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                &format!("SELECT {SESSION_COLUMNS} FROM transcript_sessions WHERE client = ?1 AND session_id = ?2"),
                params![client, session_id],
                session_of,
            )
            .optional()?)
    }

    /// Sessions, most recently imported first.
    pub fn transcript_sessions(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<TranscriptSession>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM transcript_sessions ORDER BY imported_at DESC, id DESC LIMIT ?1 OFFSET ?2"
        ))?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], session_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn transcript_session_count(&self) -> Result<usize> {
        let n: i64 =
            self.conn()
                .query_row("SELECT count(*) FROM transcript_sessions", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// (sessions, quarantined) per client, for the Sources list.
    pub fn transcript_session_counts(&self) -> Result<BTreeMap<String, (usize, usize)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT client, count(*), sum(quarantined) FROM transcript_sessions GROUP BY client",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            ))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (client, sessions, quarantined) = row?;
            out.insert(
                client,
                (sessions.max(0) as usize, quarantined.max(0) as usize),
            );
        }
        Ok(out)
    }

    /// Sessions that pass `filter`, newest first by when the session took
    /// place (when it was read, for one with no times of its own), and how
    /// many pass in all, for a pager.
    pub fn transcript_sessions_matching(
        &self,
        filter: &SessionFilter,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<TranscriptSession>, usize)> {
        let mut conditions = vec!["1 = 1".to_owned()];
        let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
        if let Some(client) = &filter.client {
            args.push(client);
            conditions.push(format!("client = ?{}", args.len()));
        }
        if let Some(project) = &filter.project {
            args.push(project);
            conditions.push(format!("project = ?{}", args.len()));
        }
        if filter.held {
            conditions.push("quarantined = 1".to_owned());
        }
        if filter.with_signals {
            conditions.push(
                "EXISTS (SELECT 1 FROM daydream_signals g WHERE g.session = transcript_sessions.id)"
                    .to_owned(),
            );
        }
        let condition = conditions.join(" AND ");
        let conn = self.conn();
        let total: i64 = conn.query_row(
            &format!("SELECT count(*) FROM transcript_sessions WHERE {condition}"),
            args.as_slice(),
            |r| r.get(0),
        )?;
        let (limit, offset) = (limit as i64, offset as i64);
        args.push(&limit);
        let limit_at = args.len();
        args.push(&offset);
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM transcript_sessions WHERE {condition}
              ORDER BY coalesce(started_at, imported_at) DESC, id DESC LIMIT ?{limit_at} OFFSET ?{}",
            limit_at + 1
        ))?;
        let rows = stmt.query_map(args.as_slice(), session_of)?;
        Ok((
            rows.collect::<rusqlite::Result<_>>()?,
            total.max(0) as usize,
        ))
    }

    /// What has been read and what the detectors found in it, counted, for
    /// the panel's charts. Nothing here is a session's words: clients,
    /// project names, detector names, error classes and numbers. Signals
    /// are counted from sessions that aren't held, as the reinforcement
    /// gate counts them. `week_origin` is the start of the first of `weeks`
    /// seven-day columns; a session falls in the column of the time it
    /// started (the time it was read, when its log gave none).
    pub fn daydream_tallies(&self, week_origin: f64, weeks: usize) -> Result<DaydreamTallies> {
        let conn = self.conn();
        let (sessions, held, last_read): (i64, Option<i64>, Option<f64>) = conn.query_row(
            "SELECT count(*), sum(quarantined), max(imported_at) FROM transcript_sessions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let signal_join = "FROM daydream_signals g JOIN transcript_sessions s ON s.id = g.session WHERE s.quarantined = 0";
        let (signals, sessions_with_signals): (i64, i64) = conn.query_row(
            &format!("SELECT count(*), count(DISTINCT g.session) {signal_join}"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let grouped = |sql: &str| -> Result<Vec<Tally>> {
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([], |r| {
                Ok(Tally {
                    name: r.get(0)?,
                    sessions: r.get::<_, i64>(1)?.max(0) as usize,
                    signals: r.get::<_, i64>(2)?.max(0) as usize,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let per_session = "FROM transcript_sessions s LEFT JOIN
                 (SELECT session, count(*) AS n FROM daydream_signals GROUP BY session) g ON g.session = s.id";
        let by_client = grouped(&format!(
            "SELECT s.client, count(*), coalesce(sum(CASE WHEN s.quarantined = 0 THEN g.n END), 0)
               {per_session} GROUP BY s.client ORDER BY count(*) DESC, s.client"
        ))?;
        let by_project = grouped(&format!(
            "SELECT s.project, count(*), coalesce(sum(CASE WHEN s.quarantined = 0 THEN g.n END), 0)
               {per_session} GROUP BY s.project ORDER BY count(*) DESC, s.project"
        ))?;
        let by_detector = grouped(&format!(
            "SELECT g.detector, count(DISTINCT g.session), count(*) {signal_join}
              GROUP BY g.detector ORDER BY count(*) DESC, g.detector"
        ))?;
        let by_error_class = grouped(&format!(
            "SELECT g.error_class, count(DISTINCT g.session), count(*) {signal_join}
                AND g.detector = 'tool_error' AND g.error_class <> ''
              GROUP BY g.error_class ORDER BY count(*) DESC, g.error_class"
        ))?;
        let mut weekly = vec![(0usize, 0usize); weeks];
        let mut stmt = conn.prepare(&format!(
            "SELECT CAST((coalesce(s.started_at, s.imported_at) - ?1) / 604800.0 AS INTEGER), count(*),
                    coalesce(sum(CASE WHEN s.quarantined = 0 THEN g.n END), 0)
               {per_session} WHERE coalesce(s.started_at, s.imported_at) >= ?1 GROUP BY 1"
        ))?;
        let rows = stmt.query_map([week_origin], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (week, in_week, found) = row?;
            if let Some(slot) = usize::try_from(week).ok().and_then(|w| weekly.get_mut(w)) {
                *slot = (in_week.max(0) as usize, found.max(0) as usize);
            }
        }
        Ok(DaydreamTallies {
            sessions: sessions.max(0) as usize,
            held: held.unwrap_or(0).max(0) as usize,
            sessions_with_signals: sessions_with_signals.max(0) as usize,
            signals: signals.max(0) as usize,
            last_read,
            by_client,
            by_project,
            by_detector,
            by_error_class,
            weekly,
        })
    }

    /// Sessions the detectors haven't run over yet, oldest first. A
    /// quarantined session isn't among them until a person releases it.
    pub fn transcript_sessions_to_daydream(&self) -> Result<Vec<TranscriptSession>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM transcript_sessions
              WHERE daydreamed_at IS NULL AND quarantined = 0 ORDER BY imported_at, id"
        ))?;
        let rows = stmt.query_map([], session_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The scrubbed turns kept for a session, if retention kept any and
    /// their time isn't up. They come back raw: scan them before use.
    pub fn transcript_session_turns(&self, id: i64) -> Result<Option<Vec<RetainedTurn>>> {
        let raw: Option<String> = self
            .conn()
            .query_row(
                "SELECT turns FROM transcript_sessions WHERE id = ?1 AND (retain_until IS NULL OR retain_until > ?2)",
                params![id, now()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    /// The session's digest: what the detectors need of every turn read so
    /// far, with no words in it. A JSON array the engine wrote.
    pub fn transcript_session_digest(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT digest FROM transcript_sessions WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Mark every session as not yet daydreamed, so the detectors run over
    /// all of them again: for when a detector changes.
    pub fn transcript_sessions_redo(&self) -> Result<usize> {
        Ok(self
            .conn()
            .execute("UPDATE transcript_sessions SET daydreamed_at = NULL", [])?)
    }

    /// Drop retained turns whose time is up. Returns how many sessions lost
    /// their text. The maintenance pass and opening the engine call this.
    pub fn purge_expired_transcripts(&self) -> Result<usize> {
        Ok(self.conn().execute(
            "UPDATE transcript_sessions SET turns = NULL, retain_until = NULL
              WHERE turns IS NOT NULL AND retain_until IS NOT NULL AND retain_until <= ?1",
            [now()],
        )?)
    }

    /// Let a quarantined session through to the detectors: a person's call.
    pub fn transcript_session_release(&self, id: i64) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let key: Option<(String, String)> = tx
            .query_row(
                "UPDATE transcript_sessions SET quarantined = 0,
                        findings = json_set(findings, '$.drops_since_release', 0)
                  WHERE id = ?1 AND quarantined = 1 RETURNING client, session_id",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((client, session_id)) = key else {
            return Ok(false);
        };
        self.recorder().event(
            &tx,
            "log_release",
            AuditLevel::Lifecycle,
            &audit_key(&client, &session_id),
            Map::from_iter([("quarantined".to_owned(), json!(false))]),
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Delete a session, its signals and any turns kept for it, and empty
    /// what the audit log said about it: the earlier rows keep who, when and
    /// what happened, and lose their detail.
    pub fn transcript_session_delete(&self, id: i64) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let key: Option<(String, String)> = tx
            .query_row(
                "DELETE FROM transcript_sessions WHERE id = ?1 RETURNING client, session_id",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((client, session_id)) = key else {
            return Ok(false);
        };
        let key = audit_key(&client, &session_id);
        let scrubbed = crate::audit::scrub_events(&tx, &key)?;
        let mut detail = Map::new();
        if scrubbed > 0 {
            detail.insert("scrubbed".to_owned(), json!(scrubbed));
        }
        self.recorder()
            .event(&tx, "log_delete", AuditLevel::Lifecycle, &key, detail)?;
        tx.commit()?;
        Ok(true)
    }

    // ── signals ────────────────────────────────────────────────────────────

    /// For the pending-session worker: the digest must still belong to a
    /// pending, released row when the resulting signals replace its signals.
    /// `None` means another writer has already dealt with or removed it.
    pub fn daydream_pending_signals(
        &self,
        id: i64,
        detect: impl FnOnce(&str) -> Vec<NewSignal>,
    ) -> Result<Option<usize>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let pending: Option<String> = tx.query_row(
            "SELECT digest FROM transcript_sessions WHERE id = ?1 AND daydreamed_at IS NULL AND quarantined = 0",
            [id], |r| r.get(0),
        ).optional()?;
        let count = pending
            .map(|digest| Self::put_signals(&tx, id, &detect(&digest)))
            .transpose()?;
        tx.commit()?;
        Ok(count)
    }

    /// Record what the detectors found in a session, replacing whatever was
    /// recorded for it before, and mark it daydreamed.
    ///
    /// A signal that comes with no excerpt keeps the one recorded before for
    /// the same detector, turn and key. The detectors can run over a session
    /// whose words are no longer to hand (they are never kept by default),
    /// and what was quoted when they were must not be lost to that.
    pub fn daydream_signals_put(&self, session: i64, signals: &[NewSignal]) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let count = Self::put_signals(&tx, session, signals)?;
        tx.commit()?;
        Ok(count)
    }

    fn put_signals(tx: &Connection, session: i64, signals: &[NewSignal]) -> Result<usize> {
        let kept: std::collections::HashMap<(String, i64, String), (String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT detector, turn_index, signal_key, excerpt, detail FROM daydream_signals
                  WHERE session = ?1 AND excerpt != ''",
            )?;
            stmt.query_map([session], |r| {
                Ok(((r.get(0)?, r.get(1)?, r.get(2)?), (r.get(3)?, r.get(4)?)))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        tx.execute("DELETE FROM daydream_signals WHERE session = ?1", [session])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO daydream_signals (session, detector, turn_index, tool, error_class, signal_key, excerpt, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for signal in signals {
                let mut excerpt = signal.excerpt.as_str().to_owned();
                let mut detail =
                    serde_json::to_string(&signal.detail).unwrap_or_else(|_| "{}".to_owned());
                if excerpt.is_empty()
                    && let Some((old_excerpt, old_detail)) = kept.get(&(
                        signal.detector.to_owned(),
                        i64::from(signal.turn_index),
                        signal.signal_key.clone(),
                    ))
                {
                    excerpt.clone_from(old_excerpt);
                    detail.clone_from(old_detail);
                }
                stmt.execute(params![
                    session,
                    signal.detector,
                    signal.turn_index,
                    signal.tool.as_str(),
                    signal.error_class,
                    signal.signal_key,
                    excerpt,
                    detail,
                ])?;
            }
        }
        tx.execute(
            "UPDATE transcript_sessions SET daydreamed_at = ?2 WHERE id = ?1",
            params![session, now()],
        )?;
        Ok(signals.len())
    }

    /// Every signal from a session that isn't quarantined, in a fixed order
    /// (session, turn, detector, id), so whatever is built from them is the
    /// same on every run.
    pub fn daydream_signals(&self) -> Result<Vec<DaydreamSignal>> {
        self.signals_where("s.quarantined = 0", &[])
    }

    /// One session's signals.
    pub fn daydream_signals_of(&self, session: i64) -> Result<Vec<DaydreamSignal>> {
        self.signals_where("g.session = ?1", &[&session])
    }

    fn signals_where(
        &self,
        condition: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<DaydreamSignal>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT g.id, g.session, s.client, s.session_id, s.origin, s.project, s.models, g.detector,
                    g.turn_index, g.tool, g.error_class, g.signal_key, g.excerpt, g.detail
               FROM daydream_signals g JOIN transcript_sessions s ON s.id = g.session
              WHERE {condition}
              ORDER BY s.client, s.session_id, g.turn_index, g.detector, g.id"
        ))?;
        let rows = stmt.query_map(args, |row| {
            Ok(DaydreamSignal {
                id: row.get(0)?,
                session: row.get(1)?,
                client: row.get(2)?,
                session_id: row.get(3)?,
                origin: Origin::parse(&row.get::<_, String>(4)?).unwrap_or(Origin::Disk),
                project: row.get(5)?,
                models: models_of(&row.get::<_, String>(6)?),
                detector: row.get(7)?,
                turn_index: row.get::<_, i64>(8)?.max(0) as u32,
                tool: RawText::new(row.get::<_, String>(9)?),
                error_class: row.get(10)?,
                signal_key: row.get(11)?,
                excerpt: RawText::new(row.get::<_, String>(12)?),
                detail: serde_json::from_str(&row.get::<_, String>(13)?).unwrap_or(Value::Null),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn daydream_signal_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn()
            .query_row("SELECT count(*) FROM daydream_signals", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// How many signals each session has, by session id.
    pub fn daydream_signal_counts(&self) -> Result<BTreeMap<i64, usize>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT session, count(*) FROM daydream_signals GROUP BY session")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (session, count) = row?;
            out.insert(session, count.max(0) as usize);
        }
        Ok(out)
    }

    /// What the gate took out of the sessions read since `since`, per rule.
    pub fn scrub_rule_hits(&self, since: f64) -> Result<BTreeMap<String, u64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT j.key, sum(j.value) FROM transcript_sessions s, json_each(s.findings, '$.counts') j
              WHERE s.imported_at >= ?1 GROUP BY j.key",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (rule, count) = row?;
            out.insert(rule, count.max(0) as u64);
        }
        Ok(out)
    }

    // ── the gate's own records ─────────────────────────────────────────────

    /// The key placeholders are hashed with, made the first time it is asked
    /// for and kept, so one secret reads as the same placeholder in every
    /// session this store reads.
    pub fn scrub_placeholder_key(&self) -> Result<[u8; 32]> {
        store_secret(&self.conn(), "scrub_placeholder_key")
    }

    fn scrub_salt(&self) -> Result<[u8; 32]> {
        store_secret(&self.conn(), "scrub_salt")
    }

    /// Register a secret by its fingerprint. The value is hashed here and
    /// never stored; `None` when it is too short to register.
    pub fn scrub_fingerprint_add(
        &self,
        label: &str,
        value: &str,
    ) -> Result<Option<ScrubFingerprint>> {
        let known = KnownSecrets::new(self.scrub_salt()?.to_vec());
        let Some(fingerprint) = known.fingerprint(label, value) else {
            return Ok(None);
        };
        let conn = self.conn();
        conn.execute(
            "INSERT INTO scrub_fingerprints (label, len, hash, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (hash) DO UPDATE SET label = excluded.label",
            params![label, fingerprint.len as i64, hex(&fingerprint.hash), now()],
        )?;
        Ok(Some(conn.query_row(
            "SELECT id, label, len, created_at FROM scrub_fingerprints WHERE hash = ?1",
            [hex(&fingerprint.hash)],
            fingerprint_of,
        )?))
    }

    pub fn scrub_fingerprints(&self) -> Result<Vec<ScrubFingerprint>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, label, len, created_at FROM scrub_fingerprints ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], fingerprint_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn scrub_fingerprint_delete(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM scrub_fingerprints WHERE id = ?1", [id])?
            == 1)
    }

    /// The registered secrets, ready for the gate.
    pub fn known_secrets(&self) -> Result<KnownSecrets> {
        let mut known = KnownSecrets::new(self.scrub_salt()?.to_vec());
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT label, len, hash FROM scrub_fingerprints ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (label, len, hash) = row?;
            if let Some(hash) = unhex(&hash).and_then(|h| <[u8; 32]>::try_from(h).ok()) {
                known.insert(Fingerprint {
                    label,
                    len: len.max(0) as usize,
                    hash,
                });
            }
        }
        Ok(known)
    }

    /// Add a rule file or an allowlist entry. One already there is returned
    /// as it is.
    pub fn scrub_rule_add(&self, kind: ScrubRuleKind, rule: &str, body: &str) -> Result<ScrubRule> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO scrub_rules (kind, rule, body, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (kind, rule, body) DO NOTHING",
            params![kind.as_str(), rule, body, now()],
        )?;
        Ok(conn.query_row(
            "SELECT id, kind, rule, body, enabled, created_at FROM scrub_rules WHERE kind = ?1 AND rule = ?2 AND body = ?3",
            params![kind.as_str(), rule, body],
            rule_of,
        )?)
    }

    pub fn scrub_rules(&self) -> Result<Vec<ScrubRule>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, kind, rule, body, enabled, created_at FROM scrub_rules ORDER BY created_at, id")?;
        let rows = stmt.query_map([], rule_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn scrub_rule_set_enabled(&self, id: i64, enabled: bool) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE scrub_rules SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )? == 1)
    }

    pub fn scrub_rule_delete(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM scrub_rules WHERE id = ?1", [id])?
            == 1)
    }

    /// A gate builder carrying everything this store holds for it: the
    /// placeholder key, the registered secrets, and a person's enabled rule
    /// files and allowlist entries. The caller adds what the settings say
    /// (`ScrubberBuilder::with_settings`) and builds it.
    pub fn gate_builder(&self) -> Result<ScrubberBuilder> {
        let mut builder = Scrubber::builder()
            .placeholder_key(self.scrub_placeholder_key()?)
            .known_secrets(self.known_secrets()?);
        for rule in self.scrub_rules()?.into_iter().filter(|r| r.enabled) {
            builder = match rule.kind {
                ScrubRuleKind::Rules => {
                    let name = if rule.rule.is_empty() {
                        format!("custom rules {}", rule.id)
                    } else {
                        rule.rule
                    };
                    builder.rules_toml(name, rule.body)
                }
                ScrubRuleKind::AllowRegex => builder.allow(
                    Some(rule.rule.as_str()).filter(|r| !r.is_empty()),
                    Allow::Regex(rule.body),
                ),
                ScrubRuleKind::AllowStopword => builder.allow(
                    Some(rule.rule.as_str()).filter(|r| !r.is_empty()),
                    Allow::Stopword(rule.body),
                ),
            };
        }
        Ok(builder)
    }

    // ── backups ────────────────────────────────────────────────────────────

    /// The daydream tables as a backup carries them, or `None` when they are
    /// all empty, so a store that never read a log writes the backup it
    /// always did. Retained turns travel only while their time isn't up.
    pub fn dump_daydream(&self) -> Result<Option<Value>> {
        let sources = self.transcript_sources()?;
        let rules = self.scrub_rules()?;
        let fingerprints: Vec<Value> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT label, len, hash, created_at FROM scrub_fingerprints ORDER BY id",
            )?;
            stmt.query_map([], |r| {
                Ok(json!({
                    "label": r.get::<_, String>(0)?,
                    "len": r.get::<_, i64>(1)?,
                    "hash": r.get::<_, String>(2)?,
                    "created_at": r.get::<_, f64>(3)?,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        let sessions: Vec<Value> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT id, client, session_id, client_version, models, project, origin, started_at, ended_at,
                        source_path, source_sha256, byte_start, byte_end, turn_count, findings, quarantined,
                        imported_at, daydreamed_at,
                        CASE WHEN retain_until IS NULL OR retain_until > ?1 THEN turns END, retain_until, digest
                   FROM transcript_sessions ORDER BY client, session_id",
            )?;
            let mut signals = conn.prepare(
                "SELECT detector, turn_index, tool, error_class, signal_key, excerpt, detail
                   FROM daydream_signals WHERE session = ?1 ORDER BY turn_index, detector, id",
            )?;
            let json_of = |raw: String| serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
            let mut rows = stmt.query([now()])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let mut session = json!({
                    "client": r.get::<_, String>(1)?,
                    "session_id": r.get::<_, String>(2)?,
                    "client_version": r.get::<_, String>(3)?,
                    "models": json_of(r.get(4)?),
                    "project": r.get::<_, String>(5)?,
                    "origin": r.get::<_, String>(6)?,
                    "started_at": r.get::<_, Option<f64>>(7)?,
                    "ended_at": r.get::<_, Option<f64>>(8)?,
                    "source_path": r.get::<_, String>(9)?,
                    "source_sha256": r.get::<_, String>(10)?,
                    "byte_start": r.get::<_, i64>(11)?,
                    "byte_end": r.get::<_, i64>(12)?,
                    "turn_count": r.get::<_, i64>(13)?,
                    "findings": json_of(r.get(14)?),
                    "quarantined": r.get::<_, bool>(15)?,
                    "imported_at": r.get::<_, f64>(16)?,
                    "daydreamed_at": r.get::<_, Option<f64>>(17)?,
                    "digest": json_of(r.get(20)?),
                });
                if let Some(turns) = r.get::<_, Option<String>>(18)? {
                    session["turns"] = json_of(turns);
                    session["retain_until"] = json!(r.get::<_, Option<f64>>(19)?);
                }
                let found: Vec<Value> = signals
                    .query_map([id], |g| {
                        Ok(json!({
                            "detector": g.get::<_, String>(0)?,
                            "turn_index": g.get::<_, i64>(1)?,
                            "tool": g.get::<_, String>(2)?,
                            "error_class": g.get::<_, String>(3)?,
                            "signal_key": g.get::<_, String>(4)?,
                            "excerpt": g.get::<_, String>(5)?,
                            "detail": json_of(g.get(6)?),
                        }))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                session["signals"] = Value::Array(found);
                out.push(session);
            }
            out
        };
        if sources.is_empty() && rules.is_empty() && fingerprints.is_empty() && sessions.is_empty()
        {
            return Ok(None);
        }
        let mut whole = json!({
            "sources": sources,
            "sessions": sessions,
            "scrub_rules": rules.iter().map(|r| json!({
                "kind": r.kind.as_str(), "rule": r.rule, "body": r.body, "enabled": r.enabled, "created_at": r.created_at,
            })).collect::<Vec<_>>(),
        });
        if !fingerprints.is_empty() {
            whole["scrub_fingerprints"] =
                json!({ "salt": hex(&self.scrub_salt()?), "items": fingerprints });
        }
        Ok(Some(whole))
    }

    /// Merge a backup's daydream section into the store.
    ///
    /// Every piece of text in it goes through `gate` on the way in: a backup
    /// is a file, and nothing a file says is taken as already scrubbed. What
    /// isn't text is checked for being what it should be (a client's id, a
    /// role, a hash), and a row that isn't is skipped and counted. A session
    /// the store already has is left alone, as are sources, rules and
    /// fingerprints already there, so restoring twice adds nothing.
    /// Retained turns expire at the earlier of their original deadline and
    /// the receiving store's policy, and `None` restores no turn text.
    ///
    /// Rules and allowlist entries come in switched off, whatever the file
    /// says: they decide what counts as a secret, an agent can ask for a
    /// restore, and an allowlist of `.` would switch every rule off. A
    /// person switches them on in the settings panel, where each is checked
    /// first. Fingerprints only ever add redactions, and come in as they
    /// are.
    /// Fingerprints made with another store's salt can't be matched here and
    /// are counted, not restored.
    pub fn restore_daydream(
        &self,
        section: &Value,
        gate: &Scrubber,
        retention_days: Option<u32>,
    ) -> Result<DaydreamRestore> {
        let Value::Object(section) = section else {
            return Err(StoreError::Backup(
                "the backup's `daydream` is not an object".into(),
            ));
        };
        let mut report = DaydreamRestore::default();
        let list = |name: &str| {
            section
                .get(name)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
        };
        let text = |row: &Value, name: &str| {
            row.get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let number =
            |row: &Value, name: &str| row.get(name).and_then(Value::as_i64).unwrap_or(0).max(0);
        let time = |row: &Value, name: &str| {
            row.get(name)
                .and_then(Value::as_f64)
                .filter(|t| t.is_finite())
        };

        // The salt is settled before the connection is held for the merge.
        let salt = hex(&self.scrub_salt()?);
        let mut conn = self.conn();
        let tx = conn.transaction()?;

        for row in list("sources") {
            let (client, path) = (text(row, "client"), text(row, "path"));
            let prefix = text(row, "prefix_sha256");
            if !is_name(&client)
                || path.is_empty()
                || path.len() > MAX_RESTORED_PATH
                || !(prefix.is_empty() || is_hash(&prefix))
            {
                report.skipped_invalid += 1;
                continue;
            }
            let path = gate.scan(&RawText::new(path)).0;
            let path = path.as_str();
            let kind = SourceKind::parse(&text(row, "kind"));
            let state = SourceState::parse(&text(row, "state"));
            report.sources += tx.execute(
                "INSERT INTO transcript_sources (client, path, kind, state, enabled, byte_offset, size, prefix_sha256, last_import_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT (client, path) DO NOTHING",
                params![
                    client,
                    path,
                    kind.as_str(),
                    state.as_str(),
                    row.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    number(row, "byte_offset"),
                    number(row, "size"),
                    prefix,
                    time(row, "last_import_at"),
                    time(row, "created_at").unwrap_or_else(now),
                ],
            )?;
        }

        for row in list("scrub_rules") {
            let Some(kind) = ScrubRuleKind::parse(&text(row, "kind")) else {
                report.skipped_invalid += 1;
                continue;
            };
            let (rule, body) = (text(row, "rule"), text(row, "body"));
            let longest = if kind == ScrubRuleKind::Rules {
                MAX_RESTORED_RULES
            } else {
                MAX_RESTORED_ENTRY
            };
            if body.is_empty() || body.len() > longest || rule.len() > MAX_RESTORED_LABEL {
                report.skipped_invalid += 1;
                continue;
            }
            let added = tx.execute(
                "INSERT INTO scrub_rules (kind, rule, body, enabled, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (kind, rule, body) DO NOTHING",
                params![
                    kind.as_str(),
                    rule,
                    body,
                    false,
                    time(row, "created_at").unwrap_or_else(now),
                ],
            )?;
            report.scrub_rules += added;
            report.scrub_rules_switched_off += added;
        }

        if let Some(fingerprints) = section.get("scrub_fingerprints") {
            let items = fingerprints
                .get("items")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            if text(fingerprints, "salt") == salt {
                for row in items {
                    let (hash, len) = (text(row, "hash"), number(row, "len"));
                    if unhex(&hash).is_none_or(|h| h.len() != 32)
                        || len < omnimem_scrub::MIN_KNOWN_LEN as i64
                        || len > omnimem_scrub::MAX_KNOWN_LEN as i64
                    {
                        report.skipped_invalid += 1;
                        continue;
                    }
                    report.fingerprints += tx.execute(
                        "INSERT INTO scrub_fingerprints (label, len, hash, created_at) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (hash) DO NOTHING",
                        params![
                            gate.scan(&RawText::new(
                                text(row, "label").chars().take(MAX_RESTORED_LABEL).collect::<String>()
                            ))
                            .0
                            .as_str(),
                            len,
                            hash,
                            time(row, "created_at").unwrap_or_else(now)
                        ],
                    )?;
                }
            } else {
                report.fingerprints_other_salt = items.len();
            }
        }

        for row in list("sessions") {
            let Some(origin) = Origin::parse(&text(row, "origin")) else {
                report.skipped_invalid += 1;
                continue;
            };
            let client = text(row, "client");
            let mut scan = gate.session();
            let clean = |scan: &mut ScanSession<'_>, raw: String| scan.scan(&RawText::new(raw));
            let session_id = clean(&mut scan, text(row, "session_id"));
            let source_sha256 = text(row, "source_sha256");
            if !is_name(&client)
                || session_id.is_empty()
                || !(source_sha256.is_empty() || is_hash(&source_sha256))
            {
                report.skipped_invalid += 1;
                continue;
            }
            let exists: bool = tx
                .prepare_cached(
                    "SELECT 1 FROM transcript_sessions WHERE client = ?1 AND session_id = ?2",
                )?
                .exists(params![client, session_id.as_str()])?;
            if exists {
                report.sessions_already_present += 1;
                continue;
            }
            let models: Vec<CleanText> = row
                .get("models")
                .and_then(Value::as_array)
                .map(|models| {
                    models
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|m| clean(&mut scan, m.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            // Retained turns are scrubbed again, field by field.
            let turns: Option<Vec<StoredTurn>> = row
                .get("turns")
                .filter(|t| t.is_array())
                .and_then(|t| serde_json::from_value::<Vec<RetainedTurn>>(t.clone()).ok())
                .map(|turns| {
                    turns
                        .into_iter()
                        .map(|turn| StoredTurn {
                            index: turn.index,
                            role: named(turn.role),
                            ts: turn.ts,
                            text: scan.scan(&turn.text),
                            tool_calls: turn
                                .tool_calls
                                .into_iter()
                                .map(|call| StoredToolCall {
                                    name: scan.scan(&call.name),
                                    input_summary: scan.scan(&call.input_summary),
                                    status: named(call.status),
                                    exit_code: call.exit_code,
                                    error_class: named(call.error_class),
                                })
                                .collect(),
                        })
                        .collect()
                });
            // The receiving store decides whether it keeps words at all.
            // Neither an import nor a future timestamp restarts their clock.
            let at = now();
            let imported_at = time(row, "imported_at").unwrap_or(at);
            let retain_until = retention_days
                .zip(time(row, "retain_until"))
                .map(|(days, until)| until.min(imported_at.min(at) + f64::from(days) * 86_400.0));
            let (turns, retain_until) = match (turns, retain_until) {
                (Some(turns), Some(until)) if until > at => (
                    Some(serde_json::to_string(&turns).unwrap_or_else(|_| "[]".to_owned())),
                    Some(until),
                ),
                _ => (None, None),
            };
            // The digest is the engine's, and still goes through the gate.
            let digest = match row.get("digest") {
                Some(digest @ Value::Array(_)) => clean(&mut scan, digest.to_string()),
                _ => clean(&mut scan, "[]".to_owned()),
            };
            // The findings are counts and positions; anything else in them is dropped.
            let mut findings: Report = row
                .get("findings")
                .and_then(|f| serde_json::from_value::<ReportIn>(f.clone()).ok())
                .map(ReportIn::into_report)
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO transcript_sessions (client, session_id, client_version, models, project, origin,
                        started_at, ended_at, source_path, source_sha256, byte_start, byte_end, turn_count,
                        findings, quarantined, imported_at, daydreamed_at, turns, retain_until, digest)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, '{}', 1, ?14, ?15, ?16, ?17, ?18)",
                params![
                    client,
                    session_id.as_str(),
                    clean(&mut scan, text(row, "client_version")).as_str(),
                    serde_json::to_string(&models).unwrap_or_else(|_| "[]".to_owned()),
                    clean(&mut scan, text(row, "project")).as_str(),
                    origin.as_str(),
                    time(row, "started_at"),
                    time(row, "ended_at"),
                    clean(&mut scan, text(row, "source_path")).as_str(),
                    source_sha256,
                    number(row, "byte_start"),
                    number(row, "byte_end"),
                    number(row, "turn_count"),
                    imported_at,
                    time(row, "daydreamed_at"),
                    turns,
                    retain_until,
                    digest.as_str(),
                ],
            )?;
            let id = tx.last_insert_rowid();
            report.sessions += 1;
            for signal in row
                .get("signals")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
            {
                let (detector, signal_key) = (text(signal, "detector"), text(signal, "signal_key"));
                if detector.is_empty() || signal_key.is_empty() {
                    report.skipped_invalid += 1;
                    continue;
                }
                let detail = clean_detail(signal.get("detail"), &mut scan);
                tx.execute(
                    "INSERT INTO daydream_signals (session, detector, turn_index, tool, error_class, signal_key, excerpt, detail)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        id,
                        clean(&mut scan, detector).as_str(),
                        number(signal, "turn_index"),
                        clean(&mut scan, text(signal, "tool")).as_str(),
                        clean(&mut scan, text(signal, "error_class")).as_str(),
                        clean(&mut scan, signal_key).as_str(),
                        clean(&mut scan, text(signal, "excerpt")).as_str(),
                        detail,
                    ],
                )?;
                report.signals += 1;
            }
            // Check the complete rescan, including signal excerpts and
            // detail. A clean backup adds no new findings; a stricter
            // local rule may find more. A file cannot authorise release.
            let fresh = scan.finish();
            if !fresh.counts.is_empty() || fresh.dropped_segments > 0 {
                merge_reports(&mut findings, &fresh);
            }
            findings.quarantined |= gate.should_quarantine(findings.dropped_segments)
                || row
                    .get("quarantined")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            tx.execute(
                "UPDATE transcript_sessions SET findings = ?2, quarantined = ?3 WHERE id = ?1",
                params![id, json!(findings).to_string(), findings.quarantined],
            )?;
        }
        tx.commit()?;
        Ok(report)
    }
}

/// Two JSON arrays as one. Anything that isn't an array counts as empty.
fn concat_arrays(first: &str, second: &str) -> String {
    let list = |raw: &str| match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    let mut all = list(first);
    all.extend(list(second));
    Value::Array(all).to_string()
}

/// A session's findings so far with a later read's added: counts summed, and
/// the later findings' segments numbered on from the earlier ones.
fn merge_reports(merged: &mut Report, later: &Report) {
    let base = merged.segments;
    merged.segments = base.saturating_add(later.segments);
    for (rule, count) in &later.counts {
        let total = merged.counts.entry(rule.clone()).or_default();
        *total = total.saturating_add(*count);
    }
    for finding in &later.findings {
        if merged.findings.len() >= omnimem_scrub::MAX_FINDINGS {
            merged.findings_truncated = true;
            break;
        }
        merged.findings.push(omnimem_scrub::Finding {
            rule: finding.rule.clone(),
            segment: base.saturating_add(finding.segment),
            offset: finding.offset,
        });
    }
    merged.findings_truncated |= later.findings_truncated;
    merged.dropped_segments = merged
        .dropped_segments
        .saturating_add(later.dropped_segments);
    merged.quarantined |= later.quarantined;
}

/// A signal's detail from a backup: numbers kept, strings scrubbed,
/// anything else dropped.
fn clean_detail(detail: Option<&Value>, scan: &mut ScanSession<'_>) -> String {
    let mut out = Map::new();
    if let Some(Value::Object(map)) = detail {
        for (name, value) in map {
            let name = scan.scan(&RawText::from(name.as_str())).into_string();
            match value {
                Value::Number(n) if n.is_i64() => {
                    out.insert(name, value.clone());
                }
                Value::String(s) => {
                    out.insert(
                        name,
                        Value::String(scan.scan(&RawText::from(s.as_str())).into_string()),
                    );
                }
                _ => {}
            }
        }
    }
    Value::Object(out).to_string()
}

/// A findings report read from a file: only its own fields, typed.
#[derive(Deserialize)]
struct ReportIn {
    #[serde(default)]
    segments: u64,
    #[serde(default)]
    counts: BTreeMap<String, u64>,
    #[serde(default)]
    findings: Vec<FindingIn>,
    #[serde(default)]
    findings_truncated: bool,
    #[serde(default)]
    dropped_segments: u64,
    #[serde(default)]
    quarantined: bool,
}

#[derive(Deserialize)]
struct FindingIn {
    rule: String,
    #[serde(default)]
    segment: u64,
    #[serde(default)]
    offset: u64,
}

/// A rule id as the gate writes one: anything else in a file's report isn't.
fn rule_id(raw: &str) -> Option<String> {
    (!raw.is_empty()
        && raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c)))
    .then(|| raw.to_owned())
}

impl ReportIn {
    fn into_report(self) -> Report {
        Report {
            segments: self.segments,
            counts: self
                .counts
                .into_iter()
                .filter_map(|(rule, n)| Some((rule_id(&rule)?, n)))
                .collect(),
            findings: self
                .findings
                .into_iter()
                .filter_map(|f| {
                    Some(omnimem_scrub::Finding {
                        rule: rule_id(&f.rule)?,
                        segment: f.segment,
                        offset: f.offset,
                    })
                })
                .take(omnimem_scrub::MAX_FINDINGS)
                .collect(),
            findings_truncated: self.findings_truncated,
            dropped_segments: self.dropped_segments,
            quarantined: self.quarantined,
        }
    }
}

fn fingerprint_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScrubFingerprint> {
    Ok(ScrubFingerprint {
        id: row.get(0)?,
        label: row.get(1)?,
        len: row.get::<_, i64>(2)?.max(0) as usize,
        created_at: row.get(3)?,
    })
}

fn rule_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScrubRule> {
    Ok(ScrubRule {
        id: row.get(0)?,
        kind: ScrubRuleKind::parse(&row.get::<_, String>(1)?).unwrap_or(ScrubRuleKind::Rules),
        rule: row.get(2)?,
        body: row.get(3)?,
        enabled: row.get(4)?,
        created_at: row.get(5)?,
    })
}
