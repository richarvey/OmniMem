//! OpenCode: `$XDG_DATA_HOME/opencode` (else `~/.local/share/opencode`, on
//! every OS), where a session has been kept three ways.
//!
//! Built from OpenCode's source, `anomalyco/opencode` at `8e1c6a43` (2.3.0),
//! and from notes on the tags `v1.1.65`, `v1.2.0` and `v1.19.6`. It has NOT
//! yet been checked against a real install: the fixtures are built from the
//! schemas in source.
//!
//! - up to 1.1.x, a tree of JSON files: `storage/session/<project>/<id>.json`
//!   is the session, `storage/message/<session>/<id>.json` each message and
//!   `storage/part/<message>/<id>.json` each part of one. File names sort in
//!   the order they were written
//! - 1.2.0 to 1.19.x, `opencode.db` (SQLite) with tables `session`,
//!   `message` and `part`. A row's `data` is the same JSON object the tree
//!   held, without the ids its columns carry
//! - 2.x, the same file with tables `session_v2`, `session_message` (ordered
//!   by `seq`) and `session_part` (ordered by `ordinal`). An assistant row's
//!   content is its part rows and then whatever its `data.content` holds
//!
//! A database that has both sets of tables came from 1.x: a session is read
//! from the 2.x tables when it is there, and from the 1.x ones only when it
//! isn't, as the importer never deletes what it has copied. Beside a
//! database the JSON tree is a stale copy and isn't read.
//!
//! An assistant message is one step of the model: its `text` parts and its
//! `tool` parts, each of which holds the call and its result. A shell command
//! that exits non-zero is `status: "completed"` all the same, and only
//! `state.metadata.exit` says it failed. Not read as turns: reasoning,
//! `synthetic` and `ignored` text parts (the client's words), a compaction's
//! summary, and in 2.x the `synthetic`, `system`, `skill`, `shell` (a command
//! the person ran themselves), `compaction` and `idle` messages.
//!
//! The database is opened read-only and read from its file: an upload of one
//! is refused as unsupported, and so is a lone session file from the tree,
//! whose messages are in other files. Only `opencode.db` is looked for; a
//! build on another channel keeps `opencode-<channel>.db`, which is read when
//! `OPENCODE_DB` names it. Not confirmed anywhere but in source: the 2.x tool
//! names and the `path` key they take, and what a 1.x session looks like
//! after the 2.x importer has copied it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use rusqlite::Connection;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, files_under, read_file};
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::patch;
use crate::sqlite;
use crate::text::{
    compact_json, contains, file_name, folder_name, input_text, millis_to_secs, output_text,
    turn_text,
};

pub struct OpenCode;

const FORMAT: &str = "OpenCode session store";
/// How much of a database is searched for its tables' names when asked
/// whether it is OpenCode's.
const DETECT_BYTES: usize = 1024 * 1024;
/// The most one file of the JSON tree may be.
const MAX_TREE_FILE: u64 = 64 * 1024 * 1024;

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

/// A session being put together from its rows or files.
#[derive(Default)]
struct Builder {
    id: String,
    version: String,
    directory: String,
    started: Option<f64>,
    ended: Option<f64>,
    models: Vec<String>,
    turns: Vec<RawTurn>,
}

impl Builder {
    fn model(&mut self, model: &str) {
        if !model.is_empty() && !self.models.iter().any(|m| m == model) {
            self.models.push(model.to_owned());
        }
    }

    fn push(&mut self, role: Role, said: &[&str], calls: Vec<RawToolCall>, ts: Option<f64>) {
        let said = said
            .iter()
            .filter(|text| !text.trim().is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n");
        if said.is_empty() && calls.is_empty() {
            return;
        }
        self.turns.push(RawTurn {
            role,
            text: turn_text(&said),
            ts,
            tool_calls: calls,
        });
    }

    /// A message as 1.x has it, in the tree or in a `message` row: its
    /// record, and its parts in order.
    fn v1_message(&mut self, info: &Value, parts: &[Value]) {
        let ts = info
            .get("time")
            .and_then(|t| t.get("created"))
            .and_then(millis_to_secs);
        // What the client added for the model is not what was said.
        let spoken = |part: &&Value| {
            text_of(part, "type") == "text" && !flag(part, "synthetic") && !flag(part, "ignored")
        };
        match text_of(info, "role") {
            "user" => {
                let said: Vec<&str> = parts
                    .iter()
                    .filter(spoken)
                    .map(|p| text_of(p, "text"))
                    .collect();
                self.push(Role::User, &said, Vec::new(), ts);
            }
            // `summary` marks a compaction's recap of earlier turns.
            "assistant" if !flag(info, "summary") => {
                self.model(text_of(info, "modelID"));
                let said: Vec<&str> = parts
                    .iter()
                    .filter(spoken)
                    .map(|p| text_of(p, "text"))
                    .collect();
                let null = Value::Null;
                let calls = parts
                    .iter()
                    .filter(|p| text_of(p, "type") == "tool")
                    .map(|p| tool_call(text_of(p, "tool"), p.get("state").unwrap_or(&null)))
                    .collect();
                self.push(Role::Assistant, &said, calls, ts);
            }
            _ => {}
        }
    }

    /// A `session_message` row of 2.x: its type, its `data`, and its part
    /// rows in order.
    fn v2_message(&mut self, kind: &str, data: &Value, parts: &[Value]) {
        let ts = data
            .get("time")
            .and_then(|t| t.get("created"))
            .and_then(millis_to_secs);
        match kind {
            "user" => self.push(Role::User, &[text_of(data, "text")], Vec::new(), ts),
            "assistant" => {
                self.model(data.get("model").map_or("", |m| text_of(m, "id")));
                // Part rows first, then whatever is inline: rows written
                // before there were part rows, and sessions copied from 1.x,
                // have only the second.
                let inline = data
                    .get("content")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                let mut said = Vec::new();
                let mut calls = Vec::new();
                for item in parts.iter().chain(inline) {
                    match text_of(item, "type") {
                        "text" => said.push(text_of(item, "text")),
                        "tool" => {
                            let null = Value::Null;
                            let state = item.get("state").unwrap_or(&null);
                            calls.push(tool_call(text_of(item, "name"), state));
                        }
                        _ => {}
                    }
                }
                self.push(Role::Assistant, &said, calls, ts);
            }
            _ => {}
        }
    }

    fn finish(self) -> Option<RawSession> {
        if self.turns.is_empty() {
            return None;
        }
        Some(RawSession {
            client: Client::OpenCode,
            id: RawText::new(self.id),
            client_version: RawText::new(self.version),
            models: self.models.into_iter().map(RawText::new).collect(),
            project: RawText::new(folder_name(&self.directory)),
            started_at: self.started,
            ended_at: self.ended,
            turns: self.turns,
            source: SourceRef::default(),
        })
    }
}

/// A tool call and its result, from a tool part's name and `state`. The
/// names are those of both generations (`bash` became `shell`, `task`
/// `subagent`, `apply_patch` `patch`, and `filePath` `path`), since a session
/// copied from 1.x keeps the old ones inside the new shape.
fn tool_call(name: &str, state: &Value) -> RawToolCall {
    let null = Value::Null;
    let input = state.get("input").unwrap_or(&null);
    let field = |keys: &[&str]| {
        keys.iter()
            .map(|key| text_of(input, key))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    };
    let at = |before: Option<&str>, after: Option<&str>| {
        Some(RawFileChange {
            path: RawText::from(field(&["filePath", "path"])),
            before: before.map(RawText::from),
            after: after.map(RawText::from),
        })
    };
    let (kind, summary, file) = match name {
        "bash" | "shell" => (ToolKind::Shell, field(&["command"]), None),
        "edit" => (
            ToolKind::Edit,
            field(&["filePath", "path"]),
            at(Some(field(&["oldString"])), Some(field(&["newString"]))),
        ),
        "multiedit" => (ToolKind::Edit, field(&["filePath", "path"]), at(None, None)),
        "write" => (
            ToolKind::Write,
            field(&["filePath", "path"]),
            at(None, Some(field(&["content"]))),
        ),
        "read" => (ToolKind::Read, field(&["filePath", "path"]), None),
        "grep" | "glob" => (ToolKind::Search, field(&["pattern"]), None),
        "list" => (ToolKind::Search, field(&["path"]), None),
        "websearch" | "codesearch" => (ToolKind::Search, field(&["query"]), None),
        "webfetch" => (ToolKind::Fetch, field(&["url"]), None),
        "task" | "subagent" => (ToolKind::Agent, field(&["description"]), None),
        _ => (ToolKind::Other, "", None),
    };
    let mut call = match name {
        "apply_patch" | "patch" => patch::call(name, field(&["patchText"])),
        _ => RawToolCall {
            name: RawText::from(name),
            kind,
            input: if kind == ToolKind::Other {
                input_text(&compact_json(input))
            } else {
                input_text(summary)
            },
            output: RawText::default(),
            status: ToolStatus::Unknown,
            exit_code: None,
            file,
        },
    };
    let metadata = state.get("metadata").unwrap_or(&null);
    if call.kind == ToolKind::Shell {
        call.exit_code = metadata.get("exit").and_then(Value::as_i64);
    }
    let mut output = String::new();
    let mut add = |text: &str| {
        if !text.is_empty() {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(text);
        }
    };
    call.status = match text_of(state, "status") {
        // A command that exits non-zero has still "completed".
        "completed" if call.exit_code.is_some_and(|code| code != 0) => ToolStatus::Error,
        "completed" => ToolStatus::Ok,
        "error" => {
            let error = state.get("error").unwrap_or(&null);
            // A call cut short: by the person (2.x says so), or by OpenCode
            // stopping with it unfinished (what the 2.x importer writes).
            if flag(metadata, "interrupted") || text_of(error, "type") == "tool.interrupted" {
                add("[interrupted]");
            }
            // 1.x: a sentence. 2.x: an object with a `message`.
            add(error.as_str().unwrap_or_else(|| text_of(error, "message")));
            ToolStatus::Error
        }
        // `pending`, `running`, `streaming`: it never finished.
        _ => ToolStatus::Unknown,
    };
    // 1.x: `output` is the text. 2.x: `content` is text and file items.
    add(text_of(state, "output"));
    for item in state
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        if text_of(item, "type") == "text" {
            add(text_of(item, "text"));
        }
    }
    call.output = output_text(&output);
    call
}

/// A session row of either generation.
struct SessionRow {
    id: String,
    directory: String,
    version: String,
    created: Option<f64>,
    updated: Option<f64>,
}

impl SessionRow {
    fn builder(self) -> Builder {
        Builder {
            id: self.id,
            version: self.version,
            directory: self.directory,
            started: self.created.map(|ms| ms / 1000.0),
            ended: self.updated.map(|ms| ms / 1000.0),
            ..Builder::default()
        }
    }
}

/// The sessions in `table`, oldest first. Columns have come and gone, so
/// each is asked for only if the table has it.
fn session_rows(conn: &Connection, table: &'static str) -> Result<Vec<SessionRow>, ParseError> {
    let has = sqlite::columns(conn, table)?;
    let col = |name: &str| {
        if has.contains(name) {
            format!("`{name}`")
        } else {
            "NULL".to_owned()
        }
    };
    let sql = format!(
        "SELECT {}, {}, {}, {}, {} FROM `{table}` ORDER BY 4, 1",
        col("id"),
        col("directory"),
        col("version"),
        col("time_created"),
        col("time_updated"),
    );
    sqlite::rows(conn, &sql, [], |row| SessionRow {
        id: sqlite::text(row, 0),
        directory: sqlite::text(row, 1),
        version: sqlite::text(row, 2),
        created: sqlite::number(row, 3),
        updated: sqlite::number(row, 4),
    })
}

/// A row's `data` as JSON, counting one that is missing, too long or not
/// JSON.
fn row_json(text: &str, skipped: &mut usize) -> Option<Value> {
    let value = serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object);
    if value.is_none() {
        *skipped += 1;
    }
    value
}

/// A session's part rows, by the message they belong to, in order.
fn part_rows(
    conn: &Connection,
    sql: &str,
    session: &str,
    skipped: &mut usize,
) -> Result<HashMap<String, Vec<Value>>, ParseError> {
    let rows = sqlite::rows(conn, sql, [session], |row| {
        (sqlite::text(row, 0), sqlite::text(row, 1))
    })?;
    let mut by_message: HashMap<String, Vec<Value>> = HashMap::new();
    for (message, data) in rows {
        if let Some(part) = row_json(&data, skipped) {
            by_message.entry(message).or_default().push(part);
        }
    }
    Ok(by_message)
}

fn read_db(path: &Path) -> Result<Parsed, ParseError> {
    let conn = sqlite::open(path)?;
    // The first query is where a file that isn't a database says so.
    let tables = sqlite::tables(&conn).map_err(|_| ParseError::NotThisFormat(FORMAT))?;
    let has = |name: &str| tables.contains(name);
    let v2 = has("session_v2") && has("session_message");
    let v1 = has("session") && has("message") && has("part");
    if !v1 && !v2 {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    let data = sqlite::bounded("data");
    let mut parsed = Parsed::default();
    let mut seen = HashSet::new();
    if v2 {
        let messages = format!(
            "SELECT `id`, `type`, {data} FROM `session_message` WHERE `session_id` = ?1 ORDER BY `seq`"
        );
        let parts = format!(
            "SELECT `message_id`, {data} FROM `session_part` WHERE `session_id` = ?1 ORDER BY `message_id`, `ordinal`"
        );
        for session in session_rows(&conn, "session_v2")? {
            seen.insert(session.id.clone());
            // Part rows came in a later 2.x; before them there is no table.
            let mut by_message = if has("session_part") {
                part_rows(&conn, &parts, &session.id, &mut parsed.skipped)?
            } else {
                HashMap::new()
            };
            let rows = sqlite::rows(&conn, &messages, [&session.id], |row| {
                (
                    sqlite::text(row, 0),
                    sqlite::text(row, 1),
                    sqlite::text(row, 2),
                )
            })?;
            let mut builder = session.builder();
            for (id, kind, data) in rows {
                if let Some(data) = row_json(&data, &mut parsed.skipped) {
                    let parts = by_message.remove(&id).unwrap_or_default();
                    builder.v2_message(&kind, &data, &parts);
                }
            }
            parsed.sessions.extend(builder.finish());
        }
    }
    if v1 {
        let messages = format!(
            "SELECT `id`, {data} FROM `message` WHERE `session_id` = ?1 ORDER BY `time_created`, `id`"
        );
        let parts = format!(
            "SELECT `message_id`, {data} FROM `part` WHERE `session_id` = ?1 ORDER BY `id`"
        );
        for session in session_rows(&conn, "session")? {
            // Already read from the 2.x tables it was copied to.
            if seen.contains(&session.id) {
                continue;
            }
            let mut by_message = part_rows(&conn, &parts, &session.id, &mut parsed.skipped)?;
            let rows = sqlite::rows(&conn, &messages, [&session.id], |row| {
                (sqlite::text(row, 0), sqlite::text(row, 1))
            })?;
            let mut builder = session.builder();
            for (id, data) in rows {
                if let Some(info) = row_json(&data, &mut parsed.skipped) {
                    let parts = by_message.remove(&id).unwrap_or_default();
                    builder.v1_message(&info, &parts);
                }
            }
            parsed.sessions.extend(builder.finish());
        }
    }
    parsed.consumed = std::fs::metadata(path).map_or(0, |m| m.len());
    Ok(parsed)
}

/// The `.json` files directly in a folder of the tree, in name order, which
/// is the order they were written in.
fn json_files(dir: &Path) -> Vec<PathBuf> {
    files_under(dir, 0, &|path| {
        path.extension().and_then(|e| e.to_str()) == Some("json")
    })
}

/// One file of the tree as a JSON object, or nothing if it isn't one.
fn tree_json(path: &Path) -> Option<Value> {
    if std::fs::metadata(path).ok()?.len() > MAX_TREE_FILE {
        return None;
    }
    let bytes = read_file(path).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

/// Whether a JSON object is a session record of the tree.
fn is_session_info(info: &Value) -> bool {
    text_of(info, "id").starts_with("ses_")
        && info.get("projectID").is_some_and(Value::is_string)
        && info.get("directory").is_some_and(Value::is_string)
        && info.get("time").is_some_and(|t| t.get("created").is_some())
}

/// A session of the JSON tree, from its file in `storage/session/<project>/`.
/// Its messages and parts are found by the names of the files, as OpenCode
/// finds them, and never by an id read out of one.
fn read_tree(session_file: &Path) -> Result<Parsed, ParseError> {
    let info = tree_json(session_file)
        .filter(is_session_info)
        .ok_or(ParseError::NotThisFormat(FORMAT))?;
    let storage = session_file
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or(ParseError::NotThisFormat(FORMAT))?;
    let stem = session_file
        .file_stem()
        .ok_or(ParseError::NotThisFormat(FORMAT))?;
    let time = |key: &str| {
        info.get("time")
            .and_then(|t| t.get(key))
            .and_then(millis_to_secs)
    };
    let mut builder = Builder {
        id: text_of(&info, "id").to_owned(),
        version: text_of(&info, "version").to_owned(),
        directory: text_of(&info, "directory").to_owned(),
        started: time("created"),
        ended: time("updated"),
        ..Builder::default()
    };
    let mut parsed = Parsed::default();
    for message_file in json_files(&storage.join("message").join(stem)) {
        let Some(message) = tree_json(&message_file) else {
            parsed.skipped += 1;
            continue;
        };
        let mut parts = Vec::new();
        if let Some(message_stem) = message_file.file_stem() {
            for part_file in json_files(&storage.join("part").join(message_stem)) {
                match tree_json(&part_file) {
                    Some(part) => parts.push(part),
                    None => parsed.skipped += 1,
                }
            }
        }
        builder.v1_message(&message, &parts);
    }
    parsed.sessions.extend(builder.finish());
    parsed.consumed = std::fs::metadata(session_file).map_or(0, |m| m.len());
    Ok(parsed)
}

/// Rows given as lines of text, for the fuzzer, which can't make a database:
/// `m <json>` is a 1.x message and `p <json>` a part of it; `u <json>` and
/// `a <json>` are a 2.x user and assistant row and `q <json>` a part row.
#[doc(hidden)]
pub fn rows_from_lines(data: &[u8]) -> Option<RawSession> {
    fn flush(builder: &mut Builder, open: &mut Option<(u8, Value)>, parts: &mut Vec<Value>) {
        match open.take() {
            Some((b'm', info)) => builder.v1_message(&info, parts),
            Some((b'u', info)) => builder.v2_message("user", &info, parts),
            Some((_, info)) => builder.v2_message("assistant", &info, parts),
            None => {}
        }
        parts.clear();
    }
    let mut builder = Builder::default();
    let mut open: Option<(u8, Value)> = None;
    let mut parts = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let Some((&kind, rest)) = line.split_first() else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(rest) else {
            continue;
        };
        match kind {
            b'm' | b'u' | b'a' => {
                flush(&mut builder, &mut open, &mut parts);
                open = Some((kind, value));
            }
            b'p' | b'q' => parts.push(value),
            _ => {}
        }
    }
    flush(&mut builder, &mut open, &mut parts);
    builder.finish()
}

impl Adapter for OpenCode {
    fn client(&self) -> Client {
        Client::OpenCode
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        if head.starts_with(sqlite::MAGIC) {
            // The schema is kept as the text that made it.
            let look = head.get(..DETECT_BYTES).unwrap_or(head);
            let v2 = contains(look, b"session_v2") && contains(look, b"session_message");
            let v1 = contains(look, b"CREATE TABLE `session`")
                && contains(look, b"CREATE TABLE `message`")
                && contains(look, b"CREATE TABLE `part`");
            let name = file_name(input.name);
            let named =
                name == "opencode.db" || (name.starts_with("opencode-") && name.ends_with(".db"));
            return match (v1 || v2, named) {
                (true, _) => 90,
                (false, true) => 60,
                _ => 0,
            };
        }
        // A session record of the tree is a small file.
        let session = head.len() <= DETECT_BYTES
            && serde_json::from_slice::<Value>(head).is_ok_and(|info| is_session_info(&info));
        if session { 85 } else { 0 }
    }

    /// Nothing of OpenCode's is one file's bytes that can be read alone.
    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if input.bytes.starts_with(sqlite::MAGIC) {
            return Err(ParseError::Unsupported(
                "an OpenCode database is read from where OpenCode keeps it, and can't be read from an upload yet"
                    .to_owned(),
            ));
        }
        if input.bytes.len() <= DETECT_BYTES
            && serde_json::from_slice::<Value>(input.bytes).is_ok_and(|info| is_session_info(&info))
        {
            return Err(ParseError::Unsupported(
                "this is one file of an OpenCode session from before 1.2: its messages are in other files, so it is read from OpenCode's storage folder and not from an upload"
                    .to_owned(),
            ));
        }
        Err(ParseError::NotThisFormat(FORMAT))
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let data = match env.var("XDG_DATA_HOME") {
            Some(dir) => Some(PathBuf::from(dir).join("opencode")),
            None => env.home_join(".local/share/opencode"),
        };
        let Some(data) = data else {
            return Vec::new();
        };
        match env.var("OPENCODE_DB") {
            // A file name inside the data folder, or a path of its own. An
            // in-memory database leaves nothing to read.
            Some(":memory:") => Vec::new(),
            Some(db) => vec![data.join(db)],
            None => vec![data],
        }
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        // A root that is a file is the database `OPENCODE_DB` named.
        if root.is_file() {
            return vec![root.to_owned()];
        }
        let db = root.join("opencode.db");
        if db.is_file() {
            // Beside a database the JSON tree is the copy 1.2 imported from.
            return vec![db];
        }
        // storage/session/<project>/<session>.json
        let sessions = root.join("storage/session");
        files_under(&sessions, 1, &|path| {
            path.extension().and_then(|e| e.to_str()) == Some("json")
                && path
                    .strip_prefix(&sessions)
                    .is_ok_and(|rest| rest.components().count() == 2)
        })
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            read_tree(path)
        } else {
            read_db(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_command_that_exits_non_zero_failed_though_it_completed() {
        let v1 = json!({"status": "completed", "input": {"command": "npm test"},
            "output": "boom\n", "metadata": {"exit": 1}});
        let call = tool_call("bash", &v1);
        assert_eq!(
            (call.kind, call.status, call.exit_code),
            (ToolKind::Shell, ToolStatus::Error, Some(1))
        );
        let v2 = json!({"status": "completed", "input": {"command": "npm test"},
            "content": [{"type": "text", "text": "boom\n"}, {"type": "text", "text": "Exit code: 1"}],
            "metadata": {"status": "completed", "exit": 1}});
        let call = tool_call("shell", &v2);
        assert_eq!((call.status, call.exit_code), (ToolStatus::Error, Some(1)));
        // Ended by a signal: no exit code, and nothing says it failed.
        let killed = json!({"status": "completed", "input": {"command": "sleep 9"},
            "content": [{"type": "text", "text": ""}], "metadata": {"signal": "SIGKILL"}});
        let call = tool_call("shell", &killed);
        assert_eq!((call.status, call.exit_code), (ToolStatus::Ok, None));
    }

    #[test]
    fn a_call_that_never_finished_is_unknown() {
        for state in [
            json!({"status": "pending", "input": {}, "raw": ""}),
            json!({"status": "running", "input": {"command": "ls"}}),
            json!({"status": "streaming", "input": "{\"comm"}),
            json!(null),
            json!("completed"),
        ] {
            assert_eq!(tool_call("bash", &state).status, ToolStatus::Unknown);
        }
    }

    #[test]
    fn both_generations_of_a_file_tool_give_its_path() {
        let old = json!({"status": "completed", "output": "",
            "input": {"filePath": "/a/b.js", "oldString": "x", "newString": "y"}});
        let new = json!({"status": "completed", "content": [],
            "input": {"path": "/a/b.js", "oldString": "x", "newString": "y"}});
        for state in [old, new] {
            let call = tool_call("edit", &state);
            assert_eq!(call.kind, ToolKind::Edit);
            let file = call.file.unwrap();
            assert!(file.before.is_some() && file.after.is_some());
        }
        let patch = json!({"status": "completed", "output": "",
            "input": {"patchText": "*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch"}});
        assert_eq!(tool_call("patch", &patch).kind, ToolKind::Write);
        assert_eq!(tool_call("apply_patch", &patch).status, ToolStatus::Ok);
    }
}
