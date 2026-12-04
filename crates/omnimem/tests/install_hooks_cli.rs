//! `omnimem install-hooks`, run against a scratch home folder: what it says
//! it will do, what it writes, and what it leaves alone.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use omnimem_app::client_files::HooksState;
use omnimem_app::shell::hook_base;
use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-cli-install-hooks-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["home", "project", "bin"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    /// The home folder the command is given.
    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    /// The folder the command runs in, which `--project` writes to.
    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn db(&self) -> PathBuf {
        self.0.join("omnimem.db")
    }

    /// What the hooks other than Claude Code's start with, for `db`.
    fn base(&self, db: &Path) -> String {
        hook_base(&program(), Some(db))
    }

    /// `omnimem --db <db> install-hooks <args>`, at home in the scratch
    /// folder and with nothing of the real one's in reach.
    fn install_for(&self, db: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.0.join("empty.env"))
            .env("HOME", self.home())
            // An omnimem of the person's own on the PATH is not this one.
            .env("PATH", self.0.join("bin"))
            .current_dir(self.project());
        for name in [
            "OMNIMEM_DB",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "VIBE_HOME",
            "HERMES_HOME",
            "LOCALAPPDATA",
            "FLATPAK_ID",
        ] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command
            .arg("--db")
            .arg(db)
            .arg("install-hooks")
            .args(args)
            .output()
            .unwrap()
    }

    fn install(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.install_for(&self.db(), args, env)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The program the hooks run: the binary under test, as it names itself.
fn program() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_omnimem"))
        .canonicalize()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn done(output: &Output) -> String {
    assert!(output.status.success(), "{}", stderr(output));
    stdout(output)
}

/// The command failed, and this is why.
fn refused(output: &Output) -> String {
    assert!(!output.status.success(), "{}", stdout(output));
    stderr(output)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn json_of(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

fn backup_of(path: &Path) -> PathBuf {
    omnimem_app::client_files::backup_path(path)
}

/// The same folder, however the two paths spell it (macOS's temporary
/// folder is behind a symlink, and a program is told the far side of it).
fn same_file(shown: &str, path: &Path) -> bool {
    Path::new(shown).canonicalize().ok() == path.canonicalize().ok()
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

#[test]
fn claude_codes_hooks_are_shown_then_written_then_found() {
    let scratch = Scratch::new("claude");
    let settings = scratch.home().join(".claude/settings.json");

    let dry = done(&scratch.install(&["--dry-run"], &[]));
    assert_eq!(first_line(&dry), settings.to_str().unwrap());
    for event in ["SessionStart", "PreToolUse", "SessionEnd"] {
        assert!(
            dry.lines()
                .any(|line| line.starts_with("  would add") && line.contains(event)),
            "{dry}"
        );
    }
    assert!(dry.ends_with("Nothing written (--dry-run).\n"), "{dry}");
    assert!(
        !scratch.home().join(".claude").exists(),
        "a dry run wrote something"
    );

    let wrote = done(&scratch.install(&[], &[]));
    assert_eq!(wrote.matches("  added ").count(), 3, "{wrote}");
    assert!(
        wrote.ends_with(
            "Claude Code uses them from its next session. See docs/claude-code-hook.md.\n"
        ),
        "{wrote}"
    );
    assert!(
        !wrote.contains("The file as it was"),
        "there was no file to keep a copy of: {wrote}"
    );
    let text = read(&settings);
    assert!(text.ends_with("}\n"), "{text}");
    let written = json_of(&settings);
    let program = program();
    let db = scratch.db();
    for (event, ends, timeout) in [
        ("SessionStart", " hook session-start", 15),
        ("PreToolUse", " hook", 15),
        ("SessionEnd", " hook session-end", 30),
    ] {
        let groups = written["hooks"][event].as_array().unwrap();
        assert_eq!(groups.len(), 1, "{event}");
        let hook = &groups[0]["hooks"][0];
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["timeout"], timeout, "{event}");
        let command = hook["command"].as_str().unwrap();
        assert!(command.ends_with(ends), "{command}");
        // By its full path, since it isn't what the PATH finds, and with the
        // database it was installed for.
        assert!(command.contains(program.to_str().unwrap()), "{command}");
        assert!(
            command.contains(&format!(" --db {}", db.display()))
                || command.contains(&format!(" --db \"{}\"", db.display())),
            "{command}"
        );
        assert!(wrote.contains(command), "{wrote}");
    }
    assert_eq!(
        written["hooks"]["PreToolUse"][0]["matcher"],
        "Edit|MultiEdit|Write|NotebookEdit|Bash"
    );
    assert_eq!(written["hooks"]["SessionStart"][0].get("matcher"), None);

    for args in [&[][..], &["--dry-run"]] {
        let again = done(&scratch.install(args, &[]));
        assert_eq!(again.matches("  present ").count(), 3, "{again}");
        assert!(
            again.ends_with("Every hook is already there; nothing changed.\n"),
            "{again}"
        );
    }
    assert_eq!(read(&settings), text);
    assert!(!backup_of(&settings).exists(), "nothing changed, no copy");
}

#[test]
fn claude_codes_other_settings_and_hooks_are_kept_with_a_copy() {
    let scratch = Scratch::new("claude-kept");
    let settings = scratch.home().join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let before = json!({
        "model": "opus",
        "hooks": {
            "PreToolUse": [
                { "matcher": "Bash", "hooks": [{ "type": "command", "command": "lint.sh" }] },
                { "hooks": [{ "type": "command", "command": "/opt/omnimem/omnimem --db /x.db hook" }] }
            ],
            "Stop": [{ "hooks": [{ "type": "command", "command": "notify.sh" }] }]
        }
    })
    .to_string();
    std::fs::write(&settings, &before).unwrap();

    let dry = done(&scratch.install(&["--dry-run"], &[]));
    assert!(
        dry.contains("  present   PreToolUse    /opt/omnimem/omnimem --db /x.db hook\n"),
        "{dry}"
    );
    assert_eq!(dry.matches("  would add ").count(), 2, "{dry}");
    assert_eq!(read(&settings), before, "a dry run changed the file");
    assert!(!backup_of(&settings).exists());

    let wrote = done(&scratch.install(&[], &[]));
    assert_eq!(wrote.matches("  added ").count(), 2, "{wrote}");
    let backup = backup_of(&settings);
    assert!(
        wrote.contains(&format!("The file as it was is in {}\n", backup.display())),
        "{wrote}"
    );
    assert_eq!(read(&backup), before);
    let written = json_of(&settings);
    assert_eq!(written["model"], "opus");
    assert_eq!(
        written["hooks"]["Stop"][0]["hooks"][0]["command"],
        "notify.sh"
    );
    let guards = written["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(guards.len(), 2, "the guard already there is the guard");
    assert_eq!(guards[0]["hooks"][0]["command"], "lint.sh");
    for event in ["SessionStart", "SessionEnd"] {
        assert_eq!(written["hooks"][event].as_array().unwrap().len(), 1);
    }
}

#[test]
fn claude_codes_hooks_for_a_project_go_in_its_own_folder() {
    let scratch = Scratch::new("claude-project");
    let shown = done(&scratch.install(&["--project"], &[]));
    let settings = scratch.project().join(".claude/settings.json");
    assert!(same_file(first_line(&shown), &settings), "{shown}");
    assert_eq!(
        json_of(&settings)["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["SessionStart", "PreToolUse", "SessionEnd"]
    );
    assert!(!scratch.home().join(".claude").exists());
}

#[test]
fn a_settings_file_that_cant_be_merged_is_left_as_it_was() {
    let scratch = Scratch::new("claude-refused");
    let settings = scratch.home().join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    for (content, why) in [
        ("{ \"model\": ", "isn't valid JSON, so it was left alone"),
        ("[]", "the settings file isn't a JSON object"),
        (
            r#"{"hooks": []}"#,
            "\"hooks\" in the settings file isn't a JSON object",
        ),
        (
            r#"{"hooks": {"SessionStart": {}}}"#,
            "hooks.SessionStart in the settings file isn't a list",
        ),
    ] {
        std::fs::write(&settings, content).unwrap();
        for args in [&[][..], &["--dry-run"]] {
            let said = refused(&scratch.install(args, &[]));
            assert!(said.contains(why), "{content}: {said}");
        }
        assert_eq!(read(&settings), content);
        assert!(!backup_of(&settings).exists(), "{content}");
    }

    // A file with nothing in it yet is a settings file with nothing in it.
    std::fs::write(&settings, " \n").unwrap();
    let wrote = done(&scratch.install(&[], &[]));
    assert_eq!(wrote.matches("  added ").count(), 3, "{wrote}");
    assert_eq!(json_of(&settings)["hooks"].as_object().unwrap().len(), 3);

    // And something that can't be read at all is said so.
    std::fs::remove_file(&settings).unwrap();
    std::fs::create_dir(&settings).unwrap();
    let said = refused(&scratch.install(&[], &[]));
    assert!(
        said.contains(&format!("reading {}", settings.display())),
        "{said}"
    );
}

/// The hooks are only any use if the command they hold runs: found by name
/// when that is what the PATH finds, with a path a shell reads back whole.
#[cfg(unix)]
#[test]
fn the_hooks_written_run_this_program_by_name_when_the_path_finds_it() {
    use std::io::Write;
    use std::process::Stdio;

    let scratch = Scratch::new("claude-path");
    let bin = scratch.0.join("bin");
    std::os::unix::fs::symlink(program(), bin.join("omnimem")).unwrap();
    let db = scratch.0.join("my data").join("omnimem.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();

    done(&scratch.install_for(&db, &[], &[]));
    let written = json_of(&scratch.home().join(".claude/settings.json"));
    let command = |event: &str| {
        written["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let base = format!("omnimem --db \"{}\"", db.display());
    assert_eq!(
        command("SessionStart"),
        format!("{base} hook session-start")
    );
    assert_eq!(command("PreToolUse"), format!("{base} hook"));
    assert_eq!(command("SessionEnd"), format!("{base} hook session-end"));

    // A store with one dead end on project `alpha`, and the guard as Claude
    // Code would start it.
    let store = omnimem_store::Store::open(&db).unwrap();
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
    store.upsert("mem:episodic:01A", &fields, None).unwrap();
    drop(store);
    let mut guard = Command::new("/bin/sh")
        .arg("-c")
        .arg(command("PreToolUse"))
        .env("PATH", &bin)
        .env("HOME", scratch.home())
        .env("OMNIMEM_ENV_FILE", scratch.0.join("empty.env"))
        .env_remove("OMNIMEM_DB")
        .env_remove("OMNIMEM_PROJECT")
        .env_remove("GRAVEYARD_SCOPE")
        .current_dir(scratch.project())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({
        "tool_name": "Bash",
        "cwd": "/home/me/alpha",
        "tool_input": {"command": "cargo add kestrel-rs"},
    });
    guard
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let answered = guard.wait_with_output().unwrap();
    assert!(answered.status.success(), "{}", stderr(&answered));
    let answer: Value = serde_json::from_slice(&answered.stdout).unwrap();
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn opencodes_plugin_is_added_updated_and_never_takes_anothers_place() {
    use omnimem_app::opencode::{PluginState, hook_command, plugin_source, plugin_state};

    let scratch = Scratch::new("opencode");
    let config = scratch.0.join("xdg");
    let env = [("XDG_CONFIG_HOME", config.to_str().unwrap())];
    let plugin = config.join("opencode/plugins/omnimem.js");
    let source = |db: &Path| plugin_source(&hook_command(&program(), Some(db)));

    let dry = done(&scratch.install(&["--opencode", "--dry-run"], &env));
    assert_eq!(
        dry,
        format!(
            "{}\n  would add the OmniMem plugin\nNothing written (--dry-run).\n",
            plugin.display()
        )
    );
    assert!(!config.exists(), "a dry run wrote something");

    let wrote = done(&scratch.install(&["--opencode"], &env));
    assert!(wrote.contains("  added the OmniMem plugin\n"), "{wrote}");
    assert!(wrote.contains("See guides/opencode.md."), "{wrote}");
    let text = read(&plugin);
    assert!(text.starts_with("// OmniMem for OpenCode"), "{text}");
    assert!(!text.contains("__OMNIMEM_COMMAND__"));
    assert_eq!(text, source(&scratch.db()));
    let command = serde_json::to_string(&[
        program().to_str().unwrap(),
        "--db",
        scratch.db().to_str().unwrap(),
    ])
    .unwrap();
    assert!(text.contains(&command), "the plugin runs {command}");

    let again = done(&scratch.install(&["--opencode"], &env));
    assert!(
        again.ends_with("The OmniMem plugin is already there; nothing changed.\n"),
        "{again}"
    );
    assert!(!backup_of(&plugin).exists());

    // Installed again for another database, it is OmniMem's own to replace.
    let other = scratch.0.join("other.db");
    let dry = done(&scratch.install_for(&other, &["--opencode", "--dry-run"], &env));
    assert!(dry.contains("  would update the OmniMem plugin\n"), "{dry}");
    assert_eq!(read(&plugin), text);
    let wrote = done(&scratch.install_for(&other, &["--opencode"], &env));
    assert!(wrote.contains("  updated the OmniMem plugin\n"), "{wrote}");
    assert_eq!(plugin_state(&plugin, &source(&other)), PluginState::Current);
    assert_eq!(read(&backup_of(&plugin)), text);

    // Somebody else's file of the same name is not.
    let theirs = "export default { id: \"mine\" }\n";
    std::fs::write(&plugin, theirs).unwrap();
    for args in [&["--opencode"][..], &["--opencode", "--dry-run"]] {
        let said = refused(&scratch.install(args, &env));
        assert!(
            said.contains("isn't OmniMem's plugin, so it was left alone"),
            "{said}"
        );
    }
    assert_eq!(read(&plugin), theirs);

    std::fs::remove_file(&plugin).unwrap();
    std::fs::create_dir(&plugin).unwrap();
    let said = refused(&scratch.install(&["--opencode"], &env));
    assert!(
        said.contains(&format!("couldn't read {}", plugin.display())),
        "{said}"
    );
}

#[test]
fn opencodes_plugin_goes_in_the_home_folders_config_or_the_projects() {
    let scratch = Scratch::new("opencode-where");
    let global = scratch.home().join(".config/opencode/plugins/omnimem.js");
    let shown = done(&scratch.install(&["--opencode"], &[]));
    assert_eq!(first_line(&shown), global.to_str().unwrap());
    assert!(read(&global).starts_with("// OmniMem for OpenCode"));

    let local = scratch.project().join(".opencode/plugins/omnimem.js");
    let shown = done(&scratch.install(&["--opencode", "--project"], &[]));
    assert!(same_file(first_line(&shown), &local), "{shown}");
    assert_eq!(read(&local), read(&global));
}

#[test]
fn vibes_hooks_go_in_hooks_toml_beside_the_persons_own() {
    use omnimem_app::vibe::hooks_state;

    let scratch = Scratch::new("vibe");
    let vibe = scratch.0.join("vibe-home");
    std::fs::create_dir_all(&vibe).unwrap();
    let env = [("VIBE_HOME", vibe.to_str().unwrap())];
    let hooks = vibe.join("hooks.toml");
    let before = "# My own hooks.\n[[hooks]]\nname = \"lint\"\ntype = \"post_tool\"\ncommand = \"lint.sh\"\n";
    std::fs::write(&hooks, before).unwrap();
    let base = scratch.base(&scratch.db());

    let dry = done(&scratch.install(&["--vibe", "--dry-run"], &env));
    assert_eq!(first_line(&dry), hooks.to_str().unwrap());
    assert!(
        dry.contains(&format!(
            "  would add    session_start  {base} hook session-start --agent vibe\n"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!(
            "  would add    pre_tool       {base} hook pre-tool-use --agent vibe\n"
        )),
        "{dry}"
    );
    assert!(dry.ends_with("Nothing written (--dry-run).\n"), "{dry}");
    assert_eq!(read(&hooks), before);
    assert!(!backup_of(&hooks).exists());

    let wrote = done(&scratch.install(&["--vibe"], &env));
    assert_eq!(wrote.matches("  added ").count(), 2, "{wrote}");
    assert!(
        wrote.contains("Vibe uses them from its next session"),
        "{wrote}"
    );
    assert!(!wrote.contains("once this folder is trusted"), "{wrote}");
    let text = read(&hooks);
    assert!(
        text.starts_with(before),
        "the person's hooks moved:\n{text}"
    );
    assert!(
        text.contains("match = \"re:edit|write_file|bash|process_start\""),
        "{text}"
    );
    assert_eq!(text.matches("name = \"omnimem-").count(), 2, "{text}");
    assert_eq!(hooks_state(&hooks, &base), HooksState::Current);
    assert_eq!(read(&backup_of(&hooks)), before);

    let again = done(&scratch.install(&["--vibe"], &env));
    assert!(
        again.ends_with("OmniMem's hooks are already there; nothing changed.\n"),
        "{again}"
    );
    assert_eq!(read(&hooks), text);

    // For another database they are replaced, not added to.
    let other = scratch.0.join("other.db");
    let dry = done(&scratch.install_for(&other, &["--vibe", "--dry-run"], &env));
    assert_eq!(dry.matches("  would update ").count(), 2, "{dry}");
    assert_eq!(read(&hooks), text);
    let wrote = done(&scratch.install_for(&other, &["--vibe"], &env));
    assert_eq!(wrote.matches("  updated ").count(), 2, "{wrote}");
    let updated = read(&hooks);
    assert_eq!(updated.matches("name = \"omnimem-").count(), 2, "{updated}");
    assert!(updated.contains("name = \"lint\""), "{updated}");
    assert_eq!(
        hooks_state(&hooks, &scratch.base(&other)),
        HooksState::Current
    );

    // A file that isn't TOML is nobody's to rewrite.
    let broken = "[[hooks\nname = ";
    std::fs::write(&hooks, broken).unwrap();
    let said = refused(&scratch.install(&["--vibe"], &env));
    assert!(
        said.contains(&format!("couldn't use {}", hooks.display()))
            && said.contains("isn't valid TOML"),
        "{said}"
    );
    assert_eq!(read(&hooks), broken);
}

#[test]
fn vibes_hooks_go_in_the_home_folder_or_the_projects() {
    let scratch = Scratch::new("vibe-where");
    let global = scratch.home().join(".vibe/hooks.toml");
    let shown = done(&scratch.install(&["--vibe"], &[]));
    assert_eq!(first_line(&shown), global.to_str().unwrap());
    assert!(read(&global).contains("name = \"omnimem-guard\""));

    let local = scratch.project().join(".vibe/hooks.toml");
    let shown = done(&scratch.install(&["--vibe", "--project"], &[]));
    assert!(same_file(first_line(&shown), &local), "{shown}");
    assert!(
        shown.contains("Vibe reads them once this folder is trusted.\n"),
        "{shown}"
    );
    assert_eq!(read(&local), read(&global));
}

#[test]
fn codexs_hooks_go_in_hooks_json_beside_the_persons_own() {
    use omnimem_app::codex::hooks_state;

    let scratch = Scratch::new("codex");
    let codex = scratch.0.join("codex-home");
    std::fs::create_dir_all(&codex).unwrap();
    let env = [("CODEX_HOME", codex.to_str().unwrap())];
    let hooks = codex.join("hooks.json");
    let before = json!({"hooks": {"PreToolUse": [
        {"matcher": "^Bash$", "hooks": [{"type": "command", "command": "audit.sh"}]},
    ]}})
    .to_string();
    std::fs::write(&hooks, &before).unwrap();
    let base = scratch.base(&scratch.db());

    let dry = done(&scratch.install(&["--codex", "--dry-run"], &env));
    assert_eq!(first_line(&dry), hooks.to_str().unwrap());
    assert!(
        dry.contains(&format!(
            "  would add    SessionStart  {base} hook session-start\n"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!("  would add    PreToolUse    {base} hook\n")),
        "{dry}"
    );
    assert!(dry.ends_with("Nothing written (--dry-run).\n"), "{dry}");
    assert_eq!(read(&hooks), before);

    let wrote = done(&scratch.install(&["--codex"], &env));
    assert_eq!(wrote.matches("  added ").count(), 2, "{wrote}");
    assert!(
        wrote.contains("Codex asks you to review and trust them"),
        "{wrote}"
    );
    assert!(!wrote.contains("once this project is trusted"), "{wrote}");
    let written = json_of(&hooks);
    let guards = written["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(guards.len(), 2);
    assert_eq!(guards[0]["hooks"][0]["command"], "audit.sh");
    assert_eq!(guards[1]["matcher"], "^(Bash|apply_patch)$");
    assert_eq!(
        guards[1]["hooks"][0],
        json!({"type": "command", "command": format!("{base} hook"), "timeout": 15})
    );
    assert_eq!(
        written["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        format!("{base} hook session-start")
    );
    assert_eq!(hooks_state(&hooks, &base), HooksState::Current);
    assert_eq!(read(&backup_of(&hooks)), before);

    let again = done(&scratch.install(&["--codex", "--dry-run"], &env));
    assert!(
        again.ends_with("OmniMem's hooks are already there; nothing changed.\n"),
        "{again}"
    );

    let other = scratch.0.join("other.db");
    let dry = done(&scratch.install_for(&other, &["--codex", "--dry-run"], &env));
    assert_eq!(dry.matches("  would update ").count(), 2, "{dry}");
    let wrote = done(&scratch.install_for(&other, &["--codex"], &env));
    assert_eq!(wrote.matches("  updated ").count(), 2, "{wrote}");
    let updated = json_of(&hooks);
    assert_eq!(updated["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
    assert_eq!(
        updated["hooks"]["SessionStart"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        hooks_state(&hooks, &scratch.base(&other)),
        HooksState::Current
    );

    let broken = r#"{"hooks": []}"#;
    std::fs::write(&hooks, broken).unwrap();
    let said = refused(&scratch.install(&["--codex"], &env));
    assert!(
        said.contains(&format!("couldn't use {}", hooks.display()))
            && said.contains("isn't a JSON object"),
        "{said}"
    );
    assert_eq!(read(&hooks), broken);
}

#[test]
fn codexs_hooks_go_in_the_home_folder_or_the_projects() {
    let scratch = Scratch::new("codex-where");
    let global = scratch.home().join(".codex/hooks.json");
    let shown = done(&scratch.install(&["--codex"], &[]));
    assert_eq!(first_line(&shown), global.to_str().unwrap());
    assert!(json_of(&global)["hooks"]["PreToolUse"].is_array());

    let local = scratch.project().join(".codex/hooks.json");
    let shown = done(&scratch.install(&["--codex", "--project"], &[]));
    assert!(same_file(first_line(&shown), &local), "{shown}");
    assert!(
        shown.contains("Codex reads them once this project is trusted.\n"),
        "{shown}"
    );
    assert_eq!(json_of(&local), json_of(&global));
}

#[test]
fn kiros_hooks_are_a_file_of_their_own() {
    use omnimem_app::kiro::hooks_document;

    let scratch = Scratch::new("kiro");
    let hooks = scratch.home().join(".kiro/hooks/omnimem.json");
    let base = scratch.base(&scratch.db());

    let dry = done(&scratch.install(&["--kiro", "--dry-run"], &[]));
    assert_eq!(first_line(&dry), hooks.to_str().unwrap());
    assert!(
        dry.contains(&format!(
            "  would add    SessionStart  {base} hook session-start --agent kiro\n"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!(
            "  would add    PreToolUse    {base} hook pre-tool-use --agent kiro\n"
        )),
        "{dry}"
    );
    assert!(!scratch.home().join(".kiro").exists());

    let wrote = done(&scratch.install(&["--kiro"], &[]));
    assert_eq!(wrote.matches("  added ").count(), 2, "{wrote}");
    assert!(wrote.contains("See guides/kiro.md."), "{wrote}");
    let written = json_of(&hooks);
    assert_eq!(written, hooks_document(&base));
    assert_eq!(written["version"], "v1");
    let guard = &written["hooks"][1];
    assert_eq!(guard["name"], "omnimem-guard");
    assert_eq!(guard["trigger"], "PreToolUse");
    assert_eq!(guard.get("matcher"), None, "the guard sees every tool call");
    assert_eq!(
        guard["action"],
        json!({"type": "command", "command": format!("{base} hook pre-tool-use --agent kiro")})
    );

    let again = done(&scratch.install(&["--kiro"], &[]));
    assert!(
        again.ends_with("OmniMem's hooks are already there; nothing changed.\n"),
        "{again}"
    );

    // Edited, or from another version: it is OmniMem's file, rewritten whole.
    let edited = "{\"version\": \"v1\", \"hooks\": [";
    std::fs::write(&hooks, edited).unwrap();
    let dry = done(&scratch.install(&["--kiro", "--dry-run"], &[]));
    assert_eq!(dry.matches("  would update ").count(), 2, "{dry}");
    assert_eq!(read(&hooks), edited);
    let wrote = done(&scratch.install(&["--kiro"], &[]));
    assert_eq!(wrote.matches("  updated ").count(), 2, "{wrote}");
    assert_eq!(json_of(&hooks), hooks_document(&base));
    assert_eq!(read(&backup_of(&hooks)), edited);

    // The IDE reads a workspace's own.
    let local = scratch.project().join(".kiro/hooks/omnimem.json");
    let shown = done(&scratch.install(&["--kiro", "--project"], &[]));
    assert!(same_file(first_line(&shown), &local), "{shown}");
    assert_eq!(json_of(&local), hooks_document(&base));

    std::fs::remove_file(&hooks).unwrap();
    std::fs::create_dir(&hooks).unwrap();
    let said = refused(&scratch.install(&["--kiro"], &[]));
    assert!(
        said.contains(&format!("couldn't use {}", hooks.display())),
        "{said}"
    );
}

#[test]
fn hermes_hooks_go_into_its_settings_beside_whatever_is_there() {
    use omnimem_app::hermes::{HOOKS, hooks_state, hooks_yaml, plugin_state};

    let scratch = Scratch::new("hermes");
    let config = scratch.home().join(".hermes/config.yaml");
    let base = scratch.base(&scratch.db());

    let dry = done(&scratch.install(&["--hermes", "--dry-run"], &[]));
    assert_eq!(first_line(&dry), config.to_str().unwrap());
    for (event, hook) in [
        ("pre_tool_call      ", "pre-tool-use"),
        ("pre_llm_call       ", "session-start"),
        ("on_session_finalize", "session-end"),
    ] {
        assert!(
            dry.contains(&format!(
                "  would add    {event} {base} hook {hook} --agent hermes\n"
            )),
            "{dry}"
        );
    }
    let plugin = scratch.home().join(".hermes/plugins/omnimem");
    assert!(
        dry.contains(&format!(
            "  would add    memory provider     {}\n",
            plugin.display()
        )),
        "{dry}"
    );
    assert!(!scratch.home().join(".hermes").exists());

    // With nothing there, the file is OmniMem's hooks and nothing else, and
    // the memory provider is a folder beside it that chooses nothing.
    let wrote = done(&scratch.install(&["--hermes"], &[]));
    assert_eq!(
        wrote.matches("  added ").count(),
        HOOKS.len() + 1,
        "{wrote}"
    );
    assert!(wrote.contains("approve each hook"), "{wrote}");
    assert!(
        wrote.contains(
            "To make OmniMem Hermes's memory, run `hermes memory setup` and choose omnimem.\n"
        ),
        "{wrote}"
    );
    assert!(wrote.contains("See guides/hermes.md."), "{wrote}");
    assert_eq!(read(&config), hooks_yaml(&base));
    assert_eq!(plugin_state(&plugin), HooksState::Current);
    assert!(read(&plugin.join("__init__.py")).contains("class OmniMemProvider"));
    // Approving a hook is the person's to do, in Hermes.
    assert!(
        !scratch
            .home()
            .join(".hermes/shell-hooks-allowlist.json")
            .exists()
    );

    let again = done(&scratch.install(&["--hermes"], &[]));
    assert!(
        again.ends_with(
            "OmniMem's hooks and its memory provider are already there; nothing changed.\n"
        ),
        "{again}"
    );

    // A person's own settings, comments and hooks stay where they are, and
    // hooks written for another database are replaced, not added to. The
    // memory they chose is theirs to change.
    let theirs = "# mine\nmemory:\n  provider: honcho\nmodel:\n  default: some/model\nhooks:\n  pre_tool_call:\n    - \
                  matcher: \"terminal\"\n      command: \"~/.hermes/agent-hooks/mine.sh\"\n";
    std::fs::write(&config, theirs).unwrap();
    let other = scratch.0.join("other.db");
    done(&scratch.install_for(&other, &["--hermes"], &[]));
    assert_eq!(
        hooks_state(&config, &scratch.base(&other)),
        HooksState::Current
    );
    let dry = done(&scratch.install(&["--hermes", "--dry-run"], &[]));
    assert_eq!(dry.matches("  would update ").count(), HOOKS.len(), "{dry}");
    let wrote = done(&scratch.install(&["--hermes"], &[]));
    assert_eq!(wrote.matches("  updated ").count(), HOOKS.len(), "{wrote}");
    assert!(wrote.contains("  present      memory provider"), "{wrote}");
    assert!(wrote.contains("(it is honcho now)"), "{wrote}");
    let text = read(&config);
    assert!(text.contains("provider: honcho"), "{text}");
    assert!(text.starts_with(theirs), "{text}");
    assert_eq!(
        text.matches("--agent hermes").count(),
        HOOKS.len(),
        "{text}"
    );
    assert!(!text.contains("other.db"), "{text}");
    assert_eq!(hooks_state(&config, &base), HooksState::Current);
    assert!(read(&backup_of(&config)).contains("other.db"));

    // $HERMES_HOME moves the folder, as it moves Hermes's.
    let moved = scratch.0.join("elsewhere");
    let shown = done(&scratch.install(&["--hermes"], &[("HERMES_HOME", moved.to_str().unwrap())]));
    assert_eq!(
        first_line(&shown),
        moved.join("config.yaml").to_str().unwrap()
    );
    assert_eq!(read(&moved.join("config.yaml")), hooks_yaml(&base));

    // Settings this can't follow are left alone, with the lines to add.
    // The memory provider is written all the same, since it doesn't depend
    // on the hooks.
    let flow = "hooks: {pre_tool_call: [{command: \"x.sh\"}]}\n";
    std::fs::write(&config, flow).unwrap();
    let plugin = scratch.home().join(".hermes/plugins/omnimem");
    std::fs::remove_dir_all(&plugin).unwrap();
    let out = scratch.install(&["--hermes"], &[]);
    let said = refused(&out);
    assert!(said.contains("Add this to it by hand"), "{said}");
    assert!(said.contains("hook session-end --agent hermes"), "{said}");
    assert_eq!(read(&config), flow);
    assert_eq!(plugin_state(&plugin), HooksState::Current);
    assert!(
        stdout(&out).contains("The memory provider is in place"),
        "{}",
        stdout(&out)
    );

    // A plugin folder that can't be read is named as what couldn't be used.
    std::fs::remove_dir_all(&plugin).unwrap();
    std::fs::create_dir_all(plugin.join("__init__.py")).unwrap();
    let said = refused(&scratch.install(&["--hermes"], &[]));
    assert!(
        said.contains(&format!("couldn't use {}", plugin.display())),
        "{said}"
    );
    std::fs::remove_dir_all(&plugin).unwrap();

    // And Hermes has no settings of a project's own.
    let said = refused(&scratch.install(&["--hermes", "--project"], &[]));
    assert!(said.contains("cannot be used with"), "{said}");
}

#[test]
fn cursors_stop_hook_is_kept_up_beside_the_persons_own() {
    use omnimem_app::cursor::hooks_state;

    let scratch = Scratch::new("cursor");
    let hooks = scratch.project().join(".cursor/hooks.json");
    std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    let before = json!({"version": 1, "hooks": {"stop": [{"command": "./audit.sh"}]}}).to_string();
    std::fs::write(&hooks, &before).unwrap();
    let base = scratch.base(&scratch.db());

    let dry = done(&scratch.install(&["--cursor", "--project", "--dry-run"], &[]));
    assert!(same_file(first_line(&dry), &hooks), "{dry}");
    assert!(
        dry.contains(&format!(
            "  would add    stop          {base} hook session-end --agent cursor\n"
        )),
        "{dry}"
    );
    assert_eq!(read(&hooks), before);

    let wrote = done(&scratch.install(&["--cursor", "--project"], &[]));
    assert!(wrote.contains("  added "), "{wrote}");
    assert!(wrote.contains("only when DAYDREAM=hooks is set"), "{wrote}");
    let written = json_of(&hooks);
    assert_eq!(
        written["hooks"]["stop"],
        json!([
            {"command": "./audit.sh"},
            {"command": format!("{base} hook session-end --agent cursor"), "timeout": 10},
        ])
    );
    assert_eq!(read(&backup_of(&hooks)), before);
    assert!(!scratch.home().join(".cursor").exists());

    let other = scratch.0.join("other.db");
    let dry = done(&scratch.install_for(&other, &["--cursor", "--project", "--dry-run"], &[]));
    assert!(dry.contains("  would update "), "{dry}");
    let wrote = done(&scratch.install_for(&other, &["--cursor", "--project"], &[]));
    assert!(wrote.contains("  updated "), "{wrote}");
    assert_eq!(
        json_of(&hooks)["hooks"]["stop"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        hooks_state(&hooks, &scratch.base(&other)),
        HooksState::Current
    );

    let broken = "{ \"version\": ";
    std::fs::write(&hooks, broken).unwrap();
    let said = refused(&scratch.install(&["--cursor", "--project"], &[]));
    assert!(
        said.contains("couldn't use") && said.contains("isn't valid JSON"),
        "{said}"
    );
    assert_eq!(read(&hooks), broken);
}

#[test]
fn inside_the_flatpak_nothing_is_written_and_each_client_is_told_why() {
    let scratch = Scratch::new("flatpak");
    let flatpak = [("FLATPAK_ID", "com.squarecows.OmniMem")];
    for (args, why) in [
        (
            &[][..],
            "can't reach Claude Code's settings. Add the hooks by hand",
        ),
        (&["--opencode"], "can't reach OpenCode's config folder"),
        (
            &["--vibe"],
            "Vibe outside it can't run the Flatpak's omnimem",
        ),
        (
            &["--codex"],
            "Codex outside it can't run the Flatpak's omnimem",
        ),
        (
            &["--kiro"],
            "Kiro outside it can't run the Flatpak's omnimem",
        ),
        (&["--cursor"], "can't write Cursor's hooks"),
    ] {
        for extra in [&[][..], &["--project"], &["--dry-run"]] {
            let args = [args, extra].concat();
            let said = refused(&scratch.install(&args, &flatpak));
            assert!(said.contains(why), "{args:?}: {said}");
        }
    }
    for folder in [scratch.home(), scratch.project()] {
        assert_eq!(
            std::fs::read_dir(&folder).unwrap().count(),
            0,
            "something was written in {}",
            folder.display()
        );
    }
    // An empty FLATPAK_ID is no sandbox.
    let dry = done(&scratch.install(&["--dry-run"], &[("FLATPAK_ID", "")]));
    assert!(dry.ends_with("Nothing written (--dry-run).\n"), "{dry}");
}
