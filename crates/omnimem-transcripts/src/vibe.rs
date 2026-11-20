//! Mistral Vibe: `$VIBE_HOME/logs/session` (else `~/.vibe/logs/session`),
//! or wherever `[session_logging] save_dir` in `config.toml` puts it, where a
//! session has been kept three ways.
//!
//! Built from Vibe's source, `mistralai/mistral-vibe` at `63dab302` (3.1.3),
//! and from notes on the tags `v1.3.5` and `v2.26.1`. It has NOT yet been
//! checked against a real install: the fixtures are built from the models in
//! source.
//!
//! - 1.x, one file: `session_<time>_<id>.json`, `{"metadata", "messages"}`
//! - 2.0 to 2.26, a folder: `session_<time>_<id>/meta.json` and
//!   `messages.jsonl`, one message a line. Vibe rewrites the file whole after
//!   a rewind, so it is not read as a log that only grows
//! - 3.x, the Unified store: `unified/<session id>/`, where `CURRENT` names
//!   a generation, its `manifest.json` names `projection-state.json` (the
//!   transcript as a client shows it, its entries pooled in `chunks/`), and a
//!   journal holds what has changed since. The transcript is the snapshot
//!   with the journal's `projection_advanced`, `projection_delta` and
//!   `session_relocated` records folded in, as Vibe's own reader does it.
//!   Store format minors up to 10 are read; a higher one is refused, as
//!   Vibe's readers refuse it
//!
//! In 1.x and 2.x a message is `{"role", "content", "tool_calls"}` and a
//! tool's result is the `tool` message that follows with its `tool_call_id`.
//! A command that exits non-zero raises, so its result is `<tool_error>` text
//! with `Return code: N` in it, and a result that isn't an error exited 0.
//! In 3.x a tool call and its result are one `effect` entry, and it is the
//! other way round: a command that exits non-zero is `completed`, and only
//! `state.output.structured_content.returncode` says it failed.
//!
//! Not read as turns: the system prompt, `injected` messages (Vibe's own
//! words, a compaction's summary among them), a command the person ran
//! themselves (`manual_shell`), reasoning, and in 3.x notices, checkpoints,
//! callbacks, a message the harness discarded and a `user` message whose
//! source is the harness.
//!
//! No generation records the client's version, or a time for a message
//! before 3.x. 1.x wrote local times with no zone, which are read as UTC.
//! The model is the alias the session was pinned to (3.x also gives the
//! provider's name for it, which is used when it is there).
//!
//! Not confirmed anywhere but in source: what a 3.x effect entry holds for
//! tools other than `file_system.bash` (the names and arguments of the file
//! tools are taken from their models), and whether a command's output also
//! arrives as text. 3.x gives no boundary between one step of the model and
//! the next, so an assistant message and the effects after it are one turn
//! until reasoning, a message or the person intervenes. Hashes in the store
//! are not checked: a file that doesn't parse is skipped, not repaired.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, files_under, read_file};
use crate::jsonl;
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::text::{
    compact_json, contains, file_name, folder_name, input_text, millis_to_secs, output_text,
    parse_iso_or_utc, turn_text,
};

pub struct Vibe;

const FORMAT: &str = "Mistral Vibe session";
const STORE_FORMAT: &str = "mistral.vibe.unified-session-store/v1";
/// The newest minor of the Unified store's format this reads.
const STORE_FORMAT_MINOR: u64 = 10;
/// The most one file of a session may be.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// The most chunks one session's manifest may name, and the most they may
/// come to between them.
const MAX_CHUNKS: usize = 4_096;
const MAX_CHUNK_BYTES: u64 = 512 * 1024 * 1024;
/// The most `config.toml` may be.
const MAX_CONFIG: u64 = 1024 * 1024;
const DECLINED_MARK: &str = "[declined by the user]\n";
const INTERRUPTED_MARK: &str = "[interrupted]\n";

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

fn present(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|v| !v.is_null())
}

/// A message's or an entry's `content`: text, or parts whose text is joined.
fn content_text(value: &Value) -> String {
    match value.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| text_of(part, "text"))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool call from its name and arguments, with no result yet. The names
/// are those of every generation: 3.x puts `file_system.` before the ones
/// 1.x and 2.x had bare, and the path has been `path` and `file_path`.
fn tool_call(name: &str, arguments: &Value) -> RawToolCall {
    let field = |keys: &[&str]| {
        keys.iter()
            .map(|key| text_of(arguments, key))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    };
    let path = &["file_path", "path"];
    let at = |before: Option<&str>, after: Option<&str>| {
        Some(RawFileChange {
            path: RawText::from(field(path)),
            before: before.map(RawText::from),
            after: after.map(RawText::from),
        })
    };
    let bare = name.strip_prefix("file_system.").unwrap_or(name);
    let (kind, summary, file) = match bare {
        // `process.start` is a command left running in the background.
        "bash" | "process.start" => (ToolKind::Shell, field(&["command"]), None),
        "edit" => (
            ToolKind::Edit,
            field(path),
            at(Some(field(&["old_string"])), Some(field(&["new_string"]))),
        ),
        // 1.x's edit: one argument holding search and replace blocks.
        "search_replace" => (ToolKind::Edit, field(path), at(None, None)),
        "write_file" => (
            ToolKind::Write,
            field(path),
            at(None, Some(field(&["content"]))),
        ),
        "read_file" => (ToolKind::Read, field(path), None),
        "grep" => (ToolKind::Search, field(&["pattern"]), None),
        "web_search" | "search_tool_functions" => (ToolKind::Search, field(&["query"]), None),
        "web_fetch" => (ToolKind::Fetch, field(&["url"]), None),
        "task" | "agents.spawn" => (
            ToolKind::Agent,
            field(&["task", "description", "prompt", "message"]),
            None,
        ),
        _ => (ToolKind::Other, "", None),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: if summary.is_empty() {
            input_text(&compact_json(arguments))
        } else {
            input_text(summary)
        },
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

/// What is inside `<tag>…</tag>`, when `text` starts with the opening tag.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let inner = text
        .trim()
        .strip_prefix('<')?
        .strip_prefix(tag)?
        .strip_prefix('>')?;
    Some(
        inner
            .strip_suffix('>')
            .and_then(|rest| rest.strip_suffix(tag))
            .and_then(|rest| rest.strip_suffix("</"))
            .unwrap_or(inner),
    )
}

/// `Return code: 1` in a failed command's error.
fn return_code(error: &str) -> Option<i64> {
    error
        .lines()
        .find_map(|line| line.strip_prefix("Return code: "))
        .and_then(|code| code.trim().parse().ok())
}

/// A command's output from the fields of its result, when it has them.
fn streams(result: &Value) -> Option<String> {
    let stdout = result.get("stdout").and_then(Value::as_str)?;
    let stderr = text_of(result, "stderr");
    Some(match (stdout.is_empty(), stderr.is_empty()) {
        (_, true) => stdout.to_owned(),
        (true, false) => stderr.to_owned(),
        (false, false) => format!("{stdout}\n{stderr}"),
    })
}

/// A file tool's result without the text the call asked to be written,
/// which Vibe's results repeat: that text is kept as a hash
/// ([`RawFileChange`]) and goes no further.
fn without_echo(output: String, arguments: &Value) -> String {
    let mut output = output;
    for key in ["content", "old_string", "new_string"] {
        let written = text_of(arguments, key);
        if written.len() >= 8 && output.contains(written) {
            output = output.replace(written, "[...]");
        }
    }
    output
}

/// A session of 1.x or 2.x being read from its messages.
#[derive(Default)]
struct Log {
    turns: Vec<RawTurn>,
    /// Tool call id to (turn, call) for calls with no result yet, and for a
    /// call that writes to a file, what it was asked to write.
    pending: HashMap<String, (usize, usize, Option<Value>)>,
}

impl Log {
    fn message(&mut self, message: &Value) {
        // Vibe's own words, and a command the person ran with `!`.
        if flag(message, "injected") || present(message, "manual_shell") {
            return;
        }
        match text_of(message, "role") {
            "user" => {
                let said = content_text(message);
                if !said.trim().is_empty() {
                    self.turns.push(RawTurn {
                        role: Role::User,
                        text: turn_text(&said),
                        ts: None,
                        tool_calls: Vec::new(),
                    });
                }
            }
            "assistant" => {
                let said = content_text(message);
                let calls = message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                if said.trim().is_empty() && calls.is_empty() {
                    return;
                }
                let index = self.turns.len();
                let mut turn = RawTurn {
                    role: Role::Assistant,
                    text: turn_text(&said),
                    ts: None,
                    tool_calls: Vec::new(),
                };
                for call in calls {
                    let null = Value::Null;
                    let function = call.get("function").unwrap_or(&null);
                    // The arguments are JSON in a string.
                    let raw = text_of(function, "arguments");
                    let arguments = serde_json::from_str::<Value>(raw)
                        .unwrap_or_else(|_| Value::String(raw.to_owned()));
                    let made = tool_call(text_of(function, "name"), &arguments);
                    let id = text_of(call, "id");
                    if !id.is_empty() {
                        let written = matches!(made.kind, ToolKind::Write | ToolKind::Edit)
                            .then_some(arguments);
                        self.pending
                            .insert(id.to_owned(), (index, turn.tool_calls.len(), written));
                    }
                    turn.tool_calls.push(made);
                }
                self.turns.push(turn);
            }
            "tool" => self.result(message),
            // `system` is the prompt.
            _ => {}
        }
    }

    fn result(&mut self, message: &Value) {
        let content = content_text(message);
        let null = Value::Null;
        let result = message.get("tool_result").unwrap_or(&null);
        let (found, written) = match self.pending.remove(text_of(message, "tool_call_id")) {
            Some((turn, call, written)) => (Some((turn, call)), written),
            None => (None, None),
        };
        let call =
            found.and_then(|(turn, call)| self.turns.get_mut(turn)?.tool_calls.get_mut(call));
        let shell = match &call {
            Some(call) => call.kind == ToolKind::Shell,
            None => text_of(message, "name") == "bash",
        };
        let (status, exit_code, output) = if let Some(error) = tagged(&content, "tool_error") {
            // A command that exits non-zero raises: the code is in the text.
            let exit = shell.then(|| return_code(error)).flatten();
            (ToolStatus::Error, exit, error.to_owned())
        } else if let Some(why) = tagged(&content, "user_cancellation") {
            let mark = if why.contains("skipped by user") {
                DECLINED_MARK
            } else {
                INTERRUPTED_MARK
            };
            (ToolStatus::Error, None, format!("{mark}{why}"))
        } else if flag(result, "cancelled") {
            (
                ToolStatus::Error,
                None,
                format!("{INTERRUPTED_MARK}{content}"),
            )
        } else {
            let fields = result.get("output").unwrap_or(&null);
            let exit = shell.then(|| {
                fields
                    .get("returncode")
                    .or_else(|| fields.get("exit_code"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
            });
            let output = shell.then(|| streams(fields)).flatten().unwrap_or(content);
            (ToolStatus::Ok, exit, output)
        };
        let output = match &written {
            Some(arguments) => without_echo(output, arguments),
            None => output,
        };
        if let Some(call) = call {
            call.status = status;
            call.exit_code = exit_code;
            call.output = output_text(&output);
        } else {
            // A result with no call in what was read: kept, as a turn of its own.
            self.turns.push(RawTurn {
                role: Role::Tool,
                text: RawText::default(),
                ts: None,
                tool_calls: vec![RawToolCall {
                    name: RawText::from(text_of(message, "name")),
                    kind: if shell {
                        ToolKind::Shell
                    } else {
                        ToolKind::Other
                    },
                    input: RawText::default(),
                    output: output_text(&output),
                    status,
                    exit_code,
                    file: None,
                }],
            });
        }
    }
}

/// What `meta.json` (or 1.x's `metadata`) says of a session.
#[derive(Default)]
struct Meta {
    id: String,
    directory: String,
    model: String,
    started: Option<f64>,
    ended: Option<f64>,
}

impl Meta {
    fn read(meta: &Value) -> Self {
        let environment = meta
            .get("environment")
            .map_or("", |e| text_of(e, "working_directory"));
        // `config` since 2.0, `agent_config` in 1.x. The provider's own name
        // for the model when 3.x gives it, else the alias.
        let config = |key: &str| {
            ["config", "agent_config"]
                .iter()
                .filter_map(|name| meta.get(name))
                .map(|config| text_of(config, key))
                .find(|text| !text.is_empty())
                .unwrap_or_default()
        };
        let model = match config("model_name") {
            "" => config("active_model"),
            name => name,
        };
        Self {
            id: text_of(meta, "session_id").to_owned(),
            // Where the session started, when it has since moved.
            directory: match text_of(meta, "origin_directory") {
                "" => environment.to_owned(),
                origin => origin.to_owned(),
            },
            model: model.to_owned(),
            started: parse_iso_or_utc(text_of(meta, "start_time")),
            ended: parse_iso_or_utc(text_of(meta, "end_time")),
        }
    }

    fn session(self, turns: Vec<RawTurn>) -> Option<RawSession> {
        if turns.is_empty() {
            return None;
        }
        Some(RawSession {
            client: Client::Vibe,
            id: RawText::new(self.id),
            // No generation records the version that wrote it.
            client_version: RawText::default(),
            models: Some(self.model)
                .filter(|m| !m.is_empty())
                .map(RawText::new)
                .into_iter()
                .collect(),
            project: RawText::new(folder_name(&self.directory)),
            started_at: self.started,
            ended_at: self.ended,
            turns,
            source: SourceRef::default(),
        })
    }
}

/// The name of the folder a file is in: a 2.x session's folder ends in the
/// first part of its id, which is all there is without `meta.json`.
fn parent_name(path: &str) -> &str {
    let parent = path.trim_end_matches(|c| c != '/' && c != '\\');
    file_name(parent.trim_end_matches(['/', '\\']))
}

/// A 1.x or 2.x session from its metadata and its messages.
fn from_messages<'a>(
    meta: Option<&Value>,
    messages: impl Iterator<Item = &'a Value>,
    name: &str,
) -> Option<RawSession> {
    let mut log = Log::default();
    for message in messages {
        log.message(message);
    }
    let mut meta = meta.map(Meta::read).unwrap_or_default();
    if meta.id.is_empty() {
        parent_name(name).clone_into(&mut meta.id);
    }
    meta.session(log.turns)
}

/// Whether a line of `messages.jsonl` looks like one: a role Vibe writes,
/// and none of the keys another client's log would have on the same line.
fn is_message(line: &Value) -> bool {
    matches!(
        text_of(line, "role"),
        "system" | "user" | "assistant" | "tool"
    ) && line.get("type").is_none()
        && line.get("message").is_none()
        && (line
            .get("content")
            .is_none_or(|c| c.is_string() || c.is_array() || c.is_null()))
}

/// The transcript of a 3.x session as the journal leaves it.
struct Projection {
    /// The snapshot, whose `history.entries` is empty: they are below.
    envelope: Value,
    entries: Vec<Option<Value>>,
    index: HashMap<String, usize>,
}

impl Projection {
    /// From `projection-state.json`'s `snapshot`, and the entries pooled in
    /// chunks when it has them there and not in itself.
    fn new(mut snapshot: Value, pooled: Option<Vec<Value>>) -> Self {
        let own = snapshot
            .get_mut("history")
            .and_then(|h| h.get_mut("entries"))
            .map(Value::take);
        let mut projection = Self {
            envelope: snapshot,
            entries: Vec::new(),
            index: HashMap::new(),
        };
        let entries = match (pooled, own) {
            (Some(pooled), _) => pooled,
            (None, Some(Value::Array(own))) => own,
            _ => Vec::new(),
        };
        projection.set_entries(entries);
        projection
    }

    fn set_entries(&mut self, entries: Vec<Value>) {
        self.entries.clear();
        self.index.clear();
        for entry in entries {
            self.append(entry);
        }
    }

    fn append(&mut self, entry: Value) {
        let id = text_of(&entry, "id");
        if !id.is_empty() {
            self.index.insert(id.to_owned(), self.entries.len());
        }
        self.entries.push(Some(entry));
    }

    fn set_snapshot(&mut self, mut snapshot: Value) {
        let entries = snapshot
            .get_mut("history")
            .and_then(|h| h.get_mut("entries"))
            .map(Value::take);
        self.envelope = snapshot;
        if let Some(Value::Array(entries)) = entries {
            self.set_entries(entries);
        }
    }

    /// One journal record. Only three kinds change the transcript.
    fn record(&mut self, mut record: Value) {
        let kind = text_of(&record, "type").to_owned();
        let Some(payload) = record.get_mut("payload") else {
            return;
        };
        match kind.as_str() {
            // Before store minor 2: a whole new snapshot.
            "projection_advanced" => {
                if let Some(snapshot) = payload.get_mut("snapshot").map(Value::take) {
                    self.set_snapshot(snapshot);
                }
            }
            "projection_delta" | "session_relocated" => {
                if let Some(Value::Array(ops)) = payload.get_mut("delta").map(Value::take) {
                    for op in ops {
                        self.op(op);
                    }
                }
            }
            _ => {}
        }
    }

    fn op(&mut self, mut op: Value) {
        let kind = text_of(&op, "op").to_owned();
        let id = text_of(&op, "id").to_owned();
        match kind.as_str() {
            "append_entry" => {
                if let Some(entry) = op.get_mut("entry").map(Value::take) {
                    self.append(entry);
                }
            }
            "replace_entry" => {
                let Some(&at) = self.index.get(&id) else {
                    return;
                };
                if let Some(entry) = op.get_mut("entry").map(Value::take) {
                    let new_id = text_of(&entry, "id").to_owned();
                    if new_id != id {
                        self.index.remove(&id);
                        if !new_id.is_empty() {
                            self.index.insert(new_id, at);
                        }
                    }
                    if let Some(slot) = self.entries.get_mut(at) {
                        *slot = Some(entry);
                    }
                }
            }
            "remove_entry" => {
                if let Some(at) = self.index.remove(&id)
                    && let Some(slot) = self.entries.get_mut(at)
                {
                    *slot = None;
                }
            }
            // Everything but the entries, which stay as they are.
            "set_envelope" => {
                if let Some(state) = op.get_mut("state").map(Value::take) {
                    self.envelope = state;
                }
            }
            "set_history_entries" => {
                if let Some(Value::Array(entries)) = op.get_mut("entries").map(Value::take) {
                    self.set_entries(entries);
                }
            }
            _ => {}
        }
    }

    /// The transcript as turns.
    fn session(&self, mut meta: Meta) -> Option<RawSession> {
        let mut turns: Vec<RawTurn> = Vec::new();
        // Whether the last turn is an assistant's that an effect may join.
        let mut open = false;
        let mut models = Vec::new();
        for entry in self.entries.iter().flatten() {
            let ts = entry.get("createdAt").and_then(millis_to_secs);
            let discarded = entry
                .get("outcome")
                .is_some_and(|outcome| text_of(outcome, "type") == "discarded");
            match text_of(entry, "type") {
                "message" => {
                    let role = match (text_of(entry, "role"), text_of(entry, "source")) {
                        // Typed by the person, at the start of a turn or into
                        // one already running.
                        ("user", "turn_start" | "turn_steer") => Role::User,
                        // An answer the harness threw away was never given.
                        ("assistant", _) if !discarded => Role::Assistant,
                        _ => continue,
                    };
                    let said = content_text(entry);
                    open = false;
                    if said.trim().is_empty() {
                        continue;
                    }
                    open = role == Role::Assistant;
                    turns.push(RawTurn {
                        role,
                        text: turn_text(&said),
                        ts,
                        tool_calls: Vec::new(),
                    });
                }
                "effect" => {
                    let call = effect_call(entry);
                    match turns.last_mut().filter(|_| open) {
                        Some(turn) => turn.tool_calls.push(call),
                        None => {
                            turns.push(RawTurn {
                                role: Role::Assistant,
                                text: RawText::default(),
                                ts,
                                tool_calls: vec![call],
                            });
                            open = true;
                        }
                    }
                }
                // The model thinking is the start of its next step.
                "reasoning" => open = false,
                "checkpoint" if text_of(entry, "kind") == "model_change" => {
                    let model = entry.get("details").map_or("", |d| text_of(d, "model"));
                    if !model.is_empty() && !models.iter().any(|m| m == model) {
                        models.push(model.to_owned());
                    }
                }
                _ => {}
            }
        }
        let null = Value::Null;
        let session = self.envelope.get("session").unwrap_or(&null);
        if let Some(created) = session.get("createdAt").and_then(millis_to_secs) {
            meta.started = Some(created);
        }
        if let Some(updated) = session.get("updatedAt").and_then(millis_to_secs) {
            meta.ended = Some(updated);
        }
        if meta.id.is_empty() {
            text_of(session, "id").clone_into(&mut meta.id);
        }
        let first = std::mem::take(&mut meta.model);
        let mut session = meta.session(turns)?;
        session.models = Some(first)
            .into_iter()
            .chain(models)
            .filter(|m| !m.is_empty())
            .fold(Vec::<String>::new(), |mut all, model| {
                if !all.contains(&model) {
                    all.push(model);
                }
                all
            })
            .into_iter()
            .map(RawText::new)
            .collect();
        Some(session)
    }
}

/// A 3.x tool call and its result, which are one `effect` entry.
fn effect_call(entry: &Value) -> RawToolCall {
    let null = Value::Null;
    let detail = entry.get("detail").unwrap_or(&null);
    let state = entry.get("state").unwrap_or(&null);
    let name = match text_of(detail, "toolName") {
        "" => text_of(entry, "title"),
        name => name,
    };
    let input = detail.get("input").unwrap_or(&null);
    let mut call = tool_call(name, input);
    let output = state.get("output").unwrap_or(&null);
    let fields = output.get("structured_content").unwrap_or(&null);
    let said = text_of(state, "outputText");
    let reason = || match text_of(state, "reason") {
        "" => state.get("error").map_or("", |e| text_of(e, "message")),
        reason => reason,
    };
    if call.kind == ToolKind::Shell {
        call.exit_code = fields.get("returncode").and_then(Value::as_i64);
    }
    let (status, text) = match text_of(state, "status") {
        // A command that exits non-zero has still "completed".
        "completed" => {
            let failed = call.exit_code.is_some_and(|code| code != 0)
                || text_of(output, "type") == "failure"
                || flag(fields, "timed_out");
            let text = match streams(fields).filter(|_| said.is_empty()) {
                Some(text) if flag(fields, "timed_out") => format!("command timed out\n{text}"),
                Some(text) => text,
                None => said.to_owned(),
            };
            (
                if failed {
                    ToolStatus::Error
                } else {
                    ToolStatus::Ok
                },
                text,
            )
        }
        "failed" => {
            let message = reason();
            let text = match (message.is_empty(), said.is_empty()) {
                (true, _) => said.to_owned(),
                (false, true) => message.to_owned(),
                (false, false) => format!("{message}\n{said}"),
            };
            (ToolStatus::Error, text)
        }
        // Never run: the person said no, or a rule or a hook did.
        "skipped" => {
            let mark = if text_of(state, "approvalSource") == "user" {
                DECLINED_MARK
            } else {
                ""
            };
            (ToolStatus::Error, format!("{mark}{}", reason()))
        }
        "cancelled" => (ToolStatus::Error, format!("{INTERRUPTED_MARK}{}", reason())),
        // `pending`, `running`, `blocked`: it hasn't finished.
        _ => (ToolStatus::Unknown, said.to_owned()),
    };
    let text = if matches!(call.kind, ToolKind::Write | ToolKind::Edit) {
        without_echo(text, input)
    } else {
        text
    };
    call.status = status;
    call.output = output_text(&text);
    call
}

/// A JSON file of a session, when it is there, small enough and an object.
fn json_file(path: &Path) -> Option<Value> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    serde_json::from_slice::<Value>(&read_file(path).ok()?)
        .ok()
        .filter(Value::is_object)
}

/// Whether text read from a file is safe to use as one name in a path: the
/// store's own names are digits, hex and a few fixed words.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn digits16(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| b.is_ascii_digit())
}

/// A 3.x session from its folder, `unified/<session id>/`.
fn read_unified(root: &Path) -> Result<Parsed, ParseError> {
    let not_ours = || ParseError::NotThisFormat(FORMAT);
    let broken = || ParseError::Malformed("Vibe Unified session store");
    let current = json_file(&root.join("CURRENT")).ok_or_else(not_ours)?;
    if text_of(&current, "store_format") != STORE_FORMAT {
        return Err(not_ours());
    }
    if current
        .get("store_format_minor")
        .and_then(Value::as_u64)
        .is_none_or(|minor| minor > STORE_FORMAT_MINOR)
    {
        return Err(ParseError::Unsupported(format!(
            "this Vibe session was written by a newer Vibe than can be read (its store format is past minor {STORE_FORMAT_MINOR})"
        )));
    }
    // Every name below comes out of a file, so each is checked before it is
    // made part of a path.
    let generation = text_of(&current, "generation");
    if !digits16(generation) {
        return Err(broken());
    }
    let folder = root.join("generations").join(generation);
    let manifest = json_file(&folder.join("manifest.json")).ok_or_else(broken)?;
    let stored = manifest.get("projection_state").ok_or_else(broken)?;
    let name = text_of(stored, "path");
    if !plain_name(name) {
        return Err(broken());
    }
    let mut state = json_file(&folder.join(name)).ok_or_else(broken)?;
    let mut parsed = Parsed::default();
    // When the entries are pooled, the document's own list is empty and the
    // chunks, in the manifest's order, are the list.
    let pooled = match stored.get("chunks").and_then(Value::as_array) {
        None => None,
        Some(chunks) => {
            // A manifest can name the same chunk any number of times.
            if chunks.len() > MAX_CHUNKS {
                return Err(broken());
            }
            let mut entries = Vec::new();
            let mut read = 0u64;
            for chunk in chunks {
                let sha = chunk.as_str().unwrap_or_default();
                if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(broken());
                }
                let path = root.join("chunks").join(format!("{sha}.json"));
                let chunk = std::fs::metadata(&path)
                    .ok()
                    .filter(|m| {
                        read = read.saturating_add(m.len());
                        m.len() <= MAX_FILE && read <= MAX_CHUNK_BYTES
                    })
                    .and_then(|_| read_file(&path).ok())
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                match chunk {
                    Some(Value::Array(some)) => entries.extend(some),
                    _ => return Err(broken()),
                }
            }
            Some(entries)
        }
    };
    let snapshot = state
        .get_mut("snapshot")
        .map(Value::take)
        .ok_or_else(broken)?;
    let mut projection = Projection::new(snapshot, pooled);
    // The journal: what has happened since the generation was written.
    let journal = manifest
        .get("recovery_journal_segment")
        .map_or("", |segment| text_of(segment, "path"));
    if let Some(segment) = journal
        .strip_prefix("journal/")
        .filter(|name| name.strip_suffix(".jsonl").is_some_and(digits16))
    {
        let path = root.join("journal").join(segment);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_FILE)
            && let Ok(bytes) = read_file(&path)
        {
            // A last line with no newline is a torn write, and is left.
            let lines = jsonl::read(&bytes, false);
            parsed.skipped += lines.skipped;
            for line in lines.lines {
                projection.record(line.value);
            }
        }
    }
    // Vibe's own record of the session, which a new one may not have yet;
    // the harness keeps the folder and model too.
    let mut meta = json_file(&root.join("meta.json"))
        .as_ref()
        .map(Meta::read)
        .unwrap_or_default();
    let runtime = manifest
        .get("runtime_state")
        .map_or("", |r| text_of(r, "path"));
    if (meta.directory.is_empty() || meta.model.is_empty())
        && plain_name(runtime)
        && let Some(state) = json_file(&folder.join(runtime))
        && let Some(facts) = state.get("session_metadata")
    {
        if meta.directory.is_empty() {
            meta.directory = match text_of(facts, "origin_cwd") {
                "" => text_of(facts, "cwd").to_owned(),
                origin => origin.to_owned(),
            };
        }
        if meta.model.is_empty() {
            text_of(facts, "active_model").clone_into(&mut meta.model);
        }
    }
    text_of(&current, "session_id").clone_into(&mut meta.id);
    parsed.sessions.extend(projection.session(meta));
    parsed.consumed = std::fs::metadata(root.join("CURRENT")).map_or(0, |m| m.len());
    Ok(parsed)
}

/// A 3.x transcript from one buffer, for the fuzzer, which can't make the
/// folder: a `projection-state.json`, a zero byte, and a journal.
#[doc(hidden)]
pub fn unified_from_bytes(data: &[u8]) -> Option<RawSession> {
    let split = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let (state, journal) = data.split_at(split);
    let mut state = serde_json::from_slice::<Value>(state).ok()?;
    let snapshot = state.get_mut("snapshot").map(Value::take)?;
    let mut projection = Projection::new(snapshot, None);
    for line in jsonl::read(journal.get(1..).unwrap_or_default(), false).lines {
        projection.record(line.value);
    }
    projection.session(Meta::default())
}

/// `save_dir` from `config.toml`, when it sets one.
fn configured_save_dir(home: &Path) -> Option<String> {
    let path = home.join("config.toml");
    if std::fs::metadata(&path).ok()?.len() > MAX_CONFIG {
        return None;
    }
    let text = String::from_utf8(read_file(&path).ok()?).ok()?;
    let config = text.parse::<toml::Table>().ok()?;
    let dir = config.get("session_logging")?.get("save_dir")?.as_str()?;
    Some(dir.to_owned()).filter(|dir| !dir.trim().is_empty())
}

impl Adapter for Vibe {
    fn client(&self) -> Client {
        Client::Vibe
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        let start = head.get(..8192).unwrap_or(head);
        let trimmed = start.trim_ascii_start();
        if !trimmed.starts_with(b"{") {
            return 0;
        }
        // The pointer of a Unified session.
        if contains(start, STORE_FORMAT.as_bytes()) && contains(start, b"\"generation\"") {
            return 90;
        }
        // 1.x: one document, its metadata first.
        if contains(start, b"\"metadata\"")
            && contains(start, b"\"session_id\"")
            && contains(start, b"\"start_time\"")
            && contains(start, b"\"username\"")
        {
            return 85;
        }
        // 2.x: a message a line. `injected` is on every line 2.x wrote; a
        // file brought over from 1.x has only its name to go by.
        let sample = jsonl::sample(head, 20);
        if sample.is_empty() || !sample.iter().all(is_message) {
            return 0;
        }
        if sample
            .iter()
            .any(|line| line.get("injected").is_some_and(Value::is_boolean))
        {
            85
        } else if file_name(input.name) == "messages.jsonl" {
            60
        } else {
            0
        }
    }

    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        // One document: a 1.x session, or a piece of a 3.x one.
        if let Ok(whole) = serde_json::from_slice::<Value>(input.bytes)
            && whole.is_object()
        {
            if text_of(&whole, "store_format") == STORE_FORMAT {
                return Err(ParseError::Unsupported(
                    "this is one file of a Vibe 3 session, which is a folder of them: it is read from where Vibe keeps it and not from an upload"
                        .to_owned(),
                ));
            }
            if let (Some(meta), Some(messages)) = (
                whole.get("metadata").filter(|m| m.is_object()),
                whole.get("messages").and_then(Value::as_array),
            ) {
                return Ok(Parsed {
                    sessions: from_messages(Some(meta), messages.iter(), input.name)
                        .into_iter()
                        .collect(),
                    consumed: input.bytes.len() as u64,
                    skipped: 0,
                });
            }
            if !is_message(&whole) {
                return Err(ParseError::NotThisFormat(FORMAT));
            }
        }
        // 2.x's messages, with no `meta.json` to say whose they are.
        let lines = jsonl::read(input.bytes, true);
        let messages: Vec<&Value> = lines.lines.iter().map(|l| &l.value).collect();
        if messages.is_empty() || !messages.iter().all(|line| is_message(line)) {
            return Err(ParseError::NotThisFormat(FORMAT));
        }
        Ok(Parsed {
            sessions: from_messages(None, messages.into_iter(), input.name)
                .into_iter()
                .collect(),
            consumed: input.bytes.len() as u64,
            skipped: lines.skipped,
        })
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let home = match env.var("VIBE_HOME") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join(".vibe"),
        };
        let Some(home) = home else {
            return Vec::new();
        };
        // The environment over the file, as Vibe's settings layer it.
        let named = env
            .var("VIBE_SESSION_LOGGING__SAVE_DIR")
            .map(str::to_owned)
            .or_else(|| configured_save_dir(&home));
        vec![match named {
            None => home.join("logs/session"),
            Some(dir) => match (dir.strip_prefix("~/"), &env.home) {
                (Some(rest), Some(user)) => user.join(rest),
                _ => PathBuf::from(dir),
            },
        }]
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        let named =
            |path: &Path, name: &str| path.file_name().and_then(|n| n.to_str()) == Some(name);
        // 1.x: `<prefix>_<time>_<id>.json`, straight in the folder.
        let mut found = files_under(root, 0, &|path| {
            path.extension().and_then(|e| e.to_str()) == Some("json")
                && !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_none_or(|n| n.starts_with('.'))
        });
        // 2.x: `<prefix>_<time>_<id>/messages.jsonl`, with its `meta.json`.
        found.extend(files_under(root, 1, &|path| {
            named(path, "messages.jsonl")
                && path.parent().is_some_and(|folder| {
                    folder.parent() == Some(root) && folder.join("meta.json").is_file()
                })
        }));
        // 3.x: `unified/<session id>/CURRENT`.
        let unified = root.join("unified");
        found.extend(files_under(&unified, 1, &|path| {
            named(path, "CURRENT")
                && path
                    .parent()
                    .is_some_and(|folder| folder.parent() == Some(unified.as_path()))
        }));
        found
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let folder = path.parent().unwrap_or(Path::new(""));
        match name {
            "CURRENT" => read_unified(folder),
            "messages.jsonl" => {
                let bytes = read_file(path)?;
                let lines = jsonl::read(&bytes, true);
                let messages: Vec<&Value> = lines.lines.iter().map(|l| &l.value).collect();
                if messages.is_empty() || !messages.iter().all(|line| is_message(line)) {
                    return Err(ParseError::NotThisFormat(FORMAT));
                }
                let meta = json_file(&folder.join("meta.json"));
                Ok(Parsed {
                    sessions: from_messages(
                        meta.as_ref(),
                        messages.into_iter(),
                        &path.to_string_lossy(),
                    )
                    .into_iter()
                    .collect(),
                    consumed: bytes.len() as u64,
                    skipped: lines.skipped,
                })
            }
            _ => {
                let bytes = read_file(path)?;
                self.parse(&Input::whole(&path.to_string_lossy(), &bytes))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tag_gives_what_is_inside_it() {
        assert_eq!(
            tagged("<tool_error>bash failed</tool_error>", "tool_error"),
            Some("bash failed")
        );
        assert_eq!(
            tagged("  <tool_error>cut short", "tool_error"),
            Some("cut short")
        );
        assert_eq!(tagged("<tool_errors>x</tool_errors>", "tool_error"), None);
        assert_eq!(tagged("fine", "tool_error"), None);
        assert_eq!(
            return_code("bash failed: Command failed: 'x'\nReturn code: 127\nStderr: no"),
            Some(127)
        );
        assert_eq!(return_code("bash failed: timed out"), None);
    }

    #[test]
    fn a_name_from_a_file_is_checked_before_it_is_a_path() {
        for good in ["projection-state.json", "runtime-state.json", "a_b.1"] {
            assert!(plain_name(good));
        }
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", ".hidden", "a b", "é"] {
            assert!(!plain_name(bad), "{bad}");
        }
        assert!(digits16("0000000000000014"));
        assert!(!digits16("000000000000001x") && !digits16("14") && !digits16("../../../../../.."));
    }

    #[test]
    fn the_journal_is_folded_into_the_snapshot() {
        let entry = |id: &str, text: &str| {
            json!({"id": id, "type": "message", "role": "user", "source": "turn_start",
                   "content": [{"type": "text", "text": text}], "createdAt": 1795080131400_u64})
        };
        let snapshot = json!({"session": {"id": "s"}, "history": {"entries": [entry("a", "one"), entry("b", "two")]}});
        let mut projection = Projection::new(snapshot, None);
        let delta = |ops: Value| json!({"type": "projection_delta", "payload": {"watermark": 1, "delta": ops}});
        projection.record(delta(json!([
            {"op": "append_entry", "entry": entry("c", "three")},
            {"op": "replace_entry", "id": "a", "entry": entry("a", "one again")},
            {"op": "remove_entry", "id": "b"},
            {"op": "remove_entry", "id": "nobody"},
            {"op": "set_envelope", "state": {"session": {"id": "s", "updatedAt": 1795080152800_u64}, "history": {"entries": []}}},
        ])));
        projection.record(json!({"type": "action_result", "payload": {"delta": [{"op": "remove_entry", "id": "a"}]}}));
        let said: Vec<String> = projection
            .entries
            .iter()
            .flatten()
            .map(content_text)
            .collect();
        assert_eq!(said, ["one again", "three"]);
        assert_eq!(
            projection.session(Meta::default()).unwrap().ended_at,
            Some(1_795_080_152.8)
        );
        // A whole new list, and (in older stores) a whole new snapshot.
        projection.record(delta(
            json!([{"op": "set_history_entries", "entries": [entry("z", "last")]}]),
        ));
        assert_eq!(projection.entries.len(), 1);
        projection.record(json!({"type": "projection_advanced", "payload": {"watermark": 2,
            "snapshot": {"session": {"id": "s"}, "history": {"entries": [entry("y", "new"), entry("x", "newer")]}}}}));
        assert_eq!(projection.entries.len(), 2);
    }

    #[test]
    fn a_command_that_exits_non_zero_has_completed_in_the_unified_store() {
        let effect = |state: Value| {
            json!({"type": "effect", "title": "file_system.bash",
                   "detail": {"kind": "tool", "toolName": "file_system.bash", "input": {"command": "npm test"}},
                   "state": state})
        };
        let failed = effect_call(&effect(json!({"status": "completed", "outputText": "",
            "output": {"type": "success", "content": [], "structured_content": {"returncode": 1, "stdout": "", "stderr": "boom\n"}}})));
        assert_eq!(
            (failed.kind, failed.status, failed.exit_code),
            (ToolKind::Shell, ToolStatus::Error, Some(1))
        );
        let passed = effect_call(&effect(json!({"status": "completed", "outputText": "",
            "output": {"type": "success", "structured_content": {"returncode": 0, "stdout": "ok\n", "stderr": ""}}})));
        assert_eq!((passed.status, passed.exit_code), (ToolStatus::Ok, Some(0)));
        for (status, want) in [
            ("failed", ToolStatus::Error),
            ("skipped", ToolStatus::Error),
            ("cancelled", ToolStatus::Error),
            ("running", ToolStatus::Unknown),
            ("blocked", ToolStatus::Unknown),
        ] {
            assert_eq!(effect_call(&effect(json!({"status": status}))).status, want);
        }
    }
}
