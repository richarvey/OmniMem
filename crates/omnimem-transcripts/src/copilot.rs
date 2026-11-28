//! GitHub Copilot in VS Code: the chat sessions VS Code keeps under its user
//! data folder, `User/workspaceStorage/<workspace id>/chatSessions/` for a
//! folder or workspace and `User/globalStorage/emptyWindowChatSessions/` for
//! a window with none, in Stable (`Code`) and Insiders (`Code - Insiders`).
//!
//! Built from VS Code's source, `microsoft/vscode` at `464464d0` (1.148, with
//! the Copilot extension in the same tree at 0.76.0). It has NOT yet been
//! checked against a file a real install wrote: the fixtures are built from
//! the types in source. The store is VS Code's own, so another participant's
//! chats are in it too, and a fork that kept the layout writes the same
//! files under its own name.
//!
//! Three containers, one object inside (`ISerializableChatData`, versions 1
//! to 3):
//!
//! - `<session id>.json`, the whole object: before 1.109, and still for a
//!   session handed between windows
//! - `<session id>.jsonl`, a mutation log: its first line is the object and
//!   each later line sets a property, deletes one, or pushes onto (and may
//!   first cut short) an array. It is replayed as `ObjectMutationLog#read`
//!   does. A line that can't be applied ends the replay there, where VS Code
//!   would drop the session. The file is replaced whole from time to time, so
//!   it is read from its start every time and never carried on from an offset
//! - what "Chat: Export Chat…" writes: the requests alone, with no session
//!   id, for which one is made from a hash of the file
//!
//! Beside a `.jsonl` a `.json` of the same name is a stale copy and is left.
//! The project is the folder named in `workspace.json`, beside
//! `chatSessions`; an upload has only the session's own `workingDirectory`
//! or a terminal's folder to go by.
//!
//! A request is the person's message and the whole response, whose parts
//! are in the order they streamed: Markdown fragments, tool invocations and
//! a couple of dozen kinds of furniture. A fragment after a tool call starts
//! a new turn. A tool invocation holds the call and how it ended; a terminal
//! command's exit code is `toolSpecificData.terminalCommandState.exitCode`,
//! and a non-zero exit sets no error flag of its own. What a tool was asked
//! is in `result.metadata.toolCallRounds`, which is the Copilot extension's
//! own record: without it (another participant, a turn cancelled early) a
//! call has only its display line. Not read as turns: `thinking`, progress
//! and warning parts, and a request marked as not typed by the person.
//!
//! VS Code's version isn't stored: `client_version` is the Copilot Chat
//! extension's, from the participant a request was sent to. Not confirmed
//! anywhere but in source: the product folder names (they are convention,
//! not in the tree), whether a terminal's saved output carries escape
//! sequences, and Copilot's tool ids and argument names for anything this
//! doesn't recognise, which is kept as `other` with its arguments.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::{Map, Value};

use crate::adapter::{
    Adapter, Confidence, Env, Input, ParseError, Parsed, files_under, read_file, sha256_hex,
};
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::text::{
    compact_json, contains, file_name, input_text, millis_to_secs, output_text, turn_text,
};

pub struct Copilot;

const FORMAT: &str = "VS Code chat session";
const DECLINED_MARK: &str = "[declined by the user]\n";
const INTERRUPTED_MARK: &str = "[interrupted]\n";
/// The most `workspace.json` may be: it holds one URI.
const MAX_WORKSPACE_JSON: u64 = 1024 * 1024;

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

/// Text that may be a string or a Markdown string, `{"value": …}`.
fn markdown(value: Option<&Value>) -> &str {
    match value {
        Some(Value::String(text)) => text,
        Some(other) => text_of(other, "value"),
        None => "",
    }
}

/// A mutation log's entry couldn't be applied: the log is broken from there.
struct Broken;

/// The longest path a mutation may name. With the parser's own limit on how
/// deep one line's value goes, this bounds how deep the replayed object is.
const MAX_PATH_SEGMENTS: usize = 32;

/// The object or array a path's last segment is in. String segments index
/// objects and number segments arrays, as in the log's writer.
fn walk<'a>(state: &'a mut Value, path: &[Value]) -> Result<&'a mut Value, Broken> {
    let mut at = state;
    for segment in path {
        at = match (at, segment) {
            (Value::Object(map), Value::String(key)) => map.get_mut(key),
            (Value::Array(items), Value::Number(index)) => index
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| items.get_mut(i)),
            _ => None,
        }
        .ok_or(Broken)?;
    }
    Ok(at)
}

/// Set (`Some`) or unset (`None`) the property a path names.
fn set(state: &mut Value, path: &[Value], value: Option<Value>) -> Result<(), Broken> {
    let Some((last, parents)) = path.split_last() else {
        return Ok(());
    };
    match (walk(state, parents)?, last) {
        (Value::Object(map), Value::String(key)) => {
            match value {
                Some(value) => {
                    map.insert(key.clone(), value);
                }
                None => {
                    map.shift_remove(key);
                }
            }
            Ok(())
        }
        (Value::Array(items), Value::Number(index)) => {
            let index = index
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .ok_or(Broken)?;
            let value = value.unwrap_or(Value::Null);
            // One past the end is a push. Further than that the writer never
            // goes, and it isn't followed there.
            match index.cmp(&items.len()) {
                std::cmp::Ordering::Less => {
                    if let Some(slot) = items.get_mut(index) {
                        *slot = value;
                    }
                }
                std::cmp::Ordering::Equal => items.push(value),
                std::cmp::Ordering::Greater => return Err(Broken),
            }
            Ok(())
        }
        _ => Err(Broken),
    }
}

/// One entry of a mutation log, as `ObjectMutationLog#read` applies it.
fn apply(state: &mut Option<Value>, mut entry: Value) -> Result<(), Broken> {
    let kind = entry.get("kind").and_then(Value::as_u64).ok_or(Broken)?;
    let value = entry.get_mut("v").map(Value::take);
    // Initial: the whole object, on any line.
    if kind == 0 {
        *state = Some(value.ok_or(Broken)?);
        return Ok(());
    }
    let state = state.as_mut().ok_or(Broken)?;
    let path = match entry.get("k") {
        // The writer's paths are a handful of segments. A long one could
        // hang each line's value off the last one's, and build an object
        // deeper than can be walked or dropped without running out of stack.
        Some(Value::Array(path)) if path.len() <= MAX_PATH_SEGMENTS => path.as_slice(),
        _ => return Err(Broken),
    };
    match kind {
        // Set. With no `v` the property became undefined, which JSON has
        // no way to say but leaving it out.
        1 => set(state, path, value),
        // Delete.
        3 => set(state, path, None),
        // Push: cut the array to `i` when there is one, then append `v`.
        // An array that isn't there yet is made.
        2 => {
            let Some((last, parents)) = path.split_last() else {
                return Err(Broken);
            };
            let parent = walk(state, parents)?;
            let slot = match (parent, last) {
                (Value::Object(map), Value::String(key)) => {
                    map.entry(key.clone()).or_insert(Value::Null)
                }
                (Value::Array(items), Value::Number(index)) => index
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| items.get_mut(i))
                    .ok_or(Broken)?,
                _ => return Err(Broken),
            };
            if slot.is_null() {
                *slot = Value::Array(Vec::new());
            }
            let Value::Array(items) = slot else {
                return Err(Broken);
            };
            if let Some(keep) = entry
                .get("i")
                .and_then(Value::as_u64)
                .and_then(|i| usize::try_from(i).ok())
            {
                items.truncate(keep);
            }
            if let Some(Value::Array(more)) = value {
                items.extend(more);
            }
            Ok(())
        }
        _ => Err(Broken),
    }
}

/// Replay a mutation log. Returns the object it builds, if it has a first
/// entry, and how many lines were left unread: the log stops at the first
/// line that isn't JSON or can't be applied.
fn replay(bytes: &[u8], settled: bool) -> (Option<Value>, usize) {
    let mut state = None;
    let mut lines = bytes.split_inclusive(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
        // A last line with no newline is still being written.
        if !settled && !line.ends_with(b"\n") {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let applied = serde_json::from_slice::<Value>(line)
            .map_err(|_| Broken)
            .and_then(|entry| apply(&mut state, entry));
        if applied.is_err() {
            let rest = lines
                .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
                .count();
            return (state, rest + 1);
        }
    }
    (state, 0)
}

/// The last part of a URI's path, decoded: the folder a `workspace.json`
/// names, or the workspace file without its `.code-workspace`.
fn uri_name(uri: &str) -> String {
    let path = match uri.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None => uri,
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let last = path
        .trim_end_matches('/')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    let mut bytes = Vec::with_capacity(last.len());
    let mut rest = last.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let hex = after
            .get(..2)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (byte, hex) {
            (b'%', Some(decoded)) => {
                bytes.push(decoded);
                rest = after.get(2..).unwrap_or_default();
            }
            _ => {
                bytes.push(byte);
                rest = after;
            }
        }
    }
    let name = String::from_utf8_lossy(&bytes);
    name.strip_suffix(".code-workspace")
        .unwrap_or(&name)
        .to_owned()
}

/// A URI as VS Code serialises one (`{"scheme", "path", …}`), or as text.
fn uri_path(uri: &Value) -> &str {
    match uri {
        Value::String(text) => text,
        other => match text_of(other, "path") {
            "" => text_of(other, "fsPath"),
            path => path,
        },
    }
}

/// What the model asked a tool for, by tool call id, from the Copilot
/// extension's own record of its rounds.
fn asked(request: &Value) -> HashMap<&str, Value> {
    let mut calls = HashMap::new();
    let rounds = request
        .get("result")
        .and_then(|r| r.get("metadata"))
        .and_then(|m| m.get("toolCallRounds"))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for round in rounds {
        for call in round
            .get("toolCalls")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let id = text_of(call, "id");
            // The arguments are JSON in a string.
            if !id.is_empty()
                && let Ok(arguments) = serde_json::from_str::<Value>(text_of(call, "arguments"))
            {
                calls.insert(id, arguments);
            }
        }
    }
    calls
}

/// The first resource a tool's summary names, as a path.
fn summary_path(summary: &Value) -> &str {
    summary
        .get("resources")
        .and_then(Value::as_array)
        .and_then(|all| all.first())
        .and_then(|resource| resource.get("uri"))
        .map_or("", uri_path)
}

/// A tool invocation part: the call, and how it ended.
fn tool_call(part: &Value, asked: &HashMap<&str, Value>) -> RawToolCall {
    let null = Value::Null;
    let name = text_of(part, "toolId");
    let data = part.get("toolSpecificData").unwrap_or(&null);
    let summary = part.get("summary").unwrap_or(&null);
    let details = part.get("resultDetails").unwrap_or(&null);
    let arguments = asked.get(text_of(part, "toolCallId")).unwrap_or(&null);
    let field = |keys: &[&str]| {
        keys.iter()
            .map(|key| text_of(arguments, key))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned()
    };
    let at = |before: Option<&str>, after: Option<&str>| {
        Some(RawFileChange {
            path: RawText::from(text_of(arguments, "filePath")),
            before: before.map(RawText::from),
            after: after.map(RawText::from),
        })
    };
    let terminal = text_of(data, "kind") == "terminal";
    let (mut kind, mut summary_text, mut file) = match name {
        _ if terminal => {
            // The command that ran: the person's edit of it, else the
            // tool's, else what the model asked for. Older data has only
            // `command`.
            let line = data.get("commandLine").unwrap_or(&null);
            let command = ["userEdited", "toolEdited", "original"]
                .iter()
                .map(|key| text_of(line, key))
                .chain([text_of(data, "command")])
                .find(|text| !text.is_empty())
                .unwrap_or_default();
            (ToolKind::Shell, command.to_owned(), None)
        }
        "run_in_terminal" => (ToolKind::Shell, field(&["command"]), None),
        "copilot_readFile"
        | "copilot_viewImage"
        | "copilot_getNotebookSummary"
        | "copilot_readNotebookCellOutput" => (ToolKind::Read, field(&["filePath"]), None),
        "copilot_replaceString" => (
            ToolKind::Edit,
            field(&["filePath"]),
            at(
                Some(text_of(arguments, "oldString")),
                Some(text_of(arguments, "newString")),
            ),
        ),
        "copilot_insertEdit" | "copilot_editNotebook" => {
            (ToolKind::Edit, field(&["filePath"]), at(None, None))
        }
        "copilot_multiReplaceString" => {
            let all = arguments
                .get("replacements")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let first = all.first().unwrap_or(&null);
            // One file's change is said only when there is one change.
            let single = all.len() == 1;
            (
                ToolKind::Edit,
                text_of(first, "filePath").to_owned(),
                Some(RawFileChange {
                    path: RawText::from(text_of(first, "filePath")),
                    before: single.then(|| RawText::from(text_of(first, "oldString"))),
                    after: single.then(|| RawText::from(text_of(first, "newString"))),
                }),
            )
        }
        "copilot_applyPatch" => (ToolKind::Edit, field(&["explanation"]), None),
        "copilot_createFile" => (
            ToolKind::Write,
            field(&["filePath"]),
            at(None, Some(text_of(arguments, "content"))),
        ),
        "copilot_findFiles"
        | "copilot_findTextInFiles"
        | "copilot_searchCodebase"
        | "copilot_githubRepo"
        | "copilot_githubTextSearch" => (ToolKind::Search, field(&["query"]), None),
        "copilot_searchWorkspaceSymbols" => (ToolKind::Search, field(&["symbolName"]), None),
        "copilot_listDirectory" => (ToolKind::Search, field(&["path"]), None),
        "copilot_fetchWebPage" => {
            let urls = arguments
                .get("urls")
                .and_then(Value::as_array)
                .map(|urls| {
                    let urls: Vec<&str> = urls.iter().filter_map(Value::as_str).collect();
                    urls.join("\n")
                })
                .unwrap_or_default();
            (ToolKind::Fetch, urls, None)
        }
        "runSubagent" | "execution_subagent" | "search_subagent" | "explore_subagent" => (
            ToolKind::Agent,
            field(&["description", "query", "prompt"]),
            None,
        ),
        _ => (ToolKind::Other, String::new(), None),
    };
    // A tool this doesn't know by name, or whose arguments weren't kept:
    // VS Code's own summary of the call says what kind of thing it did.
    if kind == ToolKind::Other || summary_text.is_empty() {
        let path = summary_path(summary);
        let from_summary = match text_of(summary, "kind") {
            "read" => Some((ToolKind::Read, path.to_owned())),
            "edit" => Some((ToolKind::Edit, path.to_owned())),
            "list" => Some((ToolKind::Search, path.to_owned())),
            "search" => Some((
                ToolKind::Search,
                summary
                    .get("queries")
                    .and_then(Value::as_array)
                    .map(|all| {
                        let all: Vec<&str> = all.iter().filter_map(Value::as_str).collect();
                        all.join("\n")
                    })
                    .unwrap_or_default(),
            )),
            "command" => Some((ToolKind::Shell, String::new())),
            _ => None,
        };
        if let Some((summary_kind, text)) = from_summary {
            if kind == ToolKind::Other {
                kind = summary_kind;
            }
            if summary_text.is_empty() {
                summary_text = text;
            }
            if kind == ToolKind::Edit && file.is_none() && !path.is_empty() {
                file = Some(RawFileChange {
                    path: RawText::from(path),
                    before: None,
                    after: None,
                });
            }
        }
    }
    // Failing those: the arguments whole, the input an MCP or extension
    // tool showed, or the line the person saw while it ran.
    if summary_text.is_empty() {
        summary_text = match (arguments, text_of(details, "input")) {
            (Value::Null, "") => match data.get("rawInput") {
                Some(raw) if !raw.is_null() => compact_json(raw),
                _ => markdown(part.get("invocationMessage")).to_owned(),
            },
            (Value::Null, shown) => shown.to_owned(),
            (arguments, _) => compact_json(arguments),
        };
    }

    let exit_code = data
        .get("terminalCommandState")
        .and_then(|state| state.get("exitCode"))
        .and_then(Value::as_i64)
        .filter(|_| terminal);
    // The output: a terminal's saved text, else what the tool showed.
    let shown = details
        .get("output")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter(|item| flag(item, "isText"))
        .map(|item| text_of(item, "value"))
        .collect::<Vec<_>>()
        .join("\n");
    let saved = data
        .get("terminalCommandOutput")
        .map_or("", |output| text_of(output, "text"));
    let error = part
        .get("resultError")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut output = String::new();
    // Whether it was let run: `false` and `{type: 0}` are a refusal, and
    // `{type: 5}` a skip.
    let confirmed = part.get("isConfirmed").unwrap_or(&null);
    let verdict = confirmed.get("type").and_then(Value::as_u64);
    let refused = confirmed.as_bool() == Some(false) || matches!(verdict, Some(0 | 5));
    let status = if text_of(summary, "kind") == "incomplete" {
        // Still running, or waiting to be allowed, when this was saved.
        ToolStatus::Unknown
    } else if refused || matches!(text_of(summary, "kind"), "denied" | "skipped") {
        // By the person, unless it says a hook or a risk check did it.
        if matches!(text_of(confirmed, "source"), "" | "user") {
            output.push_str(DECLINED_MARK);
        }
        ToolStatus::Error
    } else if exit_code == Some(-1) {
        // What VS Code writes when a command is cancelled before it ends.
        output.push_str(INTERRUPTED_MARK);
        ToolStatus::Error
    } else if exit_code.is_some_and(|code| code != 0)
        || part
            .get("resultError")
            .is_some_and(|e| e.is_string() || e.as_bool() == Some(true))
        || flag(details, "isError")
        || text_of(summary, "kind") == "failed"
    {
        ToolStatus::Error
    } else {
        ToolStatus::Ok
    };
    for text in [error, if saved.is_empty() { &shown } else { saved }] {
        if !text.is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(text);
        }
    }
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: input_text(&summary_text),
        output: output_text(&output),
        status,
        exit_code,
        file,
    }
}

/// An assistant turn being put together from a response's parts.
#[derive(Default)]
struct Open {
    text: String,
    calls: Vec<RawToolCall>,
    ts: Option<f64>,
}

impl Open {
    fn flush(&mut self, turns: &mut Vec<RawTurn>) {
        let open = std::mem::take(self);
        if open.text.trim().is_empty() && open.calls.is_empty() {
            return;
        }
        turns.push(RawTurn {
            role: Role::Assistant,
            text: turn_text(open.text.trim()),
            ts: open.ts,
            tool_calls: open.calls,
        });
    }

    fn say(&mut self, text: &str, clock: Option<f64>, turns: &mut Vec<RawTurn>) {
        // Words after a call are the model's next step.
        if !self.calls.is_empty() {
            self.flush(turns);
        }
        if self.text.is_empty() {
            self.ts = clock;
        }
        self.text.push_str(text);
    }
}

/// A session from the object every container holds. `fallback_id` is for
/// one with no id of its own.
fn session(state: &Value, fallback_id: &str) -> Option<RawSession> {
    let requests = state.get("requests").and_then(Value::as_array)?;
    let mut turns = Vec::new();
    let mut models: Vec<String> = Vec::new();
    let mut version = "";
    let mut folder = uri_name(text_of(state, "workingDirectory"));
    let mut started = state.get("creationDate").and_then(millis_to_secs);
    let mut ended: Option<f64> = None;
    let mut seen = |ts: Option<f64>, started: &mut Option<f64>| {
        if let Some(ts) = ts {
            ended = Some(ended.map_or(ts, |e: f64| e.max(ts)));
            if started.is_none() {
                *started = Some(ts);
            }
        }
    };
    for request in requests {
        let sent = request.get("timestamp").and_then(millis_to_secs);
        seen(sent, &mut started);
        seen(
            request
                .get("modelState")
                .and_then(|state| state.get("completedAt"))
                .and_then(millis_to_secs),
            &mut started,
        );
        // `vendor/id`, or `vendor/group/id`: the id is the model.
        let model = text_of(request, "modelId")
            .rsplit('/')
            .next()
            .unwrap_or_default();
        if !model.is_empty() && !models.iter().any(|m| m == model) {
            models.push(model.to_owned());
        }
        if version.is_empty() {
            version = request
                .get("agent")
                .map_or("", |a| text_of(a, "extensionVersion"));
        }
        // A request VS Code or the participant made is not what was said.
        let typed = ![
            "isSystemInitiated",
            "hiddenFromTranscript",
            "requestHiddenFromTranscript",
        ]
        .iter()
        .any(|key| flag(request, key));
        let said = match request.get("message") {
            Some(Value::String(text)) => text.as_str(),
            Some(message) => text_of(message, "text"),
            None => "",
        };
        if typed && !said.trim().is_empty() {
            turns.push(RawTurn {
                role: Role::User,
                text: turn_text(said),
                ts: sent,
                tool_calls: Vec::new(),
            });
        }
        let asked = asked(request);
        let mut open = Open::default();
        let mut clock = request
            .get("responseTimestamp")
            .and_then(millis_to_secs)
            .or(sent);
        let parts = match request.get("response") {
            Some(Value::Array(parts)) => parts.as_slice(),
            Some(part @ Value::String(_)) => std::slice::from_ref(part),
            _ => &[],
        };
        for part in parts {
            match (part, part.get("kind").and_then(Value::as_str)) {
                // Old data: the Markdown itself.
                (Value::String(text), _) => open.say(text, clock, &mut turns),
                // A Markdown string. One with no `value` is a file tree.
                (_, None) => open.say(text_of(part, "value"), clock, &mut turns),
                (_, Some("markdownVuln")) => {
                    open.say(markdown(part.get("content")), clock, &mut turns);
                }
                // A link in the middle of a sentence: its name stands for it.
                (_, Some("inlineReference")) => {
                    let name = match text_of(part, "name") {
                        "" => part.get("inlineReference").map_or("", |reference| {
                            file_name(uri_path(reference.get("uri").unwrap_or(reference)))
                        }),
                        name => name,
                    };
                    open.say(name, clock, &mut turns);
                }
                // "Discard what has streamed since the last tool call."
                (_, Some("clearToPreviousToolInvocation")) => {
                    if open.calls.is_empty() {
                        open.text.clear();
                    }
                }
                (_, Some("toolInvocationSerialized")) => {
                    let began = part.get("startedAt").and_then(millis_to_secs);
                    let finished = part.get("completedAt").and_then(millis_to_secs);
                    seen(began, &mut started);
                    seen(finished, &mut started);
                    if open.text.is_empty() && open.calls.is_empty() {
                        open.ts = began.or(clock);
                    }
                    clock = finished.or(began).or(clock);
                    if folder.is_empty() {
                        folder = uri_name(
                            part.get("toolSpecificData")
                                .and_then(|data| data.get("cwd"))
                                .map_or("", uri_path),
                        );
                    }
                    open.calls.push(tool_call(part, &asked));
                }
                // `thinking`, progress, warnings, confirmations, edits shown
                // as they were made, and whatever a later version adds.
                _ => {}
            }
        }
        open.flush(&mut turns);
    }
    if turns.is_empty() {
        return None;
    }
    let id = match text_of(state, "sessionId") {
        "" => fallback_id,
        id => id,
    };
    Some(RawSession {
        client: Client::Copilot,
        id: RawText::from(id),
        client_version: RawText::from(version),
        models: models.into_iter().map(RawText::new).collect(),
        project: RawText::new(folder),
        started_at: started,
        ended_at: ended.or(started),
        turns,
        source: SourceRef::default(),
    })
}

/// Whether a JSON object is a session: the flat file, or an export of one.
fn is_session(state: &Map<String, Value>) -> bool {
    state.get("requests").is_some_and(Value::is_array)
        && (state.get("sessionId").is_some_and(Value::is_string)
            || state.get("responderUsername").is_some_and(Value::is_string)
            || state.get("requesterUsername").is_some_and(Value::is_string)
            || state.get("version").is_some_and(Value::is_number))
}

/// An id for a session whose file gives none: the file's name when that is
/// the session id (as it is in `chatSessions`), else a hash of the file.
fn fallback_id(name: &str, bytes: &[u8]) -> String {
    let stem = file_name(name).split('.').next().unwrap_or_default();
    let uuid = stem.len() == 36 && stem.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if uuid {
        stem.to_owned()
    } else {
        let hash = sha256_hex(bytes);
        format!("export-{}", hash.get(..16).unwrap_or_default())
    }
}

/// The operating systems VS Code keeps its data differently on.
#[derive(Clone, Copy)]
enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    fn here() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// VS Code's user data folders, Stable then Insiders, as `userDataPath.ts`
/// works them out (all but `--user-data-dir`, which only a running VS Code
/// knows).
fn user_data(env: &Env, os: Os) -> Vec<PathBuf> {
    if let Some(portable) = env.var("VSCODE_PORTABLE") {
        return vec![PathBuf::from(portable).join("user-data")];
    }
    let app_data = match env.var("VSCODE_APPDATA") {
        Some(dir) => Some(PathBuf::from(dir)),
        None => match os {
            Os::Linux => match env.var("XDG_CONFIG_HOME") {
                Some(dir) => Some(PathBuf::from(dir)),
                None => env.home_join(".config"),
            },
            Os::Mac => env.home_join("Library/Application Support"),
            Os::Windows => match env.var("APPDATA") {
                Some(dir) => Some(PathBuf::from(dir)),
                None => env.home_join("AppData/Roaming"),
            },
        },
    };
    let Some(app_data) = app_data else {
        return Vec::new();
    };
    ["Code", "Code - Insiders"]
        .iter()
        .map(|product| app_data.join(product))
        .collect()
}

fn roots_for(env: &Env, os: Os) -> Vec<PathBuf> {
    user_data(env, os)
        .into_iter()
        .flat_map(|data| {
            let user = data.join("User");
            [
                user.join("workspaceStorage"),
                user.join("globalStorage/emptyWindowChatSessions"),
            ]
        })
        .collect()
}

/// The folder `workspace.json` names, for sessions in the `chatSessions`
/// beside it.
fn workspace_folder(session_file: &Path) -> Option<String> {
    let sessions = session_file.parent()?;
    if sessions.file_name()?.to_str()? != "chatSessions" {
        return None;
    }
    let path = sessions.parent()?.join("workspace.json");
    if std::fs::metadata(&path).ok()?.len() > MAX_WORKSPACE_JSON {
        return None;
    }
    let meta = serde_json::from_slice::<Value>(&read_file(&path).ok()?).ok()?;
    // One key: `folder`, or `workspace` for a `.code-workspace` file.
    let uri = match text_of(&meta, "folder") {
        "" => text_of(&meta, "workspace"),
        folder => folder,
    };
    Some(uri_name(uri)).filter(|name| !name.is_empty())
}

impl Adapter for Copilot {
    fn client(&self) -> Client {
        Client::Copilot
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        let start = head.get(..16_384).unwrap_or(head);
        if !start.trim_ascii_start().starts_with(b"{") {
            return 0;
        }
        // The log: its first line is the whole object, as `kind` 0.
        let first = start.split(|&b| b == b'\n').next().unwrap_or_default();
        let log = (contains(first, b"\"kind\":0") || contains(first, b"\"kind\": 0"))
            && contains(first, b"\"v\"")
            && contains(start, b"\"requests\"");
        // The flat file and the export: `requests`, and who answers.
        let flat = contains(start, b"\"requests\"")
            && (contains(start, b"\"responderUsername\"")
                || contains(start, b"\"requesterUsername\""));
        match (log, flat) {
            (true, _) => 90,
            (false, true) => 85,
            _ => 0,
        }
    }

    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        let bytes = input.bytes;
        // One document, or a log of them: a log has more than one line, or
        // is one entry.
        let first_end = bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |at| at + 1);
        let one_line = bytes
            .get(first_end..)
            .unwrap_or_default()
            .iter()
            .all(u8::is_ascii_whitespace);
        let whole = if one_line || !bytes.trim_ascii_start().starts_with(b"{\"kind\"") {
            serde_json::from_slice::<Value>(bytes).ok()
        } else {
            None
        };
        let (state, skipped) = match whole {
            Some(Value::Object(state)) if is_session(&state) => (Some(Value::Object(state)), 0),
            Some(Value::Object(entry)) if entry.get("kind").is_some_and(Value::is_number) => {
                let mut state = None;
                match apply(&mut state, Value::Object(entry)) {
                    Ok(()) => (state, 0),
                    Err(Broken) => (None, 1),
                }
            }
            Some(_) => return Err(ParseError::NotThisFormat(FORMAT)),
            None => replay(bytes, input.settled),
        };
        let Some(state) = state else {
            // Lines that are log entries with no first one to start from,
            // against something that was never a log.
            let entries = bytes.trim_ascii_start().starts_with(b"{\"kind\"");
            return Err(if entries && skipped > 0 {
                ParseError::Malformed("VS Code chat session log")
            } else {
                ParseError::NotThisFormat(FORMAT)
            });
        };
        if !state.as_object().is_some_and(is_session) {
            return Err(ParseError::NotThisFormat(FORMAT));
        }
        let fallback = fallback_id(input.name, bytes);
        Ok(Parsed {
            sessions: session(&state, &fallback).into_iter().collect(),
            consumed: bytes.len() as u64,
            skipped,
        })
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        roots_for(env, Os::here())
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        // <workspace id>/chatSessions/<session>.jsonl under workspaceStorage,
        // or <session>.jsonl straight in emptyWindowChatSessions.
        let found = files_under(root, 2, &|path| {
            let session = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("json" | "jsonl")
            );
            let folder = path.parent();
            let in_sessions = folder.is_some_and(|dir| {
                dir.file_name().and_then(|n| n.to_str()) == Some("chatSessions")
                    && dir.parent().and_then(Path::parent) == Some(root)
            });
            session && (folder == Some(root) || in_sessions)
        });
        // Once a session has a log, the flat file beside it is stale.
        let logs: HashSet<&PathBuf> = found
            .iter()
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("jsonl"))
            .collect();
        found
            .iter()
            .filter(|path| {
                path.extension().and_then(|e| e.to_str()) != Some("json")
                    || !logs.contains(&path.with_extension("jsonl"))
            })
            .cloned()
            .collect()
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        let bytes = read_file(path)?;
        let mut parsed = self.parse(&Input::whole(&path.to_string_lossy(), &bytes))?;
        if let Some(folder) = workspace_folder(path) {
            for session in &mut parsed.sessions {
                session.project = RawText::from(folder.as_str());
            }
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/copilot/replay-test")
            .join(name);
        std::fs::read(path).unwrap()
    }

    /// The vector from the format notes: one line for each shape of entry
    /// the log's writer can emit, and what they replay to.
    #[test]
    fn the_log_replays_as_vs_code_replays_it() {
        let (state, skipped) = replay(&fixture("mutation-ops.jsonl"), true);
        let expected: Value =
            serde_json::from_slice(&fixture("mutation-ops.expected.json")).unwrap();
        assert_eq!(skipped, 0);
        assert!(
            state == Some(expected),
            "the log replayed to something else"
        );
    }

    /// The fixture's own log, against what its generator says it builds.
    #[test]
    fn a_log_cannot_build_an_object_deeper_than_can_be_dropped() {
        // Each line hangs a deep value off the end of the last one's path:
        // every line is within the parser's own depth, and the object they
        // would build between them is not.
        let deep = |levels: usize| {
            let mut value = String::new();
            for _ in 0..levels {
                value.push_str("{\"a\":");
            }
            value.push('1');
            value.push_str(&"}".repeat(levels));
            value
        };
        let mut log = format!("{{\"kind\":0,\"v\":{}}}\n", deep(100));
        for line in 1..400 {
            let path = vec!["\"a\""; 100 * line].join(",");
            log.push_str(&format!(
                "{{\"kind\":1,\"k\":[{path}],\"v\":{}}}\n",
                deep(100)
            ));
        }
        let (state, unread) = replay(log.as_bytes(), true);
        // It stops at the first line whose path is too long to be the writer's.
        assert_eq!(unread, 399);
        let mut depth = 0;
        let mut at = &state.unwrap();
        while let Some(next) = at.get("a") {
            depth += 1;
            at = next;
        }
        assert_eq!(depth, 100);
        // And a path of the writer's own length still applies.
        let (state, unread) = replay(
            b"{\"kind\":0,\"v\":{\"requests\":[{\"response\":[]}]}}\n{\"kind\":2,\"k\":[\"requests\",0,\"response\"],\"v\":[1]}\n",
            true,
        );
        assert_eq!(unread, 0);
        assert_eq!(state.unwrap()["requests"][0]["response"][0], 1);
    }

    #[test]
    fn the_fixtures_log_replays_to_the_object_beside_it() {
        let log = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/fixtures/copilot/user-data/User/workspaceStorage/3f2a9c1d8e7b4a6f5d0c1b2a3e4f5a6b/chatSessions/a7d4e2b9-13f6-4b0a-8c55-9e1d3f7a2c40.jsonl",
        );
        let (state, skipped) = replay(&std::fs::read(log).unwrap(), true);
        let expected: Value = serde_json::from_slice(&fixture(
            "a7d4e2b9-13f6-4b0a-8c55-9e1d3f7a2c40.replayed.json",
        ))
        .unwrap();
        assert_eq!(skipped, 0);
        assert!(
            state == Some(expected),
            "the log replayed to something else"
        );
    }

    #[test]
    fn a_log_with_no_first_entry_or_a_bad_line_stops_there() {
        let (state, skipped) = replay(
            b"{\"kind\":1,\"k\":[\"a\"],\"v\":1}\n{\"kind\":0,\"v\":{}}\n",
            true,
        );
        assert!(state.is_none());
        assert_eq!(skipped, 2);
        // What was built before the bad line is kept; nothing after it is.
        let log = b"{\"kind\":0,\"v\":{\"a\":[]}}\n{\"kind\":2,\"k\":[\"a\"],\"v\":[1]}\n{\"kind\":1,\"k\":[\"b\",\"c\"],\"v\":1}\n{\"kind\":2,\"k\":[\"a\"],\"v\":[2]}\n";
        let (state, skipped) = replay(log, true);
        assert!(state == Some(json!({"a": [1]})));
        assert_eq!(skipped, 2);
        // A last line still being written is left for the next read.
        let (state, skipped) = replay(
            b"{\"kind\":0,\"v\":{\"a\":1}}\n{\"kind\":1,\"k\":[\"a\"],\"v\":2}",
            false,
        );
        assert!(state == Some(json!({"a": 1})));
        assert_eq!(skipped, 0);
    }

    #[test]
    fn an_index_far_past_an_arrays_end_is_not_followed() {
        let mut state = Some(json!({"a": [1]}));
        assert!(apply(&mut state, json!({"kind": 1, "k": ["a", 1], "v": 2})).is_ok());
        assert!(
            apply(
                &mut state,
                json!({"kind": 1, "k": ["a", 4_000_000_000_u64], "v": 3})
            )
            .is_err()
        );
        assert!(
            apply(
                &mut state,
                json!({"kind": 2, "k": ["a"], "i": 4_000_000_000_u64})
            )
            .is_ok()
        );
        assert!(state == Some(json!({"a": [1, 2]})));
        for bad in [
            json!({"kind": 9}),
            json!({"kind": 1}),
            json!({"kind": 2, "k": []}),
            json!([]),
        ] {
            assert!(apply(&mut state, bad).is_err());
        }
    }

    #[test]
    fn a_uri_gives_the_folders_name() {
        assert_eq!(uri_name("file:///home/dev/projects/acme-api"), "acme-api");
        assert_eq!(uri_name("file:///home/dev/my%20project/"), "my project");
        assert_eq!(
            uri_name("vscode-remote://ssh-remote%2Bbox/srv/acme-api"),
            "acme-api"
        );
        assert_eq!(uri_name("file:///home/dev/acme.code-workspace"), "acme");
        assert_eq!(uri_name("file:///c%3A/Users/dev/acme"), "acme");
        assert_eq!(uri_name("/home/dev/acme-api"), "acme-api");
        assert_eq!(uri_name("file:///x/100%25/%zz"), "%zz");
        assert_eq!(uri_name(""), "");
    }

    #[test]
    fn the_user_data_folder_is_where_vs_code_puts_it() {
        let home = Env::new("/home/dev", &[]);
        let names = |dirs: Vec<PathBuf>| -> Vec<String> {
            dirs.iter()
                .map(|d| d.to_string_lossy().replace('\\', "/"))
                .collect()
        };
        assert_eq!(
            names(user_data(&home, Os::Linux)),
            [
                "/home/dev/.config/Code",
                "/home/dev/.config/Code - Insiders"
            ]
        );
        assert_eq!(
            names(user_data(&home, Os::Mac)),
            [
                "/home/dev/Library/Application Support/Code",
                "/home/dev/Library/Application Support/Code - Insiders"
            ]
        );
        assert_eq!(
            names(user_data(&home, Os::Windows)),
            [
                "/home/dev/AppData/Roaming/Code",
                "/home/dev/AppData/Roaming/Code - Insiders"
            ]
        );
        let moved = Env::new(
            "/home/dev",
            &[("XDG_CONFIG_HOME", "/cfg"), ("APPDATA", "/roaming")],
        );
        assert_eq!(
            names(user_data(&moved, Os::Linux)).first().unwrap(),
            "/cfg/Code"
        );
        assert_eq!(
            names(user_data(&moved, Os::Windows)).first().unwrap(),
            "/roaming/Code"
        );
        let app_data = Env::new("/home/dev", &[("VSCODE_APPDATA", "/elsewhere")]);
        assert_eq!(
            names(user_data(&app_data, Os::Mac)).first().unwrap(),
            "/elsewhere/Code"
        );
        // A portable install has one folder, whatever else is set.
        let portable = Env::new(
            "/home/dev",
            &[("VSCODE_PORTABLE", "/usb/data"), ("VSCODE_APPDATA", "/x")],
        );
        assert_eq!(
            names(user_data(&portable, Os::Linux)),
            ["/usb/data/user-data"]
        );
    }

    #[test]
    fn a_tool_invocation_says_how_the_call_ended() {
        let none = HashMap::new();
        let terminal = |extra: Value| {
            let mut part = json!({"kind": "toolInvocationSerialized", "toolId": "run_in_terminal", "isComplete": true,
                "toolSpecificData": {"kind": "terminal", "commandLine": {"original": "npm test", "toolEdited": "cd /x && npm test"},
                    "terminalCommandOutput": {"text": "boom"}}});
            for (key, value) in extra.as_object().unwrap() {
                part[key] = value.clone();
            }
            part
        };
        // The command that ran is the edited one.
        let ran = tool_call(&terminal(json!({})), &none);
        assert_eq!(
            (ran.kind, ran.status, ran.exit_code),
            (ToolKind::Shell, ToolStatus::Ok, None)
        );
        let mut failed = terminal(json!({}));
        failed["toolSpecificData"]["terminalCommandState"] = json!({"exitCode": 127});
        let failed = tool_call(&failed, &none);
        assert_eq!(
            (failed.status, failed.exit_code),
            (ToolStatus::Error, Some(127))
        );
        for (extra, status) in [
            (
                json!({"summary": {"kind": "incomplete"}}),
                ToolStatus::Unknown,
            ),
            (json!({"isConfirmed": {"type": 0}}), ToolStatus::Error),
            (
                json!({"isConfirmed": {"type": 5, "source": "hook"}}),
                ToolStatus::Error,
            ),
            (json!({"isConfirmed": false}), ToolStatus::Error),
            (json!({"isConfirmed": true}), ToolStatus::Ok),
            (json!({"isConfirmed": {"type": 4}}), ToolStatus::Ok),
            (json!({"resultError": "it broke"}), ToolStatus::Error),
            (json!({"resultError": true}), ToolStatus::Error),
            (
                json!({"resultDetails": {"input": "x", "output": [], "isError": true}}),
                ToolStatus::Error,
            ),
            (json!({"summary": {"kind": "failed"}}), ToolStatus::Error),
        ] {
            assert_eq!(tool_call(&terminal(extra), &none).status, status);
        }
    }

    #[test]
    fn a_tool_with_no_record_of_its_arguments_is_read_from_its_summary() {
        let none = HashMap::new();
        let part = json!({"kind": "toolInvocationSerialized", "toolId": "some_mcp_tool", "isComplete": true,
            "invocationMessage": {"value": "Reading notes"},
            "summary": {"kind": "edit", "resources": [{"uri": {"$mid": 1, "scheme": "file", "path": "/a/b.ts"}}]}});
        let call = tool_call(&part, &none);
        assert_eq!(call.kind, ToolKind::Edit);
        assert!(call.file.is_some());
        let part = json!({"kind": "toolInvocationSerialized", "toolId": "some_mcp_tool", "isComplete": true,
            "invocationMessage": "Asking the server", "toolSpecificData": {"kind": "input", "rawInput": {"q": 1}}});
        assert_eq!(tool_call(&part, &none).kind, ToolKind::Other);
    }
    #[test]
    fn user_data_is_where_each_system_keeps_it() {
        let names = |env: &Env, os: Os| -> Vec<String> {
            user_data(env, os)
                .iter()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect()
        };
        let plain = Env::new("/home/dev", &[]);
        assert_eq!(
            names(&plain, Os::Linux),
            [
                "/home/dev/.config/Code",
                "/home/dev/.config/Code - Insiders"
            ]
        );
        assert_eq!(
            names(&plain, Os::Mac),
            [
                "/home/dev/Library/Application Support/Code",
                "/home/dev/Library/Application Support/Code - Insiders"
            ]
        );
        assert_eq!(
            names(&plain, Os::Windows),
            [
                "/home/dev/AppData/Roaming/Code",
                "/home/dev/AppData/Roaming/Code - Insiders"
            ]
        );
        // Each system's own variable moves it, and only on that system.
        let moved = Env::new(
            "/home/dev",
            &[("XDG_CONFIG_HOME", "/xdg"), ("APPDATA", "/roaming")],
        );
        assert_eq!(names(&moved, Os::Linux)[0], "/xdg/Code");
        assert_eq!(names(&moved, Os::Windows)[0], "/roaming/Code");
        assert_eq!(
            names(&moved, Os::Mac)[0],
            "/home/dev/Library/Application Support/Code"
        );
        // VS Code's own variables come first, a portable install first of all.
        let vs_code = moved.with("VSCODE_APPDATA", "/data");
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            assert_eq!(names(&vs_code, os), ["/data/Code", "/data/Code - Insiders"]);
        }
        let portable = vs_code.with("VSCODE_PORTABLE", "/stick");
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            assert_eq!(names(&portable, os), ["/stick/user-data"]);
            assert_eq!(
                roots_for(&portable, os),
                [
                    PathBuf::from("/stick/user-data/User/workspaceStorage"),
                    PathBuf::from("/stick/user-data/User/globalStorage/emptyWindowChatSessions")
                ]
            );
        }
        // With no home folder and nothing set there is nowhere to look.
        let mut nowhere = Env::new("/home/dev", &[]);
        nowhere.home = None;
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            assert!(roots_for(&nowhere, os).is_empty());
        }
    }

    #[test]
    fn a_uri_gives_the_name_of_what_it_points_at() {
        for (uri, name) in [
            ("file:///work/tide-tables", "tide-tables"),
            ("file:///work/tide%20tables/", "tide tables"),
            (
                "file:///work/Coastal%20Charts.code-workspace",
                "Coastal Charts",
            ),
            (
                "vscode-remote://ssh-remote%2Bharbour/srv/charts?x=1#top",
                "charts",
            ),
            ("/work/plain/path", "path"),
            ("C:\\work\\tide-tables", "tide-tables"),
            // A stray percent sign is itself, and bytes that aren't text survive.
            ("file:///work/100%25%20done", "100% done"),
            ("file:///work/50%", "50%"),
            ("file:///work/%zz", "%zz"),
            ("file:///work/caf%C3%A9", "café"),
            ("file://host-only", ""),
            ("", ""),
        ] {
            assert_eq!(uri_name(uri), name, "{uri}");
        }
        assert_eq!(uri_path(&json!("file:///a/b")), "file:///a/b");
        assert_eq!(uri_path(&json!({"scheme": "file", "path": "/a/b"})), "/a/b");
        assert_eq!(uri_path(&json!({"fsPath": "c:\\a\\b"})), "c:\\a\\b");
        assert_eq!(
            uri_path(&json!({"path": "", "fsPath": "/from/fs"})),
            "/from/fs"
        );
        assert_eq!(uri_path(&json!(7)), "");
    }

    #[test]
    fn text_is_a_string_or_a_markdown_string() {
        assert_eq!(markdown(Some(&json!("plain"))), "plain");
        assert_eq!(
            markdown(Some(&json!({"value": "wrapped", "isTrusted": false}))),
            "wrapped"
        );
        assert_eq!(markdown(Some(&json!({"uris": {}}))), "");
        assert_eq!(markdown(Some(&json!(7))), "");
        assert_eq!(markdown(None), "");
    }

    #[test]
    fn a_session_with_no_id_is_named_by_its_file_or_by_a_hash_of_it() {
        let id = "a7d4e2b9-13f6-4b0a-8c55-9e1d3f7a2c40";
        assert_eq!(
            fallback_id(&format!("/x/chatSessions/{id}.jsonl"), b"{}"),
            id
        );
        assert_eq!(fallback_id(&format!("{id}.json"), b"{}"), id);
        let hashed = fallback_id("chat.json", b"{}");
        assert_eq!(hashed, format!("export-{}", &sha256_hex(b"{}")[..16]));
        // Thirty-six characters that aren't an id are not one.
        assert_eq!(
            fallback_id("this-name-is-thirty-six-letters-long.json", b"{}"),
            hashed
        );
        assert_ne!(fallback_id("chat.json", b"{ }"), hashed);
    }
}
