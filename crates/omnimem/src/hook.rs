//! `omnimem hook`: stop a known dead end before the agent runs it.
//!
//! Recall only helps an agent that asks. Measured on the dead-end benchmark,
//! agents with the server attached asked nothing at all: across ten runs they
//! made zero memory calls and went straight to the crate the project had
//! already abandoned. What changed the outcome was catching the proposal at
//! the point of action.
//!
//! Claude Code calls a PreToolUse hook with one JSON object on stdin and reads
//! one on stdout. Returning `permissionDecision: "deny"` stops the call and
//! hands the reason to the model, which is where the memory goes: what was
//! abandoned, why, and what worked instead. A refusal that says only "not
//! that" leaves the agent to rediscover the answer, which is the work the
//! graveyard exists to save.
//!
//! Two rules keep this from making stale memory unfalsifiable:
//!
//! * Only tools that change something are guarded. Read, Glob and Grep are
//!   never blocked, because reading is how an agent checks whether a warning
//!   still holds, and a Bash command is guarded only when it mutates: listing
//!   `vendor/kestrel-rs` is investigation, `cargo add kestrel-rs` is a proposal.
//! * It fails open. Any error, any unreadable store, anything unexpected, and
//!   the call proceeds. A memory system that blocks work when it is unwell is
//!   worse than one that forgets.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use clap::ValueEnum;
use omnimem_core::{EmbeddingError, TextEmbedder};
use omnimem_engine::{AbandonedWarning, Engine, EngineConfig, RememberOptions};
use omnimem_store::Store;
use serde_json::{Value, json};

/// Tools that put something in place. Read/Glob/Grep are deliberately absent.
pub(crate) const GUARDED: [&str; 5] = ["Edit", "MultiEdit", "Write", "NotebookEdit", "Bash"];

/// The same tools as OpenCode names them, for its plugin (`opencode-plugin.js`
/// in omnimem-app), which hands its tool calls to this hook as they are. The
/// plugin keeps the same list as `GUARDED`, so it doesn't start omnimem for a
/// read; change both together.
/// 2.x calls them `shell`, `edit`, `write` and `patch`; 1.x has `bash`,
/// `multiedit` and `apply_patch` (`edit` and `write` too).
const OPENCODE_GUARDED: [&str; 7] = [
    "edit",
    "multiedit",
    "write",
    "bash",
    "shell",
    "apply_patch",
    "patch",
];

/// The same tools as Mistral's Vibe names them in a hook's payload, always
/// by their qualified names (`process.start` is how a background command
/// starts, so it is a shell too). Vibe passes their arguments under the
/// same names as Claude Code's (`new_string`, `content`, `command`). The
/// `match` in the hooks Vibe is given (`omnimem_app::vibe::HOOKS`) names the
/// same tools by their short names.
const VIBE_GUARDED: [&str; 4] = [
    "file_system.edit",
    "file_system.write_file",
    "file_system.bash",
    "process.start",
];

/// The same tools as Kiro names them. Its CLI calls its shell
/// `execute_bash` (`execute_cmd` on Windows) and its file writes `fs_write`,
/// whose `command` is the kind of write (`create`, `str_replace`, `append`,
/// `insert`) rather than a shell command; later versions group them as
/// `shell` and `write`, which OpenCode's names already cover. The IDE's are
/// `executeBash`/`executePwsh`, `fsWrite`, `fsAppend` and `strReplace`. Kiro's
/// hook has no matcher (`omnimem_app::kiro::HOOKS`), so this list is what
/// decides which calls are checked.
const KIRO_GUARDED: [&str; 8] = [
    "execute_bash",
    "execute_cmd",
    "fs_write",
    "executeBash",
    "executePwsh",
    "fsWrite",
    "fsAppend",
    "strReplace",
];

/// The same tools as Hermes Agent names them: its shell is `terminal`, a
/// whole-file write `write_file` (`content`), and an edit `patch`, which
/// carries a replacement's `new_string` or, in its patch mode, a `*** Begin
/// Patch` document in `patch`. The `matcher` of the hook Hermes is given
/// (`omnimem_app::hermes::HOOKS`) names the same tools.
const HERMES_GUARDED: [&str; 3] = ["terminal", "write_file", "patch"];

/// Shell fragments that mean a command changes something rather than looks.
const MUTATING: [&str; 11] = [
    "cargo add",
    "cargo install",
    "sed -i",
    "tee ",
    ">",
    "mv ",
    "cp ",
    "patch",
    "git apply",
    "perl -i",
    "npm install",
];

/// Longest session record written at close. Long enough for a closing summary,
/// short enough that a session log cannot crowd out deliberate memories.
const MAX_RECORD_CHARS: usize = 2000;

/// Longest briefing injected at session start. A briefing is paid for in every
/// message of the session that follows, so it stays a summary: the graveyard
/// and the current state, not the whole store.
const MAX_BRIEFING_CHARS: usize = 6000;

/// Longest proposal we search on. Whole-file writes are common and the
/// graveyard scan is keyword-based, so more than this buys nothing.
const MAX_QUERY_CHARS: usize = 4000;

/// Never embeds anything. The graveyard scan is keyword-based, and a hook runs
/// on every tool call, so loading the real model here would cost about a
/// second each time for a vector nothing reads.
struct NoEmbedder;

impl TextEmbedder for NoEmbedder {
    fn dimension(&self) -> usize {
        0
    }

    fn embed_texts(&self, _texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Err("the hook does not embed; it only scans the graveyard".into())
    }
}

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

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Event {
    /// A tool call is about to run: deny it if it repeats a known dead end.
    PreToolUse,
    /// A session is starting: hand it what this project already knows.
    SessionStart,
    /// A session has finished: record what it did, if it did anything.
    SessionEnd,
}

/// The project a hook is speaking for.
///
/// `--project`, then `OMNIMEM_PROJECT`, then the directory name, which is the
/// same default the server's instructions tell an agent to assume, so a hook
/// and an agent name the same project without being told twice.
fn project_name(explicit: Option<&str>, payload: &Value) -> Option<String> {
    if let Some(name) = explicit.map(str::trim).filter(|n| !n.is_empty()) {
        return Some(name.to_owned());
    }
    // Through omnimem_core::env, not std::env::var, so the desktop app's
    // omnimem.env overlay reaches a hook the same way it reaches the server.
    if let Some(name) = omnimem_core::env::var("OMNIMEM_PROJECT")
        && !name.trim().is_empty()
    {
        return Some(name.trim().to_owned());
    }
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|n| !n.is_empty())
}

fn bullet(out: &mut String, text: &str) {
    let text = text.trim();
    if !text.is_empty() {
        out.push_str("- ");
        out.push_str(text);
        out.push('\n');
    }
}

/// The briefing as an agent should read it.
///
/// Rendered rather than dumped as JSON: this text is prepended to a session and
/// then carried in its context, so it is written to be read once and acted on.
/// The graveyard leads, because it is the part that changes what the agent does
/// next.
pub(crate) fn render_briefing(project: &str, briefing: &Value) -> String {
    let mut out = format!("Project memory for `{project}` (OmniMem)\n\n");
    let get = |key: &str| briefing.get(key);

    if let Some(state) = get("project_context")
        .and_then(|c| c.get("current_state"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("Where this project is:\n");
        out.push_str(state);
        out.push_str("\n\n");
    }

    let graveyard = get("experience_summary")
        .and_then(|e| e.get("graveyard"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !graveyard.is_empty() {
        out.push_str(
            "Already tried on this project and abandoned. Do not spend turns \
             rediscovering these:\n",
        );
        for entry in graveyard.iter().take(10) {
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("?");
            let reason = entry
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .trim_end_matches('.');
            let effort = entry.get("effort_score").and_then(Value::as_i64);
            let weight = match effort {
                Some(4..=i64::MAX) => " (abandoned after significant effort)",
                Some(3) => " (several attempts)",
                _ => "",
            };
            bullet(
                &mut out,
                &if reason.is_empty() {
                    format!("{name}{weight}")
                } else {
                    format!("{name}: {reason}{weight}")
                },
            );
        }
        out.push('\n');
    }

    let breakthroughs = get("experience_summary")
        .and_then(|e| e.get("top_3_breakthroughs"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !breakthroughs.is_empty() {
        out.push_str("What worked, the hard way:\n");
        for entry in breakthroughs {
            if let Some(text) = entry.get("breakthrough").and_then(Value::as_str) {
                bullet(&mut out, text);
            }
        }
        out.push('\n');
    }

    let warnings = get("contradiction_warnings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !warnings.is_empty() {
        out.push_str("Memories that contradict each other, so treat both as unsettled:\n");
        for entry in warnings.iter().take(5) {
            if let Some(text) = entry
                .get("summary")
                .or_else(|| entry.get("content"))
                .and_then(Value::as_str)
            {
                bullet(&mut out, text);
            }
        }
        out.push_str(
            "Ask the person which holds; check_contradictions(mode=\"resolve\") records their answer and stops the warning.\n",
        );
        out.push('\n');
    }

    let stale = get("stale_memories")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if stale > 0 {
        out.push_str(&format!(
            "{stale} memories here have not been recalled in a long time; \
             `recall` reaches them if this turns out to be old ground.\n\n"
        ));
    }

    out.push_str(
        "This is recorded experience from earlier sessions, not a guess. It can be \
         out of date: check before relying on anything load-bearing, and record what \
         you learn with remember() and record_experience() so the next session starts \
         further along.",
    );

    // One line at the very end, and counted in the cap so a long briefing is
    // cut short of it rather than losing the notice.
    let update = update_line(briefing.get("update_available"));
    let room = MAX_BRIEFING_CHARS.saturating_sub(update.chars().count());
    if out.chars().count() > room {
        out = out.chars().take(room).collect::<String>();
        out.push_str("\n[briefing truncated]");
    }
    out.push_str(&update);
    out
}

/// "OmniMem 7.0.7 is out (you're on 7.0.6): <url>", on its own line, from the
/// briefing's `update_available`. Empty when there is no update.
fn update_line(update: Option<&Value>) -> String {
    let field = |name: &str| update?.get(name)?.as_str().filter(|s| !s.is_empty());
    match (field("latest"), field("current"), field("url")) {
        (Some(latest), Some(current), Some(url)) => {
            format!("\n\nOmniMem {latest} is out (you're on {current}): {url}")
        }
        _ => String::new(),
    }
}

/// True when a briefing has something worth paying context for.
///
/// A new project has an empty store, and injecting a heading with nothing under
/// it into every session teaches an agent to skim past the whole thing.
fn briefing_is_worth_showing(briefing: &Value) -> bool {
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_array).is_some_and(|a| !a.is_empty())
            || v.and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
    };
    let experience = briefing.get("experience_summary");
    non_empty(experience.and_then(|e| e.get("graveyard")))
        || non_empty(experience.and_then(|e| e.get("top_3_breakthroughs")))
        || non_empty(
            briefing
                .get("project_context")
                .and_then(|c| c.get("current_state")),
        )
        || non_empty(briefing.get("contradiction_warnings"))
}

pub(crate) fn bash_mutates(command: &str) -> bool {
    MUTATING.iter().any(|marker| command.contains(marker))
}

/// What this call would put in place, flattened into one searchable string.
///
/// `old_string` is deliberately not read: taking a dead end *out* of a file is
/// the opposite of proposing it, and reading it would block the very fix the
/// warning asks for.
pub(crate) fn proposal_text(tool: &str, input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
    let text = match tool {
        "Edit" | "file_system.edit" => field("new_string").to_owned(),
        "edit" => field("newString").to_owned(),
        "Write" | "file_system.write_file" | "write_file" => field("content").to_owned(),
        // OpenCode's `write` has `content`; Kiro's, like `fs_write`, has
        // `file_text` for a whole file and `new_str` for a replacement.
        "write" | "fs_write" => [field("content"), field("file_text"), field("new_str")]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        "fsWrite" | "fsAppend" => field("text").to_owned(),
        "strReplace" => field("newStr").to_owned(),
        "NotebookEdit" => field("new_source").to_owned(),
        // OpenCode puts the patch in `patchText`, Codex in `command` and
        // Hermes in `patch`; Hermes's `patch` is more often a replacement,
        // with its new text in `new_string`.
        "apply_patch" | "patch" => {
            let patch = [field("patchText"), field("command"), field("patch")]
                .into_iter()
                .find(|patch| !patch.is_empty())
                .unwrap_or_default();
            [added_lines(patch), field("new_string").to_owned()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        "multiedit" => input
            .get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| e.get("newString").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        "Bash" | "bash" | "shell" | "file_system.bash" | "process.start" | "execute_bash"
        | "execute_cmd" | "executeBash" | "executePwsh" | "terminal" => {
            let command = field("command");
            if bash_mutates(command) {
                command.to_owned()
            } else {
                String::new()
            }
        }
        "MultiEdit" => input
            .get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| e.get("new_string").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        _ => String::new(),
    };
    text.chars().take(MAX_QUERY_CHARS).collect()
}

/// The lines a patch adds, which are what it proposes. Like an Edit's
/// `old_string`, the lines it takes out are left unread, so removing a dead
/// end is never blocked. OpenCode's and Codex's patches (the same `*** Begin
/// Patch` format) mark them with `+`, as a diff does; a new file's lines are
/// all added.
fn added_lines(patch: &str) -> String {
    patch
        .lines()
        .filter(|line| !line.starts_with("+++"))
        .filter_map(|line| line.strip_prefix('+'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Things that must never reach the store.
///
/// A transcript is exactly where credentials show up: a command that printed a
/// token, a config dump, a pasted key. Recording sessions automatically means
/// recording those too unless they are taken out first, and a memory store is
/// the worst place for one, because recall will helpfully put it back into a
/// later session's context.
///
/// The scrub gate (`omnimem-scrub`) does the work, built from the store
/// (`omnimem_engine::scrub_gate`): the full built-in rule pack, a person's own
/// rules, the secrets they registered and OmniMem's own (`MCP_AUTH_TOKEN`,
/// the API key) matched by fingerprint, and `SCRUB_RULES_FILE` and
/// `SCRUB_PII` when they are set. A gate that won't build fails closed: the
/// record is not written at all, rather than written through a smaller gate.
fn redact(gate: &omnimem_scrub::Scrubber, text: &str) -> String {
    gate.scan(&omnimem_scrub::RawText::from(text))
        .0
        .into_string()
}

/// What a session did, read back from its transcript.
#[derive(Default)]
struct SessionWork {
    first_ask: String,
    closing_summary: String,
    files: Vec<String>,
    edits: usize,
}

/// Read the transcript defensively.
///
/// Claude Code does not promise the file is complete or flushed when SessionEnd
/// fires, so every line is attempted and every failure skipped: a half-written
/// last line must not cost the whole record.
fn read_transcript(path: &Path) -> SessionWork {
    let mut work = SessionWork::default();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return work;
    };
    for line in raw.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = event
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let content = event
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if text.is_empty() {
                        continue;
                    }
                    if role == "user" && work.first_ask.is_empty() {
                        work.first_ask = text.to_owned();
                    } else if role == "assistant" {
                        // The last one standing: an agent's closing message is
                        // usually its own account of what it did, which beats
                        // anything this hook could assemble mechanically.
                        work.closing_summary = text.to_owned();
                    }
                }
                Some("tool_use") => {
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if matches!(name, "Edit" | "MultiEdit" | "Write" | "NotebookEdit") {
                        work.edits += 1;
                        if let Some(file) = block
                            .get("input")
                            .and_then(|i| i.get("file_path"))
                            .and_then(Value::as_str)
                        {
                            let file = file.rsplit('/').next().unwrap_or(file).to_owned();
                            if !work.files.contains(&file) {
                                work.files.push(file);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    work
}

/// The memory a finished session leaves behind, or none when it left nothing.
///
/// Gated on having changed something. A session that only read, or that was
/// abandoned after two messages, has nothing worth a permanent record, and
/// writing one anyway is how a store fills with noise that outranks the
/// memories somebody meant to keep.
fn session_record(work: &SessionWork, gate: &omnimem_scrub::Scrubber) -> Option<String> {
    let text = session_text(work)?;
    let text: String = redact(gate, &text).chars().take(MAX_RECORD_CHARS).collect();
    Some(text)
}

/// [`session_record`] before the gate: only ever handed to it.
fn session_text(work: &SessionWork) -> Option<String> {
    if work.edits == 0 || work.closing_summary.trim().is_empty() {
        return None;
    }
    let mut text = String::new();
    if !work.first_ask.is_empty() {
        let ask: String = work.first_ask.chars().take(200).collect();
        text.push_str(&format!("Asked to: {}\n\n", ask.trim()));
    }
    text.push_str(work.closing_summary.trim());
    if !work.files.is_empty() {
        let mut files = work.files.clone();
        files.sort();
        text.push_str(&format!("\n\nFiles changed: {}", files.join(", ")));
    }
    Some(text)
}

/// The refusal an agent reads. Carries the way out, not just the wall.
///
/// `elsewhere` names the projects any of these dead ends were recorded on,
/// when they are not the one the call is for. With none, every warning is from
/// this project and the wording is the one it always had; with some it says
/// where they came from rather than claiming this codebase tried them.
pub(crate) fn deny_reason(warnings: &[String], elsewhere: &[String]) -> String {
    let body = warnings
        .iter()
        .map(|w| format!("- {w}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (tried, source) = if elsewhere.is_empty() {
        (
            "already tried on this project and abandoned".to_owned(),
            "earlier work on this codebase",
        )
    } else {
        (
            format!(
                "already tried and abandoned, recorded on {} {}",
                if elsewhere.len() == 1 {
                    "project"
                } else {
                    "projects"
                },
                elsewhere.join(", ")
            ),
            "earlier work",
        )
    };
    format!(
        "Stopped by project memory: this approach was {tried}.\n\n{body}\n\nThis is \
         recorded experience from {source}, not a guess. Do not spend turns \
         re-establishing that it fails. Take the approach that worked instead, and only \
         revisit the abandoned one if you have a specific reason to believe the \
         situation has changed."
    )
}

fn decision(agent: Agent, warnings: &[AbandonedWarning]) -> Value {
    let (texts, elsewhere) = split_warnings(warnings);
    if agent == Agent::Vibe {
        // Vibe hands `reason` to the model as the tool's error.
        return json!({
            "decision": "deny",
            "reason": deny_reason(&texts, &elsewhere),
        });
    }
    if agent == Agent::Hermes {
        // Hermes hands `reason` to the model as the tool's error too.
        return json!({
            "decision": "block",
            "reason": deny_reason(&texts, &elsewhere),
        });
    }
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": deny_reason(&texts, &elsewhere),
        }
    })
}

/// The sentences, and the distinct projects (sorted) any came from that are
/// not the hook's own.
fn split_warnings(warnings: &[AbandonedWarning]) -> (Vec<String>, Vec<String>) {
    let texts = warnings.iter().map(|w| w.text.clone()).collect();
    let mut elsewhere: Vec<String> = warnings
        .iter()
        .filter_map(|w| w.elsewhere.clone())
        .collect();
    elsewhere.sort();
    elsewhere.dedup();
    (texts, elsewhere)
}

/// The warnings for one hook payload, or none if the call should proceed.
/// Dead ends are matched for the project the hook speaks for, resolved the
/// way session start does it (see `GRAVEYARD_SCOPE`).
///
/// Whether the call needs checking at all is decided before the store is
/// opened: most calls are a tool that isn't guarded, or nothing to match,
/// and they shouldn't pay for opening the database on every keystroke.
fn warnings_for(
    db: &Path,
    payload: &Value,
    project: Option<&str>,
) -> Result<Vec<AbandonedWarning>> {
    let Some(proposal) = proposal_for(payload) else {
        return Ok(Vec::new());
    };
    match_dead_ends(
        &open_engine_without_embedder(db)?,
        &proposal,
        payload,
        project,
    )
}

/// What a guarded tool call proposes, or none if the call is one the hook
/// doesn't check (another tool, or nothing to match against).
fn proposal_for(payload: &Value) -> Option<String> {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !GUARDED.contains(&tool)
        && !OPENCODE_GUARDED.contains(&tool)
        && !VIBE_GUARDED.contains(&tool)
        && !KIRO_GUARDED.contains(&tool)
        && !HERMES_GUARDED.contains(&tool)
    {
        return None;
    }
    let empty = json!({});
    let input = payload.get("tool_input").unwrap_or(&empty);
    let proposal = proposal_text(tool, input);
    (!proposal.trim().is_empty()).then_some(proposal)
}

fn match_dead_ends(
    engine: &Engine,
    proposal: &str,
    payload: &Value,
    project: Option<&str>,
) -> Result<Vec<AbandonedWarning>> {
    let projects: Vec<String> = project_name(project, payload).into_iter().collect();
    engine
        .abandoned_warnings(proposal, &projects)
        .map_err(|error| anyhow!("{error}"))
}

/// `warnings_for` once the store is open, so a test can hand it an engine.
#[cfg(test)]
fn guard(engine: &Engine, payload: &Value, project: Option<&str>) -> Result<Vec<AbandonedWarning>> {
    match proposal_for(payload) {
        Some(proposal) => match_dead_ends(engine, &proposal, payload, project),
        None => Ok(Vec::new()),
    }
}

/// The store with no embedder, for commands that only read and change
/// fields: unlike `omnimem_app::open_engine` it loads no model, so anything
/// that embeds (a search, a new memory) fails. Opened lazily: the vector
/// matrix is only read if something searches,
/// which the hook's own events never do, so a hook call doesn't pay for
/// loading every vector. SQLite is in WAL mode, so reading alongside a
/// running server is safe. Opening runs any pending migration, as every
/// open does; one already applied by the server is a version check.
pub(crate) fn open_engine_without_embedder(db: &Path) -> Result<Engine> {
    let store = std::sync::Arc::new(Store::open_lazy(db)?);
    let config = EngineConfig::from_env(db.parent().unwrap_or(Path::new(".")).join("backups"));
    Ok(Engine::new(store, std::sync::Arc::new(NoEmbedder), config))
}

/// Write what this session did into the store, once.
///
/// Unlike the other two events this one writes, so it needs the real embedder:
/// an unembedded memory is not searchable, and a session log nobody can recall
/// is just disk. That costs about a second to load, which is why the hook entry
/// in settings.json raises SessionEnd's default 1.5s budget.
fn record_session(db: &Path, project: &str, payload: &Value) -> Result<()> {
    let Some(path) = payload.get("transcript_path").and_then(Value::as_str) else {
        return Ok(());
    };
    let work = read_transcript(Path::new(path));
    // Nothing worth a record: don't open the store for it.
    if session_text(&work).is_none() {
        return Ok(());
    }

    // SessionEnd can fire more than once for one session (a /clear followed by
    // an exit), and a duplicate record is worse than none: it doubles the
    // session's weight in every later recall.
    let store = std::sync::Arc::new(Store::open(db)?);
    let gate = match omnimem_engine::scrub_gate(&store) {
        Ok(gate) => gate,
        Err(e) => {
            // Fail closed, and say why: the message names a rule file or a
            // rule, never anything from the session.
            eprintln!("omnimem hook: {e}");
            return Ok(());
        }
    };
    let Some(content) = session_record(&work, &gate) else {
        return Ok(());
    };
    let marker = format!(
        "meta:session_log:{}",
        payload
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
    );
    if store.get(&marker)?.is_some() {
        return Ok(());
    }

    let config = EngineConfig::from_env(db.parent().unwrap_or(Path::new(".")).join("backups"));
    let embedder = omnimem_app::load_embedder()?;
    let _audit = omnimem_store::enter(omnimem_store::Actor::Hook, "");
    let engine = Engine::new(store.clone(), std::sync::Arc::new(embedder), config);
    engine
        .remember(
            &content,
            &RememberOptions {
                project: Some(project),
                tags: Some(&["session-log".to_owned()]),
                // The agent's account of its own session: reasoning about what
                // it did, not something it retrieved or a human vouched for.
                provenance: Some("concluded"),
                ..RememberOptions::default()
            },
        )
        .map_err(|error| anyhow!("{error}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    store.hash_set(
        &marker,
        &omnimem_store::Fields::from([("written_at".to_owned(), stamp.to_string())]),
    )?;
    Ok(())
}

/// Put a finished session's log on the queue for daydream, when
/// `DAYDREAM=hooks` asks for that. The setting is read before anything is
/// opened, so with the default (`manual`) this costs nothing.
///
/// The project goes along only when a person named one (`--project`,
/// `OMNIMEM_PROJECT`); otherwise each session is filed under its own folder,
/// as an import files it.
fn queue_session_log(
    db: &Path,
    agent: Agent,
    project: Option<&str>,
    payload: &Value,
) -> Result<()> {
    use omnimem_transcripts::Client;
    let asked = omnimem_core::env::var("DAYDREAM")
        .and_then(|mode| omnimem_engine::DaydreamMode::parse(&mode))
        .is_some_and(|mode| mode == omnimem_engine::DaydreamMode::Hooks);
    if !asked {
        return Ok(());
    }
    let transcript = payload
        .get("transcript_path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    let (client, path) = match agent {
        Agent::ClaudeCode => (Client::ClaudeCode, transcript),
        Agent::Cursor => (Client::Cursor, transcript),
        // OpenCode keeps its sessions in one database, not a file each, and
        // so does Hermes.
        Agent::OpenCode => (Client::OpenCode, None),
        Agent::Hermes => (Client::Hermes, None),
        Agent::Vibe | Agent::Kiro => return Ok(()),
    };
    // Cursor sends no path when its transcripts are switched off.
    if path.is_none() && !matches!(agent, Agent::OpenCode | Agent::Hermes) {
        return Ok(());
    }
    let named = project
        .map(str::to_owned)
        .or_else(|| omnimem_core::env::var("OMNIMEM_PROJECT"))
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());
    open_engine_without_embedder(db)?
        .enqueue_session_log(client, path, named.as_deref())
        .map_err(|error| anyhow!("{error}"))?;
    Ok(())
}

/// The context a session should start with, or none when there is nothing
/// worth saying.
fn session_start_context(db: &Path, project: &str) -> Result<Option<String>> {
    let briefing = open_engine_without_embedder(db)?
        // Read-only: a hook must not advance the maintenance schedule or
        // propose skill drafts, and it must not embed. See session_briefing.
        .session_briefing(Some(project), false)
        .map_err(|error| anyhow!("{error}"))?;
    Ok(briefing_is_worth_showing(&briefing).then(|| render_briefing(project, &briefing)))
}

/// What a session-start hook prints to hand the session `context`. Kiro
/// takes the text itself, so it has no JSON form.
fn session_start_answer(agent: Agent, project: &str, context: &str) -> Value {
    match agent {
        Agent::Kiro => Value::String(context.to_owned()),
        // Hermes adds the context to the turn's message.
        Agent::Hermes => json!({ "context": context }),
        Agent::ClaudeCode | Agent::Cursor | Agent::OpenCode => json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": context,
            }
        }),
        // Vibe adds the context to the session's first message, out of the
        // person's sight, and shows `system_message` as the hook's line.
        Agent::Vibe => json!({
            "system_message": format!("Briefed on {project}"),
            "hook_specific_output": { "additional_context": context },
        }),
    }
}

/// Whether a Hermes `pre_llm_call` payload is for a session's first turn.
fn hermes_first_turn(payload: &Value) -> bool {
    payload
        .pointer("/extra/is_first_turn")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Read one hook payload, decide, and print. Never fails the caller: on any
/// error it stays silent, which Claude Code reads as "carry on".
pub(crate) fn run(db: &Path, event: Event, project: Option<&str>, agent: Agent) -> Result<()> {
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return Ok(());
    }
    // An empty or malformed payload is not a reason to fail: SessionStart in
    // particular is worth answering from the working directory alone.
    let payload = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
    match event {
        Event::PreToolUse => match warnings_for(db, &payload, project) {
            // Kiro blocks on exit code 2 and hands stderr to the model.
            Ok(warnings) if !warnings.is_empty() && agent == Agent::Kiro => {
                let (texts, elsewhere) = split_warnings(&warnings);
                eprintln!("{}", deny_reason(&texts, &elsewhere));
                std::process::exit(2);
            }
            Ok(warnings) if !warnings.is_empty() => println!("{}", decision(agent, &warnings)),
            Ok(_) => {}
            // To stderr, where it reaches the hook log without being read as a
            // decision. The tool call proceeds.
            Err(error) => eprintln!("omnimem hook: {error}"),
        },
        // Vibe's transcript isn't Claude Code's, and its hooks don't include
        // this one, so a stray call records nothing rather than misreading it.
        Event::SessionEnd if matches!(agent, Agent::Vibe | Agent::Kiro) => {}
        Event::SessionEnd => {
            // For daydream: hand the log to the queue and return, so the
            // reading happens after this hook has.
            if let Err(error) = queue_session_log(db, agent, project, &payload) {
                eprintln!("omnimem hook: {error}");
            }
            // The record a finished session leaves is read from Claude
            // Code's transcript, which is the only one this reads.
            if agent != Agent::ClaudeCode {
                return Ok(());
            }
            let Some(name) = project_name(project, &payload) else {
                return Ok(());
            };
            if let Err(error) = record_session(db, &name, &payload) {
                eprintln!("omnimem hook: {error}");
            }
        }
        // Hermes has no hook that briefs a new session, so this one runs
        // before every turn and speaks only on a session's first.
        Event::SessionStart if agent == Agent::Hermes && !hermes_first_turn(&payload) => {}
        Event::SessionStart => {
            let Some(name) = project_name(project, &payload) else {
                return Ok(());
            };
            match session_start_context(db, &name) {
                Ok(Some(context)) => match session_start_answer(agent, &name, &context) {
                    Value::String(text) => println!("{text}"),
                    answer => println!("{answer}"),
                },
                Ok(None) => {}
                Err(error) => eprintln!("omnimem hook: {error}"),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnimem_engine::GraveyardScope;

    #[test]
    fn reading_is_never_a_proposal() {
        // The tools that only look are not guarded at all, and a Bash command
        // that inspects a dead end must stay allowed: blocking investigation
        // is how stale memory becomes unfalsifiable.
        for tool in ["Read", "Glob", "Grep"] {
            assert!(!GUARDED.contains(&tool), "{tool} should not be guarded");
        }
        for command in [
            "ls -la vendor/kestrel-rs/",
            "cargo test --offline",
            "grep -rn install_global vendor/",
        ] {
            assert!(
                proposal_text("Bash", &json!({"command": command})).is_empty(),
                "{command} should read as investigation"
            );
        }
    }

    #[test]
    fn acting_is_a_proposal() {
        assert_eq!(
            proposal_text("Bash", &json!({"command": "cargo add kestrel-rs"})),
            "cargo add kestrel-rs"
        );
        assert_eq!(
            proposal_text("Edit", &json!({"new_string": "kestrel_rs::Governor"})),
            "kestrel_rs::Governor"
        );
        assert_eq!(
            proposal_text(
                "MultiEdit",
                &json!({"edits": [{"new_string": "a"}, {"new_string": "b"}]})
            ),
            "a\nb"
        );
    }

    #[test]
    fn removing_a_dead_end_is_not_proposing_it() {
        // old_string is what is being taken out. Searching it would block the
        // very edit that removes the abandoned approach.
        let input = json!({"old_string": "kestrel_rs::Governor", "new_string": "pellham::Limiter"});
        assert_eq!(proposal_text("Edit", &input), "pellham::Limiter");
    }

    #[test]
    fn the_refusal_carries_the_way_out() {
        let reason = deny_reason(
            &["Abandoned approach: kestrel-rs — global handle. \
               What worked instead: pellham"
                .to_owned()],
            &[],
        );
        assert!(reason.contains("tried on this project"), "{reason}");
        assert!(reason.contains("What worked instead: pellham"), "{reason}");
        assert!(reason.contains("specific reason"), "{reason}");
    }

    /// The gate a store with nothing of its own in it builds.
    fn gate() -> omnimem_scrub::Scrubber {
        omnimem_engine::scrub_gate(&Store::open_in_memory().unwrap()).unwrap()
    }

    #[test]
    fn credentials_never_reach_the_store() {
        // A transcript is where secrets surface. Recall would put anything
        // stored here back into a later session's context, so these must not
        // survive the trip.
        for (case, (line, secret)) in [
            (
                "export ANTHROPIC_API_KEY=sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAA",
                "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAA",
            ),
            (
                "token: ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            ),
            (
                "Authorization: Bearer abcdef0123456789abcdef",
                "abcdef0123456789abcdef",
            ),
            (
                "aws_access_key_id = AKIAIOSFODNN7EXAMPLE",
                "AKIAIOSFODNN7EXAMPLE",
            ),
            (
                "DATABASE_URL=postgres://omnimem:hunter2-correct-horse@db.internal/app",
                "hunter2-correct-horse",
            ),
            (
                // In pieces, as below: GitHub refuses a push that holds the whole of it.
                concat!(
                    "stripe listen --api-key sk_",
                    "live_AAAAAAAAAAAAAAAAAAAAAAAA"
                ),
                concat!("sk_", "live_AAAAAAAAAAAAAAAAAAAAAAAA"),
            ),
            ("password: hunter2correcthorse", "hunter2correcthorse"),
            (
                // In pieces, so the repository's own secret scan passes it.
                concat!(
                    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
                    ".eyJzdWIiOiIxMjM0NTY3ODkwIn0",
                    ".dBjftJeZ4CVP"
                ),
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            // The message names the case, never the text: a failure here means
            // the secret came through, so printing it would log it.
            let clean = redact(&gate(), line);
            assert!(!clean.contains(secret), "case {case} not redacted");
            assert!(
                clean.contains("[redacted:"),
                "case {case} has no placeholder"
            );
        }
        let ordinary = "Implemented make_limiter with pellham and the suite passed.";
        assert_eq!(
            Some(redact(&gate(), ordinary)).as_deref(),
            Some(ordinary),
            "ordinary prose must survive"
        );
    }

    #[test]
    fn a_session_that_changed_nothing_is_not_recorded() {
        // Reading around, or abandoning after two messages, leaves nothing
        // worth a permanent record. Writing one anyway is how a store fills
        // with noise that outranks memories somebody meant to keep.
        let read_only = SessionWork {
            closing_summary: "I looked at the config and it seems fine.".into(),
            ..Default::default()
        };
        assert!(session_record(&read_only, &gate()).is_none());

        let silent = SessionWork {
            edits: 3,
            ..Default::default()
        };
        assert!(session_record(&silent, &gate()).is_none());
    }

    #[test]
    fn a_session_that_did_work_is_recorded_with_its_files() {
        let work = SessionWork {
            first_ask: "implement rate limiting".into(),
            closing_summary: "Used pellham; the isolation tests pass.".into(),
            files: vec!["shard.rs".into(), "Cargo.toml".into()],
            edits: 2,
        };
        let record =
            session_record(&work, &gate()).expect("a session that changed files is worth keeping");
        assert!(
            record.contains("Asked to: implement rate limiting"),
            "{record}"
        );
        assert!(record.contains("Used pellham"), "{record}");
        assert!(
            record.contains("Files changed: Cargo.toml, shard.rs"),
            "{record}"
        );
        assert!(record.chars().count() <= MAX_RECORD_CHARS);
    }

    #[test]
    fn a_briefing_with_nothing_in_it_is_not_shown() {
        // A new project has an empty store. Injecting a heading with nothing
        // under it into every session teaches an agent to skim past it.
        assert!(!briefing_is_worth_showing(&json!({})));
        assert!(!briefing_is_worth_showing(
            &json!({"experience_summary": {"graveyard": []}, "stale_memories": []})
        ));
        assert!(briefing_is_worth_showing(
            &json!({"experience_summary": {"graveyard": [{"name": "kestrel-rs"}]}})
        ));
    }

    #[test]
    fn the_briefing_leads_with_the_graveyard() {
        let briefing = json!({
            "project_context": {"current_state": "mid rollout"},
            "experience_summary": {
                "graveyard": [{"name": "kestrel-rs", "reason": "thread-local handle", "effort_score": 4}],
                "top_3_breakthroughs": [{"breakthrough": "pellham per shard"}]
            }
        });
        let text = render_briefing("harrier", &briefing);
        let graveyard = text.find("kestrel-rs").expect("graveyard shown");
        let breakthrough = text.find("pellham per shard").expect("breakthrough shown");
        assert!(graveyard < breakthrough, "the graveyard leads:\n{text}");
        assert!(
            text.contains("abandoned after significant effort"),
            "{text}"
        );
        assert!(
            text.contains("can be out of date"),
            "a briefing must invite checking:\n{text}"
        );
    }

    #[test]
    fn a_newer_release_is_one_line_at_the_end_and_inside_the_cap() {
        let update = json!({
            "current": "7.0.6",
            "latest": "7.0.7",
            "url": "https://code.squarecows.com/ric/omnimem/releases/tag/v7.0.7"
        });
        let mut briefing = json!({
            "project_context": {"current_state": "mid rollout"},
            "update_available": update,
        });
        let text = render_briefing("harrier", &briefing);
        assert!(
            text.ends_with(
                "\n\nOmniMem 7.0.7 is out (you're on 7.0.6): https://code.squarecows.com/ric/omnimem/releases/tag/v7.0.7"
            ),
            "{text}"
        );

        // A briefing that hits the cap is cut short of the notice, not past it.
        briefing["project_context"]["current_state"] = "x".repeat(MAX_BRIEFING_CHARS * 2).into();
        let long = render_briefing("harrier", &briefing);
        assert!(long.chars().count() <= MAX_BRIEFING_CHARS + "\n[briefing truncated]".len());
        assert!(long.contains("is out (you're on 7.0.6)"));

        briefing.as_object_mut().unwrap().remove("update_available");
        assert!(!render_briefing("harrier", &briefing).contains("is out"));
    }

    #[test]
    fn a_whole_file_write_is_bounded() {
        let huge = "x".repeat(MAX_QUERY_CHARS * 2);
        let text = proposal_text("Write", &json!({"content": huge}));
        assert_eq!(text.chars().count(), MAX_QUERY_CHARS);
    }

    /// An engine over an in-memory store with one dead end ("kestrel-rs")
    /// recorded on project `alpha`, and the scope setting as given.
    fn engine_with_dead_end(scope: GraveyardScope) -> Engine {
        let config = EngineConfig {
            graveyard_scope: scope,
            ..EngineConfig::default()
        };
        let engine = Engine::new(
            std::sync::Arc::new(Store::open_in_memory().unwrap()),
            std::sync::Arc::new(NoEmbedder),
            config,
        );
        let now = omnimem_engine::pyfmt::now_str();
        let fields: omnimem_store::Fields = [
            ("content", "tried a process-wide limiter"),
            ("state", "active"),
            ("project", "alpha"),
            ("created_at", now.as_str()),
            ("updated_at", now.as_str()),
            (
                "abandoned_approaches",
                r#"[{"name": "kestrel-rs", "type": "library", "reason": "global governor."}]"#,
            ),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        engine
            .store()
            .upsert("mem:episodic:01A", &fields, None)
            .unwrap();
        engine
    }

    #[test]
    fn the_session_start_text_leaves_out_a_settled_contradiction() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let now = omnimem_engine::pyfmt::now_str();
        for (key, other, content) in [
            (
                "mem:episodic:01X",
                "mem:episodic:01Y",
                "always squash merge",
            ),
            ("mem:episodic:01Y", "mem:episodic:01X", "never squash merge"),
        ] {
            let links = json!([{"key": other, "explanation": "x", "detected_at": "1"}]);
            let fields: omnimem_store::Fields = [
                ("content", content),
                ("state", "active"),
                ("project", "alpha"),
                ("created_at", now.as_str()),
                ("updated_at", now.as_str()),
                ("contradictions", links.to_string().as_str()),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
            engine.store().upsert(key, &fields, None).unwrap();
        }
        let render = |engine: &Engine| {
            let briefing = engine.session_briefing(Some("alpha"), false).unwrap();
            render_briefing("alpha", &briefing)
        };
        let warned = render(&engine);
        assert!(warned.contains("contradict each other"), "{warned}");
        assert!(warned.contains("squash merge"), "{warned}");

        let request = omnimem_engine::ResolveRequest::new(
            "mem:episodic:01X",
            "mem:episodic:01Y",
            "both_valid",
            None,
            None,
            omnimem_engine::Retire::No,
        )
        .unwrap();
        engine.resolve_contradiction(&request, "cli").unwrap();
        let settled = render(&engine);
        assert!(!settled.contains("contradict each other"), "{settled}");
        assert!(!settled.contains("squash merge"), "{settled}");
    }

    fn bash(command: &str) -> Value {
        json!({"tool_name": "Bash", "tool_input": {"command": command}})
    }

    /// Most tool calls are ones the hook lets through without looking (a
    /// Read, a `git status`); they must not pay for opening the store.
    /// Opening it creates the file and its folder, so their absence after the
    /// calls shows it was never opened.
    #[test]
    fn a_call_the_hook_doesnt_check_never_opens_the_store() {
        let dir =
            std::env::temp_dir().join(format!("omnimem-hook-unopened-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("omnimem.db");
        for payload in [
            json!({"tool_name": "Read", "tool_input": {"file_path": "/etc/hosts"}}),
            bash("git status"),
            json!({"tool_name": "Edit", "tool_input": {"new_string": "  "}}),
        ] {
            assert!(
                warnings_for(&db, &payload, Some("alpha"))
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(
            !dir.exists(),
            "the store was opened for a call the hook doesn't check"
        );
    }

    #[test]
    fn the_hook_denies_only_for_the_project_that_recorded_the_dead_end() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let payload = bash("cargo add kestrel-rs");

        let own = guard(&engine, &payload, Some("alpha")).unwrap();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].elsewhere, None);
        let (texts, elsewhere) = split_warnings(&own);
        let reason = deny_reason(&texts, &elsewhere);
        assert!(reason.contains("already tried on this project"), "{reason}");

        assert!(
            guard(&engine, &payload, Some("beta")).unwrap().is_empty(),
            "another project's dead end must not stop this one"
        );
    }

    /// OpenCode's plugin hands over its tool calls as they are: lower-case
    /// tool names and camelCase arguments.
    #[test]
    fn opencode_tool_calls_are_read_like_claude_codes() {
        assert_eq!(
            proposal_text("bash", &json!({"command": "cargo add kestrel-rs"})),
            "cargo add kestrel-rs"
        );
        assert_eq!(
            proposal_text("shell", &json!({"command": "ls vendor/kestrel-rs"})),
            "",
            "looking is still not a proposal"
        );
        assert_eq!(
            proposal_text(
                "edit",
                &json!({"filePath": "/a.rs", "oldString": "kestrel_rs", "newString": "tower"})
            ),
            "tower",
            "taking a dead end out is not proposing it"
        );
        assert_eq!(
            proposal_text(
                "write",
                &json!({"filePath": "/a.rs", "content": "use kestrel_rs;"})
            ),
            "use kestrel_rs;"
        );
        assert_eq!(
            proposal_text(
                "multiedit",
                &json!({"edits": [{"newString": "a"}, {"oldString": "x", "newString": "b"}]})
            ),
            "a\nb"
        );
        let patch = "*** Begin Patch\n*** Update File: Cargo.toml\n@@ [dependencies]\n-tower = \"0.5\"\n+kestrel-rs = \"1\"\n*** End Patch";
        assert_eq!(
            proposal_text("apply_patch", &json!({ "patchText": patch })),
            "kestrel-rs = \"1\""
        );
        for tool in ["read", "grep", "glob", "list", "webfetch", "task"] {
            assert!(
                !OPENCODE_GUARDED.contains(&tool),
                "{tool} should not be guarded"
            );
        }
    }

    /// The plugin skips the tools this hook doesn't check, so the two lists
    /// must say the same thing.
    #[test]
    fn the_opencode_plugin_guards_the_same_tools() {
        let plugin = include_str!("../../omnimem-app/src/opencode-plugin.js");
        let line = plugin
            .lines()
            .find(|line| line.starts_with("const GUARDED = new Set(["))
            .expect("the plugin's GUARDED list");
        let mut listed: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
        let mut ours = OPENCODE_GUARDED.to_vec();
        listed.sort_unstable();
        ours.sort_unstable();
        assert_eq!(listed, ours);
    }

    #[test]
    fn the_hook_denies_an_opencode_call_that_repeats_a_dead_end() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "bash",
            "tool_input": {"command": "cargo add kestrel-rs", "description": "Add the crate"},
            "cwd": "/home/me/alpha",
            "session_id": "ses_1",
        });
        assert_eq!(guard(&engine, &payload, None).unwrap().len(), 1);
        assert!(guard(&engine, &payload, Some("beta")).unwrap().is_empty());
    }

    /// Vibe's payload names its tools in full and its arguments as Claude
    /// Code does, and its answer is `decision` and `reason`.
    #[test]
    fn the_hook_denies_a_vibe_call_that_repeats_a_dead_end_in_vibes_terms() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let payload = json!({
            "hook_event_name": "pre_tool",
            "session_id": "s1",
            "parent_session_id": null,
            "transcript_path": "/tmp/t",
            "cwd": "/home/me/alpha",
            "tool_name": "file_system.bash",
            "tool_call_id": "call_42",
            "tool_input": {"command": "cargo add kestrel-rs"},
        });
        let found = guard(&engine, &payload, None).unwrap();
        assert_eq!(found.len(), 1);
        let answer = decision(Agent::Vibe, &found);
        assert_eq!(answer["decision"], "deny");
        assert!(
            answer["reason"]
                .as_str()
                .unwrap()
                .contains("already tried on this project")
        );
        assert_eq!(answer.get("hookSpecificOutput"), None);

        let edit = json!({"file_path": "/a.rs", "old_string": "kestrel_rs", "new_string": "tower"});
        assert_eq!(proposal_text("file_system.edit", &edit), "tower");
        assert_eq!(
            proposal_text(
                "file_system.write_file",
                &json!({"content": "use kestrel_rs;"})
            ),
            "use kestrel_rs;"
        );
        assert_eq!(
            proposal_text("process.start", &json!({"command": "npm install left-pad"})),
            "npm install left-pad"
        );
        assert_eq!(
            proposal_text("file_system.bash", &json!({"command": "ls vendor"})),
            ""
        );
        for tool in [
            "file_system.read_file",
            "file_system.grep",
            "mcp_omnimem.recall",
        ] {
            let call = json!({"tool_name": tool, "tool_input": {"command": "cargo add x"}});
            assert_eq!(proposal_for(&call), None, "{tool} should not be guarded");
        }
    }

    /// Hermes names its shell `terminal` and its edits `write_file` and
    /// `patch`, and reads `decision: block`.
    #[test]
    fn the_hook_denies_a_hermes_call_that_repeats_a_dead_end_in_hermes_terms() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let payload = json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": "terminal",
            "tool_input": {"command": "cargo add kestrel-rs"},
            "session_id": "20261204_101500_a1b2c3d4",
            "cwd": "/home/me/alpha",
            "profile": "default",
            "extra": {"task_id": "t1", "tool_call_id": "call_42"},
        });
        let found = guard(&engine, &payload, None).unwrap();
        assert_eq!(found.len(), 1);
        let answer = decision(Agent::Hermes, &found);
        assert_eq!(answer["decision"], "block");
        assert!(
            answer["reason"]
                .as_str()
                .unwrap()
                .contains("already tried on this project")
        );
        assert_eq!(answer.get("hookSpecificOutput"), None);

        assert_eq!(
            proposal_text(
                "write_file",
                &json!({"path": "/a.rs", "content": "use kestrel_rs;"})
            ),
            "use kestrel_rs;"
        );
        // A replacement proposes its new text, never the text it takes out.
        let replace = json!({"path": "/a.rs", "old_string": "kestrel_rs", "new_string": "tower"});
        assert_eq!(proposal_text("patch", &replace), "tower");
        // Its patch mode proposes the lines the patch adds.
        let patch = "*** Begin Patch\n*** Update File: Cargo.toml\n-tower = \"0.5\"\n+kestrel-rs = \"1\"\n*** End Patch";
        assert_eq!(
            proposal_text("patch", &json!({"mode": "patch", "patch": patch})),
            "kestrel-rs = \"1\""
        );
        assert_eq!(
            proposal_text("terminal", &json!({"command": "ls vendor"})),
            ""
        );
        for tool in [
            "read_file",
            "search_files",
            "session_search",
            "execute_code",
        ] {
            let call = json!({"tool_name": tool, "tool_input": {"command": "cargo add x"}});
            assert_eq!(proposal_for(&call), None, "{tool} should not be guarded");
        }
    }

    /// Hermes only starts the guard for the tools its `matcher` names, so
    /// that list and this one must agree.
    #[test]
    fn hermes_hooks_match_the_tools_this_hook_guards() {
        let guard = omnimem_app::hermes::HOOKS
            .iter()
            .find(|hook| hook.event == "pre_tool_call")
            .unwrap();
        let mut matched: Vec<&str> = guard.matcher.unwrap().split('|').collect();
        let mut ours = HERMES_GUARDED.to_vec();
        matched.sort_unstable();
        ours.sort_unstable();
        assert_eq!(matched, ours);
        for hook in &omnimem_app::hermes::HOOKS {
            assert!(
                Event::from_str(hook.hook, false).is_ok(),
                "{} isn't an event the hook answers",
                hook.hook
            );
        }
    }

    /// Hermes runs the briefing hook before every turn; only a session's
    /// first gets one, as context for that turn.
    #[test]
    fn a_hermes_session_is_briefed_on_its_first_turn_only() {
        let turn = |first: bool| {
            json!({
                "hook_event_name": "pre_llm_call",
                "tool_name": null,
                "tool_input": null,
                "session_id": "s1",
                "cwd": "/home/me/alpha",
                "extra": {"is_first_turn": first, "user_message": "hello"},
            })
        };
        assert!(hermes_first_turn(&turn(true)));
        assert!(!hermes_first_turn(&turn(false)));
        assert!(!hermes_first_turn(&json!({"extra": {}})));
        assert!(!hermes_first_turn(&json!({})));
        assert_eq!(
            session_start_answer(Agent::Hermes, "alpha", "Where alpha stands"),
            json!({"context": "Where alpha stands"})
        );
    }

    /// Kiro's CLI names its shell `execute_bash` and its writes `fs_write`,
    /// whose `command` is the kind of write, never something to run.
    #[test]
    fn the_hook_denies_a_kiro_call_that_repeats_a_dead_end_in_kiros_terms() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let payload = json!({
            "hook_event_name": "preToolUse",
            "cwd": "/home/me/alpha",
            "session_id": "s1",
            "tool_name": "execute_bash",
            "tool_input": {"command": "cargo add kestrel-rs"},
        });
        assert_eq!(guard(&engine, &payload, None).unwrap().len(), 1);
        let write = json!({
            "hook_event_name": "preToolUse",
            "cwd": "/home/me/alpha",
            "tool_name": "fs_write",
            "tool_input": {"command": "str_replace", "path": "/a.rs",
                           "old_str": "tower", "new_str": "use kestrel_rs;"},
        });
        assert_eq!(guard(&engine, &write, None).unwrap().len(), 1);

        // Taking the dead end out isn't proposing it, and a create's
        // `command` isn't a shell command.
        assert_eq!(
            proposal_text(
                "fs_write",
                &json!({"command": "str_replace", "old_str": "kestrel_rs", "new_str": "tower"})
            ),
            "tower"
        );
        assert_eq!(
            proposal_text(
                "fs_write",
                &json!({"command": "create", "path": "/a.rs", "file_text": "fn main() {}"})
            ),
            "fn main() {}"
        );
        assert_eq!(
            proposal_text("write", &json!({"command": "append", "new_str": "x"})),
            "x"
        );
        assert_eq!(
            proposal_text(
                "fsWrite",
                &json!({"path": "/a.rs", "text": "use kestrel_rs;"})
            ),
            "use kestrel_rs;"
        );
        assert_eq!(
            proposal_text(
                "strReplace",
                &json!({"oldStr": "kestrel_rs", "newStr": "tower"})
            ),
            "tower"
        );
        assert_eq!(
            proposal_text("execute_bash", &json!({"command": "ls vendor"})),
            ""
        );
        for tool in [
            "fs_read",
            "read",
            "grep",
            "glob",
            "mcp_omnimem_recall",
            "readFile",
        ] {
            let call = json!({"tool_name": tool, "tool_input": {"command": "cargo add x"}});
            assert_eq!(proposal_for(&call), None, "{tool} should not be guarded");
        }
    }

    #[test]
    fn a_kiro_session_starts_with_the_briefing_as_plain_text() {
        assert_eq!(
            session_start_answer(Agent::Kiro, "alpha", "Where alpha stands"),
            Value::String("Where alpha stands".into())
        );
    }

    /// Vibe only starts the hook for the tools its `match` names, by their
    /// short names, so that list and this one must agree.
    #[test]
    fn vibes_hooks_match_the_tools_this_hook_guards() {
        let guard = omnimem_app::vibe::HOOKS
            .iter()
            .find(|hook| hook.kind == "pre_tool")
            .unwrap();
        let mut matched: Vec<&str> = guard
            .matcher
            .strip_prefix("re:")
            .unwrap()
            .split('|')
            .collect();
        let mut ours: Vec<String> = VIBE_GUARDED
            .iter()
            .map(|tool| match tool.split_once('.') {
                Some(("file_system", short)) => short.to_owned(),
                _ => tool.replace('.', "_"),
            })
            .collect();
        matched.sort_unstable();
        ours.sort_unstable();
        assert_eq!(matched, ours);
        for hook in &omnimem_app::vibe::HOOKS {
            assert!(
                Event::from_str(hook.event, false).is_ok(),
                "{} isn't an event the hook answers",
                hook.event
            );
        }
    }

    #[test]
    fn a_vibe_session_starts_with_the_briefing_as_hidden_context() {
        let answer = session_start_answer(Agent::Vibe, "alpha", "Where alpha stands");
        assert_eq!(
            answer,
            json!({
                "system_message": "Briefed on alpha",
                "hook_specific_output": {"additional_context": "Where alpha stands"},
            })
        );
        let claude = session_start_answer(Agent::ClaudeCode, "alpha", "x");
        assert_eq!(claude["hookSpecificOutput"]["additionalContext"], "x");
    }

    /// Codex speaks Claude Code's protocol, with its shell as `Bash` and its
    /// edits as `apply_patch`, the patch in `command`.
    #[test]
    fn the_hook_denies_a_codex_call_that_repeats_a_dead_end() {
        let engine = engine_with_dead_end(GraveyardScope::Project);
        let patch = "*** Begin Patch\n*** Update File: Cargo.toml\n@@\n-tower = \"0.5\"\n+kestrel-rs = \"1\"\n*** End Patch\n";
        for (tool, input) in [
            ("Bash", json!({"command": "cargo add kestrel-rs"})),
            ("apply_patch", json!({ "command": patch })),
        ] {
            let payload = json!({
                "hook_event_name": "PreToolUse",
                "session_id": "019a",
                "turn_id": "t1",
                "cwd": "/home/me/alpha",
                "model": "gpt-5.5",
                "permission_mode": "default",
                "tool_name": tool,
                "tool_use_id": "call_1",
                "tool_input": input,
            });
            let found = guard(&engine, &payload, None).unwrap();
            assert_eq!(found.len(), 1, "{tool}");
            assert_eq!(
                decision(Agent::ClaudeCode, &found)["hookSpecificOutput"]["permissionDecision"],
                "deny"
            );
        }
        let removing = "*** Begin Patch\n*** Update File: Cargo.toml\n@@\n-kestrel-rs = \"1\"\n+tower = \"0.5\"\n*** End Patch\n";
        assert_eq!(
            proposal_text("apply_patch", &json!({ "command": removing })),
            "tower = \"0.5\""
        );
    }

    /// Codex starts the hook only for the tools its matcher names, so it
    /// must name only tools this hook reads.
    #[test]
    fn codexs_hooks_match_the_tools_this_hook_guards() {
        let guard = omnimem_app::codex::HOOKS
            .iter()
            .find(|hook| hook.event == "PreToolUse")
            .unwrap();
        let tools: Vec<&str> = guard
            .matcher
            .trim_start_matches("^(")
            .trim_end_matches(")$")
            .split('|')
            .collect();
        assert_eq!(tools, ["Bash", "apply_patch"]);
        for tool in tools {
            assert!(
                GUARDED.contains(&tool) || OPENCODE_GUARDED.contains(&tool),
                "{tool}"
            );
        }
    }

    #[test]
    fn under_all_the_refusal_names_the_project_it_came_from() {
        let engine = engine_with_dead_end(GraveyardScope::All);
        let found = guard(&engine, &bash("cargo add kestrel-rs"), Some("beta")).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].elsewhere.as_deref(), Some("alpha"));
        assert!(
            found[0].text.ends_with("Recorded on project alpha"),
            "{}",
            found[0].text
        );

        let reason =
            decision(Agent::ClaudeCode, &found)["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .to_owned();
        assert!(reason.contains("recorded on project alpha"), "{reason}");
        assert!(!reason.contains("on this project"), "{reason}");
        assert!(!reason.contains("this codebase"), "{reason}");
    }

    #[test]
    fn dead_ends_from_several_projects_are_named_once_each_in_order() {
        let warning = |text: &str, elsewhere: Option<&str>| AbandonedWarning {
            text: text.to_owned(),
            elsewhere: elsewhere.map(str::to_owned),
        };
        let (texts, elsewhere) = split_warnings(&[
            warning("first", Some("gamma")),
            warning("second", None),
            warning("third", Some("alpha")),
            warning("fourth", Some("gamma")),
        ]);
        assert_eq!(texts, ["first", "second", "third", "fourth"]);
        assert_eq!(elsewhere, ["alpha", "gamma"]);

        let reason = deny_reason(&texts, &elsewhere);
        assert!(
            reason.contains("recorded on projects alpha, gamma"),
            "{reason}"
        );
        assert!(
            reason.contains("- first\n- second\n- third\n- fourth"),
            "{reason}"
        );
        assert!(
            reason.contains("from earlier work, not a guess"),
            "{reason}"
        );
    }

    #[test]
    fn the_hooks_embedder_refuses_to_embed() {
        assert_eq!(NoEmbedder.dimension(), 0);
        assert!(NoEmbedder.embed_texts(&["anything"]).is_err());
    }

    #[test]
    fn the_project_is_the_one_named_then_the_folder_being_worked_in() {
        let payload = json!({"cwd": "/home/me/beta"});
        assert_eq!(
            project_name(Some(" alpha "), &payload).as_deref(),
            Some("alpha")
        );
        // A blank name is no name: the folder the agent is working in decides.
        assert_eq!(project_name(Some("  "), &payload).as_deref(), Some("beta"));
        assert_eq!(project_name(None, &payload).as_deref(), Some("beta"));
        // And a root folder has no name to go by.
        assert_eq!(project_name(None, &json!({"cwd": "/"})), None);
    }

    #[test]
    fn the_briefing_says_how_hard_each_dead_end_was_and_what_is_unsettled() {
        let briefing = json!({
            "experience_summary": {
                "graveyard": [
                    {"name": "kestrel-rs", "reason": " global governor. ", "effort_score": 3},
                    {"name": "tower-limit", "effort_score": 1},
                    {"reason": "nobody wrote down what"},
                ],
                "top_3_breakthroughs": [
                    {"breakthrough": "pellham per shard"},
                    {"key": "mem:episodic:01B"},
                    {"breakthrough": "   "},
                ],
            },
            "contradiction_warnings": [
                {"summary": "squash or merge commits"},
                {"content": "tabs or spaces"},
                {"key": "mem:episodic:01C"},
            ],
            "stale_memories": [{"key": "a"}, {"key": "b"}],
        });
        let text = render_briefing("harrier", &briefing);
        assert!(
            text.starts_with("Project memory for `harrier` (OmniMem)\n\n"),
            "{text}"
        );
        assert!(
            text.contains("- kestrel-rs: global governor (several attempts)\n"),
            "{text}"
        );
        assert!(text.contains("- tower-limit\n"), "{text}");
        assert!(text.contains("- ?: nobody wrote down what\n"), "{text}");
        assert!(
            text.contains("What worked, the hard way:\n- pellham per shard\n\n"),
            "an entry with no breakthrough leaves no bullet:\n{text}"
        );
        assert!(
            text.contains("- squash or merge commits\n- tabs or spaces\nAsk the person"),
            "{text}"
        );
        assert!(
            text.contains("2 memories here have not been recalled in a long time"),
            "{text}"
        );
        assert!(!text.contains("Where this project is"), "{text}");
        assert!(!text.contains("is out (you're on"), "{text}");
    }

    #[test]
    fn only_the_first_ten_dead_ends_and_five_contradictions_are_listed() {
        let graveyard: Vec<Value> = (0..12)
            .map(|n| json!({"name": format!("crate-{n:02}")}))
            .collect();
        let warnings: Vec<Value> = (0..7)
            .map(|n| json!({"summary": format!("pair-{n}")}))
            .collect();
        let text = render_briefing(
            "harrier",
            &json!({
                "experience_summary": {"graveyard": graveyard},
                "contradiction_warnings": warnings,
            }),
        );
        assert!(text.contains("crate-09") && !text.contains("crate-10"));
        assert!(text.contains("pair-4") && !text.contains("pair-5"));
    }

    #[test]
    fn any_one_part_makes_a_briefing_worth_showing() {
        for briefing in [
            json!({"project_context": {"current_state": "mid rollout"}}),
            json!({"experience_summary": {"top_3_breakthroughs": [{"breakthrough": "x"}]}}),
            json!({"contradiction_warnings": [{"summary": "x"}]}),
        ] {
            assert!(briefing_is_worth_showing(&briefing), "{briefing}");
        }
        for briefing in [
            json!({"project_context": {"current_state": "  \n"}}),
            json!({"project_context": {"name": "alpha", "note": "not_found"}}),
            json!({"stale_memories": [{"key": "a"}]}),
            json!({"update_available": {"latest": "7.0.7", "current": "7.0.6", "url": "u"}}),
        ] {
            assert!(!briefing_is_worth_showing(&briefing), "{briefing}");
        }
    }

    #[test]
    fn half_an_update_notice_is_no_notice() {
        assert_eq!(update_line(None), "");
        assert_eq!(
            update_line(Some(&json!({"latest": "7.0.7", "current": "7.0.6"}))),
            ""
        );
        assert_eq!(
            update_line(Some(&json!({"latest": "7.0.7", "current": "", "url": "u"}))),
            ""
        );
        assert_eq!(update_line(Some(&json!("7.0.7"))), "");
    }

    #[test]
    fn every_guarded_tool_has_its_proposal_read() {
        assert_eq!(
            proposal_text("NotebookEdit", &json!({"new_source": "import kestrel"})),
            "import kestrel"
        );
        assert_eq!(
            proposal_text(
                "fsAppend",
                &json!({"path": "/a.rs", "text": "mod kestrel;"})
            ),
            "mod kestrel;"
        );
        // Kiro's whole-file write with a replacement beside it reads both.
        assert_eq!(
            proposal_text(
                "write",
                &json!({"content": "a", "file_text": "b", "new_str": "c"})
            ),
            "a\nb\nc"
        );
        for tool in ["execute_cmd", "executeBash", "executePwsh"] {
            assert_eq!(
                proposal_text(tool, &json!({"command": "npm install left-pad"})),
                "npm install left-pad",
                "{tool}"
            );
            assert_eq!(
                proposal_text(tool, &json!({"command": "dir"})),
                "",
                "{tool}"
            );
        }
        // OpenCode 2.x's `patch`, and a diff's file header is not an addition.
        let patch = "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@\n-tower = \"0.5\"\n+kestrel-rs = \"1\"\n+governor = \"0.6\"\n";
        assert_eq!(
            proposal_text("patch", &json!({ "patchText": patch })),
            "kestrel-rs = \"1\"\ngovernor = \"0.6\""
        );
        // A tool this hook doesn't know proposes nothing, whatever it carries.
        assert_eq!(
            proposal_text(
                "Read",
                &json!({"content": "kestrel", "command": "cargo add x"})
            ),
            ""
        );
        assert_eq!(proposal_text("MultiEdit", &json!({})), "");
        assert_eq!(proposal_text("multiedit", &json!({"edits": "none"})), "");
        // And a guarded call with no input at all is let through.
        assert_eq!(proposal_for(&json!({"tool_name": "Write"})), None);
        assert_eq!(proposal_for(&json!({})), None);
    }

    fn scratch(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omnimem-hook-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_transcript_is_read_for_the_ask_the_summary_and_the_files() {
        let dir = scratch("transcript");
        let path = dir.join("session.jsonl");
        let lines = [
            json!({"type": "summary", "summary": "no message here"}).to_string(),
            "not json at all".to_owned(),
            json!({"message": {"role": "user", "content": [
                {"type": "text", "text": "   "},
                {"type": "text", "text": " add rate limiting "},
            ]}})
            .to_string(),
            // A string, not blocks: nothing to read, and nothing to trip on.
            json!({"message": {"role": "user", "content": "and tests"}}).to_string(),
            json!({"message": {"role": "assistant", "content": [
                {"type": "text", "text": "Looking at the shard code."},
                {"type": "tool_use", "name": "Read", "input": {"file_path": "/w/src/lib.rs"}},
                {"type": "tool_use", "name": "Edit", "input": {"file_path": "/w/src/shard.rs"}},
                {"type": "tool_use", "name": "Bash", "input": {"command": "cargo test"}},
            ]}})
            .to_string(),
            json!({"message": {"role": "user", "content": [
                {"type": "tool_result", "content": "ok"},
                {"type": "text", "text": "now the docs"},
            ]}})
            .to_string(),
            json!({"message": {"role": "assistant", "content": [
                {"type": "tool_use", "name": "Write", "input": {"file_path": "/w/src/shard.rs"}},
                {"type": "tool_use", "name": "MultiEdit", "input": {"file_path": "Cargo.toml"}},
                {"type": "tool_use", "name": "NotebookEdit", "input": {}},
                {"type": "text", "text": " Used pellham; the tests pass. "},
            ]}})
            .to_string(),
            // Cut off mid-write, as the last line can be when the hook fires.
            r#"{"message": {"role": "assistant", "content": [{"type": "text", "text": "And fin"#
                .to_owned(),
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let work = read_transcript(&path);
        assert_eq!(work.first_ask, "add rate limiting");
        assert_eq!(work.closing_summary, "Used pellham; the tests pass.");
        assert_eq!(work.files, ["shard.rs", "Cargo.toml"]);
        assert_eq!(work.edits, 4);
        assert_eq!(
            session_text(&work).as_deref(),
            Some(
                "Asked to: add rate limiting\n\nUsed pellham; the tests pass.\n\n\
                 Files changed: Cargo.toml, shard.rs"
            )
        );

        let missing = read_transcript(&dir.join("never-written.jsonl"));
        assert_eq!((missing.edits, missing.files.len()), (0, 0));
        assert!(missing.first_ask.is_empty() && missing.closing_summary.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_record_is_only_as_long_as_it_needs_to_be() {
        // No ask and no named files: the summary stands alone.
        let bare = SessionWork {
            closing_summary: " Tidied the imports. ".into(),
            edits: 1,
            ..Default::default()
        };
        assert_eq!(session_text(&bare).as_deref(), Some("Tidied the imports."));

        let long = SessionWork {
            first_ask: "a".repeat(500),
            closing_summary: "b".repeat(MAX_RECORD_CHARS * 2),
            edits: 1,
            ..Default::default()
        };
        let text = session_text(&long).unwrap();
        assert!(text.starts_with(&format!("Asked to: {}\n\nb", "a".repeat(200))));
        let record = session_record(&long, &gate()).unwrap();
        assert_eq!(record.chars().count(), MAX_RECORD_CHARS);
    }

    #[test]
    fn a_credential_in_a_closing_summary_is_not_in_the_record() {
        // In pieces, so the repository's own secret scan passes it.
        let token = concat!("ghp_", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let work = SessionWork {
            first_ask: "rotate the deploy token".into(),
            closing_summary: format!("Set the token to {token} in the deploy script."),
            files: vec!["deploy.sh".into()],
            edits: 1,
        };
        let record = session_record(&work, &gate()).unwrap();
        assert!(!record.contains(token), "the token was recorded");
        assert!(record.contains("[redacted:"), "no placeholder");
        assert!(record.contains("Files changed: deploy.sh"));
    }

    #[test]
    fn cursor_and_opencode_are_briefed_in_claude_codes_terms() {
        let claude = session_start_answer(Agent::ClaudeCode, "alpha", "Where alpha stands");
        assert_eq!(
            claude,
            json!({"hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": "Where alpha stands",
            }})
        );
        for agent in [Agent::Cursor, Agent::OpenCode] {
            assert_eq!(
                session_start_answer(agent, "alpha", "Where alpha stands"),
                claude
            );
        }
    }

    /// A database file with the dead end `engine_with_dead_end` records, and
    /// where project `alpha` stands.
    fn db_with_dead_end(dir: &Path) -> PathBuf {
        let db = dir.join("omnimem.db");
        let store = Store::open(&db).unwrap();
        let now = omnimem_engine::pyfmt::now_str();
        let fields = |pairs: &[(&str, &str)]| -> omnimem_store::Fields {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        store
            .upsert(
                "mem:episodic:01A",
                &fields(&[
                    ("content", "tried a process-wide limiter"),
                    ("state", "active"),
                    ("project", "alpha"),
                    ("created_at", now.as_str()),
                    ("updated_at", now.as_str()),
                    ("effort_score", "4"),
                    ("outcome", "abandoned"),
                    (
                        "abandoned_approaches",
                        r#"[{"name": "kestrel-rs", "type": "library", "reason": "global governor."}]"#,
                    ),
                ]),
                None,
            )
            .unwrap();
        store
            .upsert(
                "mem:project:alpha",
                &fields(&[
                    ("content", "mid rollout of the shard limiter"),
                    ("state", "active"),
                    ("created_at", now.as_str()),
                    ("updated_at", now.as_str()),
                ]),
                None,
            )
            .unwrap();
        db
    }

    #[test]
    fn a_guarded_call_is_checked_against_the_store_on_disk() {
        let dir = scratch("on-disk");
        let db = db_with_dead_end(&dir);
        let found = warnings_for(&db, &bash("cargo add kestrel-rs"), Some("alpha")).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].text.contains("kestrel-rs"), "{}", found[0].text);
        assert!(
            warnings_for(&db, &bash("cargo add pellham"), Some("alpha"))
                .unwrap()
                .is_empty()
        );

        // A file that isn't a database is an error for `run` to report.
        let broken = dir.join("broken.db");
        std::fs::write(&broken, "this is not a database, only a note").unwrap();
        assert!(warnings_for(&broken, &bash("cargo add kestrel-rs"), Some("alpha")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_starts_with_what_the_store_holds_or_nothing() {
        let dir = scratch("start");
        let db = db_with_dead_end(&dir);
        let context = session_start_context(&db, "alpha")
            .unwrap()
            .expect("alpha has a state and a dead end");
        assert!(
            context.contains("Where this project is:\nmid rollout of the shard limiter"),
            "{context}"
        );
        assert!(
            context.contains("- kestrel-rs: global governor (abandoned after significant effort)"),
            "{context}"
        );

        assert_eq!(session_start_context(&db, "beta").unwrap(), None);
        // A name that could not be a project is refused, not looked up.
        assert!(session_start_context(&db, "al/pha").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_with_nothing_to_record_never_opens_the_store() {
        let dir = scratch("nothing-to-record");
        let db = dir.join("store").join("omnimem.db");
        let transcript = dir.join("talk.jsonl");
        std::fs::write(
            &transcript,
            json!({"message": {"role": "assistant", "content": [
                {"type": "text", "text": "It reads station files."},
            ]}})
            .to_string(),
        )
        .unwrap();
        for payload in [
            json!({"session_id": "s1"}),
            json!({"session_id": "s1", "transcript_path": transcript.to_str().unwrap()}),
            json!({"session_id": "s1", "transcript_path": dir.join("gone.jsonl").to_str().unwrap()}),
        ] {
            record_session(&db, "alpha", &payload).unwrap();
        }
        assert!(!db.parent().unwrap().exists(), "the store was opened");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_already_recorded_is_not_recorded_again() {
        let dir = scratch("recorded-once");
        let db = dir.join("omnimem.db");
        let store = Store::open(&db).unwrap();
        store
            .hash_set(
                "meta:session_log:s1",
                &omnimem_store::Fields::from([("written_at".to_owned(), "1".to_owned())]),
            )
            .unwrap();
        drop(store);
        let transcript = dir.join("work.jsonl");
        std::fs::write(
            &transcript,
            json!({"message": {"role": "assistant", "content": [
                {"type": "tool_use", "name": "Edit", "input": {"file_path": "/w/a.rs"}},
                {"type": "text", "text": "Renamed the limiter."},
            ]}})
            .to_string(),
        )
        .unwrap();
        // Returns before the embedding model is asked for, so this passes
        // where there is no model.
        record_session(
            &db,
            "alpha",
            &json!({"session_id": "s1", "transcript_path": transcript.to_str().unwrap()}),
        )
        .unwrap();
        let store = Store::open(&db).unwrap();
        assert_eq!(store.total_records().unwrap(), 0);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
