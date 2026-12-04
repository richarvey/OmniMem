//! OmniMem in Nous Research's Hermes Agent: its MCP entry and its hooks.
//!
//! Hermes keeps a profile's settings in its home folder (`$HERMES_HOME`, or
//! `~/.hermes`, or `%LOCALAPPDATA%\hermes` on Windows) in one `config.yaml`:
//! MCP servers under `mcp_servers`, and shell hooks under `hooks`, a list of
//! commands for each event. A shell hook gets the event as JSON on stdin
//! (`hook_event_name`, `tool_name`, `tool_input`, `session_id`, `cwd`,
//! `extra`) and answers on stdout. OmniMem's are three:
//!
//! * `pre_tool_call`, the dead-end guard, answering `{"decision": "block",
//!   "reason"}`. Its `matcher` is a regular expression Hermes matches against
//!   the whole tool name.
//! * `pre_llm_call`, the briefing. Hermes ignores what an `on_session_start`
//!   hook says, so the briefing goes in as `{"context"}` on a session's
//!   first turn (`extra.is_first_turn`) and the hook says nothing after it.
//! * `on_session_finalize`, which hands the finished session to daydream's
//!   queue when `DAYDREAM=hooks`.
//!
//! Hermes asks a person to approve each hook the first time it sees it, and
//! keeps the answer in `shell-hooks-allowlist.json`. OmniMem never writes
//! that file: the approval is theirs to give.
//!
//! Hermes also has a place for a memory of the person's choosing: a memory
//! provider, a plugin in the profile's `plugins/` folder, chosen with
//! `hermes memory setup` (`memory.provider` in `config.yaml`). OmniMem's is
//! the folder `plugins/omnimem` ([`write_plugin`]): it recalls before each
//! turn, gives the agent three of OmniMem's tools, keeps what Hermes adds to
//! its own memory, and can hand a finished session to daydream, all over
//! MCP, so OmniMem needn't be on the same machine. Writing the folder
//! chooses nothing: Hermes only loads the provider `memory.provider` names,
//! and that setting is the person's.
//!
//! There is no YAML editor that keeps a file's comments, and `config.yaml`
//! is a person's own file, so the edit is made to the text: OmniMem's lines
//! are put in (and its older ones taken out) by indentation, the result is
//! parsed, and it is only written when it holds exactly what the file held
//! before plus OmniMem's entries. A file laid out in a way this can't follow
//! is left alone, and the lines to add by hand are given instead.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde_yaml_ng::{Mapping, Value};

pub use crate::client_files::HooksState;
use crate::client_files::{McpServer, replace};
pub use crate::shell::hook_base;

/// The name OmniMem's MCP entry goes under.
pub const SERVER_NAME: &str = "omnimem";

/// What every one of OmniMem's hook commands ends with, which is how one is
/// told from somebody else's.
const MARK: &str = "--agent hermes";

/// One of OmniMem's hooks, as it goes under `hooks` in `config.yaml`.
pub struct Hook {
    /// Hermes's event.
    pub event: &'static str,
    /// Which tools it runs for, matched against the whole name.
    pub matcher: Option<&'static str>,
    /// The `omnimem hook` event it answers.
    pub hook: &'static str,
    /// Seconds.
    pub timeout: u64,
}

/// The hooks. The guard's matcher names the tools `omnimem hook` checks
/// (`HERMES_GUARDED` in its `hook.rs`; a test there holds the two together).
pub const HOOKS: [Hook; 3] = [
    Hook {
        event: "pre_tool_call",
        matcher: Some("terminal|write_file|patch"),
        hook: "pre-tool-use",
        timeout: 15,
    },
    Hook {
        event: "pre_llm_call",
        matcher: None,
        hook: "session-start",
        timeout: 15,
    },
    Hook {
        event: "on_session_finalize",
        matcher: None,
        hook: "session-end",
        timeout: 30,
    },
];

/// Hermes's home folder, which is its default profile's.
pub fn home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HERMES_HOME").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty())
    {
        return Some(PathBuf::from(local).join("hermes"));
    }
    std::env::home_dir().map(|home| home.join(".hermes"))
}

/// Hermes's settings, which hold its MCP servers and its hooks.
pub fn config_path() -> Option<PathBuf> {
    home().map(|dir| dir.join("config.yaml"))
}

/// The `hermes` command: where its installers put it, then the PATH. An app
/// started from the Dock or Finder doesn't get the shell's PATH, so the
/// usual places come first.
pub fn find_cli() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "hermes.exe"
    } else {
        "hermes"
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join(".local/bin"));
    }
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty())
    {
        dirs.push(PathBuf::from(local).join("hermes").join("bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether Hermes is here: its command, or the home folder it makes the
/// first time it runs.
pub fn installed() -> bool {
    find_cli().is_some() || home().is_some_and(|dir| dir.is_dir())
}

/// OmniMem's memory provider for Hermes: each file's name and what it holds.
pub const PLUGIN_FILES: [(&str, &str); 2] = [
    ("__init__.py", include_str!("hermes-plugin/__init__.py")),
    ("plugin.yaml", include_str!("hermes-plugin/plugin.yaml")),
];

/// The folder OmniMem's memory provider goes in.
pub fn plugin_dir() -> Option<PathBuf> {
    home().map(|dir| dir.join("plugins").join(SERVER_NAME))
}

/// What a plugin folder holds of OmniMem's memory provider, against what
/// would be written.
pub fn plugin_state(dir: &Path) -> HooksState {
    let mut found = 0;
    let mut same = 0;
    for (name, want) in PLUGIN_FILES {
        match std::fs::read_to_string(dir.join(name)) {
            Ok(have) => {
                found += 1;
                same += usize::from(have == want);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return HooksState::Unreadable(format!(
                    "couldn't read {}: {e}",
                    dir.join(name).display()
                ));
            }
        }
    }
    if found == 0 {
        HooksState::Missing
    } else if same == PLUGIN_FILES.len() {
        HooksState::Current
    } else {
        HooksState::Outdated
    }
}

/// Write OmniMem's memory provider into a plugin folder. The folder is
/// OmniMem's own, so its files are written whole; a file that differed is
/// copied beside itself first.
pub fn write_plugin(dir: &Path) -> Result<HooksState> {
    let before = plugin_state(dir);
    match &before {
        HooksState::Current => return Ok(before),
        HooksState::Unreadable(why) => bail!("{why}"),
        HooksState::Missing | HooksState::Outdated => {}
    }
    for (name, text) in PLUGIN_FILES {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            replace(&path, text, false)?;
        }
    }
    Ok(before)
}

/// Which memory provider Hermes's settings name, if any.
pub fn memory_provider(path: &Path) -> Option<String> {
    let doc = parse(&read(path).ok()??).ok()?;
    doc.get("memory")?
        .get("provider")?
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// One of OmniMem's hooks' command, after `base`.
pub fn hook_command(base: &str, hook: &Hook) -> String {
    format!("{base} hook {} {MARK}", hook.hook)
}

/// Whether a hook's command is one of OmniMem's, from any version.
fn is_ours(command: &str) -> bool {
    command.contains(" hook ") && command.trim_end().ends_with(MARK)
}

/// The file's text, or none when there is no file.
fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("couldn't read {}: {e}", path.display())),
    }
}

/// A settings file's text as YAML: a mapping, or nothing at all.
fn parse(text: &str) -> Result<Value> {
    let doc: Value =
        serde_yaml_ng::from_str(text).map_err(|e| anyhow!("config.yaml isn't valid YAML: {e}"))?;
    match doc {
        Value::Null => Ok(Value::Mapping(Mapping::new())),
        Value::Mapping(_) => Ok(doc),
        _ => bail!("config.yaml isn't a list of settings"),
    }
}

/// One hook entry as YAML holds it.
fn entry(base: &str, hook: &Hook) -> Value {
    let mut map = Mapping::new();
    if let Some(matcher) = hook.matcher {
        map.insert("matcher".into(), matcher.into());
    }
    map.insert("command".into(), hook_command(base, hook).into());
    map.insert("timeout".into(), hook.timeout.into());
    Value::Mapping(map)
}

/// The command of a hook entry.
fn command_of(entry: &Value) -> Option<&str> {
    entry.get("command").and_then(Value::as_str)
}

/// What `config.yaml` holds of OmniMem's hooks, against what would be
/// written for hooks starting with `base`.
pub fn hooks_state(path: &Path, base: &str) -> HooksState {
    let text = match read(path) {
        Ok(Some(text)) => text,
        Ok(None) => return HooksState::Missing,
        Err(e) => return HooksState::Unreadable(e.to_string()),
    };
    let doc = match parse(&text) {
        Ok(doc) => doc,
        Err(e) => return HooksState::Unreadable(e.to_string()),
    };
    let mut have: Vec<(String, Value)> = Vec::new();
    if let Some(Value::Mapping(events)) = doc.get("hooks") {
        for (event, entries) in events {
            let (Some(event), Some(entries)) = (event.as_str(), entries.as_sequence()) else {
                continue;
            };
            for entry in entries {
                if command_of(entry).is_some_and(is_ours) {
                    have.push((event.to_owned(), entry.clone()));
                }
            }
        }
    }
    if have.is_empty() {
        return HooksState::Missing;
    }
    let want: Vec<(String, Value)> = HOOKS
        .iter()
        .map(|hook| (hook.event.to_owned(), entry(base, hook)))
        .collect();
    if have.len() == want.len() && want.iter().all(|w| have.contains(w)) {
        HooksState::Current
    } else {
        HooksState::Outdated
    }
}

/// Put OmniMem's hooks in `config.yaml`, replacing its older ones, with a
/// copy of the file as it was beside it. Everything else in the file stays
/// as it is, comments included.
pub fn write_hooks(path: &Path, base: &str) -> Result<HooksState> {
    let before = hooks_state(path, base);
    match &before {
        HooksState::Current => return Ok(before),
        HooksState::Unreadable(why) => bail!("{why}"),
        HooksState::Missing | HooksState::Outdated => {}
    }
    let text = read(path)?.unwrap_or_default();
    let new = with_hooks(&text, base)?;
    replace(path, &new, false)?;
    Ok(before)
}

/// The MCP servers in Hermes's `config.yaml`: none when the file is missing.
pub fn mcp_servers(path: &Path) -> Result<Vec<McpServer>> {
    let Some(text) = read(path)? else {
        return Ok(Vec::new());
    };
    let doc = parse(&text)?;
    let servers = match doc.get("mcp_servers") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Mapping(servers)) => servers,
        Some(_) => bail!("config.yaml's mcp_servers isn't a list of servers"),
    };
    Ok(servers
        .iter()
        .filter_map(|(name, server)| Some((name.as_str()?, server)))
        .map(|(name, server)| {
            let text = |key: &str| server.get(key).and_then(Value::as_str).map(str::to_owned);
            let authorization = server
                .get("headers")
                .and_then(Value::as_mapping)
                .and_then(|headers| {
                    headers.iter().find(|(key, _)| {
                        key.as_str()
                            .is_some_and(|key| key.eq_ignore_ascii_case("authorization"))
                    })
                })
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned);
            // A header naming a variable (`${MCP_OMNIMEM_API_KEY}`, which is
            // how `hermes mcp add` stores a token) or a sign-in is a
            // credential that can't be read here.
            let other_auth = server.get("auth").is_some_and(|auth| !auth.is_null())
                || authorization.as_deref().is_some_and(|a| a.contains("${"));
            McpServer {
                name: name.to_owned(),
                url: text("url"),
                command: text("command"),
                args: server
                    .get("args")
                    .and_then(Value::as_sequence)
                    .map(|args| {
                        args.iter()
                            .filter_map(|a| a.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                authorization: authorization.filter(|a| !a.contains("${")),
                other_auth,
            }
        })
        .collect())
}

/// Add this server to Hermes's `config.yaml`, or point its `omnimem` entry
/// here, with the token as a header when one is set. Everything else stays
/// as it was, with a copy beside it.
pub fn write_mcp_server(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<()> {
    let text = read(path)?.unwrap_or_default();
    let new = with_mcp_server(&text, mcp_url, token)?;
    if new != text {
        replace(path, &new, token.is_some())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The text of a YAML file, edited by its indentation.
// ---------------------------------------------------------------------------

/// A string as YAML reads it back exactly: in double quotes.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// How far a line is indented, or none for a line that holds nothing: a
/// blank one or a comment.
fn indent_of(line: &str) -> Option<usize> {
    let rest = line.trim_start_matches(' ');
    (!rest.is_empty() && !rest.starts_with('#')).then(|| line.len() - rest.len())
}

/// What follows `key:` on a line that starts with it (after its indent),
/// without a trailing comment: empty when the value is on the lines below.
fn value_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim_start_matches(' ').strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let rest = rest.trim();
    let rest = match rest.find(" #") {
        Some(at) => rest[..at].trim_end(),
        None if rest.starts_with('#') => "",
        None => rest,
    };
    Some(rest)
}

/// Whether a value written on a key's own line is nothing: no value, or an
/// empty one.
fn is_empty_value(value: &str) -> bool {
    matches!(value, "" | "{}" | "[]" | "null" | "~")
}

/// The lines of a file being edited.
struct Lines {
    lines: Vec<String>,
    newline: &'static str,
}

/// A key's line and the line after the last one under it.
#[derive(Clone, Copy)]
struct Block {
    key: usize,
    end: usize,
    indent: usize,
}

impl Lines {
    fn new(text: &str) -> Self {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        Self {
            lines: text.lines().map(str::to_owned).collect(),
            newline,
        }
    }

    fn text(&self) -> String {
        let mut out = self.lines.join(self.newline);
        if !out.is_empty() {
            out.push_str(self.newline);
        }
        out
    }

    /// The block of `key` written at `indent`, among the lines from `from`
    /// up to `until`.
    fn block(&self, key: &str, indent: usize, from: usize, until: usize) -> Option<Block> {
        let at = (from..until).find(|&i| {
            indent_of(&self.lines[i]) == Some(indent) && value_after(&self.lines[i], key).is_some()
        })?;
        // A list may sit at its key's own indent, so an item there is still
        // under the key.
        let end = (at + 1..until)
            .find(|&i| {
                indent_of(&self.lines[i]).is_some_and(|n| {
                    n < indent || (n == indent && !self.lines[i].trim_start().starts_with('-'))
                })
            })
            .unwrap_or(until);
        Some(Block {
            key: at,
            end,
            indent,
        })
    }

    /// The line after the last one in a block that holds something, which is
    /// where a new line goes: before any blank lines and comments that lead
    /// into whatever comes next.
    fn tail(&self, block: Block) -> usize {
        (block.key..block.end)
            .rev()
            .find(|&i| indent_of(&self.lines[i]).is_some())
            .map_or(block.key + 1, |i| i + 1)
    }

    /// How far the lines under a key are indented: as the first of them is,
    /// or two more than the key when there are none.
    fn child_indent(&self, block: Block) -> usize {
        (block.key + 1..block.end)
            .find_map(|i| indent_of(&self.lines[i]))
            .filter(|&n| n > block.indent)
            .unwrap_or(block.indent + 2)
    }

    /// Make a key's own line hold no value, so its value can go on the lines
    /// below. Refused when it holds one that isn't empty.
    fn open(&mut self, block: Block, key: &str) -> Result<()> {
        let line = &self.lines[block.key];
        let value = value_after(line, key).unwrap_or_default();
        if !is_empty_value(value) {
            bail!("`{key}` is written on one line");
        }
        if !value.is_empty() {
            self.lines[block.key] = format!("{}{key}:", " ".repeat(block.indent));
        }
        Ok(())
    }

    /// The top-level block of `key`, made at the end of the file when it
    /// isn't there.
    fn top(&mut self, key: &str) -> Result<Block> {
        if let Some(block) = self.block(key, 0, 0, self.lines.len()) {
            self.open(block, key)?;
            return Ok(block);
        }
        if self
            .lines
            .last()
            .is_some_and(|line| !line.trim().is_empty())
        {
            self.lines.push(String::new());
        }
        self.lines.push(format!("{key}:"));
        Ok(Block {
            key: self.lines.len() - 1,
            end: self.lines.len(),
            indent: 0,
        })
    }
}

/// Why a file is left alone, with the lines to add by hand.
fn by_hand(why: &str, lines: &str) -> anyhow::Error {
    anyhow!(
        "config.yaml is laid out in a way OmniMem won't edit ({why}), so it was left alone. \
         Add this to it by hand:\n\n{lines}"
    )
}

/// OmniMem's hooks as they would be written in an empty file.
pub fn hooks_yaml(base: &str) -> String {
    let mut out = String::from("hooks:\n");
    for hook in &HOOKS {
        out.push_str(&format!("  {}:\n", hook.event));
        for line in item_lines(base, hook, 4) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// One hook entry's lines, as a list item indented by `indent`.
fn item_lines(base: &str, hook: &Hook, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let mut fields = Vec::new();
    if let Some(matcher) = hook.matcher {
        fields.push(format!("matcher: {}", quoted(matcher)));
    }
    fields.push(format!("command: {}", quoted(&hook_command(base, hook))));
    fields.push(format!("timeout: {}", hook.timeout));
    fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            if i == 0 {
                format!("{pad}- {field}")
            } else {
                format!("{pad}  {field}")
            }
        })
        .collect()
}

/// What the file should hold once OmniMem's hooks are in it: everything it
/// held, less OmniMem's older hooks, plus the ones for `base`.
fn expected_hooks(mut doc: Value, base: &str) -> Result<Value> {
    let Some(root) = doc.as_mapping_mut() else {
        bail!("config.yaml isn't a list of settings");
    };
    let hooks = root
        .entry("hooks".into())
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    if hooks.is_null() {
        *hooks = Value::Mapping(Mapping::new());
    }
    let Some(events) = hooks.as_mapping_mut() else {
        bail!("config.yaml's hooks isn't a list of events");
    };
    for (_, entries) in events.iter_mut() {
        if let Some(list) = entries.as_sequence_mut() {
            let before = list.len();
            list.retain(|entry| !command_of(entry).is_some_and(is_ours));
            if list.is_empty() && before > 0 {
                *entries = Value::Null;
            }
        }
    }
    for hook in &HOOKS {
        let entries = events
            .entry(hook.event.into())
            .or_insert_with(|| Value::Sequence(Vec::new()));
        if entries.is_null() {
            *entries = Value::Sequence(Vec::new());
        }
        let Some(list) = entries.as_sequence_mut() else {
            bail!("config.yaml's hooks.{} isn't a list", hook.event);
        };
        list.push(entry(base, hook));
    }
    Ok(doc)
}

/// The text with OmniMem's hooks for `base` in it.
fn with_hooks(text: &str, base: &str) -> Result<String> {
    let expected = expected_hooks(parse(text)?, base)?;
    let edited = edit_hooks(text, base).map_err(|e| by_hand(&e.to_string(), &hooks_yaml(base)))?;
    match parse(&edited) {
        Ok(doc) if doc == expected => Ok(edited),
        _ => Err(by_hand(
            "the edit didn't come out as meant",
            &hooks_yaml(base),
        )),
    }
}

fn edit_hooks(text: &str, base: &str) -> Result<String> {
    let mut file = Lines::new(text);

    // OmniMem's older entries come out first: each list item under `hooks`
    // whose command is one of its own.
    if let Some(hooks) = file.block("hooks", 0, 0, file.lines.len()) {
        let mut drop: Vec<(usize, usize)> = Vec::new();
        let mut i = hooks.key + 1;
        while i < hooks.end {
            let Some(indent) = indent_of(&file.lines[i]) else {
                i += 1;
                continue;
            };
            if !file.lines[i].trim_start().starts_with('-') {
                i += 1;
                continue;
            }
            let end = (i + 1..hooks.end)
                .find(|&j| indent_of(&file.lines[j]).is_some_and(|n| n <= indent))
                .unwrap_or(hooks.end);
            let last = (i..end)
                .rev()
                .find(|&j| indent_of(&file.lines[j]).is_some())
                .unwrap_or(i);
            let ours = file.lines[i..=last].iter().any(|line| {
                let field = line.trim_start().trim_start_matches("- ");
                field.starts_with("command:") && field.contains(MARK)
            });
            if ours {
                drop.push((i, last + 1));
            }
            i = end;
        }
        for (from, to) in drop.into_iter().rev() {
            file.lines.drain(from..to);
        }
    }

    for hook in &HOOKS {
        let hooks = file.top("hooks")?;
        let hooks = Block {
            end: file
                .block("hooks", 0, 0, file.lines.len())
                .map_or(hooks.end, |b| b.end),
            ..hooks
        };
        let events_indent = file.child_indent(hooks);
        match file.block(hook.event, events_indent, hooks.key + 1, hooks.end) {
            Some(event) => {
                file.open(event, hook.event)?;
                // A list may sit at its key's own indent.
                let indent = (event.key + 1..event.end)
                    .find(|&i| file.lines[i].trim_start().starts_with('-'))
                    .and_then(|i| indent_of(&file.lines[i]))
                    .unwrap_or(event.indent + 2);
                let at = file.tail(event);
                file.lines.splice(at..at, item_lines(base, hook, indent));
            }
            None => {
                let at = file.tail(hooks);
                let mut lines = vec![format!("{}{}:", " ".repeat(events_indent), hook.event)];
                lines.extend(item_lines(base, hook, events_indent + 2));
                file.lines.splice(at..at, lines);
            }
        }
    }
    Ok(file.text())
}

/// Hermes's MCP entry for this server, as it would be written in an empty
/// file.
pub fn mcp_yaml(mcp_url: &str, token: Option<&str>) -> String {
    let mut out = String::from("mcp_servers:\n");
    for line in server_lines(mcp_url, token, 2) {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn server_lines(mcp_url: &str, token: Option<&str>, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let mut lines = vec![
        format!("{pad}{SERVER_NAME}:"),
        format!("{pad}  url: {}", quoted(mcp_url)),
    ];
    if let Some(token) = token {
        lines.push(format!("{pad}  headers:"));
        lines.push(format!(
            "{pad}    Authorization: {}",
            quoted(&format!("Bearer {token}"))
        ));
    }
    lines
}

fn expected_mcp(mut doc: Value, mcp_url: &str, token: Option<&str>) -> Result<Value> {
    let Some(root) = doc.as_mapping_mut() else {
        bail!("config.yaml isn't a list of settings");
    };
    let servers = root
        .entry("mcp_servers".into())
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    if servers.is_null() {
        *servers = Value::Mapping(Mapping::new());
    }
    let Some(servers) = servers.as_mapping_mut() else {
        bail!("config.yaml's mcp_servers isn't a list of servers");
    };
    let mut server = Mapping::new();
    server.insert("url".into(), mcp_url.into());
    if let Some(token) = token {
        let mut headers = Mapping::new();
        headers.insert("Authorization".into(), format!("Bearer {token}").into());
        server.insert("headers".into(), Value::Mapping(headers));
    }
    servers.remove(SERVER_NAME);
    servers.insert(SERVER_NAME.into(), Value::Mapping(server));
    Ok(doc)
}

/// The text with this server as its `omnimem` MCP entry.
fn with_mcp_server(text: &str, mcp_url: &str, token: Option<&str>) -> Result<String> {
    let before = parse(text)?;
    let expected = expected_mcp(before.clone(), mcp_url, token)?;
    if before == expected {
        return Ok(text.to_owned());
    }
    // The token is in the lines to add by hand only when it is in the edit.
    let lines = mcp_yaml(mcp_url, token);
    let edited = edit_mcp(text, mcp_url, token).map_err(|e| by_hand(&e.to_string(), &lines))?;
    match parse(&edited) {
        Ok(doc) if doc == expected => Ok(edited),
        _ => Err(by_hand("the edit didn't come out as meant", &lines)),
    }
}

fn edit_mcp(text: &str, mcp_url: &str, token: Option<&str>) -> Result<String> {
    let mut file = Lines::new(text);
    let servers = file.top("mcp_servers")?;
    let servers = file
        .block("mcp_servers", 0, 0, file.lines.len())
        .unwrap_or(servers);
    let indent = file.child_indent(servers);
    if let Some(old) = file.block(SERVER_NAME, indent, servers.key + 1, servers.end) {
        let to = file.tail(old);
        file.lines.drain(old.key..to);
    }
    let servers = file
        .block("mcp_servers", 0, 0, file.lines.len())
        .unwrap_or(servers);
    let at = file.tail(servers);
    file.lines
        .splice(at..at, server_lines(mcp_url, token, indent));
    Ok(file.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "/opt/omnimem";

    fn scratch(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("omnimem-hermes-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn commands(text: &str, event: &str) -> Vec<String> {
        let doc = parse(text).unwrap();
        doc["hooks"][event]
            .as_sequence()
            .map(|list| {
                list.iter()
                    .filter_map(|e| command_of(e).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_hooks_go_into_a_file_that_isnt_there_yet() {
        let dir = scratch("new");
        let path = dir.join("config.yaml");
        assert_eq!(hooks_state(&path, BASE), HooksState::Missing);
        assert_eq!(write_hooks(&path, BASE).unwrap(), HooksState::Missing);
        assert_eq!(hooks_state(&path, BASE), HooksState::Current);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, hooks_yaml(BASE));
        assert_eq!(
            commands(&text, "pre_tool_call"),
            ["/opt/omnimem hook pre-tool-use --agent hermes"]
        );
        let doc = parse(&text).unwrap();
        assert_eq!(
            doc["hooks"]["pre_tool_call"][0]["matcher"].as_str(),
            Some("terminal|write_file|patch")
        );
        assert_eq!(
            doc["hooks"]["pre_tool_call"][0]["timeout"].as_u64(),
            Some(15)
        );
        assert!(doc["hooks"]["pre_llm_call"][0].get("matcher").is_none());
        // Written once: a second time changes nothing and makes no copy.
        std::fs::remove_file(crate::client_files::backup_path(&path)).ok();
        assert_eq!(write_hooks(&path, BASE).unwrap(), HooksState::Current);
        assert!(!crate::client_files::backup_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const THEIRS: &str = "\
# My Hermes settings.
model:
  default: anthropic/claude-sonnet-4.6   # the usual one

hooks:
  # Stop the obvious mistakes.
  pre_tool_call:
  - matcher: \"terminal\"
    command: \"~/.hermes/agent-hooks/block-rm-rf.sh\"
    timeout: 5
  post_tool_call:
    - matcher: \"write_file|patch\"
      command: \"~/.hermes/agent-hooks/auto-format.sh\"

# Servers.
mcp_servers:
  filesystem:
    command: \"npx\"
    args: [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/home/user/projects\"]
hooks_auto_accept: false
";

    #[test]
    fn somebody_elses_hooks_and_comments_stay_as_they_are() {
        let new = with_hooks(THEIRS, BASE).unwrap();
        // Every line the file had is still there, in order.
        let mut rest = new.lines();
        for line in THEIRS.lines() {
            assert!(
                rest.any(|have| have == line),
                "lost or moved: {line}\n{new}"
            );
        }
        assert_eq!(
            commands(&new, "pre_tool_call"),
            [
                "~/.hermes/agent-hooks/block-rm-rf.sh",
                "/opt/omnimem hook pre-tool-use --agent hermes"
            ]
        );
        assert_eq!(
            commands(&new, "post_tool_call"),
            ["~/.hermes/agent-hooks/auto-format.sh"]
        );
        assert_eq!(
            commands(&new, "on_session_finalize"),
            ["/opt/omnimem hook session-end --agent hermes"]
        );
        // The list that sat at its key's indent got its new item there too.
        assert!(new.contains("\n  - matcher: \"terminal|write_file|patch\"\n"));
        // And the new events went in under `hooks`, before the comment that
        // leads into the servers.
        let finalize = new.find("on_session_finalize").unwrap();
        assert!(finalize < new.find("# Servers.").unwrap());
        let doc = parse(&new).unwrap();
        assert_eq!(doc["hooks_auto_accept"].as_bool(), Some(false));
        assert_eq!(
            doc["mcp_servers"]["filesystem"]["command"].as_str(),
            Some("npx")
        );
    }

    #[test]
    fn hooks_from_another_version_are_replaced_not_added_to() {
        let dir = scratch("update");
        let path = dir.join("config.yaml");
        std::fs::write(&path, THEIRS).unwrap();
        write_hooks(&path, "/usr/bin/omnimem").unwrap();
        assert_eq!(hooks_state(&path, "/usr/bin/omnimem"), HooksState::Current);
        assert_eq!(hooks_state(&path, BASE), HooksState::Outdated);
        assert_eq!(write_hooks(&path, BASE).unwrap(), HooksState::Outdated);
        assert_eq!(hooks_state(&path, BASE), HooksState::Current);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("/usr/bin/omnimem"), "{text}");
        assert_eq!(text.matches(MARK).count(), HOOKS.len());
        assert_eq!(
            commands(&text, "pre_tool_call"),
            [
                "~/.hermes/agent-hooks/block-rm-rf.sh",
                "/opt/omnimem hook pre-tool-use --agent hermes"
            ]
        );
        // The file as it was before the last change is beside it.
        let backup = std::fs::read_to_string(crate::client_files::backup_path(&path)).unwrap();
        assert!(backup.contains("/usr/bin/omnimem"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_hooks_setting_is_opened_up() {
        for empty in ["hooks: {}", "hooks:", "hooks: null  # none yet", "hooks: ~"] {
            let text = format!("model:\n  default: x\n{empty}\nhooks_auto_accept: false\n");
            let new = with_hooks(&text, BASE).unwrap();
            assert_eq!(
                commands(&new, "pre_llm_call"),
                ["/opt/omnimem hook session-start --agent hermes"],
                "{new}"
            );
            assert_eq!(
                parse(&new).unwrap()["hooks_auto_accept"].as_bool(),
                Some(false)
            );
        }
        // An event with an empty list is opened up the same way.
        let new = with_hooks("hooks:\n  pre_tool_call: []\n", BASE).unwrap();
        assert_eq!(commands(&new, "pre_tool_call").len(), 1, "{new}");
    }

    #[test]
    fn a_file_this_cant_follow_is_left_alone_with_the_lines_to_add() {
        let dir = scratch("flow");
        let path = dir.join("config.yaml");
        let text = "hooks: {pre_tool_call: [{command: \"x.sh\"}]}\n";
        std::fs::write(&path, text).unwrap();
        let error = write_hooks(&path, BASE).unwrap_err().to_string();
        assert!(error.contains("by hand"), "{error}");
        assert!(
            error.contains("hook session-start --agent hermes"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(!crate::client_files::backup_path(&path).exists());

        // Not YAML at all: unreadable, and left alone.
        std::fs::write(&path, "hooks: [\n").unwrap();
        assert!(matches!(
            hooks_state(&path, BASE),
            HooksState::Unreadable(_)
        ));
        assert!(write_hooks(&path, BASE).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_windows_files_line_endings_are_kept() {
        let text = "model:\r\n  default: x\r\n";
        let new = with_hooks(text, BASE).unwrap();
        assert!(new.starts_with(text));
        assert_eq!(new.matches('\n').count(), new.matches("\r\n").count());
        assert_eq!(commands(&new, "pre_tool_call").len(), 1);
    }

    #[test]
    fn a_command_with_a_space_in_its_path_reads_back_whole() {
        let base = "'/Applications/Omni Mem.app/Contents/MacOS/omnimem' --db \"C:/a b/x.db\"";
        let new = with_hooks("", base).unwrap();
        assert_eq!(
            commands(&new, "pre_tool_call"),
            [format!("{base} hook pre-tool-use --agent hermes")]
        );
    }

    #[test]
    fn the_server_is_added_and_then_pointed_somewhere_else() {
        let dir = scratch("mcp");
        let path = dir.join("config.yaml");
        assert!(mcp_servers(&path).unwrap().is_empty());
        std::fs::write(&path, THEIRS).unwrap();
        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut rest = text.lines();
        for line in THEIRS.lines() {
            assert!(rest.any(|have| have == line), "lost or moved: {line}");
        }
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].name, "filesystem");
        assert_eq!(servers[0].command.as_deref(), Some("npx"));
        assert_eq!(servers[0].args.len(), 3);
        assert_eq!(servers[1].name, "omnimem");
        assert_eq!(servers[1].url.as_deref(), Some("http://127.0.0.1:8765/mcp"));
        assert_eq!(servers[1].authorization, None);

        // The same again changes nothing.
        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        // Pointed elsewhere, with a token: one entry still, and the file is
        // its owner's alone.
        write_mcp_server(&path, "https://mem.example/mcp", Some("t0k\"en")).unwrap();
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].url.as_deref(), Some("https://mem.example/mcp"));
        assert_eq!(servers[1].authorization.as_deref(), Some("Bearer t0k\"en"));
        assert!(!servers[1].other_auth);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // And back to no token: the header goes.
        write_mcp_server(&path, "https://mem.example/mcp", None).unwrap();
        assert_eq!(mcp_servers(&path).unwrap()[1].authorization, None);
        // The hooks go in beside it without disturbing it.
        write_hooks(&path, BASE).unwrap();
        assert_eq!(mcp_servers(&path).unwrap().len(), 2);
        assert_eq!(hooks_state(&path, BASE), HooksState::Current);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_kept_in_a_variable_or_a_sign_in_is_somebody_elses_to_read() {
        let dir = scratch("auth");
        let path = dir.join("config.yaml");
        std::fs::write(
            &path,
            "mcp_servers:\n  omnimem:\n    url: \"https://mem.example/mcp\"\n    headers:\n      \
             Authorization: \"Bearer ${MCP_OMNIMEM_API_KEY}\"\n  linear:\n    url: \
             \"https://mcp.linear.app/mcp\"\n    auth: oauth\n",
        )
        .unwrap();
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers[0].authorization, None);
        assert!(servers[0].other_auth);
        assert!(servers[1].other_auth);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_memory_provider_is_a_folder_of_omnimems_own() {
        let dir = scratch("plugin").join("plugins/omnimem");
        assert_eq!(plugin_state(&dir), HooksState::Missing);
        assert_eq!(write_plugin(&dir).unwrap(), HooksState::Missing);
        assert_eq!(plugin_state(&dir), HooksState::Current);
        let code = std::fs::read_to_string(dir.join("__init__.py")).unwrap();
        assert!(code.contains("def register(ctx)"));
        assert!(code.contains("ctx.register_memory_provider(OmniMemProvider())"));
        let manifest = parse(&std::fs::read_to_string(dir.join("plugin.yaml")).unwrap()).unwrap();
        assert_eq!(manifest["name"].as_str(), Some(SERVER_NAME));
        // Written once: nothing is copied aside when nothing changed.
        assert_eq!(write_plugin(&dir).unwrap(), HooksState::Current);
        assert!(!crate::client_files::backup_path(&dir.join("__init__.py")).exists());
        // An older or edited one is replaced, with the old one kept beside it.
        std::fs::write(dir.join("__init__.py"), "# older\n").unwrap();
        assert_eq!(plugin_state(&dir), HooksState::Outdated);
        assert_eq!(write_plugin(&dir).unwrap(), HooksState::Outdated);
        assert_eq!(plugin_state(&dir), HooksState::Current);
        assert_eq!(
            std::fs::read_to_string(crate::client_files::backup_path(&dir.join("__init__.py")))
                .unwrap(),
            "# older\n"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// The provider's tools are OmniMem's own under another name, so each
    /// must be one the server has.
    #[test]
    fn the_provider_calls_tools_omnimem_has() {
        let code = PLUGIN_FILES[0].1;
        for tool in [
            "recall",
            "remember",
            "warn_if_abandoned",
            "submit_session_log",
        ] {
            assert!(
                code.contains(&format!("\"{tool}\"")),
                "the provider no longer calls {tool}"
            );
        }
        assert!(code.contains("\"client\": \"hermes\""));
    }

    #[test]
    fn the_memory_provider_hermes_uses_is_read_from_its_settings() {
        let dir = scratch("provider");
        let path = dir.join("config.yaml");
        assert_eq!(memory_provider(&path), None);
        std::fs::write(&path, "memory:\n  provider: honcho\n").unwrap();
        assert_eq!(memory_provider(&path).as_deref(), Some("honcho"));
        std::fs::write(&path, "memory:\n  provider: \"\"\n").unwrap();
        assert_eq!(memory_provider(&path), None);
        std::fs::write(&path, "model: x\n").unwrap();
        assert_eq!(memory_provider(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hermes_home_moves_its_folder_and_the_settings_in_it() {
        let dir = scratch("home");
        {
            let _env = crate::TestEnv::set(&[("HERMES_HOME", Some(dir.as_os_str()))]);
            assert_eq!(home(), Some(dir.clone()));
            assert_eq!(config_path(), Some(dir.join("config.yaml")));
            assert_eq!(plugin_dir(), Some(dir.join("plugins/omnimem")));
            assert!(installed(), "the folder Hermes makes is there");
        }
        // Set to nothing is not set: the folder in the home folder.
        let _env = crate::TestEnv::set(&[("HERMES_HOME", Some("".as_ref()))]);
        let Some(home) = home() else {
            panic!("no home folder")
        };
        let name = if cfg!(windows) { "hermes" } else { ".hermes" };
        assert!(home.ends_with(name), "{}", home.display());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
