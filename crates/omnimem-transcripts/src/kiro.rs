//! Kiro: the conversations its command line keeps in `data.sqlite3`, in the
//! form Amazon Q Developer CLI gave them.
//!
//! Kiro is closed source. The only schema for any of its session stores that
//! can be read in source is its ancestor's: Amazon Q Developer CLI
//! (`aws/amazon-q-developer-cli` at `15cc8f3c`, 1.19.7), whose README says it
//! became Kiro CLI. This adapter is built from that source and reads exactly
//! that. It has NOT yet been checked against a real install, of Amazon Q CLI
//! or of Kiro.
//!
//! What is read:
//!
//! - `data.sqlite3`, table `conversations(key, value)`: one row for each
//!   working folder, `key` the folder and `value` a `ConversationState` as
//!   JSON. A new chat in a folder replaces the row, so the file holds each
//!   folder's latest conversation and no earlier one. Opened read-only and
//!   read from its file; an upload of one is refused as unsupported. No other
//!   table is touched (`auth_kv` holds credentials)
//! - the same object as a file, which is what `/save <path>` writes
//!
//! `history` is pairs of a user message and the assistant's answer. A tool's
//! results are the user half of the pair after the one that called it. A
//! command that exits non-zero has `status: "Success"` all the same: only
//! `exit_status`, a number in a string, says it failed. Not read as turns:
//! the `thinking` tool (the model's own working), the summary a compaction
//! leaves, and `transcript`, which says the same things again without the
//! results. Nothing records the client's version.
//!
//! What is NOT read, because no schema for it is published and none is
//! guessed here: the Kiro IDE's own storage, the IDE's "Export Chat" zip,
//! Kiro CLI 2.x (`conversations_v2`, and the files in `~/.kiro/sessions/cli`)
//! and Kiro CLI 3.x (a database under `~/.kiro`, which Kiro's documentation
//! says not to depend on). A database with only those is refused as
//! unsupported.
//!
//! Where it is looked for: `amazon-q/data.sqlite3` in the local data folder
//! (verified in source: `$XDG_DATA_HOME` or `~/.local/share` on Linux,
//! `~/Library/Application Support` on macOS, `%LOCALAPPDATA%` on Windows),
//! and `kiro-cli/data.sqlite3` beside it. That second path is reported by
//! third-party tools only, and whether Kiro CLI 1.x still wrote this table
//! unchanged is unverified: a file found there is read only if it has the
//! table and its rows parse as this object.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use omnimem_scrub::RawText;
use serde_json::Value;

use crate::adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, read_file};
use crate::model::{
    Client, RawFileChange, RawSession, RawToolCall, RawTurn, Role, SourceRef, ToolKind, ToolStatus,
};
use crate::sqlite;
use crate::text::{
    compact_json, contains, file_name, folder_name, input_text, millis_to_secs, output_text,
    parse_rfc3339, turn_text,
};

pub struct Kiro;

const FORMAT: &str = "Amazon Q CLI conversation";
const DECLINED_MARK: &str = "[declined by the user]\n";
/// How much of a database is searched for its table's name when asked
/// whether it is this one.
const DETECT_BYTES: usize = 1024 * 1024;

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A tool use from its name and arguments, with no result yet.
fn tool_call(name: &str, args: &Value) -> RawToolCall {
    let field = |key: &str| text_of(args, key);
    let (kind, summary, file) = match name {
        "execute_bash" | "execute_cmd" => (ToolKind::Shell, field("command").to_owned(), None),
        "fs_write" => {
            // `command` here is the kind of write, never a shell command.
            let change = |before: Option<&str>, after: Option<&str>| {
                Some(RawFileChange {
                    path: RawText::from(field("path")),
                    before: before.map(RawText::from),
                    after: after.map(RawText::from),
                })
            };
            let text = |key: &str| args.get(key).and_then(Value::as_str);
            match field("command") {
                // The whole file. `new_str` is what the model sometimes
                // gives in place of `file_text`.
                "create" => (
                    ToolKind::Write,
                    field("path").to_owned(),
                    change(None, text("file_text").or(text("new_str"))),
                ),
                "str_replace" => (
                    ToolKind::Edit,
                    field("path").to_owned(),
                    change(text("old_str"), text("new_str")),
                ),
                // `insert` and `append` add to a file: there is no "before".
                _ => (ToolKind::Edit, field("path").to_owned(), change(None, None)),
            }
        }
        "fs_read" => {
            // A list of operations now; one operation's fields before that.
            let paths = match args.get("operations").and_then(Value::as_array) {
                Some(operations) => operations
                    .iter()
                    .map(|operation| text_of(operation, "path"))
                    .filter(|path| !path.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => field("path").to_owned(),
            };
            (ToolKind::Read, paths, None)
        }
        "delegate" => (ToolKind::Agent, field("task").to_owned(), None),
        _ => (ToolKind::Other, String::new(), None),
    };
    RawToolCall {
        name: RawText::from(name),
        kind,
        input: if summary.is_empty() {
            input_text(&compact_json(args))
        } else {
            input_text(&summary)
        },
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

/// A conversation being read from its history.
#[derive(Default)]
struct Builder {
    turns: Vec<RawTurn>,
    /// Tool use id to (turn, call) for uses with no result yet. `None` is a
    /// use that isn't kept, whose result isn't either.
    pending: HashMap<String, Option<(usize, usize)>>,
    models: Vec<String>,
    cwd: String,
    started: Option<f64>,
    ended: Option<f64>,
}

impl Builder {
    fn seen(&mut self, ts: Option<f64>) {
        if let Some(ts) = ts {
            self.started = Some(self.started.map_or(ts, |s| s.min(ts)));
            self.ended = Some(self.ended.map_or(ts, |e| e.max(ts)));
        }
    }

    fn model(&mut self, model: &str) {
        if !model.is_empty() && !self.models.iter().any(|m| m == model) {
            self.models.push(model.to_owned());
        }
    }

    /// The user half of a pair: a prompt, or the results of the tools the
    /// pair before asked for.
    fn user(&mut self, user: &Value) {
        let ts = parse_rfc3339(text_of(user, "timestamp"));
        self.seen(ts);
        if self.cwd.is_empty() {
            let state = user
                .get("env_context")
                .and_then(|context| context.get("env_state"));
            // The folder only: `environment_variables` is beside it and is
            // never read.
            state
                .map_or("", |state| text_of(state, "current_working_directory"))
                .clone_into(&mut self.cwd);
        }
        let null = Value::Null;
        let content = user.get("content").unwrap_or(&null);
        // An enum as serde writes one: the variant's name is the only key.
        let prompt = if let Some(prompt) = content.get("Prompt") {
            text_of(prompt, "prompt")
        } else if let Some(results) = content.get("ToolUseResults") {
            self.results(results, false, ts);
            ""
        } else if let Some(cancelled) = content.get("CancelledToolUses") {
            // The person answered the request to run a tool with a message
            // of their own.
            self.results(cancelled, true, ts);
            text_of(cancelled, "prompt")
        } else {
            ""
        };
        if !prompt.trim().is_empty() {
            self.turns.push(RawTurn {
                role: Role::User,
                text: turn_text(prompt),
                ts,
                tool_calls: Vec::new(),
            });
        }
    }

    fn results(&mut self, results: &Value, cancelled: bool, ts: Option<f64>) {
        for result in results
            .get("tool_use_results")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let found = self.pending.remove(text_of(result, "tool_use_id"));
            // The result of a use that wasn't kept.
            if found == Some(None) {
                continue;
            }
            let call = found
                .flatten()
                .and_then(|(turn, call)| self.turns.get_mut(turn)?.tool_calls.get_mut(call));
            let shell = call
                .as_ref()
                .is_some_and(|call| call.kind == ToolKind::Shell);
            let mut output = String::new();
            let mut exit_code = None;
            if cancelled {
                output.push_str(DECLINED_MARK);
            }
            // Blocks are `{"Json": …}` or `{"Text": "…"}`.
            for block in result
                .get("content")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
            {
                let mut add = |text: &str| {
                    if !text.is_empty() {
                        if !output.is_empty() && !output.ends_with('\n') {
                            output.push('\n');
                        }
                        output.push_str(text);
                    }
                };
                match (block.get("Text"), block.get("Json")) {
                    (Some(Value::String(text)), _) => add(text),
                    // A command's result: its exit status is a number in a
                    // string, and its output is two streams.
                    (_, Some(json)) if shell && json.get("exit_status").is_some() => {
                        exit_code = text_of(json, "exit_status").trim().parse::<i64>().ok();
                        add(text_of(json, "stdout"));
                        add(text_of(json, "stderr"));
                    }
                    (_, Some(json)) => add(&compact_json(json)),
                    _ => {}
                }
            }
            // "Success" says the tool ran, not that the command worked.
            let failed = text_of(result, "status") == "Error"
                || cancelled
                || exit_code.is_some_and(|code| code != 0);
            let status = if failed {
                ToolStatus::Error
            } else {
                ToolStatus::Ok
            };
            if let Some(call) = call {
                call.status = status;
                call.exit_code = exit_code;
                call.output = output_text(&output);
            } else {
                // A result with no use in what was read: kept, as a turn of its own.
                self.turns.push(RawTurn {
                    role: Role::Tool,
                    text: RawText::default(),
                    ts,
                    tool_calls: vec![RawToolCall {
                        name: RawText::default(),
                        kind: ToolKind::Other,
                        input: RawText::default(),
                        output: output_text(&output),
                        status,
                        exit_code,
                        file: None,
                    }],
                });
            }
        }
    }

    /// The assistant half: what it said, and the tools it asked for.
    fn assistant(&mut self, assistant: &Value, ts: Option<f64>) {
        let (message, uses) = match (assistant.get("Response"), assistant.get("ToolUse")) {
            (Some(response), _) => (response, &[][..]),
            (None, Some(tool_use)) => (
                tool_use,
                tool_use
                    .get("tool_uses")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice),
            ),
            _ => return,
        };
        let said = text_of(message, "content");
        let index = self.turns.len();
        let mut calls = Vec::new();
        for tool_use in uses {
            let name = text_of(tool_use, "name");
            let id = text_of(tool_use, "id");
            // The `thinking` tool is the model's own working.
            if name == "thinking" {
                if !id.is_empty() {
                    self.pending.insert(id.to_owned(), None);
                }
                continue;
            }
            if !id.is_empty() {
                self.pending
                    .insert(id.to_owned(), Some((index, calls.len())));
            }
            let null = Value::Null;
            calls.push(tool_call(name, tool_use.get("args").unwrap_or(&null)));
        }
        if said.trim().is_empty() && calls.is_empty() {
            return;
        }
        self.turns.push(RawTurn {
            role: Role::Assistant,
            text: turn_text(said),
            ts,
            tool_calls: calls,
        });
    }
}

/// Whether a JSON object is a `ConversationState`.
fn is_conversation(state: &Value) -> bool {
    state.get("conversation_id").is_some_and(Value::is_string)
        && state.get("history").is_some_and(Value::is_array)
}

/// A session from a `ConversationState`. `key` is the row's key, the working
/// folder, which a saved file doesn't have.
fn session(state: &Value, key: &str) -> Option<RawSession> {
    let mut builder = Builder {
        cwd: key.to_owned(),
        ..Builder::default()
    };
    for entry in state
        .get("history")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let null = Value::Null;
        builder.user(entry.get("user").unwrap_or(&null));
        let metadata = entry.get("request_metadata").unwrap_or(&null);
        let asked = metadata
            .get("request_start_timestamp_ms")
            .and_then(millis_to_secs);
        builder.seen(asked);
        builder.seen(
            metadata
                .get("stream_end_timestamp_ms")
                .and_then(millis_to_secs),
        );
        builder.model(text_of(metadata, "model_id"));
        builder.assistant(entry.get("assistant").unwrap_or(&null), asked);
    }
    // A message sent and not yet answered when this was saved.
    if let Some(next) = state.get("next_message").filter(|next| next.is_object()) {
        builder.user(next);
    }
    if builder.models.is_empty() {
        // The conversation's own model, and the field older versions had.
        let model = match state
            .get("model_info")
            .map_or("", |info| text_of(info, "model_id"))
        {
            "" => text_of(state, "model"),
            model => model,
        };
        builder.model(model);
    }
    if builder.turns.is_empty() {
        return None;
    }
    Some(RawSession {
        client: Client::Kiro,
        id: RawText::from(text_of(state, "conversation_id")),
        // Nothing records which version wrote it.
        client_version: RawText::default(),
        models: builder.models.into_iter().map(RawText::new).collect(),
        project: RawText::new(folder_name(&builder.cwd)),
        started_at: builder.started,
        ended_at: builder.ended,
        turns: builder.turns,
        source: SourceRef::default(),
    })
}

fn read_db(path: &Path) -> Result<Parsed, ParseError> {
    let conn = sqlite::open(path)?;
    // The first query is where a file that isn't a database says so.
    let tables = sqlite::tables(&conn).map_err(|_| ParseError::NotThisFormat(FORMAT))?;
    if !tables.contains("conversations") {
        return Err(if tables.contains("conversations_v2") {
            ParseError::Unsupported(
                "this database holds Kiro CLI 2.x conversations, whose format isn't published and isn't read"
                    .to_owned(),
            )
        } else {
            ParseError::NotThisFormat(FORMAT)
        });
    }
    let columns = sqlite::columns(&conn, "conversations")?;
    if !columns.contains("key") || !columns.contains("value") {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    let rows = sqlite::rows(
        &conn,
        &format!(
            "SELECT `key`, {} FROM `conversations` ORDER BY `key`",
            sqlite::bounded("value")
        ),
        [],
        |row| (sqlite::text(row, 0), sqlite::text(row, 1)),
    )?;
    let mut parsed = Parsed::default();
    for (key, value) in rows {
        match serde_json::from_str::<Value>(&value) {
            Ok(state) if is_conversation(&state) => {
                parsed.sessions.extend(session(&state, &key));
            }
            _ => parsed.skipped += 1,
        }
    }
    // Rows there, and not one of them this object: another program's table
    // of the same name, or a later Kiro's.
    if parsed.sessions.is_empty() && parsed.skipped > 0 {
        return Err(ParseError::NotThisFormat(FORMAT));
    }
    parsed.consumed = std::fs::metadata(path).map_or(0, |m| m.len());
    Ok(parsed)
}

/// The operating systems the local data folder differs on.
#[derive(Clone, Copy)]
enum Os {
    Linux,
    Mac,
    Windows,
}

/// `dirs::data_local_dir()`, as the source finds its data folder.
fn data_local_dir(env: &Env, os: Os) -> Option<PathBuf> {
    match os {
        Os::Linux => match env.var("XDG_DATA_HOME") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join(".local/share"),
        },
        Os::Mac => env.home_join("Library/Application Support"),
        Os::Windows => match env.var("LOCALAPPDATA") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => env.home_join("AppData/Local"),
        },
    }
}

fn roots_for(env: &Env, os: Os) -> Vec<PathBuf> {
    data_local_dir(env, os)
        .map(|data| vec![data.join("amazon-q"), data.join("kiro-cli")])
        .unwrap_or_default()
}

impl Adapter for Kiro {
    fn client(&self) -> Client {
        Client::Kiro
    }

    fn format(&self) -> &'static str {
        FORMAT
    }

    fn detect(&self, input: &Input<'_>) -> Confidence {
        let head = input.head;
        if head.starts_with(sqlite::MAGIC) {
            // The schema is kept as the text that made it.
            let look = head.get(..DETECT_BYTES).unwrap_or(head);
            // A `messages` table beside it is another program's store with
            // a table of the same name: Open Design's has both.
            let table = contains(look, b"CREATE TABLE conversations")
                && !contains(look, b"CREATE TABLE messages");
            let named = file_name(input.name) == "data.sqlite3";
            return match (table, named) {
                (true, _) => 90,
                (false, true) => 60,
                _ => 0,
            };
        }
        // A saved conversation: its id is the first thing in it.
        let start = head.get(..4096).unwrap_or(head);
        let saved = start.trim_ascii_start().starts_with(b"{")
            && contains(start, b"\"conversation_id\"")
            && (contains(start, b"\"history\"") || contains(start, b"\"next_message\""));
        if saved { 85 } else { 0 }
    }

    /// A conversation saved with `/save`. The database is read from its
    /// file, by [`Adapter::parse_path`].
    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError> {
        if input.bytes.starts_with(sqlite::MAGIC) {
            return Err(ParseError::Unsupported(
                "an Amazon Q or Kiro CLI database is read from where the CLI keeps it, and can't be read from an upload yet"
                    .to_owned(),
            ));
        }
        let state = serde_json::from_slice::<Value>(input.bytes)
            .ok()
            .filter(is_conversation)
            .ok_or(ParseError::NotThisFormat(FORMAT))?;
        Ok(Parsed {
            sessions: session(&state, "").into_iter().collect(),
            consumed: input.bytes.len() as u64,
            skipped: 0,
        })
    }

    fn roots(&self, env: &Env) -> Vec<PathBuf> {
        let os = if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        };
        roots_for(env, os)
    }

    fn files(&self, root: &Path) -> Vec<PathBuf> {
        let db = root.join("data.sqlite3");
        if db.is_file() { vec![db] } else { Vec::new() }
    }

    fn parse_path(&self, path: &Path, _env: &Env) -> Result<Parsed, ParseError> {
        // A database by its first bytes, whatever it is called.
        let mut magic = [0u8; 16];
        let is_db = std::fs::File::open(path)
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut magic))
            .is_ok()
            && &magic == sqlite::MAGIC;
        if is_db {
            return read_db(path);
        }
        let bytes = read_file(path)?;
        self.parse(&Input::whole(&path.to_string_lossy(), &bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_data_folder_is_where_the_source_puts_it() {
        let home = Env::new("/home/dev", &[]);
        let names = |dirs: Vec<PathBuf>| -> Vec<String> {
            dirs.iter()
                .map(|d| d.to_string_lossy().replace('\\', "/"))
                .collect()
        };
        assert_eq!(
            names(roots_for(&home, Os::Linux)),
            [
                "/home/dev/.local/share/amazon-q",
                "/home/dev/.local/share/kiro-cli"
            ]
        );
        assert_eq!(
            names(roots_for(&home, Os::Mac)).first().unwrap(),
            "/home/dev/Library/Application Support/amazon-q"
        );
        assert_eq!(
            names(roots_for(&home, Os::Windows)).first().unwrap(),
            "/home/dev/AppData/Local/amazon-q"
        );
        let moved = Env::new(
            "/home/dev",
            &[("XDG_DATA_HOME", "/data"), ("LOCALAPPDATA", "/local")],
        );
        assert_eq!(
            names(roots_for(&moved, Os::Linux)).first().unwrap(),
            "/data/amazon-q"
        );
        assert_eq!(
            names(roots_for(&moved, Os::Windows)).first().unwrap(),
            "/local/amazon-q"
        );
    }

    #[test]
    fn a_write_is_told_from_an_edit_by_its_command() {
        let create = tool_call(
            "fs_write",
            &json!({"command": "create", "path": "/a/b.rs", "file_text": "x"}),
        );
        assert_eq!(create.kind, ToolKind::Write);
        let file = create.file.unwrap();
        assert!(file.before.is_none() && file.after.is_some());
        let replace = tool_call(
            "fs_write",
            &json!({"command": "str_replace", "path": "/a/b.rs", "old_str": "x", "new_str": "y"}),
        );
        assert_eq!(replace.kind, ToolKind::Edit);
        let file = replace.file.unwrap();
        assert!(file.before.is_some() && file.after.is_some());
        let insert = tool_call(
            "fs_write",
            &json!({"command": "insert", "path": "/a/b.rs", "insert_line": 3, "new_str": "y"}),
        );
        assert_eq!(insert.kind, ToolKind::Edit);
        assert!(insert.file.unwrap().after.is_none());
        // Never a shell command, though the key is `command`.
        assert_ne!(create.kind, ToolKind::Shell);
    }

    #[test]
    fn a_read_gives_its_paths_in_either_shape() {
        let now = tool_call(
            "fs_read",
            &json!({"operations": [{"mode": "Line", "path": "/a/b.rs"}, {"mode": "Directory", "path": "/a"}]}),
        );
        assert_eq!(now.kind, ToolKind::Read);
        let before = tool_call("fs_read", &json!({"mode": "Line", "path": "/a/b.rs"}));
        assert_eq!(before.kind, ToolKind::Read);
    }
}
