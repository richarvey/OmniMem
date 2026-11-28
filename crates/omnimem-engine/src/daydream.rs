//! Daydream's detectors: what a session's turns say went wrong, and what put
//! it right.
//!
//! They don't read the conversation. When a session is read, each turn is
//! boiled down to a [`TurnDigest`]: who spoke, which tools were called, how
//! each call ended, and keyed hashes of the things that have to be compared
//! (a command, an error, a file's content). No words. The digest is what the
//! store keeps, so the detectors can run again over a session whose text was
//! never kept, and over one that arrived in several reads.
//!
//! Detection is deterministic, like the skill compiler: the same digests
//! always give the same signals, in the same order. That is what makes a
//! proposal's diff mean something.
//!
//! A signal can quote a little scrubbed text (the command and the error line,
//! or what the person said). That comes from [`Words`], which only exists for
//! the turns just read. A signal found later, from the digest alone, has no
//! excerpt of its own and keeps the one the store already holds for it.

use std::collections::{BTreeMap, BTreeSet};

use omnimem_scrub::{CleanText, RawText, Scrubber};
use omnimem_store::{Detail, NewSignal};
pub use omnimem_transcripts::Goal;
use omnimem_transcripts::{CiOutcome, ErrorClass, Role, Session, ToolKind, ToolStatus, goal_of};
use serde::{Deserialize, Serialize};

/// The detectors, by the name a signal carries.
pub const TOOL_ERROR: &str = "tool_error";
pub const RETRY_LOOP: &str = "retry_loop";
pub const USER_CORRECTION: &str = "user_correction";
pub const REVERT: &str = "revert";
pub const ABANDONED: &str = "abandoned";
pub const RECOVERY: &str = "recovery";
pub const GUARD_HIT: &str = "guard_hit";

/// A retry loop is the same call this many times...
const RETRY_COUNT: usize = 3;
/// ...within this many turns.
const RETRY_WINDOW: u32 = 8;
/// A session is abandoned when it ends within this many turns of a failure.
const ABANDON_WITHIN: u32 = 2;
/// How far into what a person said a correction has to start.
const CORRECTION_WITHIN_CHARS: usize = 60;
/// An excerpt's length.
const EXCERPT_CHARS: usize = 300;

/// The built-in phrases that mark a person correcting the agent. One a line
/// in a file named by `DAYDREAM_CORRECTION_LEXICON` replaces them.
pub const DEFAULT_CORRECTIONS: &[&str] = &[
    "no,",
    "no.",
    "no ",
    "nope",
    "that's wrong",
    "thats wrong",
    "that is wrong",
    "that's not right",
    "that is not right",
    "that's not what i",
    "not what i asked",
    "not what i meant",
    "not what i wanted",
    "i didn't ask",
    "i did not ask",
    "undo",
    "revert",
    "stop",
    "wrong",
    "don't do that",
    "do not do that",
    "you broke",
    "that broke",
    "why did you",
    "i said",
    "i told you",
    "as i said",
];

/// What a person says when it worked.
const THANKS: &[&str] = &[
    "thanks",
    "thank you",
    "perfect",
    "great",
    "that works",
    "that worked",
    "works now",
    "looks good",
    "lgtm",
    "nice",
    "brilliant",
    "spot on",
];

/// A tool call, with no words in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallDigest {
    /// The tool's name.
    #[serde(rename = "n")]
    pub name: String,
    /// What kind of tool (`shell`, `edit`...).
    #[serde(rename = "k")]
    pub kind: String,
    /// A keyed hash of the input, normalised: equal for a near-identical call.
    #[serde(rename = "h")]
    pub input: String,
    /// `ok`, `error` or `unknown`.
    #[serde(rename = "s")]
    pub status: String,
    #[serde(rename = "x", default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(rename = "e", default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    /// A keyed hash of what failed and how (the command's first words and the
    /// error's first line): the same failure in another session has the same.
    #[serde(rename = "f", default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(rename = "g", default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
    /// Keyed hashes of a changed file's path, and of its text before and after.
    #[serde(rename = "p", default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(rename = "b", default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// A shell command that puts files back (`git checkout --`, `git restore`...).
    #[serde(rename = "rv", default, skip_serializing_if = "std::ops::Not::not")]
    pub restores: bool,
    /// The client had it down as having worked: the failure was read from
    /// the call's own output (a check whose exit status was hidden, or a
    /// report of a failed CI run).
    #[serde(rename = "q", default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
}

impl CallDigest {
    fn failed(&self) -> bool {
        self.status == "error" || self.exit_code.is_some_and(|c| c != 0)
    }

    fn worked(&self) -> bool {
        self.status == "ok" && self.exit_code.is_none_or(|c| c == 0) && self.error_class.is_none()
    }

    /// A failure that says something went wrong with the work, not one that
    /// is a person saying no, an interruption, or the guard doing its job.
    fn real_failure(&self) -> bool {
        self.failed()
            && !matches!(
                self.error_class.as_deref(),
                Some("declined" | "interrupted" | "omnimem_guard")
            )
    }

    fn changes_a_file(&self) -> bool {
        matches!(self.kind.as_str(), "edit" | "write")
    }
}

/// A turn, with no words in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnDigest {
    #[serde(rename = "i")]
    pub index: u32,
    /// `user`, `assistant`, `system` or `tool`.
    #[serde(rename = "r")]
    pub role: String,
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<f64>,
    /// The person corrected the agent: a keyed hash of what they said.
    #[serde(rename = "fix", default, skip_serializing_if = "Option::is_none")]
    pub correction: Option<String>,
    /// The person said it worked.
    #[serde(rename = "thx", default, skip_serializing_if = "std::ops::Not::not")]
    pub thanks: bool,
    #[serde(rename = "c", default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CallDigest>,
}

/// The scrubbed text a signal may quote, for the turns just read.
#[derive(Debug, Default)]
pub struct Words {
    /// What a person said, by turn.
    said: BTreeMap<u32, CleanText>,
    /// A call's command (or path) and its error line, by turn and call.
    calls: BTreeMap<(u32, usize), (CleanText, CleanText)>,
    /// What the assistant said, by turn.
    answers: BTreeMap<u32, CleanText>,
}

/// The phrases that mark a correction.
#[derive(Debug, Clone)]
pub struct Lexicon(Vec<String>);

impl Default for Lexicon {
    fn default() -> Self {
        Self(
            DEFAULT_CORRECTIONS
                .iter()
                .map(|p| (*p).to_owned())
                .collect(),
        )
    }
}

impl Lexicon {
    /// One phrase a line. Blank lines and lines starting `#` are skipped; a
    /// file with no phrases in it leaves the built-in list in force.
    pub fn parse(text: &str) -> Self {
        let phrases: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_lowercase)
            .collect();
        if phrases.is_empty() {
            Self::default()
        } else {
            Self(phrases)
        }
    }

    /// `DAYDREAM_CORRECTION_LEXICON` read, or the built-in list.
    pub fn from_env() -> Self {
        omnimem_core::env::var("DAYDREAM_CORRECTION_LEXICON")
            .filter(|p| !p.trim().is_empty())
            .and_then(|path| std::fs::read_to_string(path.trim()).ok())
            .map_or_else(Self::default, |text| Self::parse(&text))
    }

    fn corrects(&self, text: &str) -> bool {
        let start: String = text
            .trim_start()
            .chars()
            .take(CORRECTION_WITHIN_CHARS)
            .collect::<String>()
            .to_lowercase();
        self.0.iter().any(|phrase| {
            start.match_indices(phrase.as_str()).any(|(at, _)| {
                // At the start of a word, so "no," isn't found in "piano,".
                at == 0 || !start[..at].ends_with(|c: char| c.is_alphanumeric())
            })
        })
    }
}

/// Whitespace collapsed, case folded and every run of digits made one `0`,
/// so a retry with another timeout or line number is the same call.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = true;
    let mut last_digit = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
            last_digit = false;
        } else if c.is_ascii_digit() {
            if !last_digit {
                out.push('0');
            }
            last_digit = true;
            last_space = false;
        } else {
            out.extend(c.to_lowercase());
            last_space = false;
            last_digit = false;
        }
    }
    out.trim_end().to_owned()
}

fn hash(gate: &Scrubber, text: &str) -> String {
    gate.keyed_hash(&RawText::from(text))
}

/// The first words of a command that say what it is: `cargo test`, `npm run
/// build`, `curl`. Leading `VAR=value` and `sudo` are passed over.
fn command_head(command: &str) -> String {
    let mut words = command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|'))
        .filter(|w| !w.is_empty())
        .skip_while(|w| {
            w.contains('=') || matches!(*w, "sudo" | "env" | "time" | "nohup" | "exec")
        });
    let Some(program) = words.next() else {
        return String::new();
    };
    let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let takes_a_subcommand = matches!(
        program,
        "cargo"
            | "npm"
            | "pnpm"
            | "yarn"
            | "bun"
            | "git"
            | "go"
            | "docker"
            | "kubectl"
            | "make"
            | "pip"
            | "pip3"
            | "uv"
            | "poetry"
            | "gh"
            | "terraform"
            | "tofu"
            | "dotnet"
            | "mvn"
            | "gradle"
            | "npx"
            | "python"
            | "python3"
            | "deno"
            | "brew"
            | "apt"
            | "apt-get"
            | "systemctl"
            | "flatpak"
            | "rustup"
    );
    let mut head = program.to_owned();
    if takes_a_subcommand {
        let mut taken = 0;
        for word in words.filter(|w| !w.starts_with('-')) {
            head.push(' ');
            head.push_str(word);
            taken += 1;
            // `npm run build` and `python -m pytest` want one more.
            if taken == 2 || !matches!(word, "run" | "-m" | "compose" | "exec") {
                break;
            }
        }
    }
    head.chars().take(60).collect()
}

/// A shell command that puts files back to what version control has.
fn restores_files(command: &str) -> bool {
    let lower = command.to_lowercase();
    [
        "git checkout -- ",
        "git checkout .",
        "git restore",
        "git reset --hard",
        "git stash",
        "git checkout head",
        "git clean -f",
    ]
    .iter()
    .any(|n| lower.contains(n))
}

/// The line of an output that says what went wrong: the first one that looks
/// like an error, or failing that the first with anything on it.
fn error_line(output: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let marks = [
        "error",
        "failed",
        "exception",
        "denied",
        "not found",
        "cannot",
        "panic",
        "fatal",
        "traceback",
        "refused",
    ];
    let line = lines
        .iter()
        .find(|l| {
            let lower = l.to_lowercase();
            !lower.starts_with("exit code") && marks.iter().any(|m| lower.contains(m))
        })
        .or_else(|| {
            lines
                .iter()
                .find(|l| !l.to_lowercase().starts_with("exit code"))
        })
        .or(lines.first())
        .copied()
        .unwrap_or_default();
    line.chars().take(160).collect()
}

/// What failed in a CI run, from an excerpt that starts where the output
/// says so: the failed job's name in a JSON answer, a check's name in gh's
/// table, else the line. Empty when a JSON answer has no name within reach,
/// which leaves the failure known by the tool that reported it.
fn ci_line(excerpt: &str) -> String {
    let line = if excerpt.trim_start().starts_with(['{', '[']) {
        // The first `"name"` whose value is a string, in the failed object.
        excerpt
            .match_indices("\"name\"")
            .find_map(|(at, key)| {
                let rest = excerpt[at + key.len()..].trim_start().strip_prefix(':')?;
                let value = rest.trim_start().strip_prefix('"')?;
                value.split_once('"').map(|(name, _)| name)
            })
            .unwrap_or_default()
    } else {
        let first = excerpt.lines().next().unwrap_or_default();
        first.split('\t').next().unwrap_or_default().trim()
    };
    line.chars().take(160).collect()
}

/// Boil a session's turns down to digests, and keep the words a signal may
/// quote. `lexicon` decides what counts as a correction.
pub fn digest(session: &Session, gate: &Scrubber, lexicon: &Lexicon) -> (Vec<TurnDigest>, Words) {
    let mut words = Words::default();
    let mut out = Vec::with_capacity(session.turns.len());
    let mut last_speaker: Option<Role> = None;
    for turn in &session.turns {
        let text = turn.text.as_str();
        let mut entry = TurnDigest {
            index: turn.index,
            role: turn.role.as_str().to_owned(),
            ts: turn.ts,
            correction: None,
            thanks: false,
            calls: Vec::with_capacity(turn.tool_calls.len()),
        };
        if turn.role == Role::User && !text.trim().is_empty() {
            // Only a reply can correct: the first thing said in a session,
            // and text the client put in for the person, can't.
            let typed = !text.trim_start().starts_with('<');
            if typed && last_speaker == Some(Role::Assistant) && lexicon.corrects(text) {
                entry.correction = Some(hash(gate, &normalise(text)));
                words
                    .said
                    .insert(turn.index, turn.text.truncated(EXCERPT_CHARS));
            }
            let start = text
                .trim_start()
                .chars()
                .take(40)
                .collect::<String>()
                .to_lowercase();
            entry.thanks =
                typed && entry.correction.is_none() && THANKS.iter().any(|t| start.contains(t));
        }
        if turn.role == Role::Assistant && !text.trim().is_empty() {
            words
                .answers
                .insert(turn.index, turn.text.truncated(EXCERPT_CHARS));
        }
        for (position, call) in turn.tool_calls.iter().enumerate() {
            let input = call.input_summary.as_str();
            let shell = call.kind == ToolKind::Shell;
            // A run still under way hasn't failed and hasn't passed, however
            // the asking went (`gh pr checks` exits 8 for one): the call is
            // kept as one whose outcome isn't known.
            let pending = call.ci == Some(CiOutcome::Pending);
            let guarded = call.error_class == Some(ErrorClass::OmnimemGuard);
            let run_failed = call.error_class == Some(ErrorClass::CiFailure);
            let failed = !pending
                && (call.status == ToolStatus::Error || call.exit_code.is_some_and(|c| c != 0));
            let error_class = call.error_class.filter(|_| !pending || guarded);
            let head = if shell {
                command_head(input)
            } else {
                call.name.as_str().chars().take(60).collect()
            };
            let line = if run_failed {
                ci_line(call.output_excerpt.as_str())
            } else if failed || guarded {
                error_line(call.output_excerpt.as_str())
            } else {
                String::new()
            };
            let failure = (failed || error_class.is_some()).then(|| {
                // A failed run is known by who reported it and what failed
                // in it, never by its number.
                let about = if run_failed { "ci\n" } else { "" };
                hash(gate, &normalise(&format!("{head}\n{about}{line}")))
            });
            if failure.is_some() {
                let mut what = CleanText::default();
                // What reported a run is the tool; its input is a number.
                if run_failed && !shell {
                    what.push(&call.name.truncated(120));
                } else {
                    what.push(&call.input_summary.truncated(120));
                }
                let mut how = CleanText::default();
                // The line, as it stands in the scrubbed output.
                how.push(&call.output_excerpt);
                let how = if run_failed && line.is_empty() {
                    CleanText::default()
                } else {
                    clean_line(&how, &line)
                };
                words.calls.insert((turn.index, position), (what, how));
            } else if call.changes_file()
                && let Some(file) = &call.file
            {
                words.calls.insert(
                    (turn.index, position),
                    (file.path.truncated(160), CleanText::default()),
                );
            }
            entry.calls.push(CallDigest {
                name: call.name.as_str().chars().take(80).collect(),
                kind: call.kind.as_str().to_owned(),
                input: hash(gate, &normalise(input)),
                status: if pending {
                    ToolStatus::Unknown
                } else {
                    call.status
                }
                .as_str()
                .to_owned(),
                exit_code: call.exit_code.filter(|_| !pending),
                error_class: error_class.map(|c| c.as_str().to_owned()),
                failure,
                // A report of a run that ended is a check like any other: a
                // later one that passed is what put a failed one right.
                goal: match call.ci {
                    Some(CiOutcome::Passed | CiOutcome::Failed) => Some(Goal::Ci),
                    Some(CiOutcome::Pending) => None,
                    None => shell.then(|| goal_of(input)).flatten(),
                },
                path: call.file.as_ref().map(|f| hash(gate, f.path.as_str())),
                before: call.file.as_ref().and_then(|f| f.before.clone()),
                after: call.file.as_ref().and_then(|f| f.after.clone()),
                restores: shell && restores_files(input),
                quiet: call.quiet && failed,
            });
        }
        if matches!(turn.role, Role::User | Role::Assistant) {
            last_speaker = Some(turn.role);
        }
        out.push(entry);
    }
    (out, words)
}

/// `line` as a piece of `output`, which is clean: the excerpt cut down to the
/// one line, without making clean text from anything but clean text.
fn clean_line(output: &CleanText, line: &str) -> CleanText {
    match output.as_str().find(line) {
        Some(at) if !line.is_empty() => {
            // Cut by characters, from clean text only.
            let skipped = output.as_str()[..at].chars().count();
            let taken = line.chars().count();
            output.skip_chars(skipped).truncated(taken)
        }
        _ => output.truncated(160),
    }
}

trait ChangesFile {
    fn changes_file(&self) -> bool;
}

impl ChangesFile for omnimem_transcripts::ToolCall {
    fn changes_file(&self) -> bool {
        matches!(self.kind, ToolKind::Edit | ToolKind::Write)
    }
}

/// The digests as the JSON the store keeps, through the gate like everything
/// else that came from a log.
pub fn digest_json(digests: &[TurnDigest], gate: &Scrubber) -> CleanText {
    let json = serde_json::to_string(digests).unwrap_or_else(|_| "[]".to_owned());
    gate.scan(&RawText::new(json)).0
}

/// Read a stored digest back. Anything that isn't one reads as no turns.
pub fn parse_digest(json: &str) -> Vec<TurnDigest> {
    serde_json::from_str(json).unwrap_or_default()
}

fn signal(detector: &'static str, turn: u32, call: Option<&CallDigest>, key: String) -> NewSignal {
    NewSignal {
        detector,
        turn_index: turn,
        tool: CleanText::default(),
        error_class: "",
        signal_key: key,
        excerpt: CleanText::default(),
        detail: call
            .map(|c| {
                let mut detail = BTreeMap::new();
                if let Some(code) = c.exit_code {
                    detail.insert("exit_code", Detail::Number(code));
                }
                // Read from the output, the client having recorded a pass.
                if c.quiet {
                    detail.insert("quiet", Detail::Number(1));
                }
                detail
            })
            .unwrap_or_default(),
    }
}

/// The class names a signal may carry, as the statics they are.
fn class_name(class: Option<&str>) -> &'static str {
    const NAMES: [&str; 14] = [
        "omnimem_guard",
        "declined",
        "interrupted",
        "timeout",
        "compile_error",
        "test_failure",
        "not_found",
        "permission_denied",
        "http_4xx",
        "http_5xx",
        "network",
        "invalid_input",
        "ci_failure",
        "other",
    ];
    class
        .and_then(|c| NAMES.iter().find(|n| **n == c).copied())
        .unwrap_or("")
}

/// `"{what} → {how}"`, from clean text only.
fn joined(what: &CleanText, how: &CleanText) -> CleanText {
    let mut out = what.clone();
    if !how.is_empty() {
        out.push_static(" → ");
        out.push(how);
    }
    out.truncated(EXCERPT_CHARS)
}

/// Run every detector over a session's digests.
///
/// `words` holds what may be quoted, for the turns it has; a signal about a
/// turn it doesn't have comes out with an empty excerpt, and the store keeps
/// whatever excerpt that signal already had. `gate` scans the tool names the
/// digest carries on their way into a signal, since a digest is read back
/// from the store. Signals come out ordered by turn, then detector, then key.
pub fn detect(digests: &[TurnDigest], words: &Words, gate: &Scrubber) -> Vec<NewSignal> {
    let mut found: Vec<NewSignal> = Vec::new();
    let tool = |call: &CallDigest| gate.scan(&RawText::from(call.name.as_str())).0;
    let calls = || {
        digests.iter().flat_map(|t| {
            t.calls
                .iter()
                .enumerate()
                .map(move |(p, c)| (t.index, p, c))
        })
    };

    // Failures, and the guard's refusals.
    for (turn, position, call) in calls() {
        let Some(failure) = &call.failure else {
            continue;
        };
        let class = call.error_class.as_deref();
        let (detector, key) = if class == Some("omnimem_guard") {
            (GUARD_HIT, format!("{GUARD_HIT}:{failure}"))
        } else if call.real_failure() {
            (
                TOOL_ERROR,
                format!(
                    "{TOOL_ERROR}:{}:{}:{failure}",
                    call.kind,
                    class.unwrap_or("other")
                ),
            )
        } else {
            continue;
        };
        let mut s = signal(detector, turn, Some(call), key);
        s.tool = tool(call);
        s.error_class = class_name(class);
        if let Some((what, how)) = words.calls.get(&(turn, position)) {
            s.excerpt = joined(what, how);
        }
        found.push(s);
    }

    // The same call over and over, and not getting anywhere.
    let mut by_input: BTreeMap<(&str, &str), Vec<(u32, &CallDigest)>> = BTreeMap::new();
    for (turn, _, call) in calls() {
        by_input
            .entry((call.name.as_str(), call.input.as_str()))
            .or_default()
            .push((turn, call));
    }
    for ((_, input), uses) in &by_input {
        // Asking again how a run went isn't trying again.
        if uses.iter().any(|(_, call)| call.goal == Some(Goal::Ci)) {
            continue;
        }
        for window in uses.windows(RETRY_COUNT) {
            let (first, last) = (window[0].0, window[RETRY_COUNT - 1].0);
            let failures = window.iter().filter(|(_, c)| c.failed()).count();
            if last - first <= RETRY_WINDOW && failures >= 2 {
                let call = window[RETRY_COUNT - 1].1;
                let mut s = signal(
                    RETRY_LOOP,
                    last,
                    Some(call),
                    format!("{RETRY_LOOP}:{}:{input}", call.kind),
                );
                s.tool = tool(call);
                s.error_class = class_name(call.error_class.as_deref());
                s.detail.insert("times", Detail::Number(uses.len() as i64));
                found.push(s);
                break;
            }
        }
    }

    // The person putting the agent right.
    for turn in digests {
        if let Some(said) = &turn.correction {
            let mut s = signal(
                USER_CORRECTION,
                turn.index,
                None,
                format!("{USER_CORRECTION}:{said}"),
            );
            if let Some(text) = words.said.get(&turn.index) {
                s.excerpt = text.clone();
            }
            found.push(s);
        }
    }

    // A file put back: an edit that undoes an earlier one, a file written
    // back to what it was, or version control restoring after changes.
    let mut states: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut changed_something = false;
    let mut reverted: BTreeSet<String> = BTreeSet::new();
    for (turn, position, call) in calls() {
        if call.restores && changed_something && reverted.insert("vcs".to_owned()) {
            let mut s = signal(REVERT, turn, Some(call), format!("{REVERT}:vcs"));
            s.tool = tool(call);
            found.push(s);
        }
        if !call.changes_a_file() || !call.worked() {
            continue;
        }
        changed_something = true;
        let (Some(path), Some(after)) = (call.path.as_deref(), call.after.as_deref()) else {
            continue;
        };
        let seen = states.entry(path).or_default();
        // Back to a state it has been in and left: not the one it is in now.
        let back = seen.len() >= 2 && seen[..seen.len() - 1].contains(&after);
        if back && reverted.insert(path.to_owned()) {
            let mut s = signal(REVERT, turn, Some(call), format!("{REVERT}:{path}"));
            s.tool = tool(call);
            if let Some((what, _)) = words.calls.get(&(turn, position)) {
                s.excerpt = what.clone();
            }
            found.push(s);
        }
        if let Some(before) = call.before.as_deref()
            && seen.last() != Some(&before)
        {
            seen.push(before);
        }
        seen.push(after);
    }

    // A failure put right: the same call, or one with the same purpose,
    // working later on. One recovery for each kind of failure.
    let all: Vec<(u32, usize, &CallDigest)> = calls().collect();
    let mut recovered: BTreeSet<&str> = BTreeSet::new();
    let mut unrecovered: Vec<(u32, &CallDigest, &str)> = Vec::new();
    for (at, (turn, position, call)) in all.iter().enumerate() {
        let Some(failure) = call.failure.as_deref().filter(|_| call.real_failure()) else {
            continue;
        };
        if recovered.contains(failure) {
            continue;
        }
        let fix = all[at + 1..].iter().find(|(_, _, later)| {
            later.worked()
                && ((later.name == call.name && later.input == call.input)
                    || (call.goal.is_some() && later.goal == call.goal))
        });
        let Some((fixed_at, _, _)) = fix else {
            if !unrecovered.iter().any(|(_, _, f)| *f == failure) {
                unrecovered.push((*turn, call, failure));
            }
            continue;
        };
        recovered.insert(failure);
        let edits = all[at + 1..]
            .iter()
            .take_while(|(t, _, _)| t <= fixed_at)
            .filter(|(_, _, c)| c.changes_a_file() && c.worked())
            .count();
        let mut s = signal(RECOVERY, *turn, Some(call), format!("{RECOVERY}:{failure}"));
        s.tool = tool(call);
        s.error_class = class_name(call.error_class.as_deref());
        s.detail
            .insert("fixed_at", Detail::Number(i64::from(*fixed_at)));
        s.detail.insert("edits", Detail::Number(edits as i64));
        if let Some((what, how)) = words.calls.get(&(*turn, *position)) {
            s.excerpt = joined(what, how);
            // What the agent said once it worked, if it said anything.
            if let Some((_, answer)) = words.answers.range(*fixed_at..).next() {
                s.detail.insert("then", Detail::Text(answer.clone()));
            }
        }
        found.push(s);
    }

    // A failure the session ended on.
    if let Some(last_turn) = digests.last().map(|t| t.index) {
        for (turn, call, failure) in unrecovered {
            if last_turn.saturating_sub(turn) <= ABANDON_WITHIN {
                let mut s = signal(
                    ABANDONED,
                    turn,
                    Some(call),
                    format!("{ABANDONED}:{failure}"),
                );
                s.tool = tool(call);
                s.error_class = class_name(call.error_class.as_deref());
                if let Some(excerpt) = found
                    .iter()
                    .find(|f| {
                        f.detector == TOOL_ERROR
                            && f.turn_index == turn
                            && f.signal_key.ends_with(failure)
                    })
                    .map(|f| f.excerpt.clone())
                {
                    s.excerpt = excerpt;
                }
                found.push(s);
            }
        }
    }

    found.sort_by(|a, b| {
        (a.turn_index, a.detector, &a.signal_key).cmp(&(b.turn_index, b.detector, &b.signal_key))
    });
    found.dedup_by(|a, b| {
        a.turn_index == b.turn_index && a.detector == b.detector && a.signal_key == b.signal_key
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_a_path_does_not_recover_a_failed_edit_of_it() {
        let gate = crate::scrub_gate(&omnimem_store::Store::open_in_memory().unwrap()).unwrap();
        for (next, kind, expected) in [("Read", "read", false), ("Edit", "edit", true)] {
            let turns = serde_json::json!([
                {"i":0, "r":"assistant", "c":[{"n":"Edit", "k":"edit", "h":"same-path", "s":"error","f":"failed-edit"}]},
                {"i":1, "r":"assistant", "c":[{"n":next, "k":kind, "h":"same-path", "s":"ok"}]}
            ]);
            let signals = detect(&parse_digest(&turns.to_string()), &Words::default(), &gate);
            assert_eq!(signals.iter().any(|s| s.detector == RECOVERY), expected);
        }
    }

    #[test]
    fn a_command_is_known_by_its_first_words() {
        for (command, head) in [
            ("cargo test -p tide-parser -- --nocapture", "cargo test"),
            ("RUST_BACKTRACE=1 cargo build --release", "cargo build"),
            ("npm run build", "npm run build"),
            ("/usr/bin/curl -fsS https://example.org", "curl"),
            ("sudo systemctl restart omnimem", "systemctl restart"),
            ("python -m pytest tests/", "python pytest"),
            ("ls -la", "ls"),
            ("", ""),
        ] {
            assert_eq!(command_head(command), head, "{command}");
        }
    }

    #[test]
    fn near_identical_input_normalises_the_same() {
        assert_eq!(
            normalise("cargo  test --timeout 30"),
            normalise("Cargo test --timeout 120")
        );
        assert_ne!(normalise("cargo test"), normalise("cargo build"));
    }

    #[test]
    fn corrections_start_a_reply_and_start_a_word() {
        let lexicon = Lexicon::default();
        for yes in [
            "no, that's wrong",
            "No. Use the other one",
            "That's not what I asked for",
            "undo that",
            "Stop, wrong file",
        ] {
            assert!(lexicon.corrects(yes), "{yes}");
        }
        for no in [
            "piano, please",
            "Now add a test",
            "Can you also handle tabs?",
            "Thanks, that works",
            "Know what would help?",
        ] {
            assert!(!lexicon.corrects(no), "{no}");
        }
        // Far into a long message it isn't the reply's point.
        let long = format!("{} no, that's wrong", "word ".repeat(30));
        assert!(!lexicon.corrects(&long));
    }

    #[test]
    fn a_lexicon_file_replaces_the_built_in_list() {
        let lexicon = Lexicon::parse("# house rules\n\nnein\nfalsch\n");
        assert!(lexicon.corrects("Nein, das ist es nicht"));
        assert!(!lexicon.corrects("no, that's wrong"));
        assert!(Lexicon::parse("# nothing\n").corrects("no, that's wrong"));
    }

    #[test]
    fn goals_and_restores_are_read_from_the_command() {
        assert_eq!(goal_of("cargo test -p x"), Some(Goal::Test));
        assert_eq!(goal_of("cargo clippy --all-targets"), Some(Goal::Lint));
        assert_eq!(goal_of("npm run build"), Some(Goal::Build));
        assert_eq!(goal_of("ls stations/"), None);
        assert!(restores_files("git checkout -- src/station.rs"));
        assert!(restores_files("git restore ."));
        assert!(!restores_files("git checkout -b feature"));
    }

    #[test]
    fn the_error_line_is_the_one_that_says_what_went_wrong() {
        assert_eq!(
            error_line(
                "Exit code 101\n   Compiling x\nerror[E0308]: mismatched types\n --> src/a.rs"
            ),
            "error[E0308]: mismatched types"
        );
        assert_eq!(error_line("Exit code 1\nsomething odd"), "something odd");
        assert_eq!(error_line(""), "");
    }
}
