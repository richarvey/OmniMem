//! Each client the hook speaks for, and everything that differs between them:
//! how a tool call is refused, how a session is briefed, which turns are
//! briefed, and what a session's end leads to. Adding a client is adding a
//! variant and answering each `match` here; nothing else in the hook branches
//! on the client.
//!
//! Which tools are guarded is not here: OmniMem's OpenCode plugin speaks as
//! Claude Code with OpenCode's own tool names, so the guarded lists are keyed
//! by tool, in the hook itself.

use clap::ValueEnum;
use omnimem_transcripts::Client;
use serde_json::{Value, json};

/// Which agent is calling, which decides how the answer is written.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Agent {
    /// Claude Code, and OmniMem's OpenCode plugin, which speaks for OpenCode
    /// in Claude Code's terms.
    #[default]
    ClaudeCode,
    /// Mistral's Vibe CLI, whose hooks.toml hooks read `decision` and
    /// `hook_specific_output`.
    Vibe,
    /// Kiro, whose hooks read exit codes: 2 blocks a tool call with stderr
    /// as the reason, and what a hook prints otherwise joins the context.
    Kiro,
    /// Cursor, which only tells OmniMem that a session's work has stopped
    /// (its `stop` hook), for daydream to read the log.
    Cursor,
    /// OpenCode telling OmniMem a session has gone idle, for the same.
    #[value(name = "opencode")]
    OpenCode,
    /// Hermes Agent, whose shell hooks read `decision: block` for a tool
    /// call and `context` for what a turn should start with.
    Hermes,
}

/// What the hook hands back to its client.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Answer {
    /// One JSON object on stdout.
    Json(Value),
    /// Plain text on stdout.
    Text(String),
    /// The reason on stderr, then exit status 2: how Kiro is told no.
    Block(String),
}

impl Answer {
    pub(super) fn print(self) {
        match self {
            Self::Json(value) => println!("{value}"),
            Self::Text(text) => println!("{text}"),
            Self::Block(reason) => {
                eprintln!("{reason}");
                std::process::exit(2);
            }
        }
    }

    /// The JSON, for a test that knows this answer is JSON.
    #[cfg(test)]
    pub(super) fn json(self) -> Value {
        match self {
            Self::Json(value) => value,
            other => panic!("not a JSON answer: {other:?}"),
        }
    }
}

/// Where daydream reads a client's finished session from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LogSource {
    /// The file the payload's `transcript_path` names; nothing is queued
    /// without one (Cursor sends none when its transcripts are off).
    Transcript(Client),
    /// The client's own database, which needs no path.
    Database(Client),
}

/// What a client's session end leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SessionEnd {
    /// The log daydream is handed, when `DAYDREAM=hooks` asks for it.
    pub(super) log: LogSource,
    /// Whether the hook also writes a record of the session from its
    /// transcript, which it reads only in Claude Code's format.
    pub(super) record: bool,
}

impl Agent {
    /// How this client is told a tool call is refused, with `reason` for the
    /// model to read.
    pub(super) fn deny(self, reason: String) -> Answer {
        match self {
            // Vibe hands `reason` to the model as the tool's error.
            Self::Vibe => Answer::Json(json!({
                "decision": "deny",
                "reason": reason,
            })),
            // Hermes hands `reason` to the model as the tool's error too.
            Self::Hermes => Answer::Json(json!({
                "decision": "block",
                "reason": reason,
            })),
            // Kiro blocks on exit code 2 and hands stderr to the model.
            Self::Kiro => Answer::Block(reason),
            Self::ClaudeCode | Self::Cursor | Self::OpenCode => Answer::Json(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            })),
        }
    }

    /// Whether this session-start payload is one to brief. Hermes has no
    /// hook that briefs a new session, so its runs before every turn and
    /// speaks only on a session's first.
    pub(super) fn wants_briefing(self, payload: &Value) -> bool {
        match self {
            Self::Hermes => hermes_first_turn(payload),
            Self::ClaudeCode | Self::Vibe | Self::Kiro | Self::Cursor | Self::OpenCode => true,
        }
    }

    /// How this client is handed the `context` a session starts with.
    pub(super) fn brief(self, project: &str, context: &str) -> Answer {
        match self {
            // Kiro takes the text itself, so it has no JSON form.
            Self::Kiro => Answer::Text(context.to_owned()),
            // Hermes adds the context to the turn's message.
            Self::Hermes => Answer::Json(json!({ "context": context })),
            Self::ClaudeCode | Self::Cursor | Self::OpenCode => Answer::Json(json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": context,
                }
            })),
            // Vibe adds the context to the session's first message, out of
            // the person's sight, and shows `system_message` as the hook's line.
            Self::Vibe => Answer::Json(json!({
                "system_message": format!("Briefed on {project}"),
                "hook_specific_output": { "additional_context": context },
            })),
        }
    }

    /// What this client's session end leads to, or `None` when the hook
    /// ignores it.
    pub(super) fn session_end(self) -> Option<SessionEnd> {
        let end = |log, record| Some(SessionEnd { log, record });
        match self {
            Self::ClaudeCode => end(LogSource::Transcript(Client::ClaudeCode), true),
            Self::Cursor => end(LogSource::Transcript(Client::Cursor), false),
            // OpenCode keeps its sessions in one database, not a file each,
            // and so does Hermes.
            Self::OpenCode => end(LogSource::Database(Client::OpenCode), false),
            Self::Hermes => end(LogSource::Database(Client::Hermes), false),
            // Vibe's transcript isn't Claude Code's, and neither its hooks
            // nor Kiro's include this one, so a stray call records nothing
            // rather than misreading it.
            Self::Vibe | Self::Kiro => None,
        }
    }
}

/// Whether a Hermes `pre_llm_call` payload is for a session's first turn.
pub(super) fn hermes_first_turn(payload: &Value) -> bool {
    payload
        .pointer("/extra/is_first_turn")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}
