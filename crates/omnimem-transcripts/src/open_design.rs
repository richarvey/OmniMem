//! Open Design: the conversations its daemon keeps in `app.sqlite`.
//!
//! Built from Open Design's source (`nexu-io/open-design` at `667f1946`,
//! 0.27.2): `apps/daemon/src/db.ts` for the tables,
//! `packages/contracts/src/api/chat.ts` for the events and
//! `apps/daemon/src/transcript-export.ts` for the export. It has NOT yet been
//! checked against a real install.
//!
//! What is read:
//!
//! - `app.sqlite`, opened read-only and read from its file (an upload of one
//!   is refused as unsupported). A conversation is a session. Its `messages`
//!   rows are its turns, in `position` order: a user row's words are
//!   `content`; an assistant row's are `content` too (the visible text, with
//!   the daemon's own markers already taken out), and its tool calls are the
//!   `tool_use` and `tool_result` events in `events_json`, followed by any
//!   `message_event_batches` a run that was cut short left unfolded. The
//!   project is `projects.name`, the models `agent_sessions.model`
//! - `.transcript.jsonl`, the export a "finalize" or "handoff" writes into a
//!   project's folder (schema version 2), as a file or an upload
//!
//! Open Design drives other agents' command lines (Claude Code, Codex,
//! OpenCode and more) and keeps a copy of what they stream back. Those
//! agents keep their own logs as well, with what this copy lacks (exit
//! codes, whole output), and OmniMem reads them where it has an adapter. So
//! a conversation answered only by such an agent is left to that agent's own
//! adapter and is NOT read here: read twice it would count as two sessions
//! towards a suggestion. Conversations answered by any other agent, Open
//! Design's bundled one (`amr`) among them, are read. That Open Design
//! leaves each of those seven agents' own homes alone was traced in source
//! for Codex only.
//!
//! What the store doesn't have: an exit code (only whether a call failed),
//! the client's version, and tool output past 16 KiB.
//!
//! Where it is looked for: the packaged app's data folder,
//! `<app data>/Open Design/namespaces/<namespace>/data`, where `<app data>`
//! is `$XDG_CONFIG_HOME` or `~/.config` on Linux, `~/Library/Application
//! Support` on macOS and `%APPDATA%` on Windows, and the namespace is
//! `OD_PACKAGED_NAMESPACE` or `default`. `OD_DATA_DIR` moves it, as the
//! source says. The folder's name comes from the product name in source and
//! Electron's rule for its data folder, and is unverified.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, read_file};
use crate::jsonl;
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::report::kind_from_name;
use crate::sqlite;
use crate::text::{compact_json, contains, file_name, input_text, output_text, turn_text};

pub struct OpenDesign;

const FORMAT: &str = "Open Design conversation store";
/// The agents whose own logs OmniMem reads, by the ids Open Design gives
/// its runtimes (`apps/daemon/src/runtimes/defs/`).
const READ_ELSEWHERE: [&str; 7] = [
    "claude",
    "codex",
    "opencode",
    "cursor-agent",
    "copilot",
    "kiro",
    "vibe",
];
/// The most messages read for one conversation, and the most event batches
/// for one message: a store that claims more is damaged or hostile.
const MAX_MESSAGES: usize = 20_000;
const MAX_BATCHES: usize = 10_000;

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn first_text<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
}

/// A tool call from its name and input, with no result yet. The names and
/// inputs are whatever the agent behind the conversation reports, so the
/// kind is read from the name and the fields from the names agents share.
fn tool_call(name: &str, input: &Value) -> RawToolCall {
    let kind = kind_from_name(name);
    let path = first_text(input, &["file_path", "path", "filePath", "filename"]);
    let (summary, file) = match kind {
        ToolKind::Shell => (
            first_text(input, &["command", "cmd", "script"])
                .unwrap_or_default()
                .to_owned(),
            None,
        ),
        ToolKind::Edit | ToolKind::Write => (
            path.unwrap_or_default().to_owned(),
            path.map(|path| RawFileChange {
                path: RawText::from(path),
                before: first_text(input, &["old_string", "old_str"]).map(RawText::from),
                after: first_text(input, &["new_string", "new_str", "content", "file_text"])
                    .map(RawText::from),
            }),
        ),
        ToolKind::Read => (path.unwrap_or_default().to_owned(), None),
        _ => (String::new(), None),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: if summary.is_empty() {
            input_text(&compact_json(input))
        } else {
            input_text(&summary)
        },
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

/// A conversation being put together, from either store.
#[derive(Default)]
struct Builder {
    turns: Vec<RawTurn>,
    /// Tool use id to (turn, call), for uses with no result yet.
    pending: HashMap<String, (usize, usize)>,
    started: Option<f64>,
    ended: Option<f64>,
}

impl Builder {
    fn seen(&mut self, millis: Option<f64>) -> Option<f64> {
        let secs = millis
            .filter(|m| m.is_finite() && *m > 0.0)
            .map(|m| m / 1000.0);
        if let Some(ts) = secs {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
        secs
    }

    fn user(&mut self, text: &str, ts: Option<f64>) {
        if !text.trim().is_empty() {
            self.turns.push(RawTurn {
                role: Role::User,
                text: turn_text(text),
                ts,
                tool_calls: Vec::new(),
            });
        }
    }

    /// An assistant's turn: what it said, and its tool calls from `events`,
    /// each an object with `name`, `id` and `input` for a use, or
    /// `toolUseId`, `content` and `isError` for a result. `is_use` and
    /// `is_result` say which an event is, since the two stores name the
    /// discriminator differently.
    fn assistant<'a>(
        &mut self,
        said: &str,
        ts: Option<f64>,
        events: impl Iterator<Item = &'a Value>,
        is_use: impl Fn(&Value) -> bool,
        is_result: impl Fn(&Value) -> bool,
    ) {
        let index = self.turns.len();
        let mut calls: Vec<RawToolCall> = Vec::new();
        // A result whose use is in another turn, or nowhere.
        let mut stray: Vec<(String, ToolStatus)> = Vec::new();
        for event in events {
            if is_use(event) {
                let id = text_of(event, "id");
                if !id.is_empty() {
                    self.pending.insert(id.to_owned(), (index, calls.len()));
                }
                let null = Value::Null;
                calls.push(tool_call(
                    text_of(event, "name"),
                    event.get("input").unwrap_or(&null),
                ));
            } else if is_result(event) {
                let status = if event.get("isError").and_then(Value::as_bool) == Some(true) {
                    ToolStatus::Error
                } else {
                    ToolStatus::Ok
                };
                let output = match event.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => compact_json(other),
                    None => String::new(),
                };
                match self.pending.remove(text_of(event, "toolUseId")) {
                    Some((turn, call)) if turn == index => {
                        if let Some(call) = calls.get_mut(call) {
                            call.status = status;
                            call.output = output_text(&output);
                        }
                    }
                    Some((turn, call)) => {
                        if let Some(call) = self
                            .turns
                            .get_mut(turn)
                            .and_then(|turn| turn.tool_calls.get_mut(call))
                        {
                            call.status = status;
                            call.output = output_text(&output);
                        }
                    }
                    None => stray.push((output, status)),
                }
            }
        }
        if !said.trim().is_empty() || !calls.is_empty() {
            self.turns.push(RawTurn {
                role: Role::Assistant,
                text: turn_text(said),
                ts,
                tool_calls: calls,
            });
        }
        for (output, status) in stray {
            self.turns.push(RawTurn {
                role: Role::Tool,
                text: RawText::default(),
                ts,
                tool_calls: vec![RawToolCall {
                    name: RawText::default(),
                    kind: ToolKind::Other,
                    input: RawText::default(),
                    output: output_text(&output),
                    status,
                    exit_code: None,
                    file: None,
                }],
            });
        }
    }

    fn session(self, id: &str, project: &str, models: Vec<String>) -> Option<RawSession> {
        if self.turns.is_empty() {
            return None;
        }
        Some(RawSession {
            client: Client::OpenDesign,
            id: RawText::from(id),
            // The store doesn't record which version wrote it.
            client_version: RawText::default(),
            models: models.into_iter().map(RawText::new).collect(),
            project: RawText::from(project),
            started_at: self.started,
            ended_at: self.ended,
            turns: self.turns,
            source: SourceRef::default(),
        })
    }
}

/// The events in an `events_json` value: a JSON array, or nothing.
fn events_of(json: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Array(events)) => events,
        _ => Vec::new(),
    }
}

fn read_db(path: &Path) -> Result<Parsed, ParseError> {
    let conn = sqlite::open(path)?;
    // The first query is where a file that isn't a database says so.
    let tables = sqlite::tables(&conn).map_err(|_| ParseError::NotThisFormat(FORMAT))?;
    if !["conversations", "messages", "projects"]
        .iter()
        .all(|table| tables.contains(*table))
    {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    let need = |table: &'static str, columns: &[&str]| -> Result<(), ParseError> {
        let have = sqlite::columns(&conn, table)?;
        if columns.iter().all(|column| have.contains(*column)) {
            Ok(())
        } else {
            Err(ParseError::NotThisFormat(FORMAT))
        }
    };
    need("conversations", &["id", "project_id", "created_at"])?;
    need(
        "messages",
        &[
            "id",
            "conversation_id",
            "role",
            "content",
            "agent_id",
            "events_json",
            "position",
            "created_at",
        ],
    )?;
    need("projects", &["id", "name"])?;

    let projects: HashMap<String, String> =
        sqlite::rows(&conn, "SELECT `id`, `name` FROM `projects`", [], |row| {
            (sqlite::text(row, 0), sqlite::text(row, 1))
        })?
        .into_iter()
        .collect();
    // The model each agent last ran with, a conversation at a time.
    let mut models: HashMap<String, Vec<String>> = HashMap::new();
    if tables.contains("agent_sessions")
        && sqlite::columns(&conn, "agent_sessions").is_ok_and(|columns| {
            ["conversation_id", "agent_id", "model"]
                .iter()
                .all(|column| columns.contains(*column))
        })
    {
        for (conversation, model) in sqlite::rows(
            &conn,
            "SELECT `conversation_id`, `model` FROM `agent_sessions` ORDER BY `conversation_id`, `agent_id`",
            [],
            |row| (sqlite::text(row, 0), sqlite::text(row, 1)),
        )? {
            let list = models.entry(conversation).or_default();
            if !model.is_empty() && !list.contains(&model) {
                list.push(model);
            }
        }
    }
    let batches = tables.contains("message_event_batches")
        && sqlite::columns(&conn, "message_event_batches").is_ok_and(|columns| {
            ["id", "message_id", "events_json"]
                .iter()
                .all(|column| columns.contains(*column))
        });

    let conversations = sqlite::rows(
        &conn,
        "SELECT `id`, `project_id` FROM `conversations` ORDER BY `created_at`, `id`",
        [],
        |row| (sqlite::text(row, 0), sqlite::text(row, 1)),
    )?;
    let messages_sql = format!(
        "SELECT `id`, `role`, {}, `agent_id`, {}, `created_at` FROM `messages` \
         WHERE `conversation_id` = ?1 ORDER BY `position`, `created_at`, `id` LIMIT {}",
        sqlite::bounded("content"),
        sqlite::bounded("events_json"),
        MAX_MESSAGES + 1,
    );
    let batches_sql = format!(
        "SELECT {} FROM `message_event_batches` WHERE `message_id` = ?1 ORDER BY `id` LIMIT {}",
        sqlite::bounded("events_json"),
        MAX_BATCHES + 1,
    );

    let mut parsed = Parsed::default();
    for (conversation, project_id) in conversations {
        // A conversation at a time, so a large store is never all in memory.
        let messages = sqlite::rows(&conn, &messages_sql, [&conversation], |row| {
            (
                sqlite::text(row, 0),
                sqlite::text(row, 1),
                sqlite::text(row, 2),
                sqlite::text(row, 3),
                sqlite::text(row, 4),
                sqlite::number(row, 5),
            )
        })?;
        if messages.len() > MAX_MESSAGES {
            parsed.skipped += 1;
            continue;
        }
        // Answered only by agents whose own logs are read: theirs to read.
        let agents: BTreeSet<&str> = messages
            .iter()
            .filter(|message| message.1 == "assistant")
            .map(|message| message.3.as_str())
            .collect();
        if !agents.is_empty() && agents.iter().all(|agent| READ_ELSEWHERE.contains(agent)) {
            continue;
        }
        let mut builder = Builder::default();
        for (id, role, content, _agent, events_json, created) in &messages {
            let ts = builder.seen(*created);
            match role.as_str() {
                "user" => builder.user(content, ts),
                "assistant" => {
                    let mut events = events_of(events_json);
                    if batches {
                        let rows =
                            sqlite::rows(&conn, &batches_sql, [id], |row| sqlite::text(row, 0))?;
                        if rows.len() <= MAX_BATCHES {
                            for batch in rows {
                                events.extend(events_of(&batch));
                            }
                        }
                    }
                    builder.assistant(
                        content,
                        ts,
                        events.iter(),
                        |event| text_of(event, "kind") == "tool_use",
                        |event| text_of(event, "kind") == "tool_result",
                    );
                }
                // No other role is written; one that turns up isn't a turn.
                _ => {}
            }
        }
        let project = projects.get(&project_id).map_or("", String::as_str);
        let models = models.remove(&conversation).unwrap_or_default();
        parsed
            .sessions
            .extend(builder.session(&conversation, project, models));
    }
    parsed.consumed = std::fs::metadata(path).map_or(0, |m| m.len());
    Ok(parsed)
}

/// Whether a line is the header of a `.transcript.jsonl`.
fn is_export_header(line: &Value) -> bool {
    text_of(line, "kind") == "header"
        && line.get("schemaVersion").is_some_and(Value::is_number)
        && line.get("projectId").is_some()
        && line.get("conversationCount").is_some()
}

/// The export: a header, then each conversation's marker followed by its
/// messages. It has no model, agent or project name in it.
fn read_export(bytes: &[u8]) -> Result<Parsed, ParseError> {
    let mut parsed = Parsed::default();
    let mut order: Vec<String> = Vec::new();
    let mut builders: HashMap<String, Builder> = HashMap::new();
    let mut header = false;
    // An export is written whole and renamed into place: never half a line.
    let read = jsonl::read(bytes, true);
    parsed.skipped = read.skipped;
    for line in &read.lines {
        let value = &line.value;
        match text_of(value, "kind") {
            "header" if is_export_header(value) => header = true,
            "conversation" => {
                let id = text_of(value, "id");
                if !id.is_empty() && !builders.contains_key(id) {
                    order.push(id.to_owned());
                    builders.insert(id.to_owned(), Builder::default());
                }
            }
            "message" => {
                let conversation = text_of(value, "conversationId");
                if conversation.is_empty() {
                    parsed.skipped += 1;
                    continue;
                }
                if !builders.contains_key(conversation) {
                    order.push(conversation.to_owned());
                }
                let builder = builders.entry(conversation.to_owned()).or_default();
                let ts = builder.seen(value.get("createdAt").and_then(Value::as_f64));
                let blocks = value
                    .get("blocks")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                let said = blocks
                    .iter()
                    .filter(|block| text_of(block, "type") == "text")
                    .map(|block| text_of(block, "text"))
                    .collect::<Vec<_>>()
                    .join("\n");
                match text_of(value, "role") {
                    "user" => builder.user(&said, ts),
                    "assistant" => builder.assistant(
                        &said,
                        ts,
                        blocks.iter(),
                        |block| text_of(block, "type") == "tool_use",
                        |block| text_of(block, "type") == "tool_result",
                    ),
                    _ => parsed.skipped += 1,
                }
            }
            _ => parsed.skipped += 1,
        }
    }
    if !header {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    for id in order {
        if let Some(builder) = builders.remove(&id) {
            parsed.sessions.extend(builder.session(&id, "", Vec::new()));
        }
    }
    parsed.consumed = bytes.len() as u64;
    Ok(parsed)
}

/// The operating systems the app's data folder differs on.
#[derive(Clone, Copy)]
enum Os {
    Linux,
    Mac,
    Windows,
}

/// Electron's `appData`, which the packaged app's own folder is under.
fn app_data(env: &Env, os: Os) -> Option<PathBuf> {
    match os {
        Os::Linux => match env.var("XDG_CONFIG_HOME") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join(".config"),
        },
        Os::Mac => env.home_join("Library/Application Support"),
        Os::Windows => match env.var("APPDATA") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join("AppData/Roaming"),
        },
    }
}

fn roots_for(env: &Env, os: Os) -> Vec<PathBuf> {
    // One folder name, never a path: it is joined on.
    let namespace = env
        .var("OD_PACKAGED_NAMESPACE")
        .filter(|ns| !ns.is_empty() && !ns.contains(['/', '\\']) && *ns != "." && *ns != "..")
        .unwrap_or("default");
    let inside = |base: PathBuf| base.join("namespaces").join(namespace).join("data");
    match env.var("OD_DATA_DIR").filter(|dir| !dir.is_empty()) {
        // A build from source keeps the store in the folder itself; the
        // packaged app keeps it in the namespace's folder under it, unless
        // the folder named is already that one.
        Some(dir) => vec![PathBuf::from(dir), inside(PathBuf::from(dir))],
        None => app_data(env, os)
            .map(|data| vec![inside(data.join("Open Design"))])
            .unwrap_or_default(),
    }
}

impl Adapter for OpenDesign {
    fn client(&self) -> Client {
        Client::OpenDesign
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        if head.starts_with(sqlite::MAGIC) {
            // The schema is kept as the text that made it, and these two
            // tables are in no other client's store.
            if contains(head, b"message_event_batches") || contains(head, b"agent_sessions") {
                return 95;
            }
            return if file_name(input.name) == "app.sqlite" {
                60
            } else {
                0
            };
        }
        match jsonl::sample(head, 1).first() {
            Some(line) if is_export_header(line) => 90,
            _ => 0,
        }
    }

    /// The export. The database is read from its file, by
    /// [`Adapter::parse_path`].
    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if input.bytes.starts_with(sqlite::MAGIC) {
            return Err(ParseError::Unsupported(
                "Open Design's database is read from where the app keeps it, and can't be read from an upload yet"
                    .to_owned(),
            ));
        }
        read_export(input.bytes)
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let os = if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        };
        roots_for(env, os)
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        let db = root.join("app.sqlite");
        if db.is_file() { vec![db] } else { Vec::new() }
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        // A database by its first bytes, whatever it is called.
        let mut magic = [0u8; 16];
        let is_db = std::fs::File::open(path)
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut magic))
            .is_ok()
            && &magic == sqlite::MAGIC;
        if is_db {
            return read_db(path);
        }
        let bytes = read_file(path)?;
        self.parse(&Input::whole(&path.to_string_lossy(), &bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(dirs: Vec<PathBuf>) -> Vec<String> {
        dirs.iter()
            .map(|d| d.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn the_data_folder_is_where_the_source_puts_it() {
        let home = Env::new("/home/dev", &[]);
        assert_eq!(
            names(roots_for(&home, Os::Linux)),
            ["/home/dev/.config/Open Design/namespaces/default/data"]
        );
        assert_eq!(
            names(roots_for(&home, Os::Mac)),
            ["/home/dev/Library/Application Support/Open Design/namespaces/default/data"]
        );
        assert_eq!(
            names(roots_for(&home, Os::Windows)),
            ["/home/dev/AppData/Roaming/Open Design/namespaces/default/data"]
        );
        let moved = Env::new(
            "/home/dev",
            &[
                ("XDG_CONFIG_HOME", "/cfg"),
                ("OD_PACKAGED_NAMESPACE", "work"),
            ],
        );
        assert_eq!(
            names(roots_for(&moved, Os::Linux)),
            ["/cfg/Open Design/namespaces/work/data"]
        );
        // OD_DATA_DIR: the folder itself, or the namespace's folder in it.
        let set = Env::new("/home/dev", &[("OD_DATA_DIR", "/srv/od")]);
        assert_eq!(
            names(roots_for(&set, Os::Linux)),
            ["/srv/od", "/srv/od/namespaces/default/data"]
        );
    }

    #[test]
    fn a_namespace_is_one_folder_name_and_never_a_path() {
        for hostile in ["../../etc", "a/b", "..", ".", "a\\b", ""] {
            let env = Env::new("/home/dev", &[("OD_PACKAGED_NAMESPACE", hostile)]);
            assert_eq!(
                names(roots_for(&env, Os::Linux)),
                ["/home/dev/.config/Open Design/namespaces/default/data"],
                "{hostile:?}"
            );
        }
    }

    #[test]
    fn a_tool_is_known_by_its_name_and_the_fields_agents_share() {
        let shell = tool_call("Bash", &json!({"command": "npm run build"}));
        assert_eq!(shell.kind, ToolKind::Shell);
        let edit = tool_call(
            "Edit",
            &json!({"file_path": "/a/b.ts", "old_string": "x", "new_string": "y"}),
        );
        assert_eq!(edit.kind, ToolKind::Edit);
        let file = edit.file.unwrap();
        assert!(file.before.is_some() && file.after.is_some());
        let write = tool_call("Write", &json!({"file_path": "/a/b.ts", "content": "x"}));
        assert_eq!(write.kind, ToolKind::Write);
        assert!(write.file.unwrap().before.is_none());
        // A tool nobody has a table for keeps its whole input.
        let other = tool_call("live_artifact", &json!({"title": "Hero"}));
        assert_eq!(other.kind, ToolKind::Other);
        assert!(other.file.is_none());
    }

    #[test]
    fn a_database_is_told_from_the_export_and_from_other_stores() {
        let mut db = sqlite::MAGIC.to_vec();
        db.extend_from_slice(b"....CREATE TABLE message_event_batches (id INTEGER");
        assert_eq!(OpenDesign.detect(&Input::whole("x.db", &db)), 95);
        let bare = sqlite::MAGIC.to_vec();
        assert_eq!(OpenDesign.detect(&Input::whole("/d/app.sqlite", &bare)), 60);
        assert_eq!(
            OpenDesign.detect(&Input::whole("/d/data.sqlite3", &bare)),
            0
        );
        let export = br#"{"kind":"header","schemaVersion":2,"projectId":"p","exportedAt":"2026-11-20T10:00:00Z","conversationCount":1,"messageCount":2}
"#;
        assert_eq!(OpenDesign.detect(&Input::whole("t.jsonl", export)), 90);
        assert_eq!(
            OpenDesign.detect(&Input::whole("t.jsonl", b"{\"kind\":\"message\"}\n")),
            0
        );
        // A database can't come in as an upload.
        assert!(matches!(
            OpenDesign.parse(&Input::whole("app.sqlite", &db)),
            Err(ParseError::Unsupported(_))
        ));
    }
}
