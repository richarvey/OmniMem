//! Cursor's own store of its chats, `state.vscdb`: read only when a person
//! has asked for it (`DAYDREAM_CURSOR_STORE=on`), since it is the one file
//! here that its owner keeps open and writes to all day.
//!
//! Cursor is closed source and publishes no schema. This reader is built
//! from the source of open-source tools that read the file on real installs
//! (28 of them, most with commits from October and November 2026; the notes
//! and the list are in the adapter's fixture README), and it reads only what
//! several of them agree on. It has NOT yet been checked against a real
//! install. Where a store is laid out in a way none of those sources
//! describes, it is refused, not guessed at.
//!
//! What is read, from the table `cursorDiskKV` and nothing else:
//!
//! - `composerData:<id>`: one conversation. Its title is not read; its
//!   workspace folder, model and sub-agent parent are.
//! - the order of its messages: `fullConversationHeadersOnly` inline, or,
//!   in stores written since mid 2026, the pages
//!   `composerConvHeaders:<id>:000000`, `…:000001` that `headerLog` counts
//! - `bubbleId:<id>:<bubble>`: one message or one tool call. A user bubble
//!   (`type` 1) gives its `text`; an assistant bubble (`type` 2) its `text`
//!   and, from `toolFormerData`, the tool's name, what it was asked
//!   (`params`, else `rawArgs`), whether it worked and, for a terminal
//!   command, its output and exit code
//! - the older form with the messages inline in `conversation`
//!
//! What is never read: `ItemTable` (it holds Cursor's sign-in tokens),
//! `agentKv:` and `composer.content.` rows (file contents and what was sent
//! to the model), checkpoints and diffs, a bubble's attached context, a
//! file read's contents, an edit's new text, thinking, and the keys
//! `blobEncryptionKey` and `conversationState` in a conversation. Values
//! are reduced inside SQLite (`json_extract`), so none of that reaches this
//! program's memory at all.
//!
//! Opening it. Cursor keeps the file open. In WAL mode a reader never makes
//! a writer wait, and the file is read through the write-ahead log Cursor
//! already has. In rollback-journal mode (Cursor 2, or WAL switched off) a
//! reader's lock can make one of Cursor's writes fail, and one report says
//! Cursor then rebuilds the store without its chats; so there the file is
//! opened as immutable, which takes no lock at all, and not while a
//! `-journal` beside it says a write is under way. Nothing is ever created
//! beside the store. A pass reads the most recently changed conversations
//! and no more, by key, so a store of tens of gigabytes costs what those
//! conversations cost.

use std::collections::HashMap;
use std::path::Path;

use omnimem_scrub::RawText;
use rusqlite::Connection;
use serde_json::Value;

use crate::adapter::{ParseError, Parsed};
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::report::kind_from_name;
use crate::sqlite;
use crate::text::{
    compact_json, folder_name, input_text, millis_to_secs, output_text, parse_rfc3339, turn_text,
};

pub(crate) const FORMAT: &str = "Cursor chat store";
/// The store's own name.
pub(crate) const FILE_NAME: &str = "state.vscdb";

/// The newest conversation and message layouts any source describes. A
/// later one is refused: what changed in it is not known.
const MAX_COMPOSER_VERSION: i64 = 18;
const MAX_BUBBLE_VERSION: i64 = 3;
/// The largest store read at all, the most conversations read in one pass
/// (the most recently changed), and the most messages of one conversation.
const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024 * 1024;
const MAX_CONVERSATIONS: usize = 400;
const MAX_BUBBLES: usize = 20_000;
/// The largest value loaded: a conversation's row, and a message's.
const MAX_COMPOSER_BYTES: i64 = 32 * 1024 * 1024;
const MAX_BUBBLE_BYTES: i64 = 8 * 1024 * 1024;
/// A conversation's page of headers holds this many, and no more pages are
/// read than this.
const MAX_HEADER_PAGES: i64 = 256;
/// What a declined call's output starts with, as the other adapters write it.
const DECLINED_MARK: &str = "[declined by the user]\n";

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A field that is JSON in a string in current stores and was an object in
/// older ones: either, as a value. A string that isn't JSON is nothing.
fn decoded(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

/// When a message was written: an ISO time in current stores, and before
/// that a start time in milliseconds (which is sometimes a duration, and
/// then says nothing).
fn bubble_time(bubble: &Value) -> Option<f64> {
    parse_rfc3339(text_of(bubble, "createdAt")).or_else(|| {
        bubble
            .get("timingInfo")
            .and_then(|timing| timing.get("clientStartTime"))
            .and_then(millis_to_secs)
            .filter(|secs| *secs > 946_684_800.0)
    })
}

/// A tool call from a bubble's `toolFormerData`, or nothing when the bubble
/// has no call (a user bubble can carry a stub with only `additionalData`).
fn tool_call(former: &Value) -> Option<RawToolCall> {
    let name = text_of(former, "name");
    if name.is_empty() && text_of(former, "toolCallId").is_empty() {
        return None;
    }
    // What Cursor ran, in its own key names; then what the model asked.
    let params = decoded(former.get("params"));
    let raw_args = decoded(former.get("rawArgs"));
    let arg = |keys: &[&str]| -> Option<String> {
        [&params, &raw_args].into_iter().find_map(|args| {
            keys.iter()
                .find_map(|key| args.get(*key).and_then(Value::as_str))
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        })
    };
    let result = decoded(former.get("result"));
    let terminal = name.starts_with("run_terminal");
    let kind = if terminal {
        ToolKind::Shell
    } else {
        match name {
            "edit_file" | "edit_file_v2" | "search_replace" | "MultiEdit" | "reapply"
            | "apply_patch" | "edit_notebook" | "delete_file" => ToolKind::Edit,
            "write" => ToolKind::Write,
            "task" | "task_v2" => ToolKind::Agent,
            _ => kind_from_name(name),
        }
    };
    let path = arg(&["relativeWorkspacePath", "path", "targetFile", "file_path"]);
    let summary = match kind {
        ToolKind::Shell => arg(&["command"]),
        ToolKind::Edit | ToolKind::Write | ToolKind::Read => path.clone(),
        ToolKind::Agent => arg(&["description"]),
        ToolKind::Search => arg(&["query", "pattern", "globPattern"]),
        _ => None,
    }
    .unwrap_or_default();

    // A terminal command's result: its output, and an exit code that the
    // older key only carries when it isn't 0.
    let exit_code = terminal
        .then(|| {
            result
                .get("exitCodeV2")
                .and_then(Value::as_i64)
                .or_else(|| result.get("exitCode").and_then(Value::as_i64))
        })
        .flatten();
    let declined = result.get("rejected").and_then(Value::as_bool) == Some(true)
        || text_of(former, "userDecision") == "rejected"
        || former
            .get("additionalData")
            .is_some_and(|more| text_of(more, "userDecision") == "rejected")
        || text_of(former, "status") == "rejected";
    let error = decoded(former.get("error"));
    let said_failed = match error.get("modelVisibleErrorMessage") {
        Some(Value::String(message)) if !message.is_empty() => message.as_str(),
        _ => text_of(&error, "clientVisibleErrorMessage"),
    };
    let mut output = String::new();
    if declined {
        output.push_str(DECLINED_MARK);
    }
    // Only a command's output and a failure's own words are kept: a file
    // read's result is the file, and an edit's is the code.
    if terminal {
        output.push_str(text_of(&result, "output"));
    } else if !said_failed.is_empty() {
        output.push_str(said_failed);
    } else if let Some(Value::String(message)) = result.get("error") {
        output.push_str(message);
    }
    let failed = declined
        || exit_code.is_some_and(|code| code != 0)
        || former.get("tool").and_then(Value::as_i64) == Some(0)
        || former
            .get("additionalData")
            .is_some_and(|more| text_of(more, "status") == "error")
        || result.get("error").is_some_and(|e| !e.is_null());
    let status = match text_of(former, "status") {
        "error" | "cancelled" | "aborted" | "rejected" => ToolStatus::Error,
        "completed" if failed => ToolStatus::Error,
        "completed" => ToolStatus::Ok,
        _ if failed => ToolStatus::Error,
        // Still running when the store was read, or a status no source names.
        _ => ToolStatus::Unknown,
    };
    Some(RawToolCall {
        name: RawText::from(name),
        kind,
        input: if summary.is_empty() {
            input_text(&compact_json(&params))
        } else {
            input_text(&summary)
        },
        output: output_text(&output),
        status,
        exit_code,
        // Which file, and no more: the text an edit replaced and left is in
        // other rows, which are never read.
        file: matches!(kind, ToolKind::Edit | ToolKind::Write)
            .then_some(path)
            .flatten()
            .map(|path| RawFileChange {
                path: RawText::new(path),
                before: None,
                after: None,
            }),
    })
}

/// A conversation being put together from its messages.
#[derive(Default)]
struct Builder {
    turns: Vec<RawTurn>,
    models: Vec<String>,
    started: Option<f64>,
    ended: Option<f64>,
}

impl Builder {
    fn model(&mut self, model: &str) {
        if !model.is_empty() && model != "default" && !self.models.iter().any(|m| m == model) {
            self.models.push(model.to_owned());
        }
    }

    /// One message. `Err` when it is laid out in a way no source describes.
    fn bubble(&mut self, bubble: &Value) -> Result<(), ()> {
        if bubble
            .get("_v")
            .and_then(Value::as_i64)
            .is_some_and(|v| v > MAX_BUBBLE_VERSION)
        {
            return Err(());
        }
        let ts = bubble_time(bubble);
        if let Some(ts) = ts {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
        if let Some(info) = bubble.get("modelInfo") {
            self.model(text_of(info, "modelName"));
        }
        let text = text_of(bubble, "text");
        match bubble.get("type").and_then(Value::as_i64) {
            Some(1) => {
                if !text.trim().is_empty() {
                    self.turns.push(RawTurn {
                        role: Role::User,
                        text: turn_text(text),
                        ts,
                        tool_calls: Vec::new(),
                    });
                }
            }
            Some(2) => {
                let call = bubble.get("toolFormerData").and_then(tool_call);
                // A placeholder: the empty slot Cursor leaves after a call,
                // or a thinking block, which isn't read.
                if text.trim().is_empty() && call.is_none() {
                    return Ok(());
                }
                // A call follows the words it came with, in one turn.
                match (call, self.turns.last_mut()) {
                    (Some(call), Some(last))
                        if last.role == Role::Assistant
                            && text.trim().is_empty()
                            && last.tool_calls.len() < 64 =>
                    {
                        last.tool_calls.push(call);
                    }
                    (call, _) => self.turns.push(RawTurn {
                        role: Role::Assistant,
                        text: turn_text(text),
                        ts,
                        tool_calls: call.into_iter().collect(),
                    }),
                }
            }
            // Neither a person nor the assistant: nothing any source names.
            _ => {}
        }
        Ok(())
    }
}

/// What a conversation's own row says of it, taken out of the row by SQLite
/// so that the rest of the row is never loaded.
const COMPOSER_FIELDS: &str = "json_object(
    '_v', json_extract(value, '$._v'),
    'headers', json_extract(value, '$.fullConversationHeadersOnly'),
    'headerLog', json_extract(value, '$.headerLog'),
    'inline', json_type(value, '$.conversation'),
    'model', json_extract(value, '$.modelConfig.modelName'),
    'folder', coalesce(
        json_extract(value, '$.workspaceIdentifier.uri.fsPath'),
        json_extract(value, '$.workspaceIdentifier.uri.path'),
        json_extract(value, '$.workspaceIdentifier.uri'),
        json_extract(value, '$.trackedGitRepos[0].repoPath')),
    'parent', json_extract(value, '$.subagentInfo.parentComposerId'))";

/// What is taken of a message: who, what was said, when, with which model,
/// and its tool call. Nothing of its attached context.
const BUBBLE_FIELDS: &str = "json_object(
    '_v', json_extract(value, '$._v'),
    'type', json_extract(value, '$.type'),
    'text', json_extract(value, '$.text'),
    'createdAt', json_extract(value, '$.createdAt'),
    'timingInfo', json_object('clientStartTime', json_extract(value, '$.timingInfo.clientStartTime')),
    'modelInfo', json_object('modelName', json_extract(value, '$.modelInfo.modelName')),
    'toolFormerData', json_extract(value, '$.toolFormerData'))";

/// One row by its key, its value as text: the column is declared a blob and
/// SQLite's JSON functions read a blob as its own binary form of JSON, which
/// these are not.
const ROW: &str = "SELECT CAST(value AS TEXT) AS value FROM cursorDiskKV WHERE key = ?1";

/// An id that could be a conversation's: Cursor's are UUIDs. A key's middle
/// part is sometimes a tool call's id instead, with a newline in it.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The bubble ids of a conversation, in order, from whichever form its
/// headers are in. `None` when the layout is one no source describes, or a
/// page that should be there isn't.
fn headers(
    conn: &Connection,
    id: &str,
    composer: &Value,
) -> Result<Option<Vec<String>>, ParseError> {
    let ids = |list: &[Value]| -> Vec<String> {
        list.iter()
            .map(|header| text_of(header, "bubbleId").to_owned())
            .filter(|bubble| !bubble.is_empty())
            .collect()
    };
    if let Some(Value::Array(inline)) = composer.get("headers")
        && !inline.is_empty()
    {
        return Ok(Some(ids(inline)));
    }
    let log = composer.get("headerLog").filter(|log| log.is_object());
    let count = log
        .and_then(|log| log.get("count"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if count == 0 {
        // No messages listed, in either form: a chat nobody has typed in.
        return Ok(Some(Vec::new()));
    }
    let pages = log
        .and_then(|log| log.get("chunkCount"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if !(1..=MAX_HEADER_PAGES).contains(&pages) {
        return Ok(None);
    }
    let mut all = Vec::new();
    for page in 0..pages {
        let key = format!("composerConvHeaders:{id}:{page:06}");
        let found = sqlite::rows(
            conn,
            &format!(
                "SELECT CASE WHEN json_valid(value) THEN value END FROM ({ROW}) WHERE length(value) <= {MAX_COMPOSER_BYTES}"
            ),
            [&key],
            |row| sqlite::text(row, 0),
        )?;
        match found
            .first()
            .map(|text| serde_json::from_str::<Value>(text))
        {
            Some(Ok(Value::Array(list))) => all.extend(ids(&list)),
            // A page the log counts and the store doesn't have.
            _ => return Ok(None),
        }
    }
    Ok(Some(all))
}

/// A conversation from its messages given as JSON, a line each: the part
/// of reading a store that parses what Cursor wrote, for the fuzzer, which
/// can't make a database.
pub fn from_lines(bytes: &[u8]) -> Option<RawSession> {
    let mut builder = Builder::default();
    for line in &crate::jsonl::read(bytes, true).lines {
        builder.bubble(&line.value).ok()?;
    }
    (!builder.turns.is_empty()).then(|| RawSession {
        client: Client::Cursor,
        id: RawText::from("fuzz"),
        client_version: RawText::default(),
        models: builder.models.into_iter().map(RawText::new).collect(),
        project: RawText::default(),
        started_at: builder.started,
        ended_at: builder.ended,
        turns: builder.turns,
        source: SourceRef::default(),
    })
}

/// Read the store at `path`: the conversations most recently changed.
pub(crate) fn read(path: &Path) -> Result<Parsed, ParseError> {
    let size = std::fs::metadata(path)
        .map_err(|_| ParseError::Unreadable)?
        .len();
    if size > MAX_STORE_BYTES {
        return Err(ParseError::TooLarge(size));
    }
    let conn = sqlite::open_beside_its_writer(path)?;
    let tables = sqlite::tables(&conn).map_err(|_| ParseError::NotThisFormat(FORMAT))?;
    if !tables.contains("cursorDiskKV") {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    let columns = sqlite::columns(&conn, "cursorDiskKV")?;
    if !columns.contains("key") || !columns.contains("value") {
        return Err(ParseError::NotThisFormat(FORMAT));
    }

    // Every conversation's id and when it last changed, by the key index:
    // the rows are parsed where they are and only two numbers come back.
    let listed = sqlite::rows(
        &conn,
        "SELECT substr(key, 14),
                CASE WHEN json_valid(value) THEN json_extract(value, '$.lastUpdatedAt') END,
                length(value)
         FROM (SELECT key, CAST(value AS TEXT) AS value FROM cursorDiskKV
               WHERE key >= 'composerData:' AND key < 'composerData;' AND value IS NOT NULL)",
        [],
        |row| {
            (
                sqlite::text(row, 0),
                sqlite::number(row, 1).unwrap_or(0.0),
                sqlite::number(row, 2).unwrap_or(0.0),
            )
        },
    )?;
    let mut parsed = Parsed::default();
    let mut recent: Vec<(String, f64)> = listed
        .into_iter()
        .filter(|(id, _, length)| {
            // A draft nobody sent, a key that isn't a conversation's, or a
            // row too large to be one.
            let ours = is_id(id) && id != "empty-state-draft";
            if ours && *length > MAX_COMPOSER_BYTES as f64 {
                parsed.skipped += 1;
            }
            ours && *length <= MAX_COMPOSER_BYTES as f64
        })
        .map(|(id, changed, _)| (id, changed))
        .collect();
    recent.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    recent.truncate(MAX_CONVERSATIONS);
    // In a fixed order, so a pass over the same store is the same each time.
    recent.sort_by(|a, b| a.0.cmp(&b.0));

    let composer_sql =
        format!("SELECT CASE WHEN json_valid(value) THEN {COMPOSER_FIELDS} END FROM ({ROW})");
    let bubble_sql = format!(
        "SELECT CASE WHEN length(value) <= {MAX_BUBBLE_BYTES} AND json_valid(value) THEN {BUBBLE_FIELDS} END
         FROM ({ROW})"
    );
    let inline_sql = format!(
        "SELECT CASE WHEN json_valid(value) THEN {} END FROM ({ROW})",
        "json_extract(value, '$.conversation')"
    );
    // How many conversations had something in them, and how many of those
    // were in a layout nothing describes.
    let (mut with_content, mut unknown) = (0usize, 0usize);
    let mut parents: HashMap<String, String> = HashMap::new();
    for (id, _) in &recent {
        let key = format!("composerData:{id}");
        let Some(Ok(composer)) =
            sqlite::rows(&conn, &composer_sql, [&key], |row| sqlite::text(row, 0))?
                .first()
                .map(|text| serde_json::from_str::<Value>(text))
        else {
            parsed.skipped += 1;
            continue;
        };
        let too_new = composer
            .get("_v")
            .and_then(Value::as_i64)
            .is_some_and(|v| v > MAX_COMPOSER_VERSION);
        let mut builder = Builder::default();
        builder.model(text_of(&composer, "model"));
        let listed = if too_new {
            None
        } else {
            headers(&conn, id, &composer)?
        };
        let known = match listed {
            Some(bubbles) if !bubbles.is_empty() => {
                with_content += 1;
                let mut known = bubbles.len() <= MAX_BUBBLES;
                for bubble in bubbles.iter().take(MAX_BUBBLES) {
                    let key = format!("bubbleId:{id}:{bubble}");
                    let found =
                        sqlite::rows(&conn, &bubble_sql, [&key], |row| sqlite::text(row, 0))?;
                    // A header whose message is gone (a fork lists its
                    // parent's) or too large to load: passed over.
                    let Some(Ok(value)) = found
                        .first()
                        .map(|text| serde_json::from_str::<Value>(text))
                    else {
                        continue;
                    };
                    if builder.bubble(&value).is_err() {
                        known = false;
                        break;
                    }
                }
                known
            }
            // The older form: the messages are in the conversation's own row.
            Some(_) if text_of(&composer, "inline") == "array" => {
                let inline = sqlite::rows(&conn, &inline_sql, [&key], |row| sqlite::text(row, 0))?;
                match inline
                    .first()
                    .map(|text| serde_json::from_str::<Value>(text))
                {
                    Some(Ok(Value::Array(bubbles))) if !bubbles.is_empty() => {
                        with_content += 1;
                        bubbles
                            .iter()
                            .take(MAX_BUBBLES)
                            .all(|bubble| builder.bubble(bubble).is_ok())
                    }
                    _ => true,
                }
            }
            // Nothing in it yet.
            Some(_) => true,
            None => {
                with_content += 1;
                false
            }
        };
        if !known {
            unknown += 1;
            parsed.skipped += 1;
            continue;
        }
        if builder.turns.is_empty() {
            continue;
        }
        let parent = text_of(&composer, "parent");
        if is_id(parent) {
            parents.insert(id.clone(), parent.to_owned());
        }
        // A sub-agent's chat is a session of its own under its parent's
        // id, as its transcript is.
        let session_id = match parents.get(id) {
            Some(parent) => format!("{parent}/agent-{id}"),
            None => id.clone(),
        };
        let folder = text_of(&composer, "folder");
        let folder = folder.strip_prefix("file://").unwrap_or(folder);
        parsed.sessions.push(RawSession {
            client: Client::Cursor,
            id: RawText::new(session_id),
            // The store doesn't say which Cursor wrote a conversation.
            client_version: RawText::default(),
            models: builder.models.into_iter().map(RawText::new).collect(),
            project: RawText::new(folder_name(folder)),
            started_at: builder.started,
            ended_at: builder.ended,
            turns: builder.turns,
            source: SourceRef::default(),
        });
    }
    // Conversations there, and not one of them in a layout that is known:
    // a Cursor newer than anything this was built from.
    if with_content > 0 && unknown == with_content {
        return Err(ParseError::Unsupported(
            "this Cursor keeps its chats in a layout OmniMem doesn't know yet, so none were read"
                .to_owned(),
        ));
    }
    parsed.consumed = size;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn former(name: &str, status: &str, params: Value, result: Value) -> Value {
        json!({"name": name, "toolCallId": "call_1", "tool": 15, "status": status,
               "rawArgs": "", "params": params.to_string(), "result": result.to_string()})
    }

    #[test]
    fn a_command_that_ran_and_failed_is_a_failure_whatever_its_status() {
        // `completed` says the tool ran, not that the command worked.
        let failed = tool_call(&former(
            "run_terminal_command_v2",
            "completed",
            json!({"command": "cargo test"}),
            json!({"output": "1 failed", "exitCodeV2": 101}),
        ))
        .unwrap();
        assert_eq!(failed.kind, ToolKind::Shell);
        assert_eq!(
            (failed.status, failed.exit_code),
            (ToolStatus::Error, Some(101))
        );
        // The older key is only written when the code isn't 0.
        let old = tool_call(&former(
            "run_terminal_cmd",
            "completed",
            json!({"command": "ls"}),
            json!({"output": "a b"}),
        ))
        .unwrap();
        assert_eq!((old.status, old.exit_code), (ToolStatus::Ok, None));
        let passed = tool_call(&former(
            "run_terminal_command_v2",
            "completed",
            json!({"command": "cargo test"}),
            json!({"output": "ok", "exitCodeV2": 0}),
        ))
        .unwrap();
        assert_eq!((passed.status, passed.exit_code), (ToolStatus::Ok, Some(0)));
    }

    #[test]
    fn every_way_a_call_is_marked_as_not_having_worked_is_read() {
        let status = |former: Value| tool_call(&former).unwrap().status;
        assert_eq!(
            status(former("grep", "error", json!({}), Value::Null)),
            ToolStatus::Error
        );
        assert_eq!(
            status(former("grep", "cancelled", json!({}), Value::Null)),
            ToolStatus::Error
        );
        // Declined by the person, in each place that says so.
        assert_eq!(
            status(former(
                "run_terminal_command_v2",
                "completed",
                json!({"command": "rm x"}),
                json!({"rejected": true})
            )),
            ToolStatus::Error
        );
        let mut decided = former("edit_file_v2", "completed", json!({}), json!({}));
        decided["userDecision"] = json!("rejected");
        assert_eq!(status(decided), ToolStatus::Error);
        // A tool's own error on a call that "completed".
        assert_eq!(
            status(former(
                "ripgrep",
                "completed",
                json!({}),
                json!({"error": "bad pattern"})
            )),
            ToolStatus::Error
        );
        // Still running when the store was read.
        assert_eq!(
            status(former("grep", "loading", json!({}), Value::Null)),
            ToolStatus::Unknown
        );
        // A user bubble's stub is not a call at all.
        assert!(tool_call(&json!({"additionalData": {}})).is_none());
    }

    #[test]
    fn a_files_contents_are_never_what_is_kept_of_a_call() {
        // A read's result is the file, an edit's parameters are the code:
        // the path is kept, and nothing of either.
        let read = tool_call(&former(
            "read_file_v2",
            "completed",
            json!({"targetFile": "/w/.env"}),
            json!({"contents": "DB_PASSWORD=hunter2hunter2"}),
        ))
        .unwrap();
        assert_eq!(read.kind, ToolKind::Read);
        assert_eq!(read.output.len(), 0);
        let edit = tool_call(&former(
            "edit_file_v2",
            "completed",
            json!({"relativeWorkspacePath": "/w/src/a.rs", "streamingContent": "fn secret() {}"}),
            json!({"afterContentId": "composer.content.abc"}),
        ))
        .unwrap();
        assert_eq!(edit.kind, ToolKind::Edit);
        let file = edit.file.unwrap();
        assert!(file.before.is_none() && file.after.is_none());
        assert_eq!(edit.output.len(), 0);
        // Arguments as an object, as older stores have them, read the same.
        let object = tool_call(&json!({"name": "run_terminal_cmd", "status": "completed",
            "rawArgs": {"command": "make"}, "result": {"output": "done"}}))
        .unwrap();
        assert_eq!(object.kind, ToolKind::Shell);
    }

    #[test]
    fn only_an_id_is_an_id() {
        assert!(is_id("7c1d9e42-5b3a-4f0e-9a61-2d8c4e6f1b07"));
        for not in [
            "",
            "task-call_x\nfc_y",
            "a:b",
            "a/b",
            "../x",
            &"a".repeat(65),
        ] {
            assert!(!is_id(not), "{not:?}");
        }
    }
}
