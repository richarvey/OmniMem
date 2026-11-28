//! Codex CLI: `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`
//! (else `~/.codex`), an archived session flat in `archived_sessions/`, and
//! either as `.jsonl.zst` once Codex has compressed it.
//!
//! Built from Codex's source, `openai/codex` at `bb5b9c62` (main, 2026-11-20,
//! tree `codex-rs/`), and from notes on the same tree at the tags
//! `rust-v0.44.0`, `rust-v0.100.0` and `rust-v0.171.0`. It has NOT yet been
//! checked against a rollout written by a real install: the fixture is built
//! from the types in source.
//!
//! Each line is `{"timestamp", "type", "payload"}`. Two shapes are read:
//!
//! - legacy history (0.44 onwards): the person's words are an `event_msg`
//!   `user_message`
//! - paginated history (the default for new threads by 0.171): every line
//!   also has an `ordinal`, and the person's words are an `event_msg`
//!   `item_completed` whose item is a `UserMessage`
//!
//! In both, `session_meta` (the first line only) names the session, its
//! working folder and the client version, `turn_context` names the model,
//! and `response_item` lines are what the model saw: its own `message`s, its
//! calls (`function_call`, `custom_tool_call`, `local_shell_call`,
//! `web_search_call`, `tool_search_call`) and their results, paired by
//! `call_id`. A `response_item` with `role: "user"` is not read as a turn:
//! Codex writes the text it injects (the environment, AGENTS.md, skills,
//! hook prompts) the same way, and the events above are the only lines that
//! say a person typed something. A file with neither event has no user turns.
//!
//! A result carries no success flag. In a paginated rollout the
//! `item_completed` for a `CommandExecution`, `FileChange` or `McpToolCall`
//! says how the call ended, and it is used when it comes before the result.
//! Otherwise the exit code is read from the result's text, which has had
//! three forms: `{"output", "metadata": {"exit_code"}}` as JSON in a string,
//! a header with `Exit code: N`, and a header with `Process exited with code
//! N`. A result with none of them is taken as having worked, unless it is
//! one of the sentences Codex writes for a call the person turned down or
//! stopped.
//!
//! Not read: rollouts from before the envelope (about 0.2x, bare lines with
//! no `payload`), which are refused as unsupported; the history a forked
//! thread inherits from another file (`history_base`); a person's own `!`
//! shell commands; reasoning. The order of an `item_completed` and its
//! result, and the tool each version gave each model, are assumptions the
//! source doesn't settle.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, files_under};
use crate::jsonl;
use crate::model::{
    Client, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::patch;
use crate::text::{
    compact_json, file_name, folder_name, input_text, output_text, parse_rfc3339, turn_text,
};

pub struct Codex;

/// The four bytes every zstd frame starts with.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// The most a compressed rollout may decompress to.
const MAX_DECOMPRESSED: u64 = 512 * 1024 * 1024;
/// How much of a compressed file is decompressed to see what it is.
const DETECT_BYTES: u64 = 256 * 1024;

/// What Codex answers a call with when it was never run, by whom.
const DECLINED: [&str; 3] = [
    "exec command rejected by user",
    "patch rejected by user",
    "rejected by user",
];
const DECLINED_MARK: &str = "[declined by the user]\n";
const INTERRUPTED_MARK: &str = "[interrupted]\n";

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// How a call ended, when something other than its result said so.
struct Verdict {
    declined: bool,
}

#[derive(Default)]
struct Builder {
    id: String,
    version: String,
    cwd: String,
    models: Vec<String>,
    started: Option<f64>,
    ended: Option<f64>,
    turns: Vec<RawTurn>,
    /// call_id to (turn, call) for calls with no result yet.
    pending: HashMap<String, (usize, usize)>,
    /// Calls still waiting for their result that an `item_completed` (or a
    /// legacy end event) has already judged.
    judged: HashMap<String, Verdict>,
    /// The assistant turn being added to: one answer from the model is
    /// several lines, its words and each call it made.
    open: Option<usize>,
    /// The text of each assistant turn's messages, joined once it is whole.
    texts: HashMap<usize, Vec<String>>,
}

impl Builder {
    fn meta(&mut self, payload: &Value) {
        if !self.id.is_empty() {
            // A second session_meta is history copied from another thread.
            return;
        }
        text_of(payload, "id").clone_into(&mut self.id);
        text_of(payload, "cli_version").clone_into(&mut self.version);
        text_of(payload, "cwd").clone_into(&mut self.cwd);
        if let Some(start) = parse_rfc3339(text_of(payload, "timestamp")) {
            self.started = Some(start);
        }
    }

    fn line(&mut self, line: &Value) {
        let ts = parse_rfc3339(text_of(line, "timestamp"));
        if let Some(ts) = ts {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
        let Some(payload) = line.get("payload") else {
            return;
        };
        match text_of(line, "type") {
            "session_meta" => self.meta(payload),
            "turn_context" => {
                let model = text_of(payload, "model");
                if !model.is_empty() && !self.models.iter().any(|m| m == model) {
                    self.models.push(model.to_owned());
                }
                if self.cwd.is_empty() {
                    text_of(payload, "cwd").clone_into(&mut self.cwd);
                }
            }
            "response_item" => self.item(payload, ts),
            // Only a paginated rollout numbers its lines.
            "event_msg" => self.event(payload, ts, line.get("ordinal").is_some()),
            _ => {}
        }
    }

    /// The assistant turn to add to, opened if there isn't one.
    fn assistant(&mut self, ts: Option<f64>) -> usize {
        if let Some(open) = self.open {
            return open;
        }
        self.turns.push(RawTurn {
            role: Role::Assistant,
            text: RawText::default(),
            ts,
            tool_calls: Vec::new(),
        });
        let index = self.turns.len() - 1;
        self.open = Some(index);
        index
    }

    fn add_call(&mut self, call: RawToolCall, call_id: &str, ts: Option<f64>) {
        let index = self.assistant(ts);
        let Some(turn) = self.turns.get_mut(index) else {
            return;
        };
        if !call_id.is_empty() {
            self.pending
                .insert(call_id.to_owned(), (index, turn.tool_calls.len()));
        }
        turn.tool_calls.push(call);
    }

    fn pending_call(&mut self, call_id: &str) -> Option<&mut RawToolCall> {
        let &(turn, call) = self.pending.get(call_id)?;
        self.turns.get_mut(turn)?.tool_calls.get_mut(call)
    }

    fn user(&mut self, said: &str, ts: Option<f64>) {
        self.open = None;
        if said.trim().is_empty() {
            return;
        }
        self.turns.push(RawTurn {
            role: Role::User,
            text: turn_text(said),
            ts,
            tool_calls: Vec::new(),
        });
    }

    fn item(&mut self, item: &Value, ts: Option<f64>) {
        match text_of(item, "type") {
            "message" if text_of(item, "role") == "assistant" => {
                let said = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .filter(|part| matches!(text_of(part, "type"), "output_text" | "text"))
                    .map(|part| text_of(part, "text"))
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !said.is_empty() {
                    let index = self.assistant(ts);
                    self.texts.entry(index).or_default().push(said);
                }
            }
            "function_call" => {
                let raw = text_of(item, "arguments");
                let arguments = serde_json::from_str::<Value>(raw)
                    .unwrap_or_else(|_| Value::String(raw.to_owned()));
                let call = tool_call(text_of(item, "name"), &arguments);
                self.add_call(call, text_of(item, "call_id"), ts);
            }
            "custom_tool_call" => {
                let input = Value::String(text_of(item, "input").to_owned());
                let call = tool_call(text_of(item, "name"), &input);
                self.add_call(call, text_of(item, "call_id"), ts);
            }
            "local_shell_call" => {
                let null = Value::Null;
                let action = item.get("action").unwrap_or(&null);
                let call = tool_call("local_shell", action);
                let id = match text_of(item, "call_id") {
                    "" => text_of(item, "id"),
                    id => id,
                };
                self.add_call(call, id, ts);
            }
            "tool_search_call" => {
                let null = Value::Null;
                let mut call = tool_call("tool_search", item.get("arguments").unwrap_or(&null));
                call.kind = ToolKind::Search;
                self.add_call(call, text_of(item, "call_id"), ts);
            }
            "web_search_call" => {
                let null = Value::Null;
                let action = item.get("action").unwrap_or(&null);
                let (kind, asked) = match text_of(action, "type") {
                    "open_page" | "find_in_page" => (ToolKind::Fetch, text_of(action, "url")),
                    _ => (ToolKind::Search, text_of(action, "query")),
                };
                let queries = action
                    .get("queries")
                    .and_then(Value::as_array)
                    .map(|all| {
                        let all: Vec<&str> = all.iter().filter_map(Value::as_str).collect();
                        all.join("\n")
                    })
                    .unwrap_or_default();
                let asked = if asked.is_empty() { &queries } else { asked };
                // The search runs on the provider's side: there is no result
                // line, only how the call says it ended.
                let status = match text_of(item, "status") {
                    "completed" => ToolStatus::Ok,
                    "failed" => ToolStatus::Error,
                    _ => ToolStatus::Unknown,
                };
                let call = RawToolCall {
                    name: RawText::from("web_search"),
                    kind,
                    input: input_text(asked),
                    output: RawText::default(),
                    status,
                    exit_code: None,
                    file: None,
                };
                self.add_call(call, "", ts);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let output = match item.get("output") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(parts)) => parts
                        .iter()
                        .map(|part| text_of(part, "text"))
                        .filter(|text| !text.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                self.result(text_of(item, "call_id"), &output, ts);
            }
            "tool_search_output" => {
                let id = text_of(item, "call_id").to_owned();
                if let Some(call) = self.pending_call(&id) {
                    call.status = match text_of(item, "status") {
                        "failed" => ToolStatus::Error,
                        _ => ToolStatus::Ok,
                    };
                }
                self.pending.remove(&id);
                self.open = None;
            }
            // `reasoning` is the model's own working, a `user` or `developer`
            // message is as likely Codex's text as the person's, and the
            // rest is bookkeeping.
            _ => {}
        }
    }

    /// A call's result: the end of the answer it was part of.
    fn result(&mut self, call_id: &str, output: &str, ts: Option<f64>) {
        self.open = None;
        let (parsed_exit, body) = exec_output(output);
        let verdict = self.judged.remove(call_id);
        let last_line = body.trim_end().lines().last().unwrap_or_default();
        let declined = verdict.as_ref().is_some_and(|v| v.declined)
            || (parsed_exit.is_none() && DECLINED.contains(&body.trim()));
        let interrupted = parsed_exit.is_none()
            && (last_line == "aborted by user"
                || last_line.starts_with("aborted by user after ")
                || last_line == "aborted before dispatch");
        let mut text = String::new();
        if declined {
            text.push_str(DECLINED_MARK);
        } else if interrupted {
            text.push_str(INTERRUPTED_MARK);
        }
        text.push_str(&body);
        let read_status = if declined || interrupted || parsed_exit.is_some_and(|c| c != 0) {
            ToolStatus::Error
        } else {
            ToolStatus::Ok
        };
        let found = self.pending.remove(call_id);
        let call =
            found.and_then(|(turn, call)| self.turns.get_mut(turn)?.tool_calls.get_mut(call));
        if let Some(call) = call {
            // What an item_completed said about the call stands; the text is
            // only read for what it left out.
            if verdict.is_none() {
                call.status = read_status;
            }
            call.exit_code = call.exit_code.or(parsed_exit);
            call.output = output_text(&text);
        } else {
            // A result with no call in what was read: kept, as a turn of its own.
            self.turns.push(RawTurn {
                role: Role::Tool,
                text: RawText::default(),
                ts,
                tool_calls: vec![RawToolCall {
                    name: RawText::default(),
                    kind: ToolKind::Other,
                    input: RawText::default(),
                    output: output_text(&text),
                    status: read_status,
                    exit_code: parsed_exit,
                    file: None,
                }],
            });
        }
    }

    /// What an `item_completed` or a legacy end event says of a call still
    /// waiting for its result. One that comes after the result is not used,
    /// so the same file reads the same wherever a read of it stopped.
    fn judge(&mut self, call_id: &str, status: ToolStatus, declined: bool, exit: Option<i64>) {
        let Some(call) = self.pending_call(call_id) else {
            return;
        };
        call.status = status;
        call.exit_code = exit;
        self.judged.insert(call_id.to_owned(), Verdict { declined });
    }

    fn event(&mut self, event: &Value, ts: Option<f64>, paginated: bool) {
        match text_of(event, "type") {
            "user_message" if !paginated => {
                let said = text_of(event, "message").to_owned();
                self.user(&said, ts);
            }
            "item_completed" => {
                let Some(item) = event.get("item") else {
                    return;
                };
                let id = text_of(item, "id").to_owned();
                let ended = |failed: bool| {
                    if failed {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    }
                };
                // TurnItem has no rename: its tag is PascalCase.
                match text_of(item, "type") {
                    "UserMessage" if paginated => {
                        let said = item
                            .get("content")
                            .and_then(Value::as_array)
                            .map_or(&[][..], Vec::as_slice)
                            .iter()
                            .filter(|part| text_of(part, "type") == "text")
                            .map(|part| text_of(part, "text"))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        self.user(&said, ts);
                    }
                    "CommandExecution" => {
                        let exit = item.get("exit_code").and_then(Value::as_i64);
                        let status = text_of(item, "status");
                        if !matches!(status, "completed" | "failed" | "declined") {
                            return;
                        }
                        let failed = status != "completed" || exit.is_some_and(|c| c != 0);
                        self.judge(&id, ended(failed), status == "declined", exit);
                        // Kept in case the result never comes.
                        let output = text_of(item, "aggregated_output").to_owned();
                        if let Some(call) = self.pending_call(&id) {
                            call.output = output_text(&output);
                        }
                    }
                    "FileChange" => {
                        let status = text_of(item, "status");
                        if matches!(status, "completed" | "failed" | "declined") {
                            self.judge(
                                &id,
                                ended(status != "completed"),
                                status == "declined",
                                None,
                            );
                        }
                    }
                    "McpToolCall" => {
                        let status = text_of(item, "status");
                        if matches!(status, "completed" | "failed") {
                            let refused = item
                                .get("result")
                                .and_then(|r| r.get("isError"))
                                .and_then(Value::as_bool)
                                == Some(true);
                            let failed = status == "failed"
                                || refused
                                || item.get("error").is_some_and(|e| !e.is_null());
                            self.judge(&id, ended(failed), false, None);
                        }
                    }
                    _ => {}
                }
            }
            "patch_apply_end" if !paginated => {
                let status = text_of(event, "status");
                let failed = event.get("success").and_then(Value::as_bool) == Some(false)
                    || matches!(status, "failed" | "declined");
                let verdict = if failed {
                    ToolStatus::Error
                } else {
                    ToolStatus::Ok
                };
                self.judge(
                    text_of(event, "call_id"),
                    verdict,
                    status == "declined",
                    None,
                );
            }
            "mcp_tool_call_end" if !paginated => {
                // `Result<CallToolResult, String>` as serde writes it.
                let result = event.get("result");
                let failed = result.is_some_and(|r| r.get("Err").is_some())
                    || result
                        .and_then(|r| r.get("Ok"))
                        .and_then(|ok| ok.get("isError"))
                        .and_then(Value::as_bool)
                        == Some(true);
                let verdict = if failed {
                    ToolStatus::Error
                } else {
                    ToolStatus::Ok
                };
                self.judge(text_of(event, "call_id"), verdict, false, None);
            }
            // The turn is over (`task_started` is `TurnStarted`, and so on):
            // the answer is whole, and a call with no result by now isn't
            // going to get one.
            "task_started" | "turn_started" | "task_complete" | "turn_complete"
            | "turn_aborted" => {
                self.open = None;
                self.pending.clear();
                self.judged.clear();
            }
            _ => {}
        }
    }

    /// Whether a read could be carried on from here: no call is waiting for
    /// its result and no answer may have more lines to come.
    fn settled(&self) -> bool {
        self.pending.is_empty() && self.open.is_none()
    }
}

/// The header lines Codex puts before a command's output.
const HEADER_LINES: [&str; 7] = [
    "Chunk ID: ",
    "Wall time: ",
    "Exit code: ",
    "Process exited with code ",
    "Process running with session ID ",
    "Original token count: ",
    "Total output lines: ",
];

/// A command result's exit code and its output without the header, from any
/// of the three forms Codex has written. Text in none of them comes back
/// whole with no exit code.
fn exec_output(text: &str) -> (Option<i64>, Cow<'_, str>) {
    if text.trim_start().starts_with('{')
        && let Ok(value) = serde_json::from_str::<Value>(text)
        && let Some(exit) = value
            .get("metadata")
            .and_then(|m| m.get("exit_code"))
            .and_then(Value::as_i64)
    {
        return (Some(exit), Cow::Owned(text_of(&value, "output").to_owned()));
    }
    let mut exit = None;
    let mut at = 0;
    for line in text.split_inclusive('\n').take(HEADER_LINES.len() + 1) {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        at += line.len();
        if trimmed == "Output:" {
            return (exit, Cow::Borrowed(text.get(at..).unwrap_or_default()));
        }
        if !HEADER_LINES.iter().any(|h| trimmed.starts_with(h)) {
            break;
        }
        for marker in ["Exit code: ", "Process exited with code "] {
            if let Some(code) = trimmed.strip_prefix(marker) {
                exit = code.trim().parse().ok();
            }
        }
    }
    (None, Cow::Borrowed(text))
}

/// A command given as an argument list: the script when it is a shell run
/// on one (`bash -lc "..."`), else the words joined.
fn command_line(command: &Value) -> String {
    match command {
        Value::String(line) => line.clone(),
        Value::Array(words) => {
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            match words.as_slice() {
                [_, flag, script] if matches!(*flag, "-lc" | "-c") => (*script).to_owned(),
                _ => words.join(" "),
            }
        }
        _ => String::new(),
    }
}

/// A tool call from its name and arguments, with no result yet.
fn tool_call(name: &str, arguments: &Value) -> RawToolCall {
    let field = |key: &str| text_of(arguments, key);
    let (kind, summary) = match name {
        // The shell tool of each generation: `exec_command` now, `shell`
        // and `shell_command` before it, `local_shell_call` for a model
        // with its own, `write_stdin` typing into a command still running.
        "exec_command" => (ToolKind::Shell, field("cmd").to_owned()),
        "shell_command" => (ToolKind::Shell, field("command").to_owned()),
        "shell" | "container.exec" | "local_shell" => {
            let null = Value::Null;
            let command = arguments.get("command").unwrap_or(&null);
            // Older versions ran a patch through the shell tool.
            if let Some([program, patch]) = command.as_array().map(Vec::as_slice)
                && program.as_str() == Some("apply_patch")
            {
                return patch::call("apply_patch", patch.as_str().unwrap_or_default());
            }
            (ToolKind::Shell, command_line(command))
        }
        "write_stdin" => (ToolKind::Shell, field("chars").to_owned()),
        "apply_patch" => {
            // A freeform tool now (the patch is the whole input), a function
            // with an `input` argument before.
            let patch = arguments.as_str().unwrap_or_else(|| field("input"));
            return patch::call(name, patch);
        }
        "view_image" => (ToolKind::Read, field("path").to_owned()),
        "spawn_agent" | "send_input" | "followup_task" => {
            (ToolKind::Agent, field("message").to_owned())
        }
        _ => (ToolKind::Other, compact_json(arguments)),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: input_text(&summary),
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file: None,
    }
}

/// Read lines into one session. Returns it, and for each line whether the
/// log could be carried on from just after it.
fn build(meta: Option<&Value>, lines: &[&Value]) -> (Builder, Vec<bool>) {
    let mut builder = Builder::default();
    if let Some(meta) = meta {
        builder.meta(meta);
    }
    let mut safe = Vec::with_capacity(lines.len());
    for line in lines {
        builder.line(line);
        safe.push(builder.settled());
    }
    (builder, safe)
}

fn is_zstd(bytes: &[u8]) -> bool {
    bytes.starts_with(&ZSTD_MAGIC)
}

/// The first `limit` bytes of what `bytes` decompresses to, and whether
/// there was more. A stream that breaks partway gives what came before.
fn decompress(bytes: &[u8], limit: u64) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let Ok(decoder) = zstd::stream::read::Decoder::new(bytes) else {
        return (out, false);
    };
    let _ = decoder.take(limit.saturating_add(1)).read_to_end(&mut out);
    let more = out.len() as u64 > limit;
    out.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    (out, more)
}

/// Whether a line has the envelope every rollout since 0.44 has.
fn enveloped(line: &Value) -> bool {
    line.get("payload").is_some() && line.get("type").is_some_and(Value::is_string)
}

/// Whether a file's first line is the bare session record of a rollout from
/// before the envelope.
fn bare_meta(line: &Value) -> bool {
    line.get("payload").is_none()
        && line.get("type").is_none()
        && line.get("id").is_some_and(Value::is_string)
        && line.get("timestamp").is_some_and(Value::is_string)
}

impl Codex {
    fn parse_plain(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        let lines = jsonl::read(input.bytes, input.settled);
        if lines.lines.is_empty() && lines.skipped > 0 {
            return Err(ParseError::NotThisFormat(self.format()));
        }
        let events: Vec<&Value> = lines.lines.iter().map(|l| &l.value).collect();
        // The start of the file says who the session is, and only there.
        let head = if input.offset == 0 {
            Vec::new()
        } else {
            jsonl::sample(input.head, 1)
        };
        let first = if input.offset == 0 {
            events.first().copied()
        } else {
            head.first()
        };
        if !events.is_empty() && !events.iter().any(|line| enveloped(line)) {
            return Err(if first.is_some_and(bare_meta) {
                ParseError::Unsupported(
                    "this Codex rollout is from before version 0.44, whose format isn't read"
                        .to_owned(),
                )
            } else {
                ParseError::NotThisFormat(self.format())
            });
        }
        let meta = first
            .filter(|line| text_of(line, "type") == "session_meta")
            .and_then(|line| line.get("payload"))
            .filter(|_| input.offset > 0);
        let (mut session, safe) = build(meta, &events);
        let mut consumed = lines.complete;
        // A log still being written is read as far as the last point it can
        // be carried on from, and no further.
        if !input.settled && safe.last() == Some(&false) {
            match safe.iter().rposition(|&s| s) {
                Some(last) => {
                    consumed = lines.lines.get(last).map_or(0, |line| line.end);
                    session = build(meta, events.get(..=last).unwrap_or_default()).0;
                }
                None => {
                    consumed = 0;
                    session = Builder::default();
                }
            }
        }
        // The texts of an assistant turn's messages, joined once.
        for (index, parts) in std::mem::take(&mut session.texts) {
            if let Some(turn) = session.turns.get_mut(index) {
                turn.text = turn_text(&parts.join("\n\n"));
            }
        }
        session
            .turns
            .retain(|t| !(t.text.is_empty() && t.tool_calls.is_empty()));
        let mut sessions = Vec::new();
        if !session.turns.is_empty() {
            if session.id.is_empty() {
                // No session_meta in reach: the file's name ends in the id.
                session.id = id_from_name(input.name);
            }
            sessions.push(RawSession {
                client: Client::Codex,
                id: RawText::new(session.id),
                client_version: RawText::new(session.version),
                models: session.models.into_iter().map(RawText::new).collect(),
                project: RawText::new(folder_name(&session.cwd)),
                started_at: session.started,
                ended_at: session.ended,
                turns: session.turns,
                source: SourceRef::default(),
            });
        }
        Ok(Parsed {
            sessions,
            consumed: consumed as u64,
            skipped: lines.skipped,
        })
    }
}

/// `rollout-2026-11-20T10-15-02-<id>.jsonl`: the id, which is what follows
/// the time.
fn id_from_name(name: &str) -> String {
    let name = file_name(name);
    let stem = name.split(".jsonl").next().unwrap_or_default();
    stem.strip_prefix("rollout-")
        .and_then(|rest| rest.get(20..))
        .unwrap_or_default()
        .to_owned()
}

fn is_rollout(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.starts_with("rollout-") && (n.ends_with(".jsonl") || n.ends_with(".jsonl.zst"))
    })
}

impl Adapter for Codex {
    fn client(&self) -> Client {
        Client::Codex
    }

    fn format(&self) -> &'static str {
        "Codex rollout JSONL"
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = if is_zstd(input.head) {
            Cow::Owned(decompress(input.head, DETECT_BYTES).0)
        } else {
            Cow::Borrowed(input.head)
        };
        let sample = jsonl::sample(&head, 40);
        let meta = sample.first().is_some_and(|line| {
            text_of(line, "type") == "session_meta"
                && line.get("payload").is_some_and(|p| {
                    p.get("id").is_some_and(Value::is_string) && p.get("cwd").is_some()
                })
        });
        let lines = sample.iter().any(|line| {
            line.get("timestamp").is_some_and(Value::is_string)
                && line.get("payload").is_some_and(Value::is_object)
                && matches!(
                    text_of(line, "type"),
                    "response_item" | "event_msg" | "turn_context"
                )
                && line.get("payload").is_some_and(|p| {
                    p.get("type").is_some_and(Value::is_string) || p.get("model").is_some()
                })
        });
        let named = file_name(input.name).starts_with("rollout-");
        match (meta, lines) {
            (true, _) => 95,
            (false, true) => 80,
            // Old enough to be refused, but ours to refuse.
            (false, false) if named && sample.first().is_some_and(bare_meta) => 60,
            _ => 0,
        }
    }

    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if !is_zstd(input.bytes) {
            return self.parse_plain(input);
        }
        // Codex compresses a rollout once it is a week old and writes the
        // plain file back before adding to it, so a compressed one is whole.
        let (plain, more) = decompress(input.bytes, MAX_DECOMPRESSED);
        if more {
            return Err(ParseError::TooLarge(MAX_DECOMPRESSED));
        }
        let mut parsed = self.parse_plain(&Input::whole(input.name, &plain))?;
        parsed.consumed = input.bytes.len() as u64;
        Ok(parsed)
    }

    fn append_only(&self) -> bool {
        true
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let home = match env.var("CODEX_HOME") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join(".codex"),
        };
        home.map(|home| vec![home.join("sessions"), home.join("archived_sessions")])
            .unwrap_or_default()
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        // sessions/YYYY/MM/DD/rollout-*.jsonl, or flat in archived_sessions.
        let found = files_under(root, 3, &is_rollout);
        let plain: HashSet<&PathBuf> = found
            .iter()
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
            .collect();
        // Beside a plain file its compressed copy is stale, as Codex has it.
        found
            .iter()
            .filter(|p| {
                p.extension().and_then(|e| e.to_str()) != Some("zst")
                    || !plain.contains(&p.with_extension(""))
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_code_is_read_from_each_form_of_result() {
        let unified = "Chunk ID: 5f2a1c\nWall time: 4.3910 seconds\nProcess exited with code 101\nOriginal token count: 58\nOutput:\nrunning 1 test\n";
        assert_eq!(exec_output(unified), (Some(101), "running 1 test\n".into()));
        let shell = "Exit code: 0\nWall time: 4.3 seconds\nTotal output lines: 1\nOutput:\nok\n";
        assert_eq!(exec_output(shell), (Some(0), "ok\n".into()));
        let json = r#"{"output":"boom\n","metadata":{"exit_code":-1,"duration_seconds":0.1}}"#;
        assert_eq!(exec_output(json), (Some(-1), "boom\n".into()));
        // Still running: a header, and no exit code yet.
        let running = "Wall time: 10.0000 seconds\nProcess running with session ID 7\nOutput:\n";
        assert_eq!(exec_output(running), (None, "".into()));
        // Anything else is the output, whole.
        for plain in ["Exit code: 1\nnot a header\nOutput:\nx", "{\"a\":1}", ""] {
            assert_eq!(exec_output(plain), (None, plain.into()));
        }
    }

    #[test]
    fn a_shell_run_on_a_script_is_the_script() {
        let command = serde_json::json!(["/bin/bash", "-lc", "cargo test -p parser"]);
        assert_eq!(command_line(&command), "cargo test -p parser");
        assert_eq!(command_line(&serde_json::json!(["ls", "-la"])), "ls -la");
        assert_eq!(command_line(&serde_json::json!(7)), "");
    }

    #[test]
    fn the_id_is_the_end_of_the_files_name() {
        assert_eq!(
            id_from_name(
                "/x/rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl.zst"
            ),
            "01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f"
        );
        assert_eq!(id_from_name("rollout-é.jsonl"), "");
        assert_eq!(id_from_name("notes.txt"), "");
    }
    #[test]
    fn decompressing_stops_at_its_limit_and_says_there_was_more() {
        let plain = b"one line of a rollout\n".repeat(200);
        let packed = zstd::encode_all(&plain[..], 3).unwrap();
        assert!(is_zstd(&packed) && !is_zstd(&plain));

        let (all, more) = decompress(&packed, plain.len() as u64);
        assert!(!more);
        assert_eq!(all, plain);
        let (head, more) = decompress(&packed, 100);
        assert!(more, "the caller is told it didn't get the whole of it");
        assert_eq!(head, plain[..100]);
        // A stream that breaks partway gives what came before the break.
        let (partial, more) = decompress(&packed[..packed.len() - 4], u64::MAX);
        assert!(!more);
        assert!(plain.starts_with(&partial));
        // And bytes that only start like one give nothing.
        let (nothing, more) = decompress(&[0x28, 0xb5, 0x2f, 0xfd, 0xff, 0xff], 100);
        assert!(nothing.is_empty() && !more);
    }

    #[test]
    fn a_line_is_a_rollouts_by_its_envelope_or_its_bare_first_record() {
        let line = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert!(enveloped(&line(r#"{"type":"event_msg","payload":{}}"#)));
        assert!(!enveloped(&line(r#"{"type":"event_msg"}"#)));
        assert!(!enveloped(&line(r#"{"type":7,"payload":{}}"#)));
        assert!(bare_meta(&line(
            r#"{"id":"3f1c","timestamp":"2025-08-08T10:00:00.000Z"}"#
        )));
        for other in [
            r#"{"id":"3f1c"}"#,
            r#"{"id":7,"timestamp":"2025-08-08T10:00:00.000Z"}"#,
            r#"{"id":"3f1c","timestamp":"t","type":"message"}"#,
            r#"{"id":"3f1c","timestamp":"t","payload":{}}"#,
        ] {
            assert!(!bare_meta(&line(other)), "{other}");
        }
        assert!(is_rollout(Path::new(
            "/x/rollout-2026-11-20T10-15-02-abc.jsonl"
        )));
        assert!(is_rollout(Path::new("rollout-a.jsonl.zst")));
        assert!(!is_rollout(Path::new("rollout-a.json")));
        assert!(!is_rollout(Path::new("notes.jsonl")));
    }

    #[test]
    fn a_tool_is_known_by_its_name_whatever_generation_called_it() {
        let call = |name: &str, arguments: Value| {
            let made = tool_call(name, &arguments);
            (made.kind, made.status, made.file.is_some())
        };
        let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert_eq!(
            call("exec_command", json(r#"{"cmd":"ls"}"#)),
            (ToolKind::Shell, ToolStatus::Unknown, false)
        );
        assert_eq!(
            call("followup_task", json(r#"{"message":"carry on"}"#)).0,
            ToolKind::Agent
        );
        // A patch through the shell tool, and as a freeform tool's whole input.
        let patch = "*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch";
        let through_shell = Value::Array(vec!["apply_patch".into(), patch.into()]);
        assert!(call("shell", serde_json::json!({"command": through_shell})).2);
        assert!(call("apply_patch", Value::String(patch.to_owned())).2);
        // Three words that aren't a patch are a command like any other.
        assert_eq!(
            call("shell", json(r#"{"command":["apply_patch","a","b"]}"#)),
            (ToolKind::Shell, ToolStatus::Unknown, false)
        );
        assert_eq!(call("shell", json("{}")).0, ToolKind::Shell);
    }
}
