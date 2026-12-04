//! Reading session logs in: the adapter, the gate, the store, the detectors.
//!
//! Every route ends here (the CLI, a hook's queued job, an upload, a
//! client's own folder), so a log is treated the same way however it
//! arrived:
//!
//! 1. the adapter reads the bytes into raw sessions
//! 2. the gate scrubs each one, and nothing after this step sees raw text
//! 3. the turns are boiled down to a digest with no words in it
//! 4. the session is recorded: an index row, the gate's findings, the digest
//! 5. the detectors run over the session's whole digest and their signals
//!    are stored
//!
//! An append-only log is carried on from where it was last read: the store
//! remembers the byte offset and a hash of the few kilobytes before it, and
//! if the file still has those bytes there, only what follows is read. A file
//! that hasn't grown isn't opened at all.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use omnimem_scrub::{RawText, Report, Scrubber};
use omnimem_store::{
    NewSession, Origin, Recorded, SourceKind, SourceState, StoredToolCall, StoredTurn,
};
use omnimem_transcripts::{
    Adapter, Client, Env, Input, Session, adapter_for, adapters, detect, scrub, sha256_hex,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::DaydreamMode;
use crate::daydream::{self, Lexicon};
use crate::error::invalid;
use crate::{Engine, Result};

/// The largest file read. A session log past this is something else, and
/// what is read is held in memory while it is parsed.
pub const MAX_LOG_BYTES: u64 = 512 * 1024 * 1024;

/// The most files a zip of logs may hold, the most one may unpack to, and
/// the most they may unpack to between them.
pub const MAX_ZIP_ENTRIES: usize = 5_000;
pub const MAX_ZIP_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_ZIP_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// How much of a file's start an adapter is shown when it is carried on from
/// further in.
const HEAD_BYTES: usize = 64 * 1024;

/// The most turns of one session that are recorded.
const MAX_TURNS_IN_A_SESSION: usize = 20_000;

/// How much of an upload is looked at to tell what it is. Telling parses
/// its first lines whole, in every adapter, and a line can be as long as
/// the upload.
const DETECT_BYTES: usize = 4 * 1024 * 1024;

/// The start of an upload, for telling which client wrote it.
fn start_of<'a>(name: &'a str, bytes: &'a [u8]) -> Input<'a> {
    Input::whole(name, bytes.get(..DETECT_BYTES).unwrap_or(bytes))
}

/// The bytes before the offset whose hash says the file is still the file.
const WINDOW_BYTES: u64 = 4096;

/// A log untouched for this long is taken to be finished.
const SETTLED_AFTER: Duration = Duration::from_secs(120);

/// How a retained turn's text is capped.
const RETAINED_TURN_CHARS: usize = 20_000;

/// How an import is to be done.
#[derive(Debug, Clone, Copy)]
pub struct ImportOptions<'a> {
    pub origin: Origin,
    /// The project to file sessions under, when the caller was told one
    /// (`--project`, `OMNIMEM_PROJECT`). Otherwise each session's own folder.
    pub project: Option<&'a str>,
    /// The client whose format it is, when the caller knows. Otherwise it is
    /// worked out from the content.
    pub client: Option<Client>,
    /// The log is finished whatever its modification time says: an upload,
    /// or a session a hook has just reported the end of.
    pub settled: bool,
}

impl ImportOptions<'_> {
    pub fn new(origin: Origin) -> Self {
        Self {
            origin,
            project: None,
            client: None,
            settled: false,
        }
    }
}

/// A file that couldn't be read, and why. The reason is about the file's
/// shape or the filesystem, never its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogError {
    pub path: String,
    pub message: String,
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LogImport {
    pub files: usize,
    /// Files that hadn't grown since they were last read, and weren't opened.
    pub files_unchanged: usize,
    pub bytes_read: u64,
    pub sessions_new: usize,
    pub sessions_updated: usize,
    /// Sessions that gained turns from more of a log already read.
    pub sessions_appended: usize,
    pub sessions_unchanged: usize,
    pub turns: usize,
    pub signals: usize,
    /// What the gate took out, per rule.
    pub findings: BTreeMap<String, u64>,
    pub dropped_segments: u64,
    pub quarantined: usize,
    pub skipped_lines: usize,
    pub errors: Vec<LogError>,
    /// The store's ids of the sessions written, for whatever runs next.
    #[serde(skip)]
    pub session_ids: Vec<i64>,
}

impl LogImport {
    fn add(&mut self, other: LogImport) {
        self.files += other.files;
        self.files_unchanged += other.files_unchanged;
        self.bytes_read += other.bytes_read;
        self.sessions_new += other.sessions_new;
        self.sessions_updated += other.sessions_updated;
        self.sessions_appended += other.sessions_appended;
        self.sessions_unchanged += other.sessions_unchanged;
        self.turns += other.turns;
        self.signals += other.signals;
        for (rule, count) in other.findings {
            *self.findings.entry(rule).or_default() += count;
        }
        self.dropped_segments += other.dropped_segments;
        self.quarantined += other.quarantined;
        self.skipped_lines += other.skipped_lines;
        self.errors.extend(other.errors);
        self.session_ids.extend(other.session_ids);
    }

    fn found(&mut self, report: &Report, quarantined: bool) {
        for (rule, count) in &report.counts {
            *self.findings.entry(rule.clone()).or_default() += count;
        }
        self.dropped_segments += report.dropped_segments;
        self.quarantined += usize::from(quarantined);
    }
}

/// What a dry run found: the same counts an import would give, and nothing
/// written anywhere.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LogScan {
    pub files: usize,
    pub bytes_read: u64,
    /// The format each file was read as, by client id.
    pub formats: BTreeMap<String, usize>,
    pub sessions: usize,
    pub turns: usize,
    pub tool_calls: usize,
    pub findings: BTreeMap<String, u64>,
    pub dropped_segments: u64,
    pub quarantined: usize,
    pub skipped_lines: usize,
    pub errors: Vec<LogError>,
}

/// What discovery finds for one client.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogSource {
    pub client: &'static str,
    pub label: &'static str,
    /// Whether an adapter reads this client's files. Without one its
    /// sessions arrive by upload or `submit_session_log`.
    pub reads_files: bool,
    /// Whether `DAYDREAM_SOURCES` lets this client's logs be read.
    pub allowed: bool,
    /// Whether the client can say a session has ended (a hook of OmniMem's
    /// in it), so its log can be read then.
    pub reports_session_end: bool,
    /// The person's own switch for reading this client's sessions as each
    /// ends. On until they turn it off; `DAYDREAM=hooks` has to hold too.
    pub after_sessions: bool,
    /// How many days of sessions the client keeps before deleting them,
    /// when it deletes them at all and says so somewhere OmniMem can read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keeps_days: Option<u64>,
    pub roots: Vec<LogRoot>,
    /// Sessions recorded from this client, and how many of them are held.
    pub sessions: usize,
    pub quarantined: usize,
}

/// One folder a client keeps sessions in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogRoot {
    pub path: String,
    pub exists: bool,
    pub files: usize,
    /// The person's own switch for this folder.
    pub enabled: bool,
    pub last_import_at: Option<f64>,
}

/// The environment the adapters look for logs in: the process's own, and
/// the one setting of OmniMem's that says where to look. It is read here,
/// through the settings overlay, since an adapter knows nothing of OmniMem's
/// settings.
fn log_env() -> Env {
    let env = outside_the_sandbox(Env::from_process());
    match omnimem_core::env::var(omnimem_transcripts::CURSOR_STORE_SETTING) {
        Some(value) => env.with(omnimem_transcripts::CURSOR_STORE_SETTING, &value),
        None => env,
    }
}

/// Inside a Flatpak, `XDG_DATA_HOME` and `XDG_CONFIG_HOME` are the app's
/// own private folders, and another program's data is not under them: the
/// paths the Flatpak is allowed to read are where they are on the machine.
/// So there the adapters are told the machine's folders, which Flatpak
/// passes on as `HOST_XDG_*` when it has them, and which are otherwise
/// where they always are under the home folder.
pub fn outside_the_sandbox(env: Env) -> Env {
    if env.var("FLATPAK_ID").is_none_or(str::is_empty) {
        return env;
    }
    let mut env = env;
    for (name, host, usual) in [
        ("XDG_DATA_HOME", "HOST_XDG_DATA_HOME", ".local/share"),
        ("XDG_CONFIG_HOME", "HOST_XDG_CONFIG_HOME", ".config"),
    ] {
        let folder = env
            .var(host)
            .filter(|dir| !dir.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                env.home_join(usual)
                    .map(|dir| dir.to_string_lossy().into_owned())
            });
        if let Some(folder) = folder {
            env = env.with(name, &folder);
        }
    }
    env
}

/// The clients a person has said not to read after each session: a kv hash,
/// client id to "1". Not there, a client is read whenever `DAYDREAM=hooks`
/// and `DAYDREAM_SOURCES` allow.
const AFTER_SESSIONS_OFF: &str = "meta:daydream:after_sessions_off";

/// Whether a client has a hook of OmniMem's that reports a session ending:
/// Claude Code's SessionEnd, Cursor's `stop`, OpenCode's idle event,
/// Hermes's `on_session_finalize`.
pub fn reports_session_end(client: Client) -> bool {
    matches!(
        client,
        Client::ClaudeCode | Client::Cursor | Client::OpenCode | Client::Hermes
    )
}

/// How many days of sessions Claude Code keeps when its settings don't say.
pub const CLAUDE_CODE_KEEPS_DAYS: u64 = 30;

/// Claude Code's own settings file: `settings.json` in `CLAUDE_CONFIG_DIR`,
/// or in `~/.claude`. Never `~/.claude.json`, which running sessions rewrite.
pub fn claude_code_settings_path(env: &Env) -> Option<std::path::PathBuf> {
    match env.var("CLAUDE_CONFIG_DIR") {
        Some(dir) => Some(Path::new(dir).join("settings.json")),
        None => env.home_join(".claude/settings.json"),
    }
}

/// `cleanupPeriodDays` as a settings file gives it: Claude Code deletes a
/// session's transcript that many days after it was last used, when it next
/// starts. `None` when the file doesn't say, which is 30.
pub fn claude_code_cleanup_days(settings: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(settings).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["cleanupPeriodDays"].as_u64()
}

fn unix(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Read `len` bytes of `file` from `start`, or as many as there are.
fn read_range(file: &mut std::fs::File, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The hash that says a file still starts the way it did: of the bytes just
/// before `offset`, as many as [`WINDOW_BYTES`].
fn window_hash(file: &mut std::fs::File, offset: u64) -> std::io::Result<String> {
    let start = offset.saturating_sub(WINDOW_BYTES);
    Ok(sha256_hex(&read_range(file, start, offset - start)?))
}

/// A session's turns as the store keeps them under `TRANSCRIPT_RETENTION`.
fn stored_turns(session: &Session) -> Vec<StoredTurn> {
    session
        .turns
        .iter()
        .map(|turn| StoredTurn {
            index: turn.index,
            role: turn.role.as_str().to_owned(),
            ts: turn.ts,
            text: turn.text.truncated(RETAINED_TURN_CHARS),
            tool_calls: turn
                .tool_calls
                .iter()
                .map(|call| StoredToolCall {
                    name: call.name.clone(),
                    input_summary: call.input_summary.clone(),
                    status: call.status.as_str().to_owned(),
                    exit_code: call.exit_code,
                    error_class: call
                        .error_class
                        .map(|c| c.as_str().to_owned())
                        .unwrap_or_default(),
                })
                .collect(),
        })
        .collect()
}

/// The gate for a dry run: the built-in rules and what the settings add,
/// with a key that lasts as long as the scan. It never opens the store, so a
/// scan can't write to one; rules added in the settings panel apply when a
/// log is imported.
pub fn scan_gate() -> Result<Scrubber> {
    Scrubber::from_settings(&|name| omnimem_core::env::var(name)).map_err(|e| {
        invalid(format!(
            "the scrub gate couldn't be built, so nothing was read: {e}"
        ))
    })
}

/// The adapter for some bytes: the client the caller named, or the one whose
/// format the content is.
fn adapter_of(
    input: &Input<'_>,
    client: Option<Client>,
) -> std::result::Result<&'static dyn Adapter, String> {
    match client {
        Some(client) => adapter_for(client).ok_or_else(|| {
            format!(
                "OmniMem doesn't read {}'s files; its sessions come in by upload of an export or from the agent itself",
                client.label()
            )
        }),
        None => detect(input).ok_or_else(|| "this isn't a session log in a format OmniMem knows".to_owned()),
    }
}

/// The session stores a path names, each with the client whose it is when
/// that is known: the path itself, or for a folder everything any adapter
/// (or the named client's) finds under it. A "file" here can be a database
/// or a folder that is one session; its adapter knows how to read it.
fn files_at(path: &Path, client: Option<Client>) -> Vec<(std::path::PathBuf, Option<Client>)> {
    if !path.is_dir() {
        return vec![(path.to_owned(), client)];
    }
    // With no client named, every adapter is asked what it finds under the
    // folder, and a file is its only if its content says so too: one
    // client's folder can hold files another's adapter would pick up by name.
    let mut found: Vec<(std::path::PathBuf, Client, u8)> = Vec::new();
    for adapter in adapters()
        .into_iter()
        .filter(|a| client.is_none_or(|c| a.client() == c))
    {
        for file in adapter.files(path) {
            let confidence = if client.is_some() || !file.is_file() {
                u8::MAX
            } else {
                let head = std::fs::File::open(&file)
                    .and_then(|mut f| read_range(&mut f, 0, HEAD_BYTES as u64))
                    .unwrap_or_default();
                adapter.detect(&Input::whole(&file.to_string_lossy(), &head))
            };
            if confidence >= omnimem_transcripts::MIN_CONFIDENCE {
                found.push((file, adapter.client(), confidence));
            }
        }
    }
    // One reader for each: the surest, and for a tie the first by client.
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.2.cmp(&a.2)).then(a.1.cmp(&b.1)));
    found.dedup_by(|a, b| a.0 == b.0);
    found
        .into_iter()
        .map(|(file, client, _)| (file, Some(client)))
        .collect()
}

/// The adapter for something on disk: the client's when it is known, or the
/// one whose format the start of the file is.
fn adapter_at(
    path: &Path,
    shown: &str,
    client: Option<Client>,
) -> std::result::Result<&'static dyn Adapter, String> {
    if client.is_some() {
        return adapter_of(&Input::whole(shown, &[]), client);
    }
    if path.is_dir() {
        return Err(
            "is a folder OmniMem doesn't know as a session; say which client's it is".to_owned(),
        );
    }
    let mut file = std::fs::File::open(path).map_err(|e| format!("can't be read: {e}"))?;
    let head =
        read_range(&mut file, 0, HEAD_BYTES as u64).map_err(|e| format!("can't be read: {e}"))?;
    adapter_of(&Input::whole(shown, &head), None)
}

/// A hash that stands for a session's content, for one whose adapter read it
/// from a database or a folder and so has no file's bytes to hash: of its
/// scrubbed turns. The same session read again has the same one.
fn content_hash(session: &Session) -> String {
    sha256_hex(&serde_json::to_vec(&session.turns).unwrap_or_default())
}

/// Scan a file or a folder of them through the gate and say what was found,
/// writing nothing: no store is opened, no session recorded.
pub fn scan_path(path: &Path, client: Option<Client>, gate: &Scrubber) -> LogScan {
    let mut scan = LogScan::default();
    let env = log_env();
    for (file, client) in files_at(path, client) {
        let name = file.to_string_lossy().into_owned();
        let mut fail = |message: String| {
            scan.errors.push(LogError {
                path: name.clone(),
                message,
            })
        };
        let size = match std::fs::metadata(&file) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => 0,
            Err(e) => {
                fail(format!("can't be read: {e}"));
                continue;
            }
        };
        let adapter = match adapter_at(&file, &name, client) {
            Ok(adapter) => adapter,
            Err(message) => {
                fail(message);
                continue;
            }
        };
        // A database is read a row at a time, by its adapter's own limits.
        if adapter.append_only() && size > MAX_LOG_BYTES {
            fail(format!("is too large to be a session log ({size} bytes)"));
            continue;
        }
        let parsed = match adapter.parse_path(&file, &env) {
            Ok(parsed) => parsed,
            Err(e) => {
                fail(e.to_string());
                continue;
            }
        };
        scan.files += 1;
        scan.bytes_read += size;
        scan.skipped_lines += parsed.skipped;
        *scan
            .formats
            .entry(adapter.client().id().to_owned())
            .or_default() += 1;
        for raw in parsed.sessions {
            let (session, report) = scrub(raw, gate, 0, None);
            scan.sessions += 1;
            scan.turns += session.turns.len();
            scan.tool_calls += session
                .turns
                .iter()
                .map(|t| t.tool_calls.len())
                .sum::<usize>();
            for (rule, count) in &report.counts {
                *scan.findings.entry(rule.clone()).or_default() += count;
            }
            scan.dropped_segments += report.dropped_segments;
            scan.quarantined += usize::from(report.quarantined);
        }
    }
    scan
}

impl Engine {
    /// Refuse when `DAYDREAM=off`.
    fn daydream_allowed(&self) -> Result<()> {
        if self.config.daydream == DaydreamMode::Off {
            return Err(invalid("session logs aren't read while DAYDREAM is off"));
        }
        Ok(())
    }

    /// Whether `DAYDREAM_SOURCES` lets a client's logs be read.
    pub fn log_source_allowed(&self, client: Client) -> bool {
        self.config
            .daydream_sources
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|id| id == client.id()))
    }

    /// The person's own switch for reading a client's sessions as each one
    /// ends. It is on until they turn it off, and `DAYDREAM=hooks` and
    /// `DAYDREAM_SOURCES` have to allow it as well.
    pub fn reads_after_sessions(&self, client: Client) -> Result<bool> {
        Ok(self
            .store
            .hash_get_all(AFTER_SESSIONS_OFF)?
            .is_none_or(|off| !off.contains_key(client.id())))
    }

    pub fn set_reads_after_sessions(&self, client: Client, on: bool) -> Result<()> {
        if on {
            self.store
                .hash_delete_fields(AFTER_SESSIONS_OFF, &[client.id()])?;
        } else {
            let mut off = omnimem_store::Fields::new();
            off.insert(client.id().to_owned(), "1".to_owned());
            self.store.hash_set(AFTER_SESSIONS_OFF, &off)?;
        }
        Ok(())
    }

    /// Whether a log is under a folder the person has switched off.
    fn under_a_folder_switched_off(&self, client: Client, path: &Path) -> Result<bool> {
        let Some(adapter) = adapter_for(client) else {
            return Ok(false);
        };
        for root in adapter.roots(&log_env()) {
            if path.starts_with(&root)
                && self
                    .store
                    .transcript_source(client.id(), &root.to_string_lossy())?
                    .is_some_and(|source| !source.enabled)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Record one scrubbed session and run the detectors over it.
    ///
    /// `carried_on` says these turns follow ones already recorded for the
    /// session (more of an append-only log): they are numbered on from
    /// those and added to its row. Otherwise the session is recorded whole,
    /// replacing whatever was there for it.
    #[allow(clippy::too_many_arguments)]
    fn record_session(
        &self,
        mut session: Session,
        report: &Report,
        origin: Origin,
        carried_on: bool,
        sha256: &str,
        legacy_report: Option<&str>,
        gate: &Scrubber,
        lexicon: &Lexicon,
        out: &mut LogImport,
    ) -> Result<()> {
        // A session with nothing to be known by would be every other such
        // session too: each read would replace the last.
        if session.id.as_str().is_empty() {
            out.skipped_lines += 1;
            return Ok(());
        }
        // No real session comes near this, and the detectors compare a
        // session's turns with one another.
        session.turns.truncate(MAX_TURNS_IN_A_SESSION);
        let client = session.client.id();
        let previous = if carried_on {
            self.store
                .transcript_session_lookup(client, session.id.as_str())?
        } else {
            None
        };
        // On a checkpoint replay the turns are already in the row. Number
        // their words as before in case that import never wrote its signals.
        let base = previous.as_ref().map_or(0, |row| {
            if row.byte_end == session.source.byte_end && row.source_sha256 == sha256 {
                row.turn_count.saturating_sub(session.turns.len() as u32)
            } else {
                row.turn_count
            }
        });
        if base > 0 {
            for turn in &mut session.turns {
                turn.index = turn.index.saturating_add(base);
            }
        }
        let (digests, words) = daydream::digest(&session, gate, lexicon);
        let digest = daydream::digest_json(&digests, gate);
        let kept = self.config.transcript_retention_days.map(|days| {
            let until = unix(SystemTime::now()) + f64::from(days) * 86_400.0;
            (stored_turns(&session), until)
        });
        let turn_count = u32::try_from(session.turns.len()).unwrap_or(u32::MAX);
        let row = NewSession {
            client,
            session_id: &session.id,
            client_version: &session.client_version,
            models: &session.models,
            project: &session.project,
            origin,
            started_at: session.started_at,
            ended_at: session.ended_at,
            source_path: &session.source.path,
            source_sha256: sha256,
            byte_start: session.source.byte_start,
            byte_end: session.source.byte_end,
            turn_count,
            report,
            gate,
            retain: kept
                .as_ref()
                .map(|(turns, until)| (turns.as_slice(), *until)),
            digest: &digest,
            append: carried_on,
        };
        let (recorded, signals) = self.store.transcript_session_put_detecting(
            &row,
            previous.as_ref(),
            legacy_report.map(|id| (id, sha256)),
            |whole| {
                let whole = if carried_on {
                    daydream::parse_digest(whole)
                } else {
                    digests
                };
                daydream::detect(&whole, &words, gate)
            },
        )?;
        out.signals += signals;
        match recorded {
            Recorded::New(_) => out.sessions_new += 1,
            Recorded::Updated(_) => out.sessions_updated += 1,
            Recorded::Appended(_) => out.sessions_appended += 1,
            Recorded::Unchanged(_) => {
                out.sessions_unchanged += 1;
                return Ok(());
            }
        }
        out.turns += session.turns.len();
        let quarantined = if matches!(recorded, Recorded::Appended(_)) {
            self.store
                .transcript_session(recorded.id())?
                .is_some_and(|s| s.quarantined)
        } else {
            report.quarantined
        };
        out.found(report, quarantined);
        out.session_ids.push(recorded.id());
        Ok(())
    }

    /// Read some bytes that are a whole log: an upload, or an export.
    /// `name` is what the person called the file, for the format's sake.
    pub fn import_log_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        options: &ImportOptions<'_>,
    ) -> Result<LogImport> {
        self.daydream_allowed()?;
        let gate = self.scrub_gate()?;
        self.import_bytes_with(name, bytes, options, &gate, &Lexicon::from_env())
    }

    fn import_bytes_with(
        &self,
        name: &str,
        bytes: &[u8],
        options: &ImportOptions<'_>,
        gate: &Scrubber,
        lexicon: &Lexicon,
    ) -> Result<LogImport> {
        let input = Input::whole(name, bytes);
        let adapter = adapter_of(&start_of(name, bytes), options.client).map_err(invalid)?;
        let parsed = adapter.parse(&input).map_err(|e| invalid(e.to_string()))?;
        let mut out = LogImport {
            files: 1,
            bytes_read: bytes.len() as u64,
            skipped_lines: parsed.skipped,
            ..LogImport::default()
        };
        let sha256 = sha256_hex(bytes);
        // What the person called an upload goes through the gate with the rest.
        let shown = gate.scan(&RawText::from(name)).0;
        for mut raw in parsed.sessions {
            raw.source.sha256.clone_from(&sha256);
            raw.source.byte_end = bytes.len() as u64;
            let (mut session, report) = scrub(raw, gate, 0, options.project);
            session.source.path = shown.as_str().to_owned();
            self.record_session(
                session,
                &report,
                options.origin,
                false,
                &sha256,
                None,
                gate,
                lexicon,
                &mut out,
            )?;
        }
        Ok(out)
    }

    /// Record a session an agent reported itself (`submit_session_log`).
    ///
    /// It goes through the gate on arrival like any other log, is recorded
    /// as agent-reported (which counts half towards a suggestion, since the
    /// model chose what to say), and the detectors run over it. The answer
    /// is counts only: nothing that was sent is echoed back.
    pub fn submit_session_log(
        &self,
        client: &str,
        session_id: Option<&str>,
        model: Option<&str>,
        project: Option<&str>,
        turns: &[Value],
    ) -> Result<Value> {
        self.daydream_allowed()?;
        let known = Client::parse(client).ok_or_else(|| {
            let ids: Vec<&str> = Client::ALL.iter().map(|c| c.id()).collect();
            invalid(format!("client must be one of: {}", ids.join(", ")))
        })?;
        if !self.log_source_allowed(known) {
            return Err(invalid(format!(
                "session logs from {} aren't being read (DAYDREAM_SOURCES leaves it out)",
                known.label()
            )));
        }
        // A project is a name OmniMem files memories under, and this one
        // comes from an agent: refused here if it couldn't be one, where an
        // import takes whatever a folder is called.
        let project = project.map(str::trim).filter(|p| !p.is_empty());
        crate::tools::validate_project_name(project)?;
        let gate = self.scrub_gate()?;
        let lexicon = Lexicon::from_env();
        let raw = omnimem_transcripts::from_report(known, session_id, model, None, turns)
            .map_err(|e| invalid(e.to_string()))?;
        let (mut session, report) = scrub(raw, &gate, 0, project);
        // Known by its scrubbed turns: the same report twice is one session,
        // and nothing unscrubbed is hashed and kept.
        let sha256 = content_hash(&session);
        let named = !session.id.as_str().is_empty();
        let legacy = (!named).then(|| format!("reported-{}", &sha256[..24]));
        if !named {
            // A caller knows the turns it sent. A public checksum of what
            // remains after scrubbing would tell it whether the gate acted.
            // Use a store secret and a fixed-length content hash instead.
            let mut input = self.store.scrub_placeholder_key()?.to_vec();
            input.extend_from_slice(b"omnimem report id v2\0");
            input.extend_from_slice(known.id().as_bytes());
            input.push(0);
            input.extend_from_slice(sha256.as_bytes());
            let handle = format!("reported-{}", &sha256_hex(&input)[..32]);
            session.id = gate.scan(&RawText::from(handle.as_str())).0;
            if session.id.as_str() != handle {
                return Err(invalid(
                    "the scrub rules do not allow a generated report id",
                ));
            }
        }
        session.source.sha256.clone_from(&sha256);
        let shown_id = session.id.clone();
        let turns_read = session.turns.len();
        let mut out = LogImport::default();
        self.record_session(
            session,
            &report,
            Origin::AgentReported,
            false,
            &sha256,
            legacy.as_deref(),
            &gate,
            &lexicon,
            &mut out,
        )
        .map_err(|error| match error {
            crate::EngineError::Store(omnimem_store::StoreError::InvalidField(message)) => {
                invalid(message)
            }
            other => other,
        })?;
        // Counts, and nothing that says what the gate found: how much was
        // redacted would tell a caller whether a guess at a secret OmniMem
        // knows was right, and so would its own id handed back scrubbed.
        let mut answer = json!({
            "status": if out.sessions_unchanged > 0 { "already_recorded" } else { "recorded" },
            "turns": turns_read,
            "signals": out.signals,
            "held_for_review": report.quarantined,
        });
        if !named {
            answer["session_id"] = json!(shown_id.as_str());
        }
        Ok(answer)
    }

    /// Read an upload: a log, or a zip of them (an account's export, or a
    /// folder someone zipped).
    ///
    /// A zip is read entry by entry in memory and nothing is ever written
    /// out, so an entry's name can't reach the filesystem: it is only a hint
    /// at the format and a label, and goes through the gate like the rest.
    /// The protections are the skill bundle import's: an entry's declared
    /// size is checked and then not trusted (the read stops just past the
    /// limit), and the entry count and the total are bounded, so a zip bomb
    /// is refused rather than unpacked. Entries that aren't a log in a format
    /// OmniMem knows (an export holds other files) are passed over.
    pub fn import_log_upload(
        &self,
        name: &str,
        bytes: &[u8],
        options: &ImportOptions<'_>,
    ) -> Result<LogImport> {
        if !bytes.starts_with(b"PK\x03\x04") {
            return self.import_log_bytes(name, bytes, options);
        }
        self.daydream_allowed()?;
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|_| invalid("the zip can't be read"))?;
        if archive.len() > MAX_ZIP_ENTRIES {
            return Err(invalid(format!(
                "the zip has too many files in it ({}, and {MAX_ZIP_ENTRIES} is the most)",
                archive.len()
            )));
        }
        // One gate for the whole archive: building it compiles every rule.
        let gate = self.scrub_gate()?;
        let lexicon = Lexicon::from_env();
        let mut out = LogImport::default();
        // What the entries say they unpack to, and what they do.
        let (mut total, mut unpacked) = (0u64, 0u64);
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|_| invalid("the zip can't be read"))?;
            if entry.is_dir() {
                continue;
            }
            // A name that isn't text is no hint at anything.
            let entry_name = entry.name().map(|n| n.into_owned()).unwrap_or_default();
            let wanted = [".jsonl", ".json", ".txt"]
                .iter()
                .any(|ext| entry_name.to_ascii_lowercase().ends_with(ext));
            if !wanted {
                continue;
            }
            total = total.saturating_add(entry.size());
            if entry.size() > MAX_ZIP_ENTRY_BYTES || total > MAX_ZIP_TOTAL_BYTES {
                return Err(invalid("the zip unpacks to more than OmniMem will read"));
            }
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut (&mut entry).take(MAX_ZIP_ENTRY_BYTES + 1), &mut data)
                .map_err(|_| invalid("the zip can't be read"))?;
            // What an entry says its size is, and what it unpacks to, can differ.
            unpacked = unpacked.saturating_add(data.len() as u64);
            if data.len() as u64 > MAX_ZIP_ENTRY_BYTES || unpacked > MAX_ZIP_TOTAL_BYTES {
                return Err(invalid("the zip unpacks to more than OmniMem will read"));
            }
            drop(entry);
            if options.client.is_none() && detect(&start_of(&entry_name, &data)).is_none() {
                continue;
            }
            match self.import_bytes_with(&entry_name, &data, options, &gate, &lexicon) {
                Ok(done) => out.add(done),
                Err(e) => out.errors.push(LogError {
                    // The gate has the entry's name before it is shown.
                    path: gate
                        .scan(&RawText::from(entry_name.as_str()))
                        .0
                        .into_string(),
                    message: e.to_string(),
                }),
            }
        }
        if out.files == 0 && out.errors.is_empty() {
            return Err(invalid(
                "there's no session log in that zip in a format OmniMem knows",
            ));
        }
        Ok(out)
    }

    /// Read a log file, or every session file under a folder.
    pub fn import_log_path(&self, path: &Path, options: &ImportOptions<'_>) -> Result<LogImport> {
        self.daydream_allowed()?;
        let gate = self.scrub_gate()?;
        let lexicon = Lexicon::from_env();
        let mut out = LogImport::default();
        for (file, client) in files_at(path, options.client) {
            let options = ImportOptions { client, ..*options };
            out.add(self.import_file(&file, &options, &gate, &lexicon));
        }
        Ok(out)
    }

    /// Read everything a client's adapter finds on this machine.
    pub fn import_client_logs(
        &self,
        client: Client,
        options: &ImportOptions<'_>,
    ) -> Result<LogImport> {
        self.daydream_allowed()?;
        let adapter = adapter_for(client).ok_or_else(|| {
            invalid(format!(
                "OmniMem doesn't read {}'s files; its sessions come in by upload of an export or from the agent itself",
                client.label()
            ))
        })?;
        let gate = self.scrub_gate()?;
        let lexicon = Lexicon::from_env();
        let env = log_env();
        let options = ImportOptions {
            client: Some(client),
            ..*options
        };
        let mut out = LogImport::default();
        for root in adapter.roots(&env) {
            let shown = root.to_string_lossy();
            let state = if root.exists() {
                SourceState::Found
            } else {
                SourceState::Missing
            };
            let source = self.store.transcript_source_upsert(
                client.id(),
                &shown,
                SourceKind::Root,
                state,
            )?;
            if state == SourceState::Missing || !source.enabled {
                continue;
            }
            for file in adapter.files(&root) {
                out.add(self.import_file(&file, &options, &gate, &lexicon));
            }
            self.store.transcript_source_touch(source.id)?;
        }
        Ok(out)
    }

    /// Read every client's logs that `DAYDREAM_SOURCES` allows.
    pub fn import_all_logs(&self, options: &ImportOptions<'_>) -> Result<LogImport> {
        self.daydream_allowed()?;
        let mut out = LogImport::default();
        for adapter in adapters() {
            if self.log_source_allowed(adapter.client()) {
                out.add(self.import_client_logs(adapter.client(), options)?);
            }
        }
        Ok(out)
    }

    /// One file. A failure is that file's and is reported, not returned: a
    /// folder of logs isn't abandoned for one that can't be read.
    fn import_file(
        &self,
        path: &Path,
        options: &ImportOptions<'_>,
        gate: &Scrubber,
        lexicon: &Lexicon,
    ) -> LogImport {
        let shown = path.to_string_lossy().into_owned();
        let mut out = LogImport::default();
        // A file that breaks the reader is that file's failure, like one
        // that can't be parsed: the rest of the folder is still read.
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.import_file_inner(path, &shown, options, gate, lexicon, &mut out)
        }))
        .unwrap_or_else(|_| Err("couldn't be read: the reader failed part-way".to_owned()));
        if let Err(message) = read {
            out.errors.push(LogError {
                path: shown,
                message,
            });
        }
        out
    }

    fn import_file_inner(
        &self,
        path: &Path,
        shown: &str,
        options: &ImportOptions<'_>,
        gate: &Scrubber,
        lexicon: &Lexicon,
        out: &mut LogImport,
    ) -> std::result::Result<(), String> {
        let io = |e: std::io::Error| format!("can't be read: {e}");
        let store = |e: omnimem_store::StoreError| format!("couldn't be recorded: {e}");
        let meta = std::fs::metadata(path).map_err(io)?;
        // A pipe, a socket or a device would be waited on for ever, or
        // never end.
        if !meta.is_file() && !meta.is_dir() {
            return Err("isn't a file or a folder".to_owned());
        }
        let size = if meta.is_file() { meta.len() } else { 0 };
        let adapter = adapter_at(path, shown, options.client)?;
        let client = adapter.client();
        // A session that isn't one append-only file (a database, a folder, a
        // log rewritten whole) is read by its adapter, all of it. The adapter
        // has its own limits: a database is read a row at a time and can be
        // far larger than anything read whole.
        if !adapter.append_only() || !meta.is_file() {
            return self.import_whole(adapter, path, shown, &meta, options, gate, lexicon, out);
        }
        if size > MAX_LOG_BYTES {
            return Err(format!("is too large to be a session log ({size} bytes)"));
        }
        let modified = meta.modified().ok();
        let settled = options.settled
            || modified.is_some_and(|m| m.elapsed().is_ok_and(|age| age > SETTLED_AFTER));
        let mut file = std::fs::File::open(path).map_err(io)?;
        let head = read_range(&mut file, 0, HEAD_BYTES as u64).map_err(io)?;

        // Where it was read to last time, if it is still the same file.
        let known = self
            .store
            .transcript_source(client.id(), shown)
            .map_err(store)?;
        let mut offset = 0;
        if let Some(source) = &known {
            let unmoved = source.size == size
                && modified.is_none_or(|m| source.last_import_at.is_some_and(|at| unix(m) <= at));
            if unmoved && (source.byte_offset == size || !adapter.append_only()) {
                out.files_unchanged += 1;
                return Ok(());
            }
            if adapter.append_only()
                && source.byte_offset > 0
                && source.byte_offset <= size
                && window_hash(&mut file, source.byte_offset).map_err(io)? == source.prefix_sha256
            {
                offset = source.byte_offset;
            }
        }
        let (parsed, read_to, sha256) = loop {
            let bytes = read_range(&mut file, offset, size - offset).map_err(io)?;
            out.bytes_read += bytes.len() as u64;
            let parsed = adapter
                .parse(&Input {
                    name: shown,
                    bytes: &bytes,
                    offset,
                    head: &head,
                    settled,
                })
                .map_err(|e| e.to_string())?;
            let consumed = parsed.consumed.min(bytes.len() as u64);
            let read_to = offset + consumed;
            let chunk = sha256_hex(&bytes[..consumed as usize]);
            let Some(checkpoint) = known.as_ref().filter(|_| offset > 0) else {
                break (parsed, read_to, chunk);
            };
            // Name this range independently of the row being updated. A
            // crash after a session commit but before the file checkpoint
            // must give exactly the same version on retry.
            let prefix = &checkpoint.prefix_sha256;
            let version =
                sha256_hex(format!("append:{offset}:{read_to}:{prefix}:{chunk}").as_bytes());
            // One file may contain several sessions. Check them all before
            // applying any suffix: another copy or upload may have replaced
            // one of them since this particular file was last read.
            let mut continuous = true;
            for raw in &parsed.sessions {
                let id = gate.scan(&raw.id).0;
                let row = self
                    .store
                    .transcript_session_lookup(client.id(), id.as_str())
                    .map_err(store)?;
                if !row.is_some_and(|row| {
                    row.source_path == shown
                        && matches!(row.origin, Origin::Disk | Origin::Hook)
                        && row.byte_start == 0
                        && (row.byte_end == offset
                            || (row.byte_end == read_to && row.source_sha256 == version))
                }) {
                    continuous = false;
                    break;
                }
            }
            if continuous {
                break (parsed, read_to, version);
            }
            offset = 0;
        };
        out.files += 1;
        out.skipped_lines += parsed.skipped;
        for mut raw in parsed.sessions {
            raw.source.path = shown.to_owned();
            raw.source.sha256.clone_from(&sha256);
            raw.source.byte_start = offset;
            raw.source.byte_end = read_to;
            let (session, report) = scrub(raw, gate, 0, options.project);
            self.record_session(
                session,
                &report,
                options.origin,
                offset > 0,
                &sha256,
                None,
                gate,
                lexicon,
                out,
            )
            .map_err(|e| format!("couldn't be recorded: {e}"))?;
        }
        // Advance the file only once every session and its signals committed.
        let window = window_hash(&mut file, read_to).map_err(io)?;
        let source = self
            .store
            .transcript_source_upsert(client.id(), shown, SourceKind::File, SourceState::Found)
            .map_err(store)?;
        self.store
            .transcript_source_progress(source.id, read_to, size, &window)
            .map_err(store)?;
        Ok(())
    }

    /// Read a session store whole, through its adapter's own way in: a
    /// database, a folder that is one session, or a file that is rewritten
    /// and not appended to. A file that hasn't changed since it was last
    /// read (nor the write-ahead log beside a database) isn't read again,
    /// and a session read again unchanged is left as it is.
    #[allow(clippy::too_many_arguments)]
    fn import_whole(
        &self,
        adapter: &'static dyn Adapter,
        path: &Path,
        shown: &str,
        meta: &std::fs::Metadata,
        options: &ImportOptions<'_>,
        gate: &Scrubber,
        lexicon: &Lexicon,
        out: &mut LogImport,
    ) -> std::result::Result<(), String> {
        let store = |e: omnimem_store::StoreError| format!("couldn't be recorded: {e}");
        let client = adapter.client();
        let size = if meta.is_file() { meta.len() } else { 0 };
        let known = self
            .store
            .transcript_source(client.id(), shown)
            .map_err(store)?;
        if meta.is_file()
            && let Some(source) = &known
            && source.size == size
            && let Some(read_at) = source.last_import_at
        {
            // A SQLite store's newest writes are in the file beside it.
            let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
            let newest = [Some(meta.clone()), std::fs::metadata(&wal).ok()]
                .into_iter()
                .flatten()
                .filter_map(|m| m.modified().ok())
                .map(unix)
                .fold(0.0f64, f64::max);
            if newest <= read_at {
                out.files_unchanged += 1;
                return Ok(());
            }
        }
        let parsed = adapter
            .parse_path(path, &log_env())
            .map_err(|e| e.to_string())?;
        out.files += 1;
        out.bytes_read += size;
        out.skipped_lines += parsed.skipped;
        for mut raw in parsed.sessions {
            if raw.source.path.is_empty() {
                shown.clone_into(&mut raw.source.path);
            }
            let given = std::mem::take(&mut raw.source.sha256);
            let (mut session, report) = scrub(raw, gate, 0, options.project);
            let sha256 = if given.is_empty() {
                content_hash(&session)
            } else {
                given
            };
            session.source.sha256.clone_from(&sha256);
            self.record_session(
                session,
                &report,
                options.origin,
                false,
                &sha256,
                None,
                gate,
                lexicon,
                out,
            )
            .map_err(|e| format!("couldn't be recorded: {e}"))?;
        }
        let source = self
            .store
            .transcript_source_upsert(client.id(), shown, SourceKind::File, SourceState::Found)
            .map_err(store)?;
        self.store
            .transcript_source_progress(source.id, size, size, "")
            .map_err(store)?;
        Ok(())
    }

    /// What discovery finds: every guide client, whether its files can be
    /// read, where they are and what has been read from them.
    pub fn log_sources(&self) -> Result<Vec<LogSource>> {
        Ok(sources_from(
            &self.store.transcript_session_counts()?,
            &self.store.transcript_sources()?,
            self.store.hash_get_all(AFTER_SESSIONS_OFF)?.as_ref(),
            &|client| self.log_source_allowed(client),
        ))
    }

    /// Hand a finished session's log to the queue, for the worker to read
    /// once the hook that reported it has returned. Nothing is queued unless
    /// `DAYDREAM=hooks` and the client is one `DAYDREAM_SOURCES` allows.
    ///
    /// A path is queued only when it is a file in one of the folders that
    /// client keeps its sessions in. A hook is told the path by whatever
    /// ran it, and the worker would otherwise read whatever it was pointed
    /// at: another program's file, or a pipe it would wait on for ever.
    pub fn enqueue_session_log(
        &self,
        client: Client,
        path: Option<&str>,
        project: Option<&str>,
    ) -> Result<bool> {
        self.enqueue_session_log_in(&log_env(), client, path, project)
    }

    /// [`Engine::enqueue_session_log`], with the environment the client's
    /// folders are found from given.
    pub fn enqueue_session_log_in(
        &self,
        env: &Env,
        client: Client,
        path: Option<&str>,
        project: Option<&str>,
    ) -> Result<bool> {
        if self.config.daydream != DaydreamMode::Hooks
            || !self.log_source_allowed(client)
            || !self.reads_after_sessions(client)?
        {
            return Ok(false);
        }
        if let Some(path) = path
            && !is_a_clients_log(env, client, Path::new(path))
        {
            return Ok(false);
        }
        queue_session_log(&self.store, client, path, project)?;
        Ok(true)
    }

    /// Read a queued session log (see [`Engine::enqueue_session_log`]).
    pub(crate) fn import_queued_log(&self, job: &Value) -> Result<LogImport> {
        let client = job["client"]
            .as_str()
            .and_then(Client::parse)
            .ok_or_else(|| invalid("a queued session log names no client"))?;
        let options = ImportOptions {
            origin: Origin::Hook,
            project: job["project"].as_str().filter(|p| !p.trim().is_empty()),
            client: Some(client),
            // The hook fired because the session ended.
            settled: true,
        };
        // A job already queued also follows the person's current choices,
        // including an OpenCode idle event with no individual log path.
        if self.config.daydream != DaydreamMode::Hooks
            || !self.log_source_allowed(client)
            || !self.reads_after_sessions(client)?
        {
            return Ok(LogImport::default());
        }
        match job["path"].as_str().filter(|p| !p.is_empty()) {
            Some(path) if self.under_a_folder_switched_off(client, Path::new(path))? => {
                Ok(LogImport::default())
            }
            Some(path) => {
                wait_until_still(Path::new(path));
                self.import_log_path(Path::new(path), &options)
            }
            // A client whose sessions aren't a file each: read what is new.
            None => self.import_client_logs(client, &options),
        }
    }
}

/// What discovery finds with no store to ask: where each client keeps its
/// sessions on this machine and how many logs are there, with nothing read
/// and every switch as it starts. For a machine OmniMem hasn't run on yet.
pub fn discover_log_sources() -> Vec<LogSource> {
    sources_from(&BTreeMap::new(), &[], None, &|_| true)
}

fn sources_from(
    counts: &BTreeMap<String, (usize, usize)>,
    known: &[omnimem_store::TranscriptSource],
    off: Option<&omnimem_store::Fields>,
    allowed: &dyn Fn(Client) -> bool,
) -> Vec<LogSource> {
    let env = log_env();
    Client::ALL
        .into_iter()
        .map(|client| {
            let adapter = adapter_for(client);
            let roots = adapter.map_or_else(Vec::new, |adapter| {
                adapter
                    .roots(&env)
                    .into_iter()
                    .map(|root| {
                        let path = root.to_string_lossy().into_owned();
                        let row = known
                            .iter()
                            .find(|s| s.client == client.id() && s.path == path);
                        let exists = root.exists();
                        LogRoot {
                            files: if exists {
                                adapter.files(&root).len()
                            } else {
                                0
                            },
                            exists,
                            enabled: row.is_none_or(|r| r.enabled),
                            last_import_at: row.and_then(|r| r.last_import_at),
                            path,
                        }
                    })
                    .collect()
            });
            let (sessions, quarantined) = counts.get(client.id()).copied().unwrap_or_default();
            LogSource {
                client: client.id(),
                label: client.label(),
                reads_files: adapter.is_some(),
                allowed: allowed(client),
                reports_session_end: reports_session_end(client),
                after_sessions: off.is_none_or(|off| !off.contains_key(client.id())),
                keeps_days: (client == Client::ClaudeCode).then(|| {
                    claude_code_settings_path(&env)
                        .and_then(|path| claude_code_cleanup_days(&path))
                        .unwrap_or(CLAUDE_CODE_KEEPS_DAYS)
                }),
                roots,
                sessions,
                quarantined,
            }
        })
        .collect()
}

/// Whether `path` is a file inside one of the folders `client` keeps its
/// sessions in, with links followed: where it really is, not how it is
/// spelt.
fn is_a_clients_log(env: &Env, client: Client, path: &Path) -> bool {
    let Some(adapter) = adapter_for(client) else {
        return false;
    };
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    real.is_file()
        && adapter
            .roots(env)
            .iter()
            .any(|root| std::fs::canonicalize(root).is_ok_and(|root| real.starts_with(root)))
}

/// The queue's name for a session log job.
pub const SESSION_LOG_JOB: &str = "session_log";

/// Put a session log on the queue, unless the same one is already waiting:
/// a client can report a session's work stopping after every turn, and one
/// read covers them all.
pub fn queue_session_log(
    store: &omnimem_store::Store,
    client: Client,
    path: Option<&str>,
    project: Option<&str>,
) -> Result<bool> {
    Ok(store.enqueue_enrichment_once(&json!({
        "kind": SESSION_LOG_JOB,
        "client": client.id(),
        "path": path,
        "project": project,
    }))?)
}

/// Wait, briefly, for a file to stop growing. A client can report the end of
/// a session before it has finished writing the log (Cursor's `stop` hook
/// does), and a log read mid-write is missing its last turns.
fn wait_until_still(path: &Path) {
    let size = || std::fs::metadata(path).map(|m| m.len()).ok();
    let mut last = size();
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(300));
        let now = size();
        if now == last {
            return;
        }
        last = now;
    }
}
