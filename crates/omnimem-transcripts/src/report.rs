//! A session an agent reports itself, through `submit_session_log`.
//!
//! Some clients keep no files OmniMem can read: claude.ai, Claude Desktop,
//! Le Chat, Lumo, GitLab Duo. For those the agent sends its own session as a
//! list of turns. This turns that list into the same [`RawSession`] an
//! adapter makes from a file, so it goes through the gate and the detectors
//! like any other.
//!
//! What arrives is what the model chose to report, so it is marked as such
//! by whoever records it and counts half. Nothing here trusts it further
//! than a file: every string becomes [`RawText`].

use omnimem_scrub::RawText;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::adapter::ParseError;
use crate::model::{
    Client, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::text::clip_middle;

/// The most turns one report may hold.
pub const MAX_REPORTED_TURNS: usize = 2_000;
/// The most characters of one turn's text, a tool's input or its output.
const TEXT_CHARS: usize = 50_000;
const INPUT_CHARS: usize = 4_000;
const OUTPUT_HEAD_CHARS: usize = 6_000;
const OUTPUT_TAIL_CHARS: usize = 2_000;

/// What kind of tool a name suggests, for a client OmniMem has no table for.
pub fn kind_from_name(name: &str) -> ToolKind {
    let lower = name.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if has(&["bash", "shell", "terminal", "exec", "command", "run_"]) {
        ToolKind::Shell
    } else if has(&["edit", "patch", "replace"]) {
        ToolKind::Edit
    } else if has(&["write", "create_file", "save"]) {
        ToolKind::Write
    } else if has(&["read", "view", "open_file", "cat"]) {
        ToolKind::Read
    } else if has(&["search", "grep", "glob", "find"]) {
        ToolKind::Search
    } else if has(&["fetch", "http", "browse", "web", "url"]) {
        ToolKind::Fetch
    } else if has(&["agent", "task", "delegate"]) {
        ToolKind::Agent
    } else {
        ToolKind::Other
    }
}

fn text_of<'a>(turn: &'a Value, names: &[&str]) -> &'a str {
    names
        .iter()
        .find_map(|n| turn.get(*n).and_then(Value::as_str))
        .unwrap_or_default()
}

/// Build a session from the turns an agent reported.
///
/// Each turn is an object with a `role` (`user`, `assistant`, `system` or
/// `tool`) and `text`. A turn that used a tool adds `tool` (its name) and
/// may add `input`, `output`, `outcome` (`ok` or `error`) and `exit_code`.
/// `session_id` names the session when the agent knows it; otherwise the
/// session is known by a hash of what was reported, so the same report sent
/// twice is one session. `project` is filed as given.
pub fn from_report(
    client: Client,
    session_id: Option<&str>,
    model: Option<&str>,
    project: Option<&str>,
    turns: &[Value],
) -> Result<RawSession, ParseError> {
    if turns.is_empty() {
        return Err(ParseError::Unsupported(
            "a session log needs at least one turn".to_owned(),
        ));
    }
    if turns.len() > MAX_REPORTED_TURNS {
        return Err(ParseError::Unsupported(format!(
            "a session log may hold {MAX_REPORTED_TURNS} turns at most, and this has {}",
            turns.len()
        )));
    }
    let mut hasher = Sha256::new();
    let mut out = Vec::with_capacity(turns.len());
    for (index, turn) in turns.iter().enumerate() {
        if !turn.is_object() {
            return Err(ParseError::Unsupported(format!(
                "turn {} is not an object",
                index + 1
            )));
        }
        let role = match text_of(turn, &["role"]).to_ascii_lowercase().as_str() {
            "user" | "human" => Role::User,
            "assistant" | "agent" | "model" | "ai" => Role::Assistant,
            "system" => Role::System,
            "tool" => Role::Tool,
            _ => {
                return Err(ParseError::Unsupported(format!(
                    "turn {} needs a role: user, assistant, system or tool",
                    index + 1
                )));
            }
        };
        let text = text_of(turn, &["text", "content"]);
        let tool = text_of(turn, &["tool", "tool_name"]);
        hasher.update(role.as_str().as_bytes());
        hasher.update([0]);
        hasher.update(text.as_bytes());
        hasher.update([0]);
        hasher.update(tool.as_bytes());
        hasher.update([0xff]);
        let mut tool_calls = Vec::new();
        if !tool.trim().is_empty() {
            let exit_code = turn.get("exit_code").and_then(Value::as_i64);
            let status = match text_of(turn, &["outcome", "status"])
                .to_ascii_lowercase()
                .as_str()
            {
                "ok" | "success" | "succeeded" | "passed" => ToolStatus::Ok,
                "error" | "failed" | "failure" | "fail" => ToolStatus::Error,
                _ => match exit_code {
                    Some(0) => ToolStatus::Ok,
                    Some(_) => ToolStatus::Error,
                    None => ToolStatus::Unknown,
                },
            };
            tool_calls.push(RawToolCall {
                name: RawText::from(tool),
                kind: kind_from_name(tool),
                input: RawText::new(clip_middle(
                    text_of(turn, &["input", "command"]),
                    INPUT_CHARS,
                    0,
                )),
                output: RawText::new(clip_middle(
                    text_of(turn, &["output", "result"]),
                    OUTPUT_HEAD_CHARS,
                    OUTPUT_TAIL_CHARS,
                )),
                status,
                exit_code,
                file: None,
            });
        }
        out.push(RawTurn {
            role,
            text: RawText::new(clip_middle(text, TEXT_CHARS, 0)),
            ts: None,
            tool_calls,
        });
    }
    let digest = hasher.finalize();
    let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let id = match session_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => clip_middle(id, 200, 0),
        None => format!("reported-{}", &sha256[..24]),
    };
    Ok(RawSession {
        client,
        id: RawText::new(id),
        client_version: RawText::default(),
        models: model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| vec![RawText::new(clip_middle(m, 200, 0))])
            .unwrap_or_default(),
        project: RawText::new(clip_middle(project.unwrap_or_default().trim(), 200, 0)),
        started_at: None,
        ended_at: None,
        turns: out,
        source: SourceRef {
            path: String::new(),
            sha256,
            byte_start: 0,
            byte_end: 0,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnimem_scrub::Scrubber;
    use serde_json::json;

    fn turns() -> Vec<Value> {
        vec![
            json!({"role": "user", "text": "Why does the deploy fail?"}),
            json!({"role": "assistant", "text": "Running it.", "tool": "run_command", "input": "flyctl deploy", "output": "Error: 503", "outcome": "error", "exit_code": 1}),
            json!({"role": "assistant", "text": "The registry is refusing the push."}),
        ]
    }

    #[test]
    fn a_report_becomes_a_session_like_any_other() {
        let raw = from_report(
            Client::ClaudeAi,
            None,
            Some("claude-opus-5-5"),
            Some("tide-tables"),
            &turns(),
        )
        .unwrap();
        let gate = Scrubber::builder().build().unwrap();
        let (session, _) = crate::scrub(raw, &gate, 0, None);
        assert_eq!(session.client, Client::ClaudeAi);
        assert!(session.id.as_str().starts_with("reported-"));
        assert_eq!(session.project.as_str(), "tide-tables");
        assert_eq!(session.turns.len(), 3);
        let call = &session.turns[1].tool_calls[0];
        assert_eq!(
            (call.kind, call.status, call.exit_code),
            (ToolKind::Shell, ToolStatus::Error, Some(1))
        );
        assert_eq!(call.error_class, Some(crate::ErrorClass::ServerError));
    }

    #[test]
    fn the_same_report_is_the_same_session_and_a_named_one_keeps_its_name() {
        let id = |raw: RawSession| {
            Scrubber::builder()
                .build()
                .unwrap()
                .scan(&raw.id)
                .0
                .into_string()
        };
        let a = from_report(Client::Lumo, None, None, None, &turns()).unwrap();
        let b = from_report(Client::Lumo, None, None, None, &turns()).unwrap();
        assert_eq!(a.source.sha256, b.source.sha256);
        assert_eq!(id(a), id(b));
        let mut other = turns();
        other[2]["text"] = json!("Something else.");
        let c = from_report(Client::Lumo, None, None, None, &other).unwrap();
        assert_ne!(
            id(c),
            id(from_report(Client::Lumo, None, None, None, &turns()).unwrap())
        );
        let named = from_report(Client::Lumo, Some(" chat-42 "), None, None, &turns()).unwrap();
        assert_eq!(id(named), "chat-42");
    }

    #[test]
    fn a_report_that_is_not_one_is_refused_without_quoting_it() {
        assert!(from_report(Client::Lumo, None, None, None, &[]).is_err());
        let planted = "something-in-the-wrong-place";
        for bad in [
            json!([planted]),
            json!({"text": planted}),
            json!({"role": planted, "text": "x"}),
        ] {
            let error = from_report(Client::Lumo, None, None, None, &[bad]).unwrap_err();
            assert!(!error.to_string().contains(planted));
        }
        let many = vec![json!({"role": "user", "text": "x"}); MAX_REPORTED_TURNS + 1];
        assert!(from_report(Client::Lumo, None, None, None, &many).is_err());
    }

    #[test]
    fn a_tools_kind_is_guessed_from_its_name() {
        for (name, kind) in [
            ("Bash", ToolKind::Shell),
            ("run_terminal_cmd", ToolKind::Shell),
            ("str_replace_editor", ToolKind::Edit),
            ("write_file", ToolKind::Write),
            ("web_search", ToolKind::Search),
            ("mcp__omnimem__recall", ToolKind::Other),
        ] {
            assert_eq!(kind_from_name(name), kind, "{name}");
        }
    }
}
