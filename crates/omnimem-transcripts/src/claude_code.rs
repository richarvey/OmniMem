//! Claude Code: `~/.claude/projects/<encoded cwd>/<session>.jsonl`, and a
//! subagent's own log beside it at `<session>/subagents/agent-<id>.jsonl`.
//!
//! Built from real session files written by Claude Code 2.1.290 to 2.1.326.
//! Each line is one event. The ones that carry the conversation are `user`
//! and `assistant`, each with an API-shaped `message`:
//!
//! - an assistant message arrives as several events, one per content block
//!   (`thinking`, `text`, `tool_use`), all with the same `message.id`
//! - a tool's result is a `user` event whose content is a `tool_result`
//!   block naming the `tool_use_id`. `is_error` says it failed, and a failed
//!   shell command's text starts `Exit code N`
//! - every such event carries `sessionId`, `cwd`, `version` and an RFC 3339
//!   `timestamp`; a subagent's also carry `agentId`
//!
//! Everything else (`api-request`, `attachment`, `mode`, `file-history-*`
//! and a dozen more) is bookkeeping and is skipped. `api-request-blob` in
//! particular repeats messages already seen and must never be read as turns.
//! So are `isMeta` user events (text the client injected) and a compaction's
//! summary of earlier turns, which is the model's recap and not a turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, files_under};
use crate::jsonl;
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::text::{clip_middle, compact_json, folder_name, parse_rfc3339};

pub struct ClaudeCode;

/// What a tool's input summary may run to before the gate sees it.
const INPUT_CHARS: usize = 4_000;
/// A tool's output is kept as its start and its end.
const OUTPUT_HEAD_CHARS: usize = 6_000;
const OUTPUT_TAIL_CHARS: usize = 2_000;
/// A pasted file can be megabytes; a turn's words are in its first part.
const TEXT_CHARS: usize = 400_000;

#[derive(Default)]
struct Builder {
    id: String,
    version: String,
    cwd: String,
    models: Vec<String>,
    started: Option<f64>,
    ended: Option<f64>,
    turns: Vec<RawTurn>,
    /// tool_use id to (turn, call) for calls with no result yet.
    pending: HashMap<String, (usize, usize)>,
    /// The `message.id` of the assistant turn being added to.
    open_message: Option<String>,
    /// The text blocks of each assistant turn, joined once it is whole.
    texts: HashMap<usize, Vec<String>>,
}

impl Builder {
    fn seen(&mut self, event: &Value) -> Option<f64> {
        let text = |name: &str| event.get(name).and_then(Value::as_str).unwrap_or_default();
        if self.version.is_empty() {
            text("version").clone_into(&mut self.version);
        }
        if self.cwd.is_empty() {
            text("cwd").clone_into(&mut self.cwd);
        }
        let ts = parse_rfc3339(text("timestamp"));
        if let Some(ts) = ts {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
        ts
    }

    fn user(&mut self, event: &Value) {
        let ts = self.seen(event);
        self.open_message = None;
        if event.get("isMeta").and_then(Value::as_bool) == Some(true)
            || event.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
        {
            return;
        }
        let content = event.get("message").and_then(|m| m.get("content"));
        let mut said = String::new();
        match content {
            Some(Value::String(text)) => said.push_str(text),
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                if !said.is_empty() {
                                    said.push_str("\n\n");
                                }
                                said.push_str(text);
                            }
                        }
                        Some("tool_result") => self.tool_result(block, event, ts),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if !said.trim().is_empty() {
            self.turns.push(RawTurn {
                role: Role::User,
                text: RawText::new(clip_middle(&said, TEXT_CHARS, 0)),
                ts,
                tool_calls: Vec::new(),
            });
        }
    }

    fn tool_result(&mut self, block: &Value, event: &Value, ts: Option<f64>) {
        let mut output = match block.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        let mut failed = block.get("is_error").and_then(Value::as_bool) == Some(true);
        let interrupted = event
            .get("toolUseResult")
            .and_then(|r| r.get("interrupted"))
            .and_then(Value::as_bool)
            == Some(true);
        if interrupted {
            failed = true;
            output.insert_str(0, "[interrupted]\n");
        }
        let exit_code = exit_code_of(&output);
        let output = RawText::new(clip_middle(&output, OUTPUT_HEAD_CHARS, OUTPUT_TAIL_CHARS));
        let id = block
            .get("tool_use_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some((turn, call)) = self.pending.remove(id) {
            let call = &mut self.turns[turn].tool_calls[call];
            call.status = if failed {
                ToolStatus::Error
            } else {
                ToolStatus::Ok
            };
            call.exit_code = exit_code.or((call.kind == ToolKind::Shell && !failed).then_some(0));
            call.output = output;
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
                    output,
                    status: if failed {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    },
                    exit_code,
                    file: None,
                }],
            });
        }
    }

    fn assistant(&mut self, event: &Value) {
        let ts = self.seen(event);
        let Some(message) = event.get("message") else {
            return;
        };
        if let Some(model) = message.get("model").and_then(Value::as_str)
            && !model.is_empty()
            && model != "<synthetic>"
            && !self.models.iter().any(|m| m == model)
        {
            self.models.push(model.to_owned());
        }
        let message_id = message
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let continues = !message_id.is_empty()
            && self.open_message.as_deref() == Some(message_id)
            && self.turns.last().is_some_and(|t| t.role == Role::Assistant);
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut ids = Vec::new();
        for block in message
            .get("content")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(part) = block.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(part);
                    }
                }
                Some("tool_use") => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let null = Value::Null;
                    calls.push(tool_call(name, block.get("input").unwrap_or(&null)));
                    ids.push(
                        block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    );
                }
                // `thinking` is the model's own working, and often only a
                // signature: not part of what was said or done.
                _ => {}
            }
        }
        if text.trim().is_empty() && calls.is_empty() {
            if !continues {
                self.open_message = Some(message_id.to_owned()).filter(|id| !id.is_empty());
                self.turns.push(RawTurn {
                    role: Role::Assistant,
                    text: RawText::default(),
                    ts,
                    tool_calls: Vec::new(),
                });
            }
            return;
        }
        if !continues {
            self.turns.push(RawTurn {
                role: Role::Assistant,
                text: RawText::default(),
                ts,
                tool_calls: Vec::new(),
            });
            self.open_message = Some(message_id.to_owned()).filter(|id| !id.is_empty());
        }
        let index = self.turns.len() - 1;
        self.texts.entry(index).or_default().push(text);
        let turn = &mut self.turns[index];
        for (call, id) in calls.into_iter().zip(ids) {
            if !id.is_empty() {
                self.pending.insert(id, (index, turn.tool_calls.len()));
            }
            turn.tool_calls.push(call);
        }
    }
}

/// `Exit code 101` at the start of a failed command's output.
fn exit_code_of(output: &str) -> Option<i64> {
    let rest = output.strip_prefix("[interrupted]\n").unwrap_or(output);
    let rest = rest.trim_start().strip_prefix("Exit code ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// A tool call from its name and input, with no result yet.
fn tool_call(name: &str, input: &Value) -> RawToolCall {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
    let path = |key: &str| RawFileChange {
        path: RawText::from(field(key)),
        before: None,
        after: None,
    };
    let (kind, summary, file) = match name {
        "Bash" => (ToolKind::Shell, field("command").to_owned(), None),
        "Edit" => (
            ToolKind::Edit,
            field("file_path").to_owned(),
            Some(RawFileChange {
                before: Some(RawText::from(field("old_string"))),
                after: Some(RawText::from(field("new_string"))),
                ..path("file_path")
            }),
        ),
        "MultiEdit" => (
            ToolKind::Edit,
            field("file_path").to_owned(),
            Some(path("file_path")),
        ),
        "NotebookEdit" => (
            ToolKind::Edit,
            field("notebook_path").to_owned(),
            Some(path("notebook_path")),
        ),
        "Write" => (
            ToolKind::Write,
            field("file_path").to_owned(),
            Some(RawFileChange {
                after: Some(RawText::from(field("content"))),
                ..path("file_path")
            }),
        ),
        "Read" => (ToolKind::Read, field("file_path").to_owned(), None),
        "Grep" | "Glob" => (ToolKind::Search, field("pattern").to_owned(), None),
        "WebSearch" | "ToolSearch" => (ToolKind::Search, field("query").to_owned(), None),
        "WebFetch" => (ToolKind::Fetch, field("url").to_owned(), None),
        "Agent" | "Task" => (ToolKind::Agent, field("description").to_owned(), None),
        _ => (ToolKind::Other, compact_json(input), None),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: RawText::new(clip_middle(&summary, INPUT_CHARS, 0)),
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

/// Which session an event belongs to: its `sessionId`, and for a subagent's
/// events its `agentId` too, since a subagent's log is a session of its own.
fn session_key(event: &Value) -> Option<String> {
    let session = event
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(
        match event
            .get("agentId")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
        {
            Some(agent) => format!("{session}/agent-{agent}"),
            None => session.to_owned(),
        },
    )
}

/// Read events into sessions. Returns them, and for each event whether the
/// log could be carried on from just after it: nothing is waiting for a tool
/// result, and the event isn't part of an assistant message that may have
/// more blocks to come.
fn build(events: &[&Value]) -> (Vec<Builder>, Vec<bool>) {
    let mut order: Vec<String> = Vec::new();
    let mut builders: HashMap<String, Builder> = HashMap::new();
    let mut safe = Vec::with_capacity(events.len());
    for event in events {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if matches!(kind, "user" | "assistant")
            && let Some(key) = session_key(event)
        {
            let builder = builders.entry(key.clone()).or_insert_with(|| {
                order.push(key.clone());
                Builder {
                    id: key,
                    ..Builder::default()
                }
            });
            if kind == "user" {
                builder.user(event);
            } else {
                builder.assistant(event);
            }
        }
        safe.push(kind != "assistant" && builders.values().all(|b| b.pending.is_empty()));
    }
    let sessions = order
        .into_iter()
        .filter_map(|key| builders.remove(&key))
        .collect();
    (sessions, safe)
}

impl Adapter for ClaudeCode {
    fn client(&self) -> Client {
        Client::ClaudeCode
    }

    fn format(&self) -> &'static str {
        "Claude Code JSONL"
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let sample = jsonl::sample(input.head, 40);
        let conversation = sample.iter().any(|e| {
            matches!(
                e.get("type").and_then(Value::as_str),
                Some("user" | "assistant")
            ) && e.get("sessionId").is_some_and(Value::is_string)
                && e.get("message").is_some_and(Value::is_object)
                && (e.get("parentUuid").is_some() || e.get("isSidechain").is_some())
        });
        let bookkeeping = sample.iter().any(|e| {
            e.get("sessionId").is_some_and(Value::is_string)
                && matches!(
                    e.get("type").and_then(Value::as_str),
                    Some(
                        "mode"
                            | "permission-mode"
                            | "session-owner"
                            | "file-history-snapshot"
                            | "last-prompt"
                            | "ai-title"
                    )
                )
        });
        let named = input.name.replace('\\', "/").contains("/.claude/projects/");
        match (conversation, bookkeeping) {
            (true, _) => 95,
            (false, true) => 80,
            (false, false) if named && !sample.is_empty() => 30,
            _ => 0,
        }
    }

    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        let lines = jsonl::read(input.bytes, input.settled);
        if lines.lines.is_empty() && lines.skipped > 0 {
            return Err(ParseError::NotThisFormat(self.format()));
        }
        let events: Vec<&Value> = lines.lines.iter().map(|l| &l.value).collect();
        let (mut sessions, safe) = build(&events);
        let mut consumed = lines.complete;
        // A log still being written is read as far as the last point it can
        // be carried on from, and no further.
        if !input.settled && safe.last() == Some(&false) {
            match safe.iter().rposition(|&s| s) {
                Some(last) => {
                    consumed = lines.lines[last].end;
                    sessions = build(&events[..=last]).0;
                }
                None => {
                    consumed = 0;
                    sessions = Vec::new();
                }
            }
        }
        let sessions = sessions
            .into_iter()
            .filter(|b| !b.turns.is_empty())
            .map(|mut b| {
                // The texts of an assistant turn's blocks, joined once.
                for (index, parts) in std::mem::take(&mut b.texts) {
                    let joined = parts
                        .into_iter()
                        .filter(|p| !p.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    b.turns[index].text = RawText::new(clip_middle(&joined, TEXT_CHARS, 0));
                }
                // A message that was only the model's thinking said nothing.
                b.turns
                    .retain(|t| !(t.text.is_empty() && t.tool_calls.is_empty()));
                RawSession {
                    client: Client::ClaudeCode,
                    id: RawText::new(b.id),
                    client_version: RawText::new(b.version),
                    models: b.models.into_iter().map(RawText::new).collect(),
                    project: RawText::new(folder_name(&b.cwd)),
                    started_at: b.started,
                    ended_at: b.ended,
                    turns: b.turns,
                    source: SourceRef::default(),
                }
            })
            .collect();
        Ok(Parsed {
            sessions,
            consumed: consumed as u64,
            skipped: lines.skipped,
        })
    }

    fn append_only(&self) -> bool {
        true
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        match env.var("CLAUDE_CONFIG_DIR") {
            Some(dir) => vec![PathBuf::from(dir).join("projects")],
            None => env.home_join(".claude/projects").into_iter().collect(),
        }
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        files_under(root, 3, &|path| {
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                return false;
            }
            let depth = path
                .strip_prefix(root)
                .map_or(0, |rest| rest.components().count());
            let in_subagents = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                == Some("subagents");
            // <project>/<session>.jsonl, or <project>/<session>/subagents/agent-<id>.jsonl
            depth == 2 || (depth == 4 && in_subagents)
        })
    }
}
