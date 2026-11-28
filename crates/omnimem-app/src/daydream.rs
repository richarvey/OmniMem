//! What the tray needs to switch daydream's reading on for a client: whether
//! the client's hook that reports a session ending is in place, and Claude
//! Code's own setting for how long it keeps sessions.
//!
//! Claude Code's settings are `settings.json` in its folder. Never
//! `~/.claude.json`: running sessions rewrite that one constantly.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use omnimem_engine::logs::{
    CLAUDE_CODE_KEEPS_DAYS, claude_code_cleanup_days, claude_code_settings_path,
};
use omnimem_transcripts::Env;
use serde_json::Value;

/// How long the tray offers to have Claude Code keep sessions: a year.
pub const KEEP_DAYS: u64 = 365;

/// Claude Code's settings file on this machine.
pub fn claude_settings_path() -> Option<PathBuf> {
    claude_code_settings_path(&Env::from_process())
}

/// Whether a settings file has OmniMem's SessionEnd hook, which is what
/// hands a finished session's log over: any SessionEnd command that runs
/// `hook session-end`, whichever omnimem it names.
pub fn claude_session_end_hook(settings: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(settings) else {
        return false;
    };
    let Ok(settings) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    settings["hooks"]["SessionEnd"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
        .filter_map(|hook| hook["command"].as_str())
        .any(|command| command.contains("omnimem") && command.contains("hook session-end"))
}

/// How many days of sessions Claude Code keeps, as its settings stand.
pub fn claude_keeps_days(settings: &Path) -> u64 {
    claude_code_cleanup_days(settings).unwrap_or(CLAUDE_CODE_KEEPS_DAYS)
}

/// Have Claude Code keep sessions for `days`, when it keeps them for fewer
/// now: `cleanupPeriodDays` in its settings, everything else as it was, with
/// a copy of the file beside it (whose path is returned). `None`, changing
/// nothing, when it already keeps them that long. A file that isn't a JSON
/// object is left alone and is an error.
pub fn raise_claude_keeps_days(settings: &Path, days: u64) -> Result<Option<PathBuf>> {
    let mut document = match std::fs::read_to_string(settings) {
        Ok(text) if text.trim().is_empty() => Value::Object(serde_json::Map::new()),
        Ok(text) => serde_json::from_str::<Value>(&text)
            .with_context(|| format!("{} isn't valid JSON", settings.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(serde_json::Map::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", settings.display())),
    };
    let Some(object) = document.as_object_mut() else {
        bail!("{} isn't a JSON object", settings.display());
    };
    match object.get("cleanupPeriodDays") {
        None => {}
        Some(value) => match value.as_u64() {
            Some(now) if now >= days => return Ok(None),
            Some(_) => {}
            // Something Claude Code wouldn't read as a number of days:
            // not ours to overwrite.
            None => bail!(
                "cleanupPeriodDays in {} isn't a number of days",
                settings.display()
            ),
        },
    }
    object.insert("cleanupPeriodDays".to_owned(), Value::from(days));
    let text = serde_json::to_string_pretty(&document)? + "\n";
    let backup = crate::client_files::replace(settings, &text, false)?;
    // A new file has nothing to keep a copy of; the caller is still told
    // something changed.
    Ok(Some(backup.unwrap_or_else(|| settings.to_owned())))
}

/// Why the Flatpak can't do this, said once for every caller.
pub fn refuse_in_flatpak() -> Result<()> {
    if std::env::var_os("FLATPAK_ID").is_some_and(|id| !id.is_empty()) {
        return Err(anyhow!(
            "the Flatpak can only read Claude Code's folder, so it can't change its settings"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("omnimem-daydream-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_session_end_hook_is_recognised_whichever_omnimem_it_names() {
        let dir = scratch("hook");
        let path = dir.join("settings.json");
        assert!(!claude_session_end_hook(&path), "no file");
        std::fs::write(
            &path,
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "omnimem hook session-start"}]}],
                "SessionEnd": [{"hooks": [{"type": "command", "command": "notify-send done"}]}]}}"#,
        )
        .unwrap();
        assert!(
            !claude_session_end_hook(&path),
            "someone else's SessionEnd hook"
        );
        std::fs::write(
            &path,
            r#"{"hooks": {"SessionEnd": [{"hooks": [{"type": "command", "command": "notify-send done"}]},
                {"hooks": [{"type": "command", "command": "'/opt/OmniMem/omnimem' --db '/x/omnimem.db' hook session-end", "timeout": 30}]}]}}"#,
        )
        .unwrap();
        assert!(claude_session_end_hook(&path));
        std::fs::write(&path, "[1, 2").unwrap();
        assert!(!claude_session_end_hook(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_is_only_ever_raised_and_everything_else_is_kept() {
        let dir = scratch("keep");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            "{\n  \"model\": \"opus\",\n  \"permissions\": {\"allow\": [\"Bash(ls:*)\"]},\n  \"cleanupPeriodDays\": 30\n}\n",
        )
        .unwrap();
        assert_eq!(claude_keeps_days(&path), 30);
        let backup = raise_claude_keeps_days(&path, KEEP_DAYS).unwrap().unwrap();
        assert_eq!(claude_keeps_days(&path), 365);
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["model"], "opus");
        assert_eq!(after["permissions"]["allow"][0], "Bash(ls:*)");
        // The keys stay in the order they were in.
        let keys: Vec<&String> = after.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["model", "permissions", "cleanupPeriodDays"]);
        // The copy is the file as it was.
        assert!(
            std::fs::read_to_string(&backup)
                .unwrap()
                .contains("\"cleanupPeriodDays\": 30")
        );

        // Already long enough, or longer: nothing is written.
        assert!(raise_claude_keeps_days(&path, KEEP_DAYS).unwrap().is_none());
        std::fs::write(&path, r#"{"cleanupPeriodDays": 9999}"#).unwrap();
        assert!(raise_claude_keeps_days(&path, KEEP_DAYS).unwrap().is_none());
        assert_eq!(claude_keeps_days(&path), 9999);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_settings_file_that_is_not_what_it_should_be_is_left_alone() {
        let dir = scratch("odd");
        let path = dir.join("settings.json");
        for odd in [
            "[1, 2, 3]",
            "{\"cleanupPeriodDays\": \"forever\"}",
            "{ not json",
        ] {
            std::fs::write(&path, odd).unwrap();
            assert!(raise_claude_keeps_days(&path, KEEP_DAYS).is_err(), "{odd}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), odd);
        }
        // No file yet: one is made, holding only this.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(claude_keeps_days(&path), 30, "Claude Code's default");
        assert!(raise_claude_keeps_days(&path, KEEP_DAYS).unwrap().is_some());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"cleanupPeriodDays\": 365\n}\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_codes_settings_are_the_file_in_its_folder() {
        let dir = scratch("where");
        {
            let _env = crate::TestEnv::set(&[("CLAUDE_CONFIG_DIR", Some(dir.as_os_str()))]);
            assert_eq!(claude_settings_path(), Some(dir.join("settings.json")));
        }
        let _env = crate::TestEnv::set(&[("CLAUDE_CONFIG_DIR", None)]);
        let Some(path) = claude_settings_path() else {
            panic!("no home folder")
        };
        // Never `~/.claude.json`, which running sessions rewrite.
        assert!(
            path.ends_with(".claude/settings.json"),
            "{}",
            path.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_settings_path_that_is_not_a_file_is_an_error() {
        let dir = scratch("folder");
        // A folder where the file should be.
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&path).unwrap();
        let error = raise_claude_keeps_days(&path, KEEP_DAYS).unwrap_err();
        assert!(error.to_string().starts_with("reading "), "{error}");
        assert!(path.is_dir());
        assert!(!claude_session_end_hook(&path));
        assert_eq!(claude_keeps_days(&path), 30, "Claude Code's default");

        // An empty file is settings with nothing set yet.
        let empty = dir.join("empty.json");
        std::fs::write(&empty, "\n").unwrap();
        assert!(
            raise_claude_keeps_days(&empty, KEEP_DAYS)
                .unwrap()
                .is_some()
        );
        assert_eq!(claude_keeps_days(&empty), 365);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_flatpak_is_told_why_it_cannot_change_claude_codes_settings() {
        {
            let _env =
                crate::TestEnv::set(&[("FLATPAK_ID", Some("com.squarecows.OmniMem".as_ref()))]);
            assert_eq!(
                refuse_in_flatpak().unwrap_err().to_string(),
                "the Flatpak can only read Claude Code's folder, so it can't change its settings"
            );
        }
        {
            let _env = crate::TestEnv::set(&[("FLATPAK_ID", Some("".as_ref()))]);
            assert!(refuse_in_flatpak().is_ok());
        }
        let _env = crate::TestEnv::set(&[("FLATPAK_ID", None)]);
        assert!(refuse_in_flatpak().is_ok());
    }
}
