//! Cursor: the agent transcripts under `~/.cursor/projects/<folder>/
//! agent-transcripts/`.
//!
//! Cursor is closed source and publishes no schema for these files, so this
//! adapter is NOT built from source or from a real file, and has NOT been
//! checked against a real install. It is built from notes that grade every
//! claim: Cursor's own documentation (which says only that a transcript path
//! exists), posts on Cursor's forum by people answering as Cursor staff, one
//! user's statistics over a real 87-row transcript from July 2026, and what a
//! third-party parser (`getagentseal/codeburn` at `c08d7610`) expects. Read
//! everything below as "reported", not "known".
//!
//! Reported, and read here:
//!
//! - `<conversation id>/<conversation id>.jsonl`: a line is `{"role",
//!   "message": {"content": [...]}}` with `text` and `tool_use` blocks, and
//!   nothing else: no ids, no times, no model, no working folder. Older
//!   files also have `{"type": "turn_ended"}` rows, which are skipped
//! - a tool's result is not in the file at all (staff: deliberately), so
//!   every call here is [`ToolStatus::Unknown`] and has no output or exit
//!   code. A command that failed and was run again is two calls with the
//!   same input, and that repeat is all there is to see
//! - the person's message is wrapped as `<timestamp>…</timestamp>` and
//!   `<user_query>…</user_query>`. The timestamp is a wall clock to the
//!   minute with a UTC offset, and is the only time in the file
//! - `<conversation id>/subagents/*.jsonl`, a subagent's own transcript
//! - `agent-transcripts/<name>.txt`, the older flat text form, told apart by
//!   line markers: `user:`, `A:`, `[Thinking]`, `[Tool call] <name>`,
//!   `[Tool result]`. How a call's arguments are laid out under its marker is
//!   not known, so the lines under it are kept as they are, and anything
//!   under `[Tool result]` is left out
//!
//! Unverified, each of them: that the root is `~/.cursor` on every OS, and
//! that nothing moves it; the names of tools other than `Shell`, `Read`,
//! `Glob`, `Write` and `Task` and the keys of their inputs (`StrReplace`
//! with `old_string` and `new_string` is taken from the notes' sample); the
//! timestamp's exact form; the whole of the `.txt` grammar; how subagent
//! files are named; whether the IDE and the CLI write the same thing.
//!
//! The session's id is the file's name. The project is not in the file and
//! the folder's name is a lossy encoding of the path (a `-` may be a
//! separator or part of a name), so it is only given when a path in the
//! transcript itself, encoded the same way, is the folder's name: otherwise
//! it is left empty for the caller to say. The file is read whole each time,
//! not carried on from an offset.

use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{
    Adapter, Confidence, Env, Input, ParseError, Parsed, files_under, sha256_hex,
};
use crate::jsonl;
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::text::{compact_json, contains, file_name, folder_name, input_text, turn_text};

pub struct Cursor;

const FORMAT: &str = "Cursor agent transcript";
const TRANSCRIPTS: &str = "agent-transcripts";
/// How many paths from tool inputs are kept to find the working folder among.
const MAX_PATHS: usize = 256;

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// What is between `<tag>` and `</tag>`, when both are there.
fn between<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = text.get(start..)?;
    rest.get(..rest.find(&close)?)
}

/// `Friday, Nov 20, 2026, 9:14 AM (UTC+2)` as Unix seconds: a wall clock to
/// the minute, and how far it is from UTC.
fn wall_clock(stamp: &str) -> Option<f64> {
    let (when, offset) = stamp.trim().strip_suffix(')')?.split_once(" (UTC")?;
    let when = chrono::NaiveDateTime::parse_from_str(when, "%A, %b %d, %Y, %I:%M %p").ok()?;
    let (sign, amount) = match offset.split_at_checked(1)? {
        ("+", amount) => (1, amount),
        ("-", amount) => (-1, amount),
        _ => return None,
    };
    let (hours, minutes) = amount.split_once(':').unwrap_or((amount, "0"));
    let hours: i64 = hours.parse().ok().filter(|h| (0..=14).contains(h))?;
    let minutes: i64 = minutes.parse().ok().filter(|m| (0..60).contains(m))?;
    let ahead = sign * (hours * 3600 + minutes * 60);
    Some((when.and_utc().timestamp() - ahead) as f64)
}

/// What the person typed, and when, out of the wrapping Cursor puts on it.
fn prompt(text: &str) -> (String, Option<f64>) {
    let ts = between(text, "timestamp").and_then(wall_clock);
    let said = match between(text, "user_query") {
        Some(query) => query.trim().to_owned(),
        // No wrapping: the text, less a timestamp if it has one.
        None => match (text.find("<timestamp>"), text.find("</timestamp>")) {
            (Some(start), Some(end)) if start < end => {
                let after = text.get(end + "</timestamp>".len()..).unwrap_or_default();
                format!("{}{}", text.get(..start).unwrap_or_default(), after)
                    .trim()
                    .to_owned()
            }
            _ => text.trim().to_owned(),
        },
    };
    (said, ts)
}

/// What kind of tool a name is, as far as the names are known.
fn kind_of(name: &str) -> ToolKind {
    match name {
        "Shell" => ToolKind::Shell,
        "Read" => ToolKind::Read,
        "Write" => ToolKind::Write,
        "StrReplace" => ToolKind::Edit,
        "Glob" | "Grep" => ToolKind::Search,
        "Task" => ToolKind::Agent,
        _ => ToolKind::Other,
    }
}

/// A `tool_use` block. There is never a result to go with it.
fn tool_call(name: &str, input: &Value, paths: &mut Vec<String>) -> RawToolCall {
    let field = |key: &str| text_of(input, key);
    for key in ["path", "working_directory"] {
        if !field(key).is_empty() && paths.len() < MAX_PATHS {
            paths.push(field(key).to_owned());
        }
    }
    let kind = kind_of(name);
    let summary = match kind {
        ToolKind::Shell => field("command"),
        ToolKind::Read | ToolKind::Write | ToolKind::Edit => field("path"),
        ToolKind::Search => match field("glob_pattern") {
            "" => field("pattern"),
            glob => glob,
        },
        ToolKind::Agent => match field("description") {
            "" => field("prompt"),
            description => description,
        },
        _ => "",
    };
    let text = |key: &str| input.get(key).and_then(Value::as_str).map(RawText::from);
    let file = matches!(kind, ToolKind::Write | ToolKind::Edit).then(|| RawFileChange {
        path: RawText::from(field("path")),
        before: text("old_string"),
        after: text("new_string"),
    });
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

/// What a transcript gave, before it is known whose it is.
#[derive(Default)]
struct Read {
    turns: Vec<RawTurn>,
    /// Paths seen in tool inputs, to find the working folder among.
    paths: Vec<String>,
    started: Option<f64>,
    ended: Option<f64>,
}

impl Read {
    fn user(&mut self, text: &str) {
        let (said, ts) = prompt(text);
        if let Some(ts) = ts {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
        if !said.is_empty() {
            self.turns.push(RawTurn {
                role: Role::User,
                text: turn_text(&said),
                ts,
                tool_calls: Vec::new(),
            });
        }
    }

    fn assistant(&mut self, said: &str, calls: Vec<RawToolCall>) {
        if said.trim().is_empty() && calls.is_empty() {
            return;
        }
        self.turns.push(RawTurn {
            role: Role::Assistant,
            text: turn_text(said.trim()),
            ts: None,
            tool_calls: calls,
        });
    }

    /// One line of the JSONL form.
    fn line(&mut self, line: &Value) {
        let blocks = line
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut said = Vec::new();
        let mut calls = Vec::new();
        for block in blocks {
            match text_of(block, "type") {
                "text" => said.push(text_of(block, "text")),
                "tool_use" => {
                    let null = Value::Null;
                    let input = block.get("input").unwrap_or(&null);
                    calls.push(tool_call(text_of(block, "name"), input, &mut self.paths));
                }
                // Nothing else has been seen. A later Cursor may add more.
                _ => {}
            }
        }
        let said = said.join("\n\n");
        match text_of(line, "role") {
            "user" => self.user(&said),
            "assistant" => self.assistant(&said, calls),
            _ => {}
        }
    }

    /// The older text form, by its line markers.
    fn text(&mut self, text: &str) {
        #[derive(PartialEq)]
        enum In {
            Nothing,
            User,
            Assistant,
            Call,
            Result,
        }
        let mut within = In::Nothing;
        let mut said = String::new();
        let mut calls: Vec<RawToolCall> = Vec::new();
        let mut arguments = String::new();
        let mut name = String::new();
        // A call's lines are its input, whatever their layout.
        let close_call =
            |name: &mut String, arguments: &mut String, calls: &mut Vec<RawToolCall>| {
                if name.is_empty() {
                    return;
                }
                let lines: Vec<&str> = arguments
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                calls.push(RawToolCall {
                    name: RawText::from(name.as_str()),
                    kind: kind_of(name),
                    input: input_text(&lines.join("\n")),
                    output: RawText::default(),
                    status: ToolStatus::Unknown,
                    exit_code: None,
                    file: None,
                });
                name.clear();
                arguments.clear();
            };
        for line in text.lines().chain(["A:"]) {
            let marker = line.trim_end();
            if marker == "user:" || marker == "A:" {
                close_call(&mut name, &mut arguments, &mut calls);
                match within {
                    In::User => self.user(&said),
                    In::Nothing => {}
                    _ => self.assistant(&said, std::mem::take(&mut calls)),
                }
                said.clear();
                within = if marker == "user:" {
                    In::User
                } else {
                    In::Assistant
                };
            } else if let Some(tool) = marker.strip_prefix("[Tool call]") {
                close_call(&mut name, &mut arguments, &mut calls);
                tool.trim().clone_into(&mut name);
                within = In::Call;
            } else if marker.starts_with("[Tool result]") {
                close_call(&mut name, &mut arguments, &mut calls);
                within = In::Result;
            } else if marker.starts_with("[Thinking]") {
                // The model's own working.
            } else {
                match within {
                    In::User | In::Assistant => {
                        said.push_str(line);
                        said.push('\n');
                    }
                    In::Call => {
                        arguments.push_str(line);
                        arguments.push('\n');
                    }
                    // Whether a result carries output isn't known: left out.
                    In::Result | In::Nothing => {}
                }
            }
        }
    }
}

/// Where a transcript sits, from its path: the session's id, and the name
/// of the project folder it is under (`<folder>/agent-transcripts/…`).
struct Place<'a> {
    id: String,
    folder: &'a str,
}

fn place<'a>(name: &'a str, bytes: &[u8]) -> Place<'a> {
    let parts: Vec<&str> = name.split(['/', '\\']).collect();
    let at = parts.iter().rposition(|part| *part == TRANSCRIPTS);
    let folder = at
        .and_then(|at| at.checked_sub(1))
        .and_then(|before| parts.get(before))
        .copied()
        .unwrap_or_default();
    let stem = file_name(name).split('.').next().unwrap_or_default();
    // <conversation>/subagents/<file>: a session of its own, under its parent's id.
    let subagent = parts.len() >= 3 && parts.get(parts.len() - 2) == Some(&"subagents");
    let uuid = stem.len() == 36 && stem.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    let id = if subagent && at.is_some() {
        format!(
            "{}/agent-{stem}",
            parts.get(parts.len() - 3).copied().unwrap_or_default()
        )
    } else if at.is_some() || uuid {
        stem.to_owned()
    } else {
        // An upload called anything: an id from what is in it.
        let hash = sha256_hex(bytes);
        format!("upload-{}", hash.get(..16).unwrap_or_default())
    };
    Place { id, folder }
}

/// The working folder's own name, when a path in the transcript shows which
/// part of the folder's encoded name it is. The folder's name is reported to
/// be the working folder's path with everything but letters and digits made
/// `-`: a path matches when its start, encoded that way, is the folder's
/// name and ends where one of the path's own folders does.
fn project(folder: &str, paths: &[String]) -> String {
    if folder.is_empty() {
        return String::new();
    }
    'paths: for path in paths {
        let path = path.trim_start_matches(['/', '\\']);
        let mut want = folder.chars();
        for (at, c) in path.char_indices() {
            let Some(wanted) = want.next() else {
                // The whole name is matched: this must be the end of a folder.
                if matches!(c, '/' | '\\') {
                    return folder_name(path.get(..at).unwrap_or_default());
                }
                continue 'paths;
            };
            let encoded = if c.is_ascii_alphanumeric() { c } else { '-' };
            if encoded != wanted {
                continue 'paths;
            }
        }
        if want.next().is_none() {
            return folder_name(path);
        }
    }
    String::new()
}

/// Whether a line is one of the JSONL form's: a role and a message with a
/// list of blocks, or the control row older files have.
fn is_line(line: &Value) -> bool {
    let message = matches!(text_of(line, "role"), "user" | "assistant")
        && line.get("type").is_none()
        && line.get("content").is_none()
        && line
            .get("message")
            .and_then(|m| m.get("content"))
            .is_some_and(Value::is_array);
    message || (text_of(line, "type") == "turn_ended" && line.get("role").is_none())
}

/// Whether text starts the way the older text form does.
fn is_text_form(head: &[u8]) -> bool {
    let start = head.trim_ascii_start();
    (start.starts_with(b"user:\n") || start.starts_with(b"user:\r\n"))
        && (contains(head, b"\nA:") || contains(head, b"<user_query>"))
}

/// The setting that says Cursor's own store may be read, as the engine
/// hands it on.
pub const STORE_SETTING: &str = "DAYDREAM_CURSOR_STORE";

fn store_wanted(env: &Env) -> bool {
    env.var(STORE_SETTING).is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "on" | "true" | "1" | "yes"
        )
    })
}

/// The operating systems Cursor's user folder differs on.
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

/// Where Cursor keeps its global store: `User/globalStorage` in its user
/// folder, which is where VS Code's is with Cursor's name.
fn store_folder(env: &Env, os: Os) -> Option<PathBuf> {
    let app_data = match os {
        Os::Linux => match env.var("XDG_CONFIG_HOME") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join(".config"),
        },
        Os::Mac => env.home_join("Library/Application Support"),
        Os::Windows => match env.var("APPDATA") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join("AppData/Roaming"),
        },
    };
    app_data.map(|data| data.join("Cursor/User/globalStorage"))
}

impl Adapter for Cursor {
    fn client(&self) -> Client {
        Client::Cursor
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        // Its own store, by the table no other program's has.
        if input.head.starts_with(crate::sqlite::MAGIC) {
            return if crate::text::contains(input.head, b"cursorDiskKV") {
                90
            } else {
                0
            };
        }
        let placed = input
            .name
            .split(['/', '\\'])
            .any(|part| part == TRANSCRIPTS);
        if is_text_form(input.head) {
            return if placed { 80 } else { 60 };
        }
        let sample = jsonl::sample(input.head, 20);
        let ours = !sample.is_empty()
            && sample.iter().all(is_line)
            && sample.iter().any(|line| line.get("role").is_some());
        match (ours, placed) {
            (true, true) => 85,
            (true, false) => 75,
            _ => 0,
        }
    }

    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if input.bytes.starts_with(crate::sqlite::MAGIC) {
            return Err(ParseError::Unsupported(
                "Cursor's store is read from where Cursor keeps it, and can't be read from an upload"
                    .to_owned(),
            ));
        }
        let mut read = Read::default();
        let mut skipped = 0;
        if is_text_form(input.bytes) {
            read.text(&String::from_utf8_lossy(input.bytes));
        } else {
            let lines = jsonl::read(input.bytes, true);
            if lines.lines.is_empty() || !lines.lines.iter().any(|line| is_line(&line.value)) {
                return Err(ParseError::NotThisFormat(FORMAT));
            }
            skipped = lines.skipped;
            for line in &lines.lines {
                if is_line(&line.value) {
                    read.line(&line.value);
                } else {
                    skipped += 1;
                }
            }
        }
        let place = place(input.name, input.bytes);
        let mut sessions = Vec::new();
        if !read.turns.is_empty() {
            sessions.push(RawSession {
                client: Client::Cursor,
                id: RawText::new(place.id),
                // Neither is in the file.
                client_version: RawText::default(),
                models: Vec::new(),
                project: RawText::new(project(place.folder, &read.paths)),
                started_at: read.started,
                ended_at: read.ended,
                turns: read.turns,
                source: SourceRef::default(),
            });
        }
        Ok(Parsed {
            sessions,
            consumed: input.bytes.len() as u64,
            skipped,
        })
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = env.home_join(".cursor/projects").into_iter().collect();
        // Its own store as well, only when a person has asked for it.
        if store_wanted(env) {
            roots.extend(store_folder(env, Os::here()));
        }
        roots
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        // The store by its first bytes, whatever it is called.
        let mut magic = [0u8; 16];
        let is_db = std::fs::File::open(path)
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut magic))
            .is_ok()
            && &magic == crate::sqlite::MAGIC;
        if is_db {
            return crate::cursor_store::read(path);
        }
        let bytes = crate::adapter::read_file(path)?;
        self.parse(&Input::whole(&path.to_string_lossy(), &bytes))
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        // Cursor's own store, when that is the folder asked about.
        if root.file_name().and_then(|name| name.to_str()) == Some("globalStorage") {
            let store = root.join(crate::cursor_store::FILE_NAME);
            return if store.is_file() {
                vec![store]
            } else {
                Vec::new()
            };
        }
        files_under(root, 4, &|path| {
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("jsonl" | "txt")
            ) {
                return false;
            }
            let Ok(rest) = path.strip_prefix(root) else {
                return false;
            };
            let parts: Vec<&str> = rest
                .components()
                .filter_map(|part| part.as_os_str().to_str())
                .collect();
            match parts.as_slice() {
                // <folder>/agent-transcripts/<name>.txt, the older form
                [_, TRANSCRIPTS, file] => file.ends_with(".txt"),
                // <folder>/agent-transcripts/<id>/<id>.jsonl
                [_, TRANSCRIPTS, id, file] => file.strip_suffix(".jsonl") == Some(*id),
                // <folder>/agent-transcripts/<id>/subagents/<file>
                [_, TRANSCRIPTS, _, "subagents", _] => true,
                _ => false,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_is_taken_out_of_its_wrapping() {
        let (said, ts) = prompt(
            "<timestamp>Friday, Nov 20, 2026, 9:14 AM (UTC+0)</timestamp>\n<user_query>\nRun the tests.\n</user_query>",
        );
        assert_eq!(said, "Run the tests.");
        assert_eq!(ts, Some(1_795_166_040.0));
        // Ahead of UTC is earlier in UTC.
        assert_eq!(
            wall_clock("Thursday, Jul 23, 2026, 11:20 PM (UTC+2)"),
            Some(1_784_841_600.0)
        );
        assert_eq!(
            wall_clock("Thursday, Jul 23, 2026, 11:20 PM (UTC-5:30)"),
            Some(1_784_841_600.0 + 7.5 * 3600.0)
        );
        for odd in [
            "",
            "yesterday",
            "Friday, Nov 20, 2026, 9:14 AM",
            "Friday, Nov 20, 2026, 9:14 AM (UTC+99)",
            "Friday, Nov 20, 2026, 9:14 AM (UTCé)",
        ] {
            assert_eq!(wall_clock(odd), None);
        }
        // Without the wrapping the text is the prompt.
        assert_eq!(prompt("  just this  "), ("just this".to_owned(), None));
        assert_eq!(
            prompt("<timestamp>when</timestamp>\nand this").0,
            "and this"
        );
        assert_eq!(
            prompt("<user_query>never closed").0,
            "<user_query>never closed"
        );
    }

    #[test]
    fn the_project_is_named_only_when_a_path_confirms_it() {
        let paths = ["/home/dev/projects/tide-tables/src/lib.rs".to_owned()];
        assert_eq!(
            project("home-dev-projects-tide-tables", &paths),
            "tide-tables"
        );
        // The same folder name could be /home/dev/projects/tide/tables: the
        // path says which it was.
        let other = ["/home/dev/projects/tide/tables/src/lib.rs".to_owned()];
        assert_eq!(project("home-dev-projects-tide-tables", &other), "tables");
        // Nothing under the folder, or no folder: not said.
        let elsewhere = ["/etc/hosts".to_owned(), "relative/path.rs".to_owned()];
        assert_eq!(project("home-dev-projects-tide-tables", &elsewhere), "");
        assert_eq!(project("", &paths), "");
        assert_eq!(project("home-dev-projects-tide-tables", &[]), "");
        let windows = [r"C:\Users\dev\tide-tables\src\lib.rs".to_owned()];
        assert_eq!(project("C--Users-dev-tide-tables", &windows), "tide-tables");
    }

    #[test]
    fn a_transcripts_place_gives_its_id() {
        let id = "0b6f4f0e-6f6c-4d0f-8a55-0d4c2f1f6a11";
        let at = |name: &str| place(name, b"x").id;
        assert_eq!(
            at(&format!(
                "/h/.cursor/projects/p/agent-transcripts/{id}/{id}.jsonl"
            )),
            id
        );
        assert_eq!(
            at(&format!(
                "/h/.cursor/projects/p/agent-transcripts/{id}/subagents/explore-1.jsonl"
            )),
            format!("{id}/agent-explore-1")
        );
        assert_eq!(
            at("/h/.cursor/projects/p/agent-transcripts/old-chat.txt"),
            "old-chat"
        );
        assert_eq!(at(&format!("{id}.jsonl")), id);
        assert!(at("upload.bin").starts_with("upload-"));
        assert_eq!(
            place(
                &format!("/h/.cursor/projects/p/agent-transcripts/{id}/{id}.jsonl"),
                b""
            )
            .folder,
            "p"
        );
        assert_eq!(place("upload.bin", b"").folder, "");
    }
}
