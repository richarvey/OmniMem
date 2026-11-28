//! OmniMem in Claude Desktop, Claude Code, OpenCode, Mistral Vibe and OpenAI
//! Codex, from the tray menu:
//! whether each already has it, adding it, and switching an `omnimem` entry
//! that points at another server (a 6.x install, say) to this one. Nothing is
//! ever added twice: an entry that reaches this server, under any name, counts.
//! OpenCode also gets OmniMem's hooks, as a plugin (`omnimem_app::opencode`),
//! Vibe gets them in its `hooks.toml` (`omnimem_app::vibe`) and Codex in its
//! `hooks.json` (`omnimem_app::codex`).
//!
//! Claude Desktop's config file is small and only Claude Desktop writes it, at
//! start, so it's edited here, after a backup. Claude Code's `~/.claude.json`
//! is rewritten all the time by running sessions, so it's only ever read
//! here; changes go through Claude Code's own `claude mcp` commands.
//! OpenCode's `opencode.json` is edited like Claude Desktop's, after a backup,
//! and so are Vibe's and Codex's `config.toml`, keeping comments and layout.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use omnimem_app::client_files::{HooksState, McpServer};
use serde_json::{Value, json};

/// The name OmniMem's entry goes under, as the guides use.
pub const SERVER_NAME: &str = "omnimem";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Desktop,
    Code,
    OpenCode,
    /// OmniMem's hooks in OpenCode, which is its plugin.
    OpenCodeHooks,
    /// Mistral's Vibe CLI.
    Vibe,
    /// OmniMem's hooks in Vibe's `hooks.toml`.
    VibeHooks,
    /// OpenAI's Codex CLI.
    Codex,
    /// OmniMem's hooks in Codex's `hooks.json`.
    CodexHooks,
    /// AWS's Kiro, IDE and CLI.
    Kiro,
    /// OmniMem's hooks file in Kiro's hooks folder.
    KiroHooks,
}

impl Client {
    pub fn name(self) -> &'static str {
        match self {
            Client::Desktop => "Claude Desktop",
            Client::Code => "Claude Code",
            Client::OpenCode | Client::OpenCodeHooks => "OpenCode",
            Client::Vibe | Client::VibeHooks => "Mistral Vibe",
            Client::Codex | Client::CodexHooks => "Codex",
            Client::Kiro | Client::KiroHooks => "Kiro",
        }
    }
}

/// What a client's configuration says about OmniMem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presence {
    /// The client isn't installed here.
    NotInstalled,
    /// It has no OmniMem.
    Absent,
    /// An entry already reaches this server, and can get in.
    Here,
    /// Its entry called `name` reaches this server without the token it now
    /// checks: from before MCP_AUTH_TOKEN was set or changed.
    OldToken { name: String },
    /// Its entry called `name` (`omnimem`, in any case) reaches `target`.
    Elsewhere { name: String, target: String },
    /// Its configuration couldn't be read, for this reason.
    Unreadable(String),
}

/// The server a client's entry should reach, and what gets it in.
#[derive(Debug, Clone, Copy)]
pub struct Server<'a> {
    pub url: &'a str,
    /// MCP_AUTH_TOKEN, when one is set: an entry has to send it.
    pub token: Option<&'a str>,
    /// Whether OAuth is on, so an entry with no token can sign in instead.
    pub oauth: bool,
}

/// What `mcpServers` in a client's configuration says about `server`.
pub fn presence_in(config: &Value, server: &Server) -> Presence {
    presence_under(config, "mcpServers", server)
}

/// What the `key` object of a client's configuration says about `server`.
fn presence_under(config: &Value, key: &str, server: &Server) -> Presence {
    let Some(servers) = config.get(key).and_then(Value::as_object) else {
        return Presence::Absent;
    };
    presence_among(servers, server)
}

/// What a client's servers, by name, say about `server`.
fn presence_among(servers: &serde_json::Map<String, Value>, server: &Server) -> Presence {
    let wanted = comparable(server.url);
    let reaching: Vec<(&String, &Value)> = servers
        .iter()
        .filter(|(_, entry)| urls_of(entry).any(|url| comparable(url) == wanted))
        .collect();
    if reaching.iter().any(|(_, entry)| gets_in(entry, server)) {
        return Presence::Here;
    }
    // It reaches here but would be turned away: OmniMem's own entry is the
    // one to put right, if it's among them.
    if let Some((name, _)) = reaching
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(SERVER_NAME))
        .or(reaching.first())
    {
        return Presence::OldToken {
            name: (*name).clone(),
        };
    }
    match servers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(SERVER_NAME))
    {
        Some((name, entry)) => Presence::Elsewhere {
            name: name.clone(),
            target: urls_of(entry)
                .next()
                .or_else(|| entry.get("command").and_then(Value::as_str))
                .unwrap_or("another server")
                .to_owned(),
        },
        None => Presence::Absent,
    }
}

/// The URLs an entry reaches: its `url`, or the URL arguments of a bridge
/// command such as `npx mcp-remote <url>` (Claude Desktop's `args`, or
/// OpenCode's `command`, which is a list with the program first).
fn urls_of(entry: &Value) -> impl Iterator<Item = &str> {
    let args = ["args", "command"]
        .into_iter()
        .filter_map(|key| entry.get(key).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .filter(|arg| arg.starts_with("http://") || arg.starts_with("https://"));
    entry
        .get("url")
        .and_then(Value::as_str)
        .into_iter()
        .chain(args)
}

/// What an entry sends to get in.
enum Credential<'a> {
    /// Nothing.
    Missing,
    /// A bearer token, written out.
    Bearer(&'a str),
    /// Something that can't be read from here: a variable filled in when the
    /// client starts, a helper program, or another scheme.
    Unknown,
}

/// The credential in an entry: an `Authorization` header (Claude Code's,
/// OpenCode's and Kiro's `headers`) or a `--header` argument to a bridge
/// command such as Claude Desktop's `mcp-remote`.
fn credential_of(entry: &Value) -> Credential<'_> {
    if entry.get("headersHelper").is_some() {
        return Credential::Unknown;
    }
    let header = entry
        .get("headers")
        .and_then(Value::as_object)
        .and_then(|headers| {
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        })
        .map(|(_, value)| value.as_str().unwrap_or("$"));
    let argument = ["args", "command"]
        .into_iter()
        .filter_map(|key| entry.get(key).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|arg| {
            let (name, value) = arg.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("authorization")
                .then_some(value)
        });
    let Some(value) = header.or(argument).map(str::trim) else {
        return Credential::Missing;
    };
    // `${VAR}` (Claude Code, mcp-remote) or `{env:VAR}` (OpenCode).
    if value.contains('$') || value.contains("{env:") {
        return Credential::Unknown;
    }
    match value.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => {
            Credential::Bearer(token.trim())
        }
        _ => Credential::Unknown,
    }
}

/// Whether an entry would get into `server`. One whose credentials can't be
/// read is given the benefit of the doubt.
fn gets_in(entry: &Value, server: &Server) -> bool {
    if server.token.is_none() && !server.oauth {
        return true;
    }
    match credential_of(entry) {
        Credential::Bearer(sent) => server.token.is_none_or(|token| sent == token),
        Credential::Missing => server.oauth && entry.get("oauth") != Some(&Value::Bool(false)),
        Credential::Unknown => true,
    }
}

/// A URL in a form that compares: lower case, no trailing slash, and
/// `localhost` and `[::1]` read as 127.0.0.1.
fn comparable(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .to_ascii_lowercase()
        .replace("://localhost", "://127.0.0.1")
        .replace("://[::1]", "://127.0.0.1")
}

/// The host of a URL for a menu label, or the target as it is.
pub fn host_of(target: &str) -> String {
    url::Url::parse(target)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| target.to_owned())
}

/// Claude Desktop's config file, on the platforms Claude Desktop runs on.
pub fn desktop_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::home_dir()
            .map(|home| home.join("Library/Application Support/Claude/claude_desktop_config.json"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|dir| {
            PathBuf::from(dir)
                .join("Claude")
                .join("claude_desktop_config.json")
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Whether Claude Desktop, configured at `path`, has OmniMem.
pub fn desktop_presence(path: Option<&Path>, server: &Server) -> Presence {
    let Some(path) = path else {
        return Presence::NotInstalled;
    };
    // Claude Desktop makes its folder on first run: no folder, no app.
    if !path.parent().is_some_and(Path::is_dir) {
        return Presence::NotInstalled;
    }
    match read_json(path) {
        Ok(Some(config)) => presence_in(&config, server),
        Ok(None) => Presence::Absent,
        Err(e) => Presence::Unreadable(e),
    }
}

/// Claude Desktop's entry for this server, as the guide gives it: Claude
/// Desktop runs servers as commands, so `mcp-remote` bridges to the URL.
pub fn desktop_entry(mcp_url: &str, token: Option<&str>) -> Value {
    let mut args = vec![json!("-y"), json!("mcp-remote"), json!(mcp_url)];
    if let Some(token) = token {
        args.push(json!("--header"));
        args.push(json!(format!("Authorization: Bearer {token}")));
    }
    json!({"command": "npx", "args": args})
}

/// Add this server to Claude Desktop, or point its `omnimem` entry here,
/// keeping everything else in the file and a copy of the file as it was.
pub fn write_desktop(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<(), String> {
    write_entry_at(
        path,
        &["mcpServers"],
        desktop_entry(mcp_url, token),
        token.is_some(),
    )
}

/// Put `entry` under OmniMem's name in the object at `keys` (its path from
/// the top) of the JSON config at `path`, keeping everything else in the file
/// and a copy of the file as it was. An existing `omnimem` entry keeps its
/// name and its place in the file. `private` says the entry holds the token.
fn write_entry_at(path: &Path, keys: &[&str], entry: Value, private: bool) -> Result<(), String> {
    let mut config = read_json(path)?.unwrap_or_else(|| json!({}));
    let mut servers = config
        .as_object_mut()
        .ok_or("the config file isn't a JSON object")?;
    for key in keys {
        servers = servers
            .entry(*key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("{} in the config file isn't a JSON object", keys.join(".")))?;
    }
    let name = servers
        .keys()
        .find(|name| name.eq_ignore_ascii_case(SERVER_NAME))
        .cloned()
        .unwrap_or_else(|| SERVER_NAME.to_owned());
    servers.insert(name, entry);
    let text = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("couldn't write the config: {e}"))?;
    // Written beside it and renamed into place, so the client can never read
    // half a file, and its owner's alone when the entry carries the token.
    omnimem_app::client_files::replace(path, &(text + "\n"), private)
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

/// Claude Code's user settings, which hold its user-scope MCP servers.
pub fn code_config_path() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".claude.json"))
}

/// Where Claude Code's installers put `claude`, then the PATH. An app
/// started from the Dock or Finder doesn't get the shell's PATH, so the
/// usual places come first.
pub fn find_claude() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::home_dir() {
        candidates.push(home.join(".local/bin").join(name));
        candidates.push(home.join(".claude/local").join(name));
        candidates.push(home.join(".npm-global/bin").join(name));
    }
    candidates.extend(
        ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(|dir| Path::new(dir).join(name)),
    );
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

/// Whether Claude Code, with its `claude` command at `cli` and its settings
/// at `config`, has OmniMem in its user scope.
pub fn code_presence(cli: Option<&Path>, config: Option<&Path>, server: &Server) -> Presence {
    if cli.is_none() {
        return Presence::NotInstalled;
    }
    match config.map(read_json) {
        Some(Ok(Some(settings))) => presence_in(&settings, server),
        Some(Ok(None)) | None => Presence::Absent,
        Some(Err(e)) => Presence::Unreadable(e),
    }
}

/// `claude` arguments that add this server for every project.
pub fn code_add_args(mcp_url: &str, token: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["mcp", "add", "--transport", "http", "--scope", "user"]
        .map(str::to_owned)
        .into();
    args.push(SERVER_NAME.to_owned());
    args.push(mcp_url.to_owned());
    if let Some(token) = token {
        args.push("--header".to_owned());
        args.push(format!("Authorization: Bearer {token}"));
    }
    args
}

/// Add this server to Claude Code, first removing the entry called
/// `replacing` when it points somewhere else.
pub fn write_code(
    cli: &Path,
    replacing: Option<&str>,
    mcp_url: &str,
    token: Option<&str>,
) -> Result<(), String> {
    if let Some(name) = replacing {
        run_claude(cli, &["mcp", "remove", "--scope", "user", name])?;
    }
    let args = code_add_args(mcp_url, token);
    run_claude(cli, &args.iter().map(String::as_str).collect::<Vec<_>>())
}

fn run_claude(cli: &Path, args: &[&str]) -> Result<(), String> {
    // A claude installed with npm is a Node script, so `env node` needs the
    // folders node usually lives in.
    let mut dirs: Vec<PathBuf> = cli.parent().map(Path::to_path_buf).into_iter().collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let path = std::env::join_paths(dirs).map_err(|e| e.to_string())?;
    let output = Command::new(cli)
        .args(args)
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run claude: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = if said.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        said
    };
    Err(said
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("claude mcp failed")
        .to_owned())
}

/// OpenCode's config files in its config folder, in the order it merges
/// them (a later one wins), and only those that exist.
pub fn opencode_config_paths() -> Vec<PathBuf> {
    let Some(dir) = omnimem_app::opencode::config_dir() else {
        return Vec::new();
    };
    ["config.json", "opencode.json", "opencode.jsonc"]
        .into_iter()
        .map(|file| dir.join(file))
        .filter(|path| path.is_file())
        .collect()
}

/// Which file OmniMem's entry goes in: `opencode.jsonc`, then
/// `opencode.json`, as OpenCode itself writes, or a new `opencode.json`.
/// Never `config.json`, which OpenCode 1.x reads but 2.x doesn't.
pub fn opencode_config_target(existing: &[PathBuf]) -> Option<PathBuf> {
    ["opencode.jsonc", "opencode.json"]
        .into_iter()
        .find_map(|file| {
            existing
                .iter()
                .find(|path| path.file_name().is_some_and(|name| name == file))
        })
        .cloned()
        .or_else(|| omnimem_app::opencode::config_dir().map(|dir| dir.join("opencode.json")))
}

/// Whether OpenCode, configured by the files at `paths` (in merge order),
/// has OmniMem. A `.jsonc` file with comments can't be read here, so it's
/// reported rather than guessed at.
pub fn opencode_presence(installed: bool, paths: &[PathBuf], server: &Server) -> Presence {
    if !installed {
        return Presence::NotInstalled;
    }
    let mut found = Presence::Absent;
    for path in paths {
        match read_json(path) {
            Ok(Some(config)) => match opencode_presence_in(&config, server) {
                Presence::Here => return Presence::Here,
                Presence::Absent => {}
                elsewhere => found = elsewhere,
            },
            Ok(None) => {}
            Err(e) => return Presence::Unreadable(e),
        }
    }
    found
}

/// OpenCode keeps its servers in `mcp` (1.x, which 2.x still reads) or
/// `mcp.servers` (2.x's own form).
fn opencode_presence_in(config: &Value, server: &Server) -> Presence {
    let Some(mcp) = config.get("mcp").and_then(Value::as_object) else {
        return Presence::Absent;
    };
    let native = mcp.get("servers").and_then(Value::as_object);
    let legacy: serde_json::Map<String, Value> = mcp
        .iter()
        .filter(|(name, entry)| *name != "servers" && *name != "timeout" && entry.is_object())
        .map(|(name, entry)| (name.clone(), entry.clone()))
        .collect();
    let mut found = Presence::Absent;
    for servers in native.into_iter().chain([&legacy]) {
        match presence_among(servers, server) {
            Presence::Here => return Presence::Here,
            Presence::Absent => {}
            elsewhere => found = elsewhere,
        }
    }
    found
}

/// OpenCode negotiates OAuth by default. Leave it on for an OAuth-only server.
fn opencode_entry(server: &Server) -> Value {
    let mut entry = json!({"type": "remote", "url": server.url});
    if server.token.is_some() || !server.oauth {
        entry["oauth"] = json!(false);
    }
    if let Some(token) = server.token {
        entry["headers"] = json!({"Authorization": format!("Bearer {token}")});
    }
    entry
}

/// Add this server to OpenCode's config file at `path`, or point its
/// `omnimem` entry here. A file in 2.x's form, with `mcp.servers`, gets the
/// entry there; any other gets it in `mcp`, which 1.x and 2.x both read.
pub fn write_opencode(path: &Path, server: &Server) -> Result<(), String> {
    let native = read_json(path)?
        .is_some_and(|config| config.pointer("/mcp/servers").is_some_and(Value::is_object));
    if native {
        write_entry_at(
            path,
            &["mcp", "servers"],
            opencode_entry(server),
            server.token.is_some(),
        )
    } else {
        write_entry_at(
            path,
            &["mcp"],
            opencode_entry(server),
            server.token.is_some(),
        )
    }
}

/// Whether OmniMem's hooks are in OpenCode: the plugin at `path`, against
/// what would be written now.
pub fn opencode_hooks_presence(installed: bool, path: Option<&Path>, source: &str) -> Presence {
    use omnimem_app::opencode::{PluginState, plugin_state};
    let Some(path) = path.filter(|_| installed) else {
        return Presence::NotInstalled;
    };
    match plugin_state(path, source) {
        PluginState::Missing => Presence::Absent,
        PluginState::Current => Presence::Here,
        PluginState::Outdated => Presence::Elsewhere {
            name: SERVER_NAME.to_owned(),
            target: "an older plugin".to_owned(),
        },
        PluginState::Foreign => Presence::Unreadable(format!(
            "{} isn't OmniMem's",
            omnimem_app::opencode::PLUGIN_FILE
        )),
        PluginState::Unreadable(why) => Presence::Unreadable(why),
    }
}

/// Whether Vibe, with its settings at `path`, has OmniMem.
pub fn vibe_presence(installed: bool, path: Option<&Path>, server: &Server) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => presence_of_toml(omnimem_app::vibe::mcp_servers(path), server),
        None => Presence::NotInstalled,
    }
}

/// Whether Codex, with its settings at `path`, has OmniMem.
pub fn codex_presence(installed: bool, path: Option<&Path>, server: &Server) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => presence_of_toml(omnimem_app::codex::mcp_servers(path), server),
        None => Presence::NotInstalled,
    }
}

/// Whether Kiro, with its MCP settings at `path`, has OmniMem.
pub fn kiro_presence(installed: bool, path: Option<&Path>, server: &Server) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => match read_json(path) {
            Ok(Some(config)) => presence_in(&config, server),
            Ok(None) => Presence::Absent,
            Err(e) => Presence::Unreadable(e),
        },
        None => Presence::NotInstalled,
    }
}

/// Add this server to Kiro's `mcp.json` at `path`, or point its `omnimem`
/// entry here, keeping everything else and a copy of the file as it was.
pub fn write_kiro(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<(), String> {
    write_entry_at(
        path,
        &["mcpServers"],
        omnimem_app::kiro::mcp_entry(mcp_url, token),
        token.is_some(),
    )
}

/// Whether OmniMem's hooks file is in Kiro's hooks folder at `path`, against
/// what would be written now for hooks starting with `base`.
pub fn kiro_hooks_presence(installed: bool, path: Option<&Path>, base: &str) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => presence_of_hooks(omnimem_app::kiro::hooks_state(path, base)),
        None => Presence::NotInstalled,
    }
}

/// What a TOML client's servers say about `server`, judged in the shape the
/// JSON clients' entries have: a URL, or a bridge command's URL argument, and
/// an `Authorization` header.
fn presence_of_toml(servers: anyhow::Result<Vec<McpServer>>, server: &Server) -> Presence {
    let servers: serde_json::Map<String, Value> = match servers {
        Ok(servers) => servers
            .into_iter()
            .map(|found| {
                let mut entry = json!({ "args": found.args });
                if let Some(url) = found.url {
                    entry["url"] = json!(url);
                }
                if let Some(command) = found.command {
                    entry["command"] = json!(command);
                }
                if let Some(authorization) = found.authorization {
                    entry["headers"] = json!({ "Authorization": authorization });
                } else if found.other_auth {
                    entry["headersHelper"] = json!(true);
                }
                (found.name, entry)
            })
            .collect(),
        Err(e) => return Presence::Unreadable(format!("{e:#}")),
    };
    presence_among(&servers, server)
}

/// Add this server to Vibe's `config.toml` at `path`, or point its `omnimem`
/// entry here.
pub fn write_vibe(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<(), String> {
    omnimem_app::vibe::write_mcp_server(path, mcp_url, token).map_err(|e| format!("{e:#}"))
}

/// Add this server to Codex's `config.toml` at `path`, or point its
/// `omnimem` entry here.
pub fn write_codex(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<(), String> {
    omnimem_app::codex::write_mcp_server(path, mcp_url, token).map_err(|e| format!("{e:#}"))
}

/// Whether OmniMem's hooks are in Vibe's `hooks.toml` at `path`, against what
/// would be written now for hooks starting with `base`.
pub fn vibe_hooks_presence(installed: bool, path: Option<&Path>, base: &str) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => presence_of_hooks(omnimem_app::vibe::hooks_state(path, base)),
        None => Presence::NotInstalled,
    }
}

/// Whether OmniMem's hooks are in Codex's `hooks.json` at `path`, against
/// what would be written now for hooks starting with `base`.
pub fn codex_hooks_presence(installed: bool, path: Option<&Path>, base: &str) -> Presence {
    match path.filter(|_| installed) {
        Some(path) => presence_of_hooks(omnimem_app::codex::hooks_state(path, base)),
        None => Presence::NotInstalled,
    }
}

fn presence_of_hooks(state: HooksState) -> Presence {
    match state {
        HooksState::Missing => Presence::Absent,
        HooksState::Current => Presence::Here,
        HooksState::Outdated => Presence::Elsewhere {
            name: SERVER_NAME.to_owned(),
            target: "older hooks".to_owned(),
        },
        HooksState::Unreadable(why) => Presence::Unreadable(why),
    }
}

/// The file's JSON, `None` when it's missing or empty.
fn read_json(path: &Path) -> Result<Option<Value>, String> {
    let file = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(None),
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{file} isn't valid JSON ({e})")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("couldn't read {file}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnimem_app::client_files::backup_path;

    const URL: &str = "http://127.0.0.1:8765/mcp";
    const SERVER: Server = Server {
        url: URL,
        token: None,
        oauth: false,
    };

    /// A fresh folder for one test's files.
    fn scratch(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("omnimem-clients-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_entry_reaching_this_server_counts_whatever_its_name_or_form() {
        let config = |servers: Value| json!({ "mcpServers": servers });
        assert_eq!(presence_in(&json!({}), &SERVER), Presence::Absent);
        assert_eq!(
            presence_in(&config(json!({"forgejo": {"command": "npx"}})), &SERVER),
            Presence::Absent
        );
        assert_eq!(
            presence_in(
                &config(json!({"memory": {"type": "http", "url": "http://localhost:8765/mcp/"}})),
                &SERVER
            ),
            Presence::Here
        );
        assert_eq!(
            presence_in(
                &config(json!({"omnimem": {"command": "npx", "args": ["-y", "mcp-remote", URL]}})),
                &SERVER
            ),
            Presence::Here
        );
        // Another OmniMem doesn't matter when this one is already there.
        assert_eq!(
            presence_in(
                &config(json!({
                    "OmniMem": {"type": "http", "url": "https://cloudai.example.net/mcp"},
                    "omnimem-local": {"type": "http", "url": URL},
                })),
                &SERVER
            ),
            Presence::Here
        );
    }

    #[test]
    fn an_entry_without_the_token_is_offered_for_updating() {
        let token = Server {
            token: Some("s3cret"),
            ..SERVER
        };
        let http = |headers: Value| json!({"mcpServers": {"omnimem": {"type": "http", "url": URL, "headers": headers}}});
        let old = Presence::OldToken {
            name: "omnimem".to_owned(),
        };
        assert_eq!(
            presence_in(&http(json!({"Authorization": "Bearer s3cret"})), &token),
            Presence::Here
        );
        assert_eq!(
            presence_in(&http(json!({"authorization": "bearer s3cret "})), &token),
            Presence::Here
        );
        assert_eq!(
            presence_in(&http(json!({"Authorization": "Bearer older"})), &token),
            old
        );
        assert_eq!(presence_in(&http(json!({})), &token), old);
        // Without a token to check, any entry gets in.
        assert_eq!(
            presence_in(&http(json!({"Authorization": "Bearer older"})), &SERVER),
            Presence::Here
        );
        // With OAuth on, an entry with no token can sign in instead.
        assert_eq!(
            presence_in(
                &http(json!({})),
                &Server {
                    oauth: true,
                    ..token
                }
            ),
            Presence::Here
        );
        // A token filled in when the client starts can't be judged from here.
        assert_eq!(
            presence_in(
                &http(json!({"Authorization": "Bearer ${OMNIMEM_TOKEN}"})),
                &token
            ),
            Presence::Here
        );
        assert_eq!(
            presence_in(
                &http(json!({"Authorization": "Bearer {env:OMNIMEM}"})),
                &token
            ),
            Presence::Here
        );

        // Claude Desktop's bridge carries it as an argument.
        let desktop =
            |token: Option<&str>| json!({"mcpServers": {"OmniMem": desktop_entry(URL, token)}});
        assert_eq!(
            presence_in(&desktop(Some("s3cret")), &token),
            Presence::Here
        );
        assert_eq!(
            presence_in(&desktop(Some("older")), &token),
            Presence::OldToken {
                name: "OmniMem".to_owned()
            }
        );
        assert_eq!(
            presence_in(&desktop(None), &token),
            Presence::OldToken {
                name: "OmniMem".to_owned()
            }
        );

        // One entry that gets in is enough; otherwise OmniMem's own is the
        // one to put right.
        let both = |first: &str| {
            json!({"mcpServers": {
                "memory": {"type": "http", "url": URL, "headers": {"Authorization": first}},
                "omnimem": {"type": "http", "url": URL},
            }})
        };
        assert_eq!(presence_in(&both("Bearer s3cret"), &token), Presence::Here);
        assert_eq!(presence_in(&both("Bearer older"), &token), old);
    }

    #[test]
    fn an_omnimem_entry_reaching_another_server_is_offered_for_switching() {
        let config = json!({"mcpServers": {"OmniMem": {
            "command": "npx", "args": ["-y", "mcp-remote", "https://cloudai.example.net/mcp"]
        }}});
        assert_eq!(
            presence_in(&config, &SERVER),
            Presence::Elsewhere {
                name: "OmniMem".to_owned(),
                target: "https://cloudai.example.net/mcp".to_owned()
            }
        );
        assert_eq!(
            host_of("https://cloudai.example.net/mcp"),
            "cloudai.example.net"
        );
        assert_eq!(host_of("omnimem-bridge"), "omnimem-bridge");
    }

    #[test]
    fn desktop_presence_needs_the_app_and_a_readable_file() {
        let dir = scratch("desktop-presence");
        assert_eq!(desktop_presence(None, &SERVER), Presence::NotInstalled);
        assert_eq!(
            desktop_presence(
                Some(&dir.join("missing/claude_desktop_config.json")),
                &SERVER
            ),
            Presence::NotInstalled
        );
        let path = dir.join("claude_desktop_config.json");
        assert_eq!(desktop_presence(Some(&path), &SERVER), Presence::Absent);
        std::fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            desktop_presence(Some(&path), &SERVER),
            Presence::Unreadable(_)
        ));
    }

    #[test]
    fn writing_the_desktop_config_adds_once_and_keeps_everything_else() {
        let dir = scratch("desktop-write");
        let path = dir.join("claude_desktop_config.json");
        let before = r#"{
  "mcpServers": {
    "forgejo": { "command": "npx", "args": ["@ric_/forgejo-mcp"] }
  },
  "preferences": { "sidebarMode": "chat" }
}"#;
        std::fs::write(&path, before).unwrap();
        write_desktop(&path, URL, None).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["preferences"]["sidebarMode"], "chat");
        assert_eq!(
            written["mcpServers"]["forgejo"]["args"][0],
            "@ric_/forgejo-mcp"
        );
        assert_eq!(written["mcpServers"]["omnimem"], desktop_entry(URL, None));
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), before);
        assert_eq!(desktop_presence(Some(&path), &SERVER), Presence::Here);

        // Writing again leaves one entry, not two.
        write_desktop(&path, URL, None).unwrap();
        let again: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(again["mcpServers"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn switching_repoints_the_existing_entry_in_place() {
        let dir = scratch("desktop-switch");
        let path = dir.join("claude_desktop_config.json");
        std::fs::write(
            &path,
            r#"{"mcpServers": {"a": {"command": "x"}, "OmniMem": {"command": "npx", "args": ["-y", "mcp-remote", "https://cloudai.example.net/mcp"]}, "z": {"command": "y"}}}"#,
        )
        .unwrap();
        write_desktop(&path, URL, Some("s3cret")).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let names: Vec<&String> = written["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(names, ["a", "OmniMem", "z"], "same name, same place");
        assert_eq!(
            written["mcpServers"]["OmniMem"],
            desktop_entry(URL, Some("s3cret"))
        );
        assert_eq!(
            written["mcpServers"]["OmniMem"]["args"][4],
            "Authorization: Bearer s3cret"
        );
    }

    #[test]
    fn a_new_desktop_config_is_created_and_a_broken_one_left_alone() {
        let dir = scratch("desktop-new");
        let path = dir.join("claude_desktop_config.json");
        write_desktop(&path, URL, None).unwrap();
        assert_eq!(desktop_presence(Some(&path), &SERVER), Presence::Here);
        assert!(!backup_path(&path).exists(), "nothing to back up");

        std::fs::write(&path, "{ broken").unwrap();
        assert!(write_desktop(&path, URL, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
    }

    #[test]
    fn claude_code_is_read_only_here_and_added_through_its_cli() {
        let dir = scratch("code");
        let settings = dir.join(".claude.json");
        let cli = dir.join("claude");
        assert_eq!(
            code_presence(None, Some(&settings), &SERVER),
            Presence::NotInstalled
        );
        assert_eq!(
            code_presence(Some(&cli), Some(&settings), &SERVER),
            Presence::Absent
        );
        std::fs::write(
            &settings,
            format!(r#"{{"mcpServers": {{"omnimem": {{"type": "http", "url": "{URL}"}}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            code_presence(Some(&cli), Some(&settings), &SERVER),
            Presence::Here
        );
        assert_eq!(
            code_add_args(URL, Some("t")),
            [
                "mcp",
                "add",
                "--transport",
                "http",
                "--scope",
                "user",
                "omnimem",
                URL,
                "--header",
                "Authorization: Bearer t"
            ]
        );
    }

    #[test]
    fn opencode_can_switch_an_existing_entry_to_oauth() {
        let dir = scratch("opencode-oauth");
        let path = dir.join("opencode.json");
        let server = Server {
            oauth: true,
            ..SERVER
        };
        write_opencode(&path, &SERVER).unwrap();
        assert!(matches!(
            opencode_presence(true, std::slice::from_ref(&path), &server),
            Presence::OldToken { .. }
        ));
        write_opencode(&path, &server).unwrap();
        let file = read_json(&path).unwrap().unwrap();
        assert_eq!(file["mcp"]["omnimem"], json!({"type":"remote", "url":URL}));
        assert_eq!(opencode_presence(true, &[path], &server), Presence::Here);
    }

    #[test]
    fn opencode_is_read_from_every_config_file_and_written_to_one() {
        let dir = scratch("opencode");
        let json = dir.join("opencode.json");
        assert_eq!(
            opencode_presence(false, &[], &SERVER),
            Presence::NotInstalled
        );
        assert_eq!(opencode_presence(true, &[], &SERVER), Presence::Absent);

        std::fs::write(
            &json,
            r#"{"$schema": "https://opencode.ai/config.json", "theme": "tokyonight",
                "mcp": {"OmniMem": {"type": "remote", "url": "https://cloudai.example.net/mcp"}}}"#,
        )
        .unwrap();
        assert_eq!(
            opencode_presence(true, std::slice::from_ref(&json), &SERVER),
            Presence::Elsewhere {
                name: "OmniMem".into(),
                target: "https://cloudai.example.net/mcp".into()
            }
        );
        let token_server = Server {
            token: Some("t0k"),
            ..SERVER
        };
        write_opencode(&json, &token_server).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(written["theme"], "tokyonight");
        assert_eq!(written["mcp"]["OmniMem"], opencode_entry(&token_server));
        assert_eq!(
            written["mcp"]["OmniMem"]["headers"]["Authorization"],
            "Bearer t0k"
        );
        assert_eq!(written["mcp"]["OmniMem"]["oauth"], false);
        assert!(backup_path(&json).exists());
        assert_eq!(
            opencode_presence(true, std::slice::from_ref(&json), &SERVER),
            Presence::Here
        );

        // A local entry bridging to this server counts too.
        let config = dir.join("config.json");
        std::fs::write(
            &config,
            format!(r#"{{"mcp": {{"mem": {{"type": "local", "command": ["npx", "-y", "mcp-remote", "{URL}"]}}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            opencode_presence(true, std::slice::from_ref(&config), &SERVER),
            Presence::Here
        );

        // A .jsonc with comments is reported, not rewritten.
        let jsonc = dir.join("opencode.jsonc");
        std::fs::write(&jsonc, "{\n  // mine\n  \"mcp\": {}\n}\n").unwrap();
        assert!(
            matches!(
                opencode_presence(true, &[config.clone(), jsonc.clone()], &SERVER),
                Presence::Here
            ),
            "the entry in config.json is found before the jsonc is read"
        );
        assert!(matches!(
            opencode_presence(true, std::slice::from_ref(&jsonc), &SERVER),
            Presence::Unreadable(_)
        ));
        assert!(write_opencode(&jsonc, &SERVER).is_err());

        // The entry goes where OpenCode writes its own settings, and never
        // in config.json, which OpenCode 2 doesn't read.
        assert_eq!(
            opencode_config_target(&[config.clone(), json.clone()]),
            Some(json.clone())
        );
        assert_ne!(
            opencode_config_target(std::slice::from_ref(&config)),
            Some(config.clone())
        );
        assert_eq!(
            opencode_config_target(&[config.clone(), json, jsonc.clone()]),
            Some(jsonc)
        );
    }

    #[test]
    fn opencode_2s_own_servers_form_is_read_and_kept() {
        let dir = scratch("opencode-2");
        let json = dir.join("opencode.json");
        std::fs::write(
            &json,
            r#"{"mcp": {"timeout": {"startup": 5000}, "servers": {"forgejo": {"type": "local", "command": ["forgejo-mcp"]}}}}"#,
        )
        .unwrap();
        assert_eq!(
            opencode_presence(true, std::slice::from_ref(&json), &SERVER),
            Presence::Absent
        );
        write_opencode(&json, &SERVER).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(
            written["mcp"]["servers"]["omnimem"],
            opencode_entry(&SERVER)
        );
        assert_eq!(
            written["mcp"]["servers"]["forgejo"]["command"][0],
            "forgejo-mcp"
        );
        assert_eq!(written["mcp"]["timeout"]["startup"], 5000);
        assert!(written["mcp"].get("omnimem").is_none());
        assert_eq!(
            opencode_presence(true, std::slice::from_ref(&json), &SERVER),
            Presence::Here
        );
    }

    #[test]
    fn opencode_hooks_are_the_plugin() {
        let dir = scratch("opencode-hooks");
        let path = dir.join("plugins/omnimem.js");
        let source = omnimem_app::opencode::plugin_source(&["/new/omnimem".to_owned()]);
        assert_eq!(
            opencode_hooks_presence(false, Some(&path), &source),
            Presence::NotInstalled
        );
        assert_eq!(
            opencode_hooks_presence(true, Some(&path), &source),
            Presence::Absent
        );
        let old = omnimem_app::opencode::plugin_source(&["/old/omnimem".to_owned()]);
        omnimem_app::opencode::write_plugin(&path, &old).unwrap();
        assert!(matches!(
            opencode_hooks_presence(true, Some(&path), &source),
            Presence::Elsewhere { .. }
        ));
        omnimem_app::opencode::write_plugin(&path, &source).unwrap();
        assert_eq!(
            opencode_hooks_presence(true, Some(&path), &source),
            Presence::Here
        );
        std::fs::write(&path, "export const Mine = async () => ({})").unwrap();
        assert!(matches!(
            opencode_hooks_presence(true, Some(&path), &source),
            Presence::Unreadable(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn the_cli_is_run_with_its_arguments_and_its_complaint_comes_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("cli");
        let log = dir.join("calls");
        let cli = dir.join("claude");
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$2\" = remove ] && [ \"$5\" = Broken ] && {{ echo 'No MCP server named Broken' >&2; exit 1; }}\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();

        write_code(&cli, Some("OmniMem"), URL, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "mcp remove --scope user OmniMem\nmcp add --transport http --scope user omnimem {URL}\n"
            )
        );
        assert_eq!(
            write_code(&cli, Some("Broken"), URL, None),
            Err("No MCP server named Broken".to_owned())
        );
    }

    #[test]
    fn vibe_is_read_and_written_in_its_config_toml() {
        let dir = scratch("vibe");
        let config = dir.join("config.toml");
        assert_eq!(
            vibe_presence(false, Some(&config), &SERVER),
            Presence::NotInstalled
        );
        assert_eq!(
            vibe_presence(true, Some(&config), &SERVER),
            Presence::Absent
        );

        // A 6.x server through mcp-remote is somewhere else.
        std::fs::write(
            &config,
            "[[mcp_servers]]\nname = \"omnimem\"\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"mcp-remote\", \"http://nas:8765/mcp\"]\n",
        )
        .unwrap();
        assert_eq!(
            vibe_presence(true, Some(&config), &SERVER),
            Presence::Elsewhere {
                name: "omnimem".into(),
                target: "http://nas:8765/mcp".into()
            }
        );
        write_vibe(&config, URL, None).unwrap();
        assert_eq!(vibe_presence(true, Some(&config), &SERVER), Presence::Here);

        // Once a token is set, the entry written without it is out of date,
        // and the one written with it isn't.
        let token = |token| Server {
            token: Some(token),
            ..SERVER
        };
        assert_eq!(
            vibe_presence(true, Some(&config), &token("t0k")),
            Presence::OldToken {
                name: "omnimem".into()
            }
        );
        write_vibe(&config, URL, Some("t0k")).unwrap();
        assert_eq!(
            vibe_presence(true, Some(&config), &token("t0k")),
            Presence::Here
        );
        assert!(matches!(
            vibe_presence(true, Some(&config), &token("newer")),
            Presence::OldToken { .. }
        ));
        // A key Vibe reads from the environment can't be judged from here.
        std::fs::write(
            &config,
            format!("[[mcp_servers]]\nname = \"omnimem\"\ntransport = \"http\"\nurl = \"{URL}\"\napi_key_env = \"OMNIMEM_KEY\"\n"),
        )
        .unwrap();
        assert_eq!(
            vibe_presence(true, Some(&config), &token("t0k")),
            Presence::Here
        );

        // Under another name and at localhost, it's still this server.
        std::fs::write(
            &config,
            "[[mcp_servers]]\nname = \"memory\"\ntransport = \"http\"\nurl = \"http://localhost:8765/mcp/\"\n",
        )
        .unwrap();
        assert_eq!(vibe_presence(true, Some(&config), &SERVER), Presence::Here);

        std::fs::write(&config, "mcp_servers = [\n").unwrap();
        assert!(matches!(
            vibe_presence(true, Some(&config), &SERVER),
            Presence::Unreadable(_)
        ));
    }

    #[test]
    fn vibes_hooks_are_reported_against_what_would_be_written() {
        let dir = scratch("vibe-hooks");
        let hooks = dir.join("hooks.toml");
        assert_eq!(
            vibe_hooks_presence(false, Some(&hooks), "/opt/omnimem"),
            Presence::NotInstalled
        );
        assert_eq!(
            vibe_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Absent
        );
        omnimem_app::vibe::write_hooks(&hooks, "/opt/omnimem").unwrap();
        assert_eq!(
            vibe_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Here
        );
        assert!(matches!(
            vibe_hooks_presence(true, Some(&hooks), "/usr/bin/omnimem"),
            Presence::Elsewhere { .. }
        ));
    }

    #[test]
    fn codex_is_read_and_written_in_its_config_toml() {
        let dir = scratch("codex");
        let config = dir.join("config.toml");
        assert_eq!(
            codex_presence(false, Some(&config), &SERVER),
            Presence::NotInstalled
        );
        assert_eq!(
            codex_presence(true, Some(&config), &SERVER),
            Presence::Absent
        );
        // 6.x's guide had Codex reach /sse through supergateway.
        std::fs::write(
            &config,
            "[mcp_servers.omnimem]\ncommand = \"npx\"\nargs = [\"-y\", \"supergateway\", \"--sse\", \"http://nas:8765/sse\"]\n",
        )
        .unwrap();
        assert_eq!(
            codex_presence(true, Some(&config), &SERVER),
            Presence::Elsewhere {
                name: "omnimem".into(),
                target: "http://nas:8765/sse".into()
            }
        );
        write_codex(&config, URL, None).unwrap();
        assert_eq!(codex_presence(true, Some(&config), &SERVER), Presence::Here);

        let token = |token| Server {
            token: Some(token),
            ..SERVER
        };
        assert!(matches!(
            codex_presence(true, Some(&config), &token("t0k")),
            Presence::OldToken { .. }
        ));
        write_codex(&config, URL, Some("t0k")).unwrap();
        assert_eq!(
            codex_presence(true, Some(&config), &token("t0k")),
            Presence::Here
        );
        assert!(matches!(
            codex_presence(true, Some(&config), &token("newer")),
            Presence::OldToken { .. }
        ));

        let hooks = dir.join("hooks.json");
        assert_eq!(
            codex_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Absent
        );
        omnimem_app::codex::write_hooks(&hooks, "/opt/omnimem").unwrap();
        assert_eq!(
            codex_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Here
        );
        assert!(matches!(
            codex_hooks_presence(true, Some(&hooks), "/usr/bin/omnimem"),
            Presence::Elsewhere { .. }
        ));
    }

    #[test]
    fn kiro_is_read_and_written_in_its_mcp_json() {
        let dir = scratch("kiro");
        let config = dir.join("settings/mcp.json");
        assert_eq!(
            kiro_presence(false, Some(&config), &SERVER),
            Presence::NotInstalled
        );
        assert_eq!(
            kiro_presence(true, Some(&config), &SERVER),
            Presence::Absent
        );
        std::fs::create_dir_all(dir.join("settings")).unwrap();
        std::fs::write(
            &config,
            r#"{"mcpServers": {"aws-docs": {"command": "uvx", "args": ["awslabs.aws-documentation-mcp-server"]},
                "OmniMem": {"type": "sse", "url": "http://nas:8765/sse"}}}"#,
        )
        .unwrap();
        assert_eq!(
            kiro_presence(true, Some(&config), &SERVER),
            Presence::Elsewhere {
                name: "OmniMem".into(),
                target: "http://nas:8765/sse".into()
            }
        );
        write_kiro(&config, URL, Some("t0k")).unwrap();
        assert_eq!(kiro_presence(true, Some(&config), &SERVER), Presence::Here);
        let token = |token| Server {
            token: Some(token),
            ..SERVER
        };
        assert_eq!(
            kiro_presence(true, Some(&config), &token("t0k")),
            Presence::Here
        );
        assert_eq!(
            kiro_presence(true, Some(&config), &token("newer")),
            Presence::OldToken {
                name: "OmniMem".into()
            }
        );
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(
            written["mcpServers"]["OmniMem"],
            json!({"type": "http", "url": URL, "headers": {"Authorization": "Bearer t0k"}})
        );
        assert_eq!(written["mcpServers"]["aws-docs"]["command"], "uvx");
        assert!(backup_path(&config).exists());

        let hooks = dir.join("hooks/omnimem.json");
        assert_eq!(
            kiro_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Absent
        );
        omnimem_app::kiro::write_hooks(&hooks, "/opt/omnimem").unwrap();
        assert_eq!(
            kiro_hooks_presence(true, Some(&hooks), "/opt/omnimem"),
            Presence::Here
        );
        assert!(matches!(
            kiro_hooks_presence(true, Some(&hooks), "/usr/bin/omnimem"),
            Presence::Elsewhere { .. }
        ));
    }
}
