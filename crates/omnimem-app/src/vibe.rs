//! OmniMem in Mistral's Vibe CLI: its MCP entry and its hooks.
//!
//! Vibe keeps everything in its home folder, `$VIBE_HOME` or `~/.vibe` on
//! every platform: MCP servers as `[[mcp_servers]]` tables in `config.toml`,
//! hooks as `[[hooks]]` tables in `hooks.toml` (a project's own are in its
//! `.vibe/hooks.toml`, read once the folder is trusted). Hooks are shell
//! commands, like Claude Code's, that read one JSON object on stdin and may
//! print one back, so OmniMem's are `omnimem hook ... --agent vibe`: a
//! `pre_tool` guard that denies a call repeating a dead end, and, from Vibe
//! 3.1.1, a `session_start` hook that hands the session its briefing.
//!
//! Both files are edited with `toml_edit`, so comments and layout survive,
//! after a copy of the file as it was is kept beside it. OmniMem's hooks are
//! the ones named `omnimem-*`; nothing else in the file is touched.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use toml_edit::{ArrayOfTables, InlineTable, Item, Table, TableLike, value};

pub use crate::client_files::{HooksState, McpServer};
use crate::client_files::{authorization_in, read_toml, replace};
pub use crate::shell::hook_base;

/// The name OmniMem's MCP entry goes under.
pub const SERVER_NAME: &str = "omnimem";

/// What every hook OmniMem writes is called, so its own can be told apart.
const HOOK_PREFIX: &str = "omnimem-";

/// One of OmniMem's hooks, as it goes in `hooks.toml`.
pub struct Hook {
    pub name: &'static str,
    /// Vibe's hook type.
    pub kind: &'static str,
    /// Vibe's matcher: tool names for `pre_tool`, the session's source for
    /// `session_start`.
    pub matcher: &'static str,
    /// The `omnimem hook` event it answers.
    pub event: &'static str,
    pub timeout: i64,
    pub description: &'static str,
}

/// The hooks. The guard matches Vibe's tools that change something (its
/// short names: `file_system.edit` is `edit`), and `process_start` because
/// background commands go through it rather than `bash`. Reads are never
/// matched, so they don't start omnimem at all. The briefing runs for a new
/// conversation (`startup`, or `/clear`), not a resumed or forked one, which
/// already has it.
pub const HOOKS: [Hook; 2] = [
    Hook {
        name: "omnimem-briefing",
        kind: "session_start",
        matcher: "re:startup|clear",
        event: "session-start",
        timeout: 15,
        description: "OmniMem: what this project already knows",
    },
    Hook {
        name: "omnimem-guard",
        kind: "pre_tool",
        matcher: "re:edit|write_file|bash|process_start",
        event: "pre-tool-use",
        timeout: 15,
        description: "OmniMem: stop an approach this project already abandoned",
    },
];

/// Vibe's home folder.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("VIBE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".vibe")))
}

/// Vibe's user settings, which hold its MCP servers.
pub fn config_path() -> Option<PathBuf> {
    home().map(|dir| dir.join("config.toml"))
}

/// Where the hooks go: Vibe's home folder, or with `project`, that project's
/// `.vibe` folder.
pub fn hooks_path(project: Option<&Path>) -> Option<PathBuf> {
    let dir = match project {
        Some(project) => project.join(".vibe"),
        None => home()?,
    };
    Some(dir.join("hooks.toml"))
}

/// The `vibe` command: where its installer (`uv tool`) and Homebrew put it,
/// then the PATH. An app started from the Dock or Finder doesn't get the
/// shell's PATH, so the usual places come first.
pub fn find_cli() -> Option<PathBuf> {
    let name = if cfg!(windows) { "vibe.exe" } else { "vibe" };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join(".local/bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether Vibe is here: its command, or the home folder it makes the first
/// time it runs.
pub fn installed() -> bool {
    find_cli().is_some() || home().is_some_and(|dir| dir.is_dir())
}

/// One of OmniMem's hooks' command, after `base`.
pub fn hook_command(base: &str, hook: &Hook) -> String {
    format!("{base} hook {} --agent vibe", hook.event)
}

/// What `hooks.toml` holds of OmniMem's hooks, against what would be written.
pub fn hooks_state(path: &Path, base: &str) -> HooksState {
    let doc = match read_toml(path) {
        Ok(doc) => doc,
        Err(e) => return HooksState::Unreadable(format!("{e:#}")),
    };
    let tables = match doc.get("hooks") {
        None => return HooksState::Missing,
        Some(item) => match item.as_array_of_tables() {
            Some(tables) => tables,
            None => {
                return HooksState::Unreadable(
                    "hooks.toml's hooks aren't [[hooks]] tables".to_owned(),
                );
            }
        },
    };
    let ours: Vec<&Table> = tables
        .iter()
        .filter(|table| hook_name(table).is_some_and(|name| name.starts_with(HOOK_PREFIX)))
        .collect();
    if ours.is_empty() {
        return HooksState::Missing;
    }
    let wanted: Vec<Table> = HOOKS.iter().map(|hook| hook_table(base, hook)).collect();
    let same = ours.len() == wanted.len()
        && wanted.iter().all(|want| {
            ours.iter()
                .find(|have| hook_name(have) == hook_name(want))
                .is_some_and(|have| same_hook(have, want))
        });
    if same {
        HooksState::Current
    } else {
        HooksState::Outdated
    }
}

/// Put OmniMem's hooks in `hooks.toml`, replacing any it wrote before and
/// keeping everything else as it was, with a copy of the file beside it.
pub fn write_hooks(path: &Path, base: &str) -> Result<HooksState> {
    let before = hooks_state(path, base);
    match &before {
        HooksState::Current => return Ok(before),
        HooksState::Unreadable(why) => bail!("couldn't use {}: {why}", path.display()),
        HooksState::Missing | HooksState::Outdated => {}
    }
    let mut doc = read_toml(path)?;
    let tables = doc
        .entry("hooks")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| anyhow!("hooks.toml's hooks aren't [[hooks]] tables"))?;
    tables.retain(|table| !hook_name(table).is_some_and(|name| name.starts_with(HOOK_PREFIX)));
    for hook in &HOOKS {
        tables.push(hook_table(base, hook));
    }
    replace(path, &doc.to_string(), false)?;
    Ok(before)
}

fn hook_name(table: &Table) -> Option<&str> {
    table.get("name").and_then(Item::as_str)
}

fn hook_table(base: &str, hook: &Hook) -> Table {
    let mut table = Table::new();
    table["name"] = value(hook.name);
    table["type"] = value(hook.kind);
    table["match"] = value(hook.matcher);
    table["command"] = value(hook_command(base, hook));
    table["timeout"] = value(hook.timeout);
    table["description"] = value(hook.description);
    table
}

/// Whether two hook tables say the same thing, whatever their layout.
fn same_hook(have: &Table, want: &Table) -> bool {
    let text = |table: &Table, key: &str| table.get(key).and_then(Item::as_str).map(str::to_owned);
    let seconds = |table: &Table| {
        let item = table.get("timeout")?;
        item.as_float()
            .or_else(|| item.as_integer().map(|n| n as f64))
    };
    ["name", "type", "match", "command"]
        .iter()
        .all(|key| text(have, key) == text(want, key))
        && seconds(have) == seconds(want)
        && !have.get("strict").and_then(Item::as_bool).unwrap_or(false)
}

/// The MCP servers in Vibe's `config.toml`: none when the file is missing.
pub fn mcp_servers(path: &Path) -> Result<Vec<McpServer>> {
    let doc = read_toml(path)?;
    let Some(item) = doc.get("mcp_servers") else {
        return Ok(Vec::new());
    };
    let server = |table: &dyn TableLike| {
        let text = |key: &str| table.get(key).and_then(Item::as_str).map(str::to_owned);
        let auth = table.get("auth").and_then(Item::as_table_like);
        // A static header, at the top or in `auth`, is what OmniMem writes;
        // a key from the environment or a sign-in is something else.
        let authorization = authorization_in(table.get("headers"))
            .or_else(|| authorization_in(auth.and_then(|auth| auth.get("headers"))));
        let other_auth = table.contains_key("api_key_env")
            || auth.is_some_and(|auth| auth.get("type").and_then(Item::as_str) != Some("static"));
        McpServer {
            name: text("name").unwrap_or_default(),
            url: text("url"),
            command: text("command"),
            args: table
                .get("args")
                .and_then(Item::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(|a| a.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            authorization,
            other_auth,
        }
    };
    let servers = if let Some(tables) = item.as_array_of_tables() {
        tables.iter().map(|table| server(table)).collect()
    } else if let Some(array) = item.as_array() {
        array
            .iter()
            .filter_map(|v| v.as_inline_table())
            .map(|table| server(table))
            .collect()
    } else {
        bail!("config.toml's mcp_servers isn't a list of servers");
    };
    Ok(servers)
}

/// Add this server to Vibe's `config.toml`, or point its `omnimem` entry
/// here (keeping its name and its place), with the token as a header when
/// one is set. Everything else stays as it was, with a copy beside it.
pub fn write_mcp_server(path: &Path, mcp_url: &str, token: Option<&str>) -> Result<()> {
    let mut doc = read_toml(path)?;
    // Vibe writes `mcp_servers = []` until a server is added, and a person
    // may write the list inline: either becomes [[mcp_servers]] tables,
    // holding the same servers, so there's a table to add this one as.
    if let Some(array) = doc.get("mcp_servers").and_then(Item::as_array) {
        let mut tables = ArrayOfTables::new();
        for server in array.iter() {
            let server = server.as_inline_table().ok_or_else(|| {
                anyhow!("config.toml's mcp_servers holds something that isn't a server")
            })?;
            tables.push(server.clone().into_table());
        }
        doc.remove("mcp_servers");
        doc.insert("mcp_servers", Item::ArrayOfTables(tables));
    }
    let tables = doc
        .entry("mcp_servers")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| {
            anyhow!("config.toml's mcp_servers isn't written as [[mcp_servers]] tables")
        })?;
    let existing = tables.iter_mut().find(|table| {
        table
            .get("name")
            .and_then(Item::as_str)
            .is_some_and(|name| name.eq_ignore_ascii_case(SERVER_NAME))
    });
    let table = match existing {
        Some(table) => table,
        None => {
            let mut table = Table::new();
            table["name"] = value(SERVER_NAME);
            tables.push(table);
            tables
                .iter_mut()
                .last()
                .ok_or_else(|| anyhow!("the new entry went missing"))?
        }
    };
    // Whatever the entry said about reaching another server goes, so
    // nothing left over from it contradicts what's written now.
    for key in [
        "command",
        "args",
        "env",
        "headers",
        "api_key_env",
        "api_key_header",
        "api_key_format",
        "auth",
    ] {
        table.remove(key);
    }
    table["transport"] = value("streamable-http");
    table["url"] = value(mcp_url);
    if let Some(token) = token {
        let mut headers = InlineTable::new();
        headers.insert("Authorization", format!("Bearer {token}").into());
        let mut auth = Table::new();
        auth["type"] = value("static");
        auth["headers"] = value(headers);
        table.insert("auth", Item::Table(auth));
    }
    // With a token in it, the file is its owner's alone.
    replace(path, &doc.to_string(), token.is_some()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omnimem-vibe-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_hooks_run_this_program_with_its_database() {
        let base = hook_base(
            Path::new("/opt/OmniMem/omnimem"),
            Some(Path::new("/d/x.db")),
        );
        assert_eq!(base, "/opt/OmniMem/omnimem --db /d/x.db");
        assert_eq!(
            hook_command(&base, &HOOKS[1]),
            "/opt/OmniMem/omnimem --db /d/x.db hook pre-tool-use --agent vibe"
        );
        if !cfg!(windows) {
            assert_eq!(
                hook_base(Path::new("/Users/a b/omnimem"), None),
                "'/Users/a b/omnimem'"
            );
            assert_eq!(crate::shell::shell_word("it's"), r"'it'\''s'");
        }
    }

    #[test]
    fn hooks_are_added_once_updated_in_place_and_others_kept() {
        let dir = scratch("hooks");
        let path = hooks_path(Some(&dir)).unwrap();
        assert_eq!(path, dir.join(".vibe/hooks.toml"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# my hooks\n[[hooks]]\nname = \"lint\"\ntype = \"post_agent\"\ncommand = \"make lint\"\n",
        )
        .unwrap();

        assert_eq!(hooks_state(&path, "/old/omnimem"), HooksState::Missing);
        assert_eq!(
            write_hooks(&path, "/old/omnimem").unwrap(),
            HooksState::Missing
        );
        assert_eq!(hooks_state(&path, "/old/omnimem"), HooksState::Current);
        assert_eq!(hooks_state(&path, "/new/omnimem"), HooksState::Outdated);
        assert_eq!(
            write_hooks(&path, "/new/omnimem").unwrap(),
            HooksState::Outdated
        );
        assert_eq!(
            write_hooks(&path, "/new/omnimem").unwrap(),
            HooksState::Current
        );

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my hooks\n"), "{text}");
        assert!(text.contains("command = \"make lint\""));
        assert_eq!(text.matches("name = \"omnimem-guard\"").count(), 1);
        assert!(
            text.contains(
                "command = \"/new/omnimem hook pre-tool-use --agent vibe\"\ntimeout = 15"
            )
        );
        assert!(text.contains("match = \"re:edit|write_file|bash|process_start\""));
        assert!(text.contains("type = \"session_start\""));
        assert!(dir.join(".vibe/hooks.toml.omnimem-backup").is_file());

        // One of ours gone, or made strict, is no longer current.
        let doc = text.replace("timeout = 15\n", "timeout = 15.0\n");
        std::fs::write(&path, &doc).unwrap();
        assert_eq!(hooks_state(&path, "/new/omnimem"), HooksState::Current);
        std::fs::write(
            &path,
            doc.replacen("timeout = 15.0\n", "timeout = 15.0\nstrict = true\n", 1),
        )
        .unwrap();
        assert_eq!(hooks_state(&path, "/new/omnimem"), HooksState::Outdated);

        std::fs::write(&path, "hooks = 3\n").unwrap();
        assert!(matches!(
            hooks_state(&path, "/new/omnimem"),
            HooksState::Unreadable(_)
        ));
        assert!(write_hooks(&path, "/new/omnimem").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hooks = 3\n");
        std::fs::write(&path, "[[hooks]\n").unwrap();
        assert!(matches!(
            hooks_state(&path, "/new/omnimem"),
            HooksState::Unreadable(_)
        ));
    }

    #[test]
    fn the_mcp_entry_is_added_or_pointed_here_and_the_rest_kept() {
        let dir = scratch("mcp");
        let path = dir.join("config.toml");
        assert_eq!(mcp_servers(&path).unwrap(), []);
        std::fs::write(
            &path,
            "active_model = \"devstral\" # mine\n\n[[mcp_servers]]\nname = \"fetch\"\ntransport = \"stdio\"\ncommand = \"uvx\"\nargs = [\"mcp-server-fetch\"]\n\n[[mcp_servers]]\nname = \"OmniMem\"\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"mcp-remote\", \"http://old:8765/mcp\"]\n",
        )
        .unwrap();
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].name, "OmniMem");
        assert_eq!(servers[1].args, ["mcp-remote", "http://old:8765/mcp"]);

        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", Some("t0k")).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("active_model = \"devstral\" # mine\n"),
            "{text}"
        );
        assert!(text.contains("command = \"uvx\""));
        assert!(!text.contains("npx"), "{text}");
        assert!(text.contains("name = \"OmniMem\""));
        assert!(text.contains("transport = \"streamable-http\""));
        assert!(
            text.contains("[mcp_servers.auth]\ntype = \"static\""),
            "{text}"
        );
        assert!(text.contains("Authorization = \"Bearer t0k\""));
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].url.as_deref(), Some("http://127.0.0.1:8765/mcp"));
        assert_eq!(servers[1].command, None);
        assert!(dir.join("config.toml.omnimem-backup").is_file());

        // Without a token the old one goes, and a new file gets one entry.
        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("t0k"));
        let fresh = dir.join("fresh/config.toml");
        write_mcp_server(&fresh, "http://127.0.0.1:8765/mcp", None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&fresh).unwrap(),
            "[[mcp_servers]]\nname = \"omnimem\"\ntransport = \"streamable-http\"\nurl = \"http://127.0.0.1:8765/mcp\"\n"
        );

        // An inline list is read, and written back as tables with this
        // server added and the others kept.
        std::fs::write(
            &path,
            "active_model = \"devstral\"\nmcp_servers = [{ name = \"x\", transport = \"http\", url = \"http://x/mcp\", headers = { A = \"b\" } }]\ntheme = \"dark\"\n",
        )
        .unwrap();
        assert_eq!(
            mcp_servers(&path).unwrap()[0].url.as_deref(),
            Some("http://x/mcp")
        );
        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let servers = mcp_servers(&path).unwrap();
        assert_eq!(servers.len(), 2, "{text}");
        assert_eq!(servers[0].url.as_deref(), Some("http://x/mcp"));
        assert_eq!(servers[1].url.as_deref(), Some("http://127.0.0.1:8765/mcp"));
        assert!(text.contains("[[mcp_servers]]"), "{text}");
        assert!(text.contains("theme = \"dark\""), "{text}");
        let doc: toml_edit::DocumentMut = text.parse().unwrap();
        assert_eq!(doc["mcp_servers"][0]["headers"]["A"].as_str(), Some("b"));
        assert_eq!(doc["theme"].as_str(), Some("dark"));

        // Vibe's own empty list, as it writes a fresh config.toml.
        std::fs::write(&path, "active_model = \"devstral\"\nmcp_servers = []\n").unwrap();
        write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "active_model = \"devstral\"\n\n[[mcp_servers]]\nname = \"omnimem\"\ntransport = \"streamable-http\"\nurl = \"http://127.0.0.1:8765/mcp\"\n"
        );

        // Anything else in the list is left alone.
        std::fs::write(&path, "mcp_servers = [\"x\"]\n").unwrap();
        assert!(write_mcp_server(&path, "http://127.0.0.1:8765/mcp", None).is_err());
    }

    #[test]
    fn vibe_home_moves_its_folder_and_everything_kept_in_it() {
        let dir = scratch("home");
        {
            let _env = crate::TestEnv::set(&[("VIBE_HOME", Some(dir.as_os_str()))]);
            assert_eq!(home(), Some(dir.clone()));
            assert_eq!(config_path(), Some(dir.join("config.toml")));
            assert_eq!(hooks_path(None), Some(dir.join("hooks.toml")));
            assert!(installed(), "the folder Vibe makes is there");
        }
        // Set to nothing is not set: the folder in the home folder.
        let _env = crate::TestEnv::set(&[("VIBE_HOME", Some("".as_ref()))]);
        let Some(home) = home() else {
            panic!("no home folder")
        };
        assert!(home.ends_with(".vibe"), "{}", home.display());
        assert_eq!(hooks_path(None), Some(home.join("hooks.toml")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_command_is_found_on_the_path_and_means_vibe_is_here() {
        let dir = scratch("cli");
        let name = if cfg!(windows) { "vibe.exe" } else { "vibe" };
        std::fs::write(dir.join(name), "").unwrap();
        let nowhere = dir.join("no-such-folder");
        let _env = crate::TestEnv::set(&[
            ("PATH", Some(dir.as_os_str())),
            ("VIBE_HOME", Some(nowhere.as_os_str())),
        ]);
        // Wherever it found one (this machine may have its own), it is a
        // file called vibe, and that alone makes Vibe installed.
        let cli = find_cli().expect("the command on the PATH");
        assert!(cli.is_file(), "{}", cli.display());
        assert_eq!(cli.file_name().unwrap(), name);
        assert!(installed());
        drop(_env);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_that_are_not_what_vibe_reads_are_left_alone() {
        let dir = scratch("odd");
        let hooks = dir.join("hooks.toml");
        for odd in ["hooks = 3\n", "[hooks]\nname = \"x\"\n", "[[hooks"] {
            std::fs::write(&hooks, odd).unwrap();
            assert!(
                matches!(hooks_state(&hooks, "omnimem"), HooksState::Unreadable(_)),
                "{odd}"
            );
            assert!(write_hooks(&hooks, "omnimem").is_err(), "{odd}");
            assert_eq!(std::fs::read_to_string(&hooks).unwrap(), odd);
        }

        let config = dir.join("config.toml");
        for odd in [
            "mcp_servers = 3\n",
            "mcp_servers = [1, 2]\n",
            "[mcp_servers]\nname = \"omnimem\"\n",
        ] {
            std::fs::write(&config, odd).unwrap();
            assert!(
                write_mcp_server(&config, "http://127.0.0.1:8765/mcp", None).is_err(),
                "{odd}"
            );
            assert_eq!(std::fs::read_to_string(&config).unwrap(), odd);
        }
        std::fs::write(&config, "mcp_servers = 3\n").unwrap();
        assert_eq!(
            mcp_servers(&config).unwrap_err().to_string(),
            "config.toml's mcp_servers isn't a list of servers"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
