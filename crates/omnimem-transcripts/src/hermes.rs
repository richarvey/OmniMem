//! Hermes Agent (Nous Research): `state.db` in its home folder,
//! `$HERMES_HOME`, else `~/.hermes`, else `%LOCALAPPDATA%\hermes` on Windows,
//! and one more in each profile's folder under `profiles/`.
//!
//! Built from Hermes's source, `NousResearch/hermes-agent` at `d43602a`
//! (4 December 2026): the schema in `persistence/sqlite/_schema_ddl.py` and
//! its session storage notes. It has NOT yet been checked against a real
//! install: the fixture is built from that schema.
//!
//! The database is SQLite in WAL mode, and Hermes's gateway keeps it open
//! for as long as it runs, so it is opened the way a file with a writer
//! beside it is: read-only, through the log the gateway already has, never
//! making it wait. Two tables are read:
//!
//! - `sessions`: `id`, `model`, `started_at` and `ended_at` (Unix seconds)
//!   and `cwd`, the folder the session worked in
//! - `messages`, in `id` order: `role` (`user`, `assistant`, `tool`,
//!   `system`), `content`, and for an assistant message `tool_calls`, a JSON
//!   list in OpenAI's shape (`id`, `function.name`, `function.arguments` as
//!   JSON text). A `tool` row answers the call its `tool_call_id` names, and
//!   its `content` is the tool's own JSON: `{"output", "exit_code",
//!   "error"}` from `terminal`, `{"error"}` from any tool that failed
//!
//! Not read as turns: `system` rows (the prompt), a compaction's summary
//! (`_compressed_summary`), and `observed` rows, which are messages Hermes
//! saw in a shared chat and wasn't asked to answer. Compaction keeps the
//! rows it replaced (`active = 0`), so the history is read whole, and a
//! message it carried into the next generation, which is there twice with
//! one `message_uid`, is read once.
//!
//! Only the database where Hermes keeps it is read. An upload of one is
//! refused as unsupported, and so is a `hermes sessions export` file, whose
//! shape this hasn't been built for. Not confirmed anywhere but in source:
//! the tools' argument names, what a tool that was refused by a hook leaves
//! as its result, and how `content` holds a message with an attachment.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed};
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::patch;
use crate::report::kind_from_name;
use crate::sqlite;
use crate::text::{
    compact_json, contains, file_name, folder_name, input_text, output_text, turn_text,
};

pub struct Hermes;

const FORMAT: &str = "Hermes Agent session database";
/// How much of a database is searched for its columns' names when asked
/// whether it is Hermes's.
const DETECT_BYTES: usize = 1024 * 1024;
/// Columns of Hermes's own that no other client's `sessions` and `messages`
/// tables have together.
const MARKERS: [&[u8]; 3] = [b"system_prompt_hash", b"tool_call_id", b"parent_session_id"];

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A message's words. A message with an attachment is a JSON list of parts,
/// of which the `text` ones are the words.
fn words(content: &str) -> String {
    if content.trim_start().starts_with('[')
        && let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(content)
        && parts.iter().all(|part| part.get("type").is_some())
    {
        return parts
            .iter()
            .filter(|part| text_of(part, "type") == "text")
            .map(|part| text_of(part, "text"))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    content.to_owned()
}

/// A tool call from its name and its arguments.
fn tool_call(name: &str, input: &Value) -> RawToolCall {
    let field = |key: &str| text_of(input, key);
    let at = |before: Option<&str>, after: Option<&str>| {
        Some(RawFileChange {
            path: RawText::from(field("path")),
            before: before.map(RawText::from),
            after: after.map(RawText::from),
        })
    };
    let (kind, summary, file) = match name {
        "terminal" => (ToolKind::Shell, field("command"), None),
        // `patch` is a replacement unless it carries a patch document.
        "patch" if !field("patch").is_empty() => return patch::call(name, field("patch")),
        "patch" => (
            ToolKind::Edit,
            field("path"),
            at(Some(field("old_string")), Some(field("new_string"))),
        ),
        "write_file" => (
            ToolKind::Write,
            field("path"),
            at(None, Some(field("content"))),
        ),
        "read_file" => (ToolKind::Read, field("path"), None),
        "search_files" => (ToolKind::Search, field("pattern"), None),
        "web_search" | "session_search" | "x_search" => (ToolKind::Search, field("query"), None),
        "delegate_task" => (ToolKind::Agent, field("goal"), None),
        // Whatever else it is, its name says roughly what it does, and its
        // arguments are kept as they are.
        _ => (kind_from_name(name), "", None),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: if summary.is_empty() {
            input_text(&compact_json(input))
        } else {
            input_text(summary)
        },
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

/// Put a tool's result on the call it answers. Hermes's tools answer in
/// JSON: an `error` that says something is a failure, and so is a shell
/// command's exit code other than 0.
fn answer(call: &mut RawToolCall, content: &str) {
    let result = serde_json::from_str::<Value>(content)
        .ok()
        .filter(Value::is_object);
    let Some(result) = result else {
        call.output = output_text(content);
        call.status = ToolStatus::Ok;
        return;
    };
    let error = match result.get("error") {
        Some(Value::String(text)) => text.trim().to_owned(),
        // `"error": false` says there wasn't one, as the plugin reads it.
        Some(Value::Null | Value::Bool(false)) | None => String::new(),
        Some(Value::Bool(true)) => "error".to_owned(),
        Some(other) => compact_json(other),
    };
    if call.kind == ToolKind::Shell {
        call.exit_code = result.get("exit_code").and_then(Value::as_i64);
    }
    let failed = !error.is_empty()
        || call.exit_code.is_some_and(|code| code != 0)
        || result.get("success").and_then(Value::as_bool) == Some(false);
    let said = match result.get("output") {
        Some(Value::String(text)) => text.clone(),
        // No `output` of its own: the result is whatever the tool sent.
        _ if error.is_empty() => content.to_owned(),
        _ => String::new(),
    };
    let output = [error.as_str(), said.as_str()]
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    call.output = output_text(&output);
    call.status = if failed {
        ToolStatus::Error
    } else {
        ToolStatus::Ok
    };
}

/// The calls an assistant message made, with the id each is answered by.
fn calls_of(tool_calls: &str, skipped: &mut usize) -> Vec<(String, RawToolCall)> {
    if tool_calls.trim().is_empty() {
        return Vec::new();
    }
    let Ok(Value::Array(calls)) = serde_json::from_str::<Value>(tool_calls) else {
        *skipped += 1;
        return Vec::new();
    };
    calls
        .iter()
        .filter_map(|call| {
            let function = call.get("function").unwrap_or(call);
            let name = text_of(function, "name");
            if name.is_empty() {
                return None;
            }
            // The arguments are JSON text, as OpenAI sends them.
            let input = match function.get("arguments") {
                Some(Value::String(text)) => {
                    serde_json::from_str::<Value>(text).unwrap_or(Value::Null)
                }
                Some(other) => other.clone(),
                None => Value::Null,
            };
            Some((text_of(call, "id").to_owned(), tool_call(name, &input)))
        })
        .collect()
}

struct SessionRow {
    id: String,
    model: String,
    started: Option<f64>,
    ended: Option<f64>,
    cwd: String,
}

/// One row of `messages`, as much of it as is read.
struct MessageRow {
    role: String,
    content: String,
    tool_calls: String,
    call_id: String,
    ts: Option<f64>,
    summary: bool,
    observed: bool,
    uid: String,
}

/// A session from its row in `sessions` and its rows in `messages`, in
/// order, or none when nothing in it is a turn.
fn session_from_rows(
    session: SessionRow,
    rows: Vec<MessageRow>,
    skipped: &mut usize,
) -> Option<RawSession> {
    let mut turns: Vec<RawTurn> = Vec::new();
    // Where each call is, by the id its result names.
    let mut open: HashMap<String, (usize, usize)> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut last: Option<f64> = None;
    for row in rows {
        if row.summary || row.observed || (!row.uid.is_empty() && !seen.insert(row.uid)) {
            continue;
        }
        let ts = row.ts;
        last = ts.or(last);
        match row.role.as_str() {
            "user" | "assistant" => {
                let calls = calls_of(&row.tool_calls, skipped);
                let said = words(&row.content);
                if said.trim().is_empty() && calls.is_empty() {
                    continue;
                }
                let turn = turns.len();
                let mut tool_calls = Vec::with_capacity(calls.len());
                for (index, (id, call)) in calls.into_iter().enumerate() {
                    if !id.is_empty() {
                        open.insert(id, (turn, index));
                    }
                    tool_calls.push(call);
                }
                turns.push(RawTurn {
                    role: if row.role == "user" {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    text: turn_text(&said),
                    ts,
                    tool_calls,
                });
            }
            "tool" => match open.remove(&row.call_id) {
                Some((turn, index)) => answer(&mut turns[turn].tool_calls[index], &row.content),
                // A result with no call to put it on.
                None if !row.content.trim().is_empty() => turns.push(RawTurn {
                    role: Role::Tool,
                    text: turn_text(&row.content),
                    ts,
                    tool_calls: Vec::new(),
                }),
                None => {}
            },
            // `system` is the prompt, and anything else isn't a turn.
            _ => {}
        }
    }
    if turns.is_empty() {
        return None;
    }
    Some(RawSession {
        client: Client::Hermes,
        id: RawText::new(session.id),
        client_version: RawText::default(),
        models: Some(session.model)
            .filter(|model| !model.is_empty())
            .map(RawText::new)
            .into_iter()
            .collect(),
        project: RawText::new(folder_name(&session.cwd)),
        started_at: session.started,
        ended_at: session.ended.or(last),
        turns,
        source: SourceRef::default(),
    })
}

/// For the fuzzer, which can't make a database: one session from lines of
/// bytes, each a `messages` row as a JSON object (`role`, `content`,
/// `tool_calls`, `tool_call_id`, `timestamp`, `observed`,
/// `_compressed_summary`, `message_uid`). A line that isn't one is skipped,
/// as a row that can't be read is.
#[doc(hidden)]
pub fn rows_from_lines(data: &[u8]) -> Option<RawSession> {
    let mut skipped = 0;
    let rows = data
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(Value::is_object)
        .map(|row| {
            let text = |key: &str| match row.get(key) {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            let flag = |key: &str| {
                row.get(key)
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n != 0.0)
            };
            MessageRow {
                role: text("role"),
                content: text("content"),
                tool_calls: text("tool_calls"),
                call_id: text("tool_call_id"),
                ts: row.get("timestamp").and_then(Value::as_f64),
                summary: flag("_compressed_summary"),
                observed: flag("observed"),
                uid: text("message_uid"),
            }
        })
        .collect();
    let session = SessionRow {
        id: String::new(),
        model: String::new(),
        started: None,
        ended: None,
        cwd: String::new(),
    };
    session_from_rows(session, rows, &mut skipped)
}

fn read_db(path: &Path) -> Result<Parsed, ParseError> {
    let conn = sqlite::open_beside_its_writer(path)?;
    // The first query is where a file that isn't a database says so.
    let tables = sqlite::tables(&conn).map_err(|_| ParseError::NotThisFormat(FORMAT))?;
    if !tables.contains("sessions") || !tables.contains("messages") {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    let session_columns = sqlite::columns(&conn, "sessions")?;
    let message_columns = sqlite::columns(&conn, "messages")?;
    let needed = [
        "session_id",
        "role",
        "content",
        "tool_call_id",
        "tool_calls",
    ];
    // Both tables are read and ordered by `id`, so a file without it is
    // another program's.
    if !session_columns.contains("started_at")
        || !session_columns.contains("id")
        || !message_columns.contains("id")
        || needed.iter().any(|name| !message_columns.contains(*name))
    {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    // Columns a later version added are read where the file has them.
    let or = |have: &HashSet<String>, name: &str, otherwise: &str| {
        if have.contains(name) {
            format!("`{name}`")
        } else {
            otherwise.to_owned()
        }
    };
    let sessions = sqlite::rows(
        &conn,
        &format!(
            "SELECT `id`, {}, `started_at`, {}, {} FROM `sessions` ORDER BY `started_at`, `id`",
            or(&session_columns, "model", "NULL"),
            or(&session_columns, "ended_at", "NULL"),
            or(&session_columns, "cwd", "NULL"),
        ),
        [],
        |row| SessionRow {
            id: sqlite::text(row, 0),
            model: sqlite::text(row, 1),
            started: sqlite::number(row, 2),
            ended: sqlite::number(row, 3),
            cwd: sqlite::text(row, 4),
        },
    )?;
    let messages = format!(
        "SELECT `role`, {}, {}, `tool_call_id`, {}, {}, {}, {} FROM `messages` \
         WHERE `session_id` = ?1 ORDER BY `id`",
        sqlite::bounded("content"),
        sqlite::bounded("tool_calls"),
        or(&message_columns, "timestamp", "NULL"),
        or(&message_columns, "_compressed_summary", "0"),
        or(&message_columns, "observed", "0"),
        or(&message_columns, "message_uid", "NULL"),
    );
    let mut parsed = Parsed::default();
    for session in sessions {
        let rows = sqlite::rows(&conn, &messages, [&session.id], |row| {
            (
                sqlite::text(row, 0),
                sqlite::text(row, 1),
                sqlite::text(row, 2),
                sqlite::text(row, 3),
                sqlite::number(row, 4),
                sqlite::number(row, 5).is_some_and(|n| n != 0.0),
                sqlite::number(row, 6).is_some_and(|n| n != 0.0),
                sqlite::text(row, 7),
            )
        })?;
        let rows = rows
            .into_iter()
            .map(
                |(role, content, tool_calls, call_id, ts, summary, observed, uid)| MessageRow {
                    role,
                    content,
                    tool_calls,
                    call_id,
                    ts,
                    summary,
                    observed,
                    uid,
                },
            )
            .collect();
        parsed
            .sessions
            .extend(session_from_rows(session, rows, &mut parsed.skipped));
    }
    parsed.consumed = std::fs::metadata(path).map_or(0, |m| m.len());
    Ok(parsed)
}

impl Adapter for Hermes {
    fn client(&self) -> Client {
        Client::Hermes
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        if !head.starts_with(sqlite::MAGIC) {
            return 0;
        }
        // The schema is kept as the text that made it.
        let look = head.get(..DETECT_BYTES).unwrap_or(head);
        if MARKERS.iter().all(|marker| contains(look, marker)) {
            if file_name(input.name) == "state.db" {
                90
            } else {
                85
            }
        } else {
            0
        }
    }

    /// Hermes's sessions are a database, which is read where it is kept.
    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if input.bytes.starts_with(sqlite::MAGIC) {
            return Err(ParseError::Unsupported(
                "a Hermes database is read from where Hermes keeps it, and can't be read from an upload yet"
                    .to_owned(),
            ));
        }
        Err(ParseError::NotThisFormat(FORMAT))
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let home = match (env.var("HERMES_HOME"), env.var("LOCALAPPDATA")) {
            (Some(dir), _) => Some(PathBuf::from(dir)),
            (None, Some(local)) if cfg!(windows) => Some(PathBuf::from(local).join("hermes")),
            _ => env.home_join(".hermes"),
        };
        home.into_iter().collect()
    }

    /// The default profile's database, then each named profile's, by name.
    fn files(&self, root: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let own = root.join("state.db");
        if own.is_file() {
            files.push(own);
        }
        let mut profiles: Vec<PathBuf> = std::fs::read_dir(root.join("profiles"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("state.db"))
            .filter(|db| db.is_file())
            .collect();
        profiles.sort();
        files.extend(profiles);
        files
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        read_db(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exposed(text: &RawText) -> String {
        format!("{}", text.len())
    }

    #[test]
    fn a_shell_command_that_exits_non_zero_failed() {
        let mut call = tool_call("terminal", &json!({"command": "cargo test"}));
        assert_eq!(call.kind, ToolKind::Shell);
        answer(
            &mut call,
            r#"{"output": "test result: FAILED", "exit_code": 101, "error": null}"#,
        );
        assert_eq!(call.status, ToolStatus::Error);
        assert_eq!(call.exit_code, Some(101));
        let mut call = tool_call("terminal", &json!({"command": "ls"}));
        answer(
            &mut call,
            r#"{"output": "a\nb", "exit_code": 0, "error": null}"#,
        );
        assert_eq!(call.status, ToolStatus::Ok);
        assert_eq!(call.exit_code, Some(0));
    }

    #[test]
    fn an_error_of_false_is_no_error() {
        let mut call = tool_call("terminal", &json!({"command": "ls"}));
        answer(
            &mut call,
            r#"{"error": false, "output": "ok", "exit_code": 0}"#,
        );
        assert_eq!(call.status, ToolStatus::Ok);
        let mut call = tool_call("read_file", &json!({"path": "/a"}));
        answer(&mut call, r#"{"error": true}"#);
        assert_eq!(call.status, ToolStatus::Error);
    }

    #[test]
    fn a_tool_that_answers_with_an_error_failed() {
        let mut call = tool_call("read_file", &json!({"path": "/nowhere"}));
        assert_eq!(call.kind, ToolKind::Read);
        answer(&mut call, r#"{"error": "File not found: /nowhere"}"#);
        assert_eq!(call.status, ToolStatus::Error);
        // Only a shell has an exit code.
        let mut call = tool_call("write_file", &json!({"path": "/a", "content": "x"}));
        answer(&mut call, r#"{"bytes_written": 1, "exit_code": 3}"#);
        assert_eq!(call.status, ToolStatus::Ok);
        assert_eq!(call.exit_code, None);
        // And a result that isn't JSON is what the tool said.
        let mut call = tool_call("vision_analyze", &json!({"image": "a.png"}));
        answer(&mut call, "a cat on a mat");
        assert_eq!(call.status, ToolStatus::Ok);
        assert_eq!(exposed(&call.output), "14");
    }

    #[test]
    fn a_patch_is_a_replacement_or_a_patch_document() {
        let replace = tool_call(
            "patch",
            &json!({"path": "/a.rs", "old_string": "a", "new_string": "b"}),
        );
        assert_eq!(replace.kind, ToolKind::Edit);
        let file = replace.file.unwrap();
        assert!(file.before.is_some() && file.after.is_some());
        let document = tool_call(
            "patch",
            &json!({"mode": "patch", "patch": "*** Begin Patch\n*** Add File: b.rs\n+fn b() {}\n*** End Patch"}),
        );
        assert_eq!(document.kind, ToolKind::Write);
    }

    #[test]
    fn a_tool_this_doesnt_know_is_kept_by_what_its_name_says() {
        assert_eq!(
            tool_call("execute_code", &json!({"code": "print(1)"})).kind,
            ToolKind::Shell
        );
        assert_eq!(
            tool_call("mcp_omnimem_recall", &json!({"query": "x"})).kind,
            ToolKind::Other
        );
        assert_eq!(
            tool_call("delegate_task", &json!({"goal": "look"})).kind,
            ToolKind::Agent
        );
    }

    #[test]
    fn arguments_are_read_as_text_or_as_they_are() {
        let mut skipped = 0;
        let calls = calls_of(
            r#"[{"id": "c1", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\": \"ls\"}"}},
                {"id": "c2", "function": {"name": "read_file", "arguments": {"path": "/a"}}},
                {"id": "c3", "function": {"arguments": "{}"}}]"#,
            &mut skipped,
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "c1");
        assert_eq!(calls[0].1.kind, ToolKind::Shell);
        assert_eq!(calls[1].1.kind, ToolKind::Read);
        assert_eq!(skipped, 0);
        assert!(calls_of("not json", &mut skipped).is_empty());
        assert_eq!(skipped, 1);
        assert!(calls_of("", &mut skipped).is_empty());
        assert_eq!(skipped, 1);
    }

    #[test]
    fn a_message_with_an_attachment_is_its_words() {
        assert_eq!(
            words(
                r#"[{"type": "text", "text": "look at this"}, {"type": "image_url", "image_url": {"url": "data:..."}}]"#
            ),
            "look at this"
        );
        // A message that only looks like a list is kept as it was written.
        assert_eq!(words("[1, 2, 3] is the answer"), "[1, 2, 3] is the answer");
        assert_eq!(words("[1, 2]"), "[1, 2]");
    }
}
