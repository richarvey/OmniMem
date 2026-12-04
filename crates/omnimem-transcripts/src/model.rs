//! One shape for a session, whichever client wrote it.
//!
//! There are two of everything. An adapter produces the `Raw*` types, whose
//! text is [`RawText`] and can't be printed or stored. [`crate::scrub`] turns
//! them into [`Session`], [`Turn`] and [`ToolCall`], whose text is
//! [`CleanText`], and that is the only way to make one.
//!
//! Where OpenTelemetry's GenAI conventions name the same thing, this is how
//! they line up, so an OTLP receiver can map onto the model later:
//!
//! | Here | OpenTelemetry GenAI |
//! |---|---|
//! | `Session::id` | `gen_ai.conversation.id` |
//! | `Session::client` | `gen_ai.agent.name` |
//! | `Session::client_version` | `gen_ai.agent.version` |
//! | `Session::models` | `gen_ai.response.model` |
//! | `Turn::role` (`user`, `assistant`, `system`, `tool`) | the role of a `gen_ai.*.message` |
//! | `ToolCall::name` | `gen_ai.tool.name` |
//! | `ToolCall::error_class` | `error.type` |

use omnimem_scrub::{CleanText, RawText};
use serde::Serialize;

/// The clients OmniMem has a guide for, and so a route for their sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    ClaudeAi,
    Codex,
    Cursor,
    Copilot,
    GitlabDuo,
    Hermes,
    Kiro,
    LeChat,
    Lumo,
    OpenCode,
    OpenDesign,
    Vibe,
}

impl Client {
    pub const ALL: [Self; 14] = [
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::ClaudeAi,
        Self::Codex,
        Self::Cursor,
        Self::Copilot,
        Self::GitlabDuo,
        Self::Hermes,
        Self::Kiro,
        Self::LeChat,
        Self::Lumo,
        Self::OpenCode,
        Self::OpenDesign,
        Self::Vibe,
    ];

    /// The id used in settings (`DAYDREAM_SOURCES`), the store and the CLI.
    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::ClaudeDesktop => "claude-desktop",
            Self::ClaudeAi => "claude-ai",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Copilot => "copilot",
            Self::GitlabDuo => "gitlab-duo",
            Self::Hermes => "hermes",
            Self::Kiro => "kiro",
            Self::LeChat => "le-chat",
            Self::Lumo => "lumo",
            Self::OpenCode => "opencode",
            Self::OpenDesign => "open-design",
            Self::Vibe => "vibe",
        }
    }

    /// What a person calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::ClaudeAi => "claude.ai",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::Copilot => "GitHub Copilot",
            Self::GitlabDuo => "GitLab Duo",
            Self::Hermes => "Hermes Agent",
            Self::Kiro => "Kiro",
            Self::LeChat => "Mistral Le Chat",
            Self::Lumo => "Lumo",
            Self::OpenCode => "OpenCode",
            Self::OpenDesign => "Open Design",
            Self::Vibe => "Mistral Vibe",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        let id = id.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|c| c.id() == id)
    }
}

impl std::fmt::Display for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

/// Who a turn is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
    /// A tool result that arrived with no call to attach it to.
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::Tool => "tool",
        }
    }
}

/// What a tool does, whatever the client calls it: `Bash`, `shell`,
/// `execute_bash` and `run_terminal_cmd` are all [`ToolKind::Shell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Shell,
    /// Changes part of a file.
    Edit,
    /// Writes a whole file.
    Write,
    Read,
    Search,
    Fetch,
    /// Hands work to another agent.
    Agent,
    Other,
}

impl ToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Read => "read",
            Self::Search => "search",
            Self::Fetch => "fetch",
            Self::Agent => "agent",
            Self::Other => "other",
        }
    }
}

/// How a tool call ended, as far as the log says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Error,
    /// The log has the call and no result for it.
    Unknown,
}

impl ToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Unknown => "unknown",
        }
    }
}

/// Why a tool call failed, worked out from its (scrubbed) output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// OmniMem's own PreToolUse refusal: the graveyard doing its job.
    OmnimemGuard,
    /// The person said no, or the client's permission rules did.
    Declined,
    Interrupted,
    Timeout,
    CompileError,
    TestFailure,
    NotFound,
    PermissionDenied,
    /// An HTTP 4xx.
    ClientError,
    /// An HTTP 5xx.
    ServerError,
    Network,
    /// The tool was called with input it refused.
    InvalidInput,
    /// The call reported how a CI run ended, and it had failed.
    CiFailure,
    /// It failed and nothing more specific fits.
    Other,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OmnimemGuard => "omnimem_guard",
            Self::Declined => "declined",
            Self::Interrupted => "interrupted",
            Self::Timeout => "timeout",
            Self::CompileError => "compile_error",
            Self::TestFailure => "test_failure",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::ClientError => "http_4xx",
            Self::ServerError => "http_5xx",
            Self::Network => "network",
            Self::InvalidInput => "invalid_input",
            Self::CiFailure => "ci_failure",
            Self::Other => "other",
        }
    }
}

/// Where a session was read from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SourceRef {
    /// The file, or the name of the upload. Empty for an agent's own report.
    pub path: String,
    /// SHA-256 (hex) of the bytes the session was read from.
    pub sha256: String,
    pub byte_start: u64,
    pub byte_end: u64,
}

/// A file a tool call wrote to, with the text it replaced and the text it
/// left when the call says them. The gate turns each into a keyed hash
/// ([`omnimem_scrub::Scrubber::keyed_hash`]) and the text goes no further.
#[derive(Debug, Default)]
pub struct RawFileChange {
    pub path: RawText,
    pub before: Option<RawText>,
    pub after: Option<RawText>,
}

/// A tool call as an adapter read it.
#[derive(Debug)]
pub struct RawToolCall {
    pub name: RawText,
    pub kind: ToolKind,
    /// The part of the input that says what was asked: the command, the
    /// path, or the arguments as compact JSON.
    pub input: RawText,
    /// The result's text, already cut to a sensible length.
    pub output: RawText,
    pub status: ToolStatus,
    pub exit_code: Option<i64>,
    pub file: Option<RawFileChange>,
}

/// A turn as an adapter read it.
#[derive(Debug)]
pub struct RawTurn {
    pub role: Role,
    pub text: RawText,
    /// Unix seconds.
    pub ts: Option<f64>,
    pub tool_calls: Vec<RawToolCall>,
}

/// A session as an adapter read it. Nothing here can be printed or stored:
/// [`crate::scrub`] is the way on.
#[derive(Debug)]
pub struct RawSession {
    pub client: Client,
    pub id: RawText,
    pub client_version: RawText,
    pub models: Vec<RawText>,
    /// The working folder's own name: what the project is called when
    /// nobody says otherwise.
    pub project: RawText,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub turns: Vec<RawTurn>,
    /// Filled in by whoever read the bytes; an adapter leaves it empty.
    pub source: SourceRef,
}

/// A file a tool call wrote to. `before` and `after` are keyed hashes of the
/// text replaced and the text left: equal hashes mean the same content, which
/// is all the revert detector needs, and the content itself isn't kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: CleanText,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A tool call, scrubbed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolCall {
    pub name: CleanText,
    pub kind: ToolKind,
    pub input_summary: CleanText,
    /// The start of the result, enough to say what went wrong.
    pub output_excerpt: CleanText,
    pub status: ToolStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_class: Option<ErrorClass>,
    /// The client recorded this call as having worked, and its own output
    /// says it didn't (`outcome.rs`): `status` is then `Error`, and this
    /// says where that came from.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
    /// What the call said of a CI run, when it reported one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<FileChange>,
}

/// How a CI run stood when a call asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CiOutcome {
    Passed,
    Failed,
    /// Still under way, or ended neither way (cancelled, skipped).
    Pending,
}

/// A turn, scrubbed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Turn {
    pub index: u32,
    pub role: Role,
    pub text: CleanText,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
}

/// A session, scrubbed: what everything after the gate works with.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Session {
    pub client: Client,
    pub id: CleanText,
    pub client_version: CleanText,
    pub models: Vec<CleanText>,
    pub project: CleanText,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub source: SourceRef,
    pub turns: Vec<Turn>,
}
