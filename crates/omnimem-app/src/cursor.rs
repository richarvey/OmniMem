//! OmniMem's hook in Cursor: the end of a session, for daydream.
//!
//! Cursor reads hooks from `hooks.json`, in `~/.cursor` for every project or
//! in a project's own `.cursor` (which is also what its cloud agents read):
//! `{"version": 1, "hooks": {"<event>": [{"command": "...", "timeout": N}]}}`,
//! as its documentation gives it. OmniMem adds one, on `stop`, which Cursor
//! runs when the agent finishes a turn's work, with the session's
//! `conversation_id`, `workspace_roots` and `transcript_path` on stdin.
//!
//! The hook does no reading itself. It puts the transcript's path on
//! OmniMem's queue and returns, and the running app reads the log from
//! there, after waiting for the file to stop growing: Cursor can fire `stop`
//! before it has finished writing the transcript. Nothing is queued unless
//! `DAYDREAM=hooks`, and `transcript_path` is null when transcripts are
//! switched off in Cursor, in which case there is nothing to read.
//!
//! The hook answers nothing, so it never asks Cursor to carry on (`stop`
//! may return a `followup_message`, and OmniMem's never does).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

pub use crate::client_files::HooksState;
use crate::client_files::replace;
pub use crate::shell::hook_base;

/// One of OmniMem's hooks in Cursor.
pub struct Hook {
    /// Cursor's name for the event.
    pub event: &'static str,
    /// What follows `omnimem hook`.
    pub arguments: &'static str,
    /// Seconds Cursor waits for it.
    pub timeout: u64,
}

pub const HOOKS: [Hook; 1] = [Hook {
    event: "stop",
    arguments: "session-end --agent cursor",
    timeout: 10,
}];

/// Cursor's folder: `~/.cursor` on every platform.
pub fn home() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".cursor"))
}

/// The hooks file: Cursor's own, or a project's.
pub fn hooks_path(project: Option<&Path>) -> Option<PathBuf> {
    match project {
        Some(project) => Some(project.join(".cursor").join("hooks.json")),
        None => home().map(|home| home.join("hooks.json")),
    }
}

/// Whether Cursor has been used on this machine: its folder is there.
pub fn installed() -> bool {
    home().is_some_and(|home| home.is_dir())
}

pub fn hook_command(base: &str, hook: &Hook) -> String {
    format!("{base} hook {}", hook.arguments)
}

/// Whether a handler is one of OmniMem's, whoever wrote it.
fn is_ours(handler: &Value) -> bool {
    handler
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| command.contains("omnimem") && command.contains(" hook"))
}

fn handler(base: &str, hook: &Hook) -> Value {
    json!({ "command": hook_command(base, hook), "timeout": hook.timeout })
}

/// The file as JSON: an empty object when it's missing or empty.
fn read_json(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| anyhow!("hooks.json isn't valid JSON ({e})"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("couldn't read {}", path.display())),
    }
}

/// The `hooks` object of a hooks file, if it has one, refused if it isn't
/// the shape Cursor reads.
fn events_of(config: &Value) -> Result<Option<&Map<String, Value>>> {
    let object = config
        .as_object()
        .ok_or_else(|| anyhow!("hooks.json isn't a JSON object"))?;
    match object.get("hooks") {
        None => Ok(None),
        Some(Value::Object(events)) => {
            if let Some((event, _)) = events.iter().find(|(_, handlers)| !handlers.is_array()) {
                bail!("hooks.{event} in hooks.json isn't a list");
            }
            Ok(Some(events))
        }
        Some(_) => bail!("\"hooks\" in hooks.json isn't a JSON object"),
    }
}

/// What `hooks.json` holds of OmniMem's hooks, against what would be written.
pub fn hooks_state(path: &Path, base: &str) -> HooksState {
    let config = match read_json(path) {
        Ok(config) => config,
        Err(e) => return HooksState::Unreadable(format!("{e:#}")),
    };
    let events = match events_of(&config) {
        Ok(Some(events)) => events,
        Ok(None) => return HooksState::Missing,
        Err(e) => return HooksState::Unreadable(format!("{e:#}")),
    };
    let ours: Vec<(&String, &Value)> = events
        .iter()
        .flat_map(|(event, handlers)| {
            handlers
                .as_array()
                .into_iter()
                .flatten()
                .map(move |h| (event, h))
        })
        .filter(|(_, handler)| is_ours(handler))
        .collect();
    if ours.is_empty() {
        return HooksState::Missing;
    }
    let current = ours.len() == HOOKS.len()
        && HOOKS.iter().all(|hook| {
            let want = handler(base, hook);
            ours.iter().any(|(event, have)| {
                *event == hook.event
                    && have.get("command") == want.get("command")
                    && have.get("timeout").and_then(Value::as_u64) == Some(hook.timeout)
            })
        });
    if current {
        HooksState::Current
    } else {
        HooksState::Outdated
    }
}

/// Put OmniMem's hook in `hooks.json`, taking out any of OmniMem's it held
/// before and keeping everything else as it was, with a copy beside it.
pub fn write_hooks(path: &Path, base: &str) -> Result<HooksState> {
    let before = hooks_state(path, base);
    match &before {
        HooksState::Current => return Ok(before),
        HooksState::Unreadable(why) => bail!("couldn't use {}: {why}", path.display()),
        HooksState::Missing | HooksState::Outdated => {}
    }
    let mut config = read_json(path)?;
    let object = config
        .as_object_mut()
        .ok_or_else(|| anyhow!("hooks.json isn't a JSON object"))?;
    // Cursor wants a version; one already there is the person's to keep.
    object.entry("version").or_insert_with(|| json!(1));
    let events = object
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("\"hooks\" in hooks.json isn't a JSON object"))?;
    // An event goes only if taking ours out is what emptied it.
    let mut emptied = Vec::new();
    for (event, handlers) in events.iter_mut() {
        let Some(handlers) = handlers.as_array_mut() else {
            continue;
        };
        let had = handlers.len();
        handlers.retain(|handler| !is_ours(handler));
        if had > 0 && handlers.is_empty() {
            emptied.push(event.clone());
        }
    }
    events.retain(|event, _| !emptied.contains(event));
    for hook in &HOOKS {
        events
            .entry(hook.event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow!("hooks.{} in hooks.json isn't a list", hook.event))?
            .push(handler(base, hook));
    }
    let text = serde_json::to_string_pretty(&config)? + "\n";
    replace(path, &text, false)?;
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("omnimem-cursor-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_hook_is_added_beside_what_is_there_and_only_once() {
        let dir = scratch("add");
        let path = dir.join("hooks.json");
        std::fs::write(
            &path,
            r#"{"version": 1, "hooks": {"afterFileEdit": [{"command": "./hooks/format.sh"}], "stop": [{"command": "./audit.sh", "loop_limit": 10}]}}"#,
        )
        .unwrap();
        let base = "/usr/bin/omnimem";
        assert_eq!(hooks_state(&path, base), HooksState::Missing);
        write_hooks(&path, base).unwrap();
        assert_eq!(hooks_state(&path, base), HooksState::Current);
        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["version"], 1);
        assert_eq!(
            config["hooks"]["afterFileEdit"][0]["command"],
            "./hooks/format.sh"
        );
        let stop = config["hooks"]["stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "the person's own stop hook stays");
        assert_eq!(stop[0]["loop_limit"], 10);
        assert_eq!(
            stop[1]["command"],
            "/usr/bin/omnimem hook session-end --agent cursor"
        );
        assert_eq!(stop[1]["timeout"], 10);
        // Again changes nothing.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(write_hooks(&path, base).unwrap(), HooksState::Current);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_made_and_an_old_hook_replaced() {
        let dir = scratch("new");
        let path = dir.join(".cursor").join("hooks.json");
        write_hooks(&path, "/old/omnimem").unwrap();
        assert_eq!(
            hooks_state(&path, "/new/omnimem --db /x.db"),
            HooksState::Outdated
        );
        write_hooks(&path, "/new/omnimem --db /x.db").unwrap();
        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["version"], 1);
        let stop = config["hooks"]["stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(
            stop[0]["command"],
            "/new/omnimem --db /x.db hook session-end --agent cursor"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_what_cursor_reads_is_left_alone() {
        let dir = scratch("bad");
        let path = dir.join("hooks.json");
        for bad in [
            "[1, 2]",
            "{\"hooks\": []}",
            "{\"hooks\": {\"stop\": {}}}",
            "not json",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(
                matches!(hooks_state(&path, "omnimem"), HooksState::Unreadable(_)),
                "{bad}"
            );
            assert!(write_hooks(&path, "omnimem").is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_persons_own_hooks_are_in_cursors_folder() {
        // Read where it is, never written: this is the real home folder.
        let Some(home) = home() else {
            panic!("no home folder")
        };
        assert!(home.ends_with(".cursor"), "{}", home.display());
        assert_eq!(hooks_path(None), Some(home.join("hooks.json")));
        // Cursor has been used here exactly when its folder is there.
        assert_eq!(installed(), home.is_dir());
    }

    #[test]
    fn a_hooks_file_that_cannot_be_read_is_not_written_over() {
        let dir = scratch("unreadable");
        // A folder where the file should be.
        let path = dir.join("hooks.json");
        std::fs::create_dir_all(&path).unwrap();
        let HooksState::Unreadable(why) = hooks_state(&path, "omnimem") else {
            panic!("a folder is not a hooks file")
        };
        assert!(why.starts_with("couldn't read "), "{why}");
        assert!(write_hooks(&path, "omnimem").is_err());
        assert!(path.is_dir());

        // An empty file is a file with no hooks yet.
        let empty = dir.join("empty.json");
        std::fs::write(&empty, "\n").unwrap();
        assert_eq!(hooks_state(&empty, "omnimem"), HooksState::Missing);
        write_hooks(&empty, "omnimem").unwrap();
        assert_eq!(hooks_state(&empty, "omnimem"), HooksState::Current);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
