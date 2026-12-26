//! `omnimem hook`, run as an agent runs it: a payload on stdin, the answer
//! on stdout or in the exit code, and a real database file behind it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use omnimem_store::{Fields, Store};
use serde_json::{Value, json};

/// Planted in a transcript; in pieces so the repository's own secret scan
/// passes this file. Made up; never live.
const PLANTED: &str = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("omnimem-cli-hook-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("omnimem.db")
    }

    /// A database that exists and holds nothing.
    fn with_db(self) -> Self {
        drop(Store::open(self.db()).unwrap());
        self
    }

    /// A database with one dead end ("kestrel-rs") recorded on project
    /// `alpha`, and where that project stands.
    fn with_dead_end(self) -> Self {
        let store = Store::open(self.db()).unwrap();
        let now = omnimem_engine::pyfmt::now_str();
        let fields = |pairs: &[(&str, &str)]| -> Fields {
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
        drop(store);
        self
    }

    fn command(&self, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.0.join("empty.env"))
            .env("HOME", &self.0)
            .env("HF_HUB_OFFLINE", "1")
            .current_dir(&self.0);
        for name in [
            "OMNIMEM_DB",
            "OMNIMEM_PROJECT",
            "OMNIMEM_LOG",
            "DAYDREAM",
            "DAYDREAM_SOURCES",
            "GRAVEYARD_SCOPE",
            "SCRUB_RULES_FILE",
            "SCRUB_PII",
            "CLAUDE_CONFIG_DIR",
            "ANTHROPIC_API_KEY",
            "MISTRAL_API_KEY",
            "MCP_AUTH_TOKEN",
        ] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    /// Run a hook with `stdin` as its payload.
    fn hook_raw(&self, args: &[&str], stdin: &[u8], env: &[(&str, &str)], cwd: &Path) -> Output {
        let mut child = self
            .command(env)
            .current_dir(cwd)
            .arg("--db")
            .arg(self.db())
            .arg("hook")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that has already decided (no store to read, say) may exit
        // before reading its input, and then the write meets a closed pipe.
        // That is the hook's business, not a failure: its output is what is
        // checked.
        if let Err(error) = child.stdin.take().unwrap().write_all(stdin)
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            panic!("writing the hook's input: {error}");
        }
        child.wait_with_output().unwrap()
    }

    fn hook(&self, args: &[&str], payload: &Value, env: &[(&str, &str)]) -> Output {
        self.hook_raw(args, payload.to_string().as_bytes(), env, &self.0)
    }

    /// A Claude Code transcript of a session that changed a file and said
    /// so, with a credential in what it said.
    fn transcript_of_work(&self) -> PathBuf {
        let path = self.0.join("work.jsonl");
        let lines = [
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "text", "text": "rotate the deploy token"},
            ]}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "name": "Edit", "input": {"file_path": "/w/scripts/deploy.sh"}},
            ]}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "text", "text": format!("Set the token to {PLANTED} in the deploy script.")},
            ]}}),
        ];
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&path, text.join("\n")).unwrap();
        path
    }

    fn memories(&self) -> Vec<Fields> {
        let store = Store::open(self.db()).unwrap();
        store
            .scan_prefix("mem:episodic:")
            .unwrap()
            .iter()
            .map(|key| store.get(key).unwrap().unwrap())
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A hook that let the call through: nothing printed, and a clean exit.
fn assert_silent(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what}: {} {}",
        output.status,
        stderr(output)
    );
    assert_eq!(stdout(output), "", "{what}");
}

fn bash(command: &str, cwd: &str) -> Value {
    json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s1",
        "cwd": cwd,
        "tool_name": "Bash",
        "tool_input": {"command": command},
    })
}

#[test]
fn a_call_that_repeats_a_dead_end_is_refused_in_each_agents_terms() {
    let scratch = Scratch::new("deny").with_dead_end();

    // Claude Code, and Codex and OpenCode's plugin, which speak as it does.
    let out = scratch.hook(&[], &bash("cargo add kestrel-rs", "/home/me/alpha"), &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let decision = &answer["hookSpecificOutput"];
    assert_eq!(decision["hookEventName"], "PreToolUse");
    assert_eq!(decision["permissionDecision"], "deny");
    let reason = decision["permissionDecisionReason"].as_str().unwrap();
    assert!(
        reason.starts_with(
            "Stopped by project memory: this approach was already tried on this project"
        ),
        "{reason}"
    );
    assert!(
        reason.contains("kestrel-rs") && reason.contains("global governor"),
        "{reason}"
    );

    // Naming the event changes nothing: it is the default.
    let named = scratch.hook(
        &["pre-tool-use", "--agent", "claude-code"],
        &json!({
            "tool_name": "apply_patch",
            "cwd": "/home/me/alpha",
            "tool_input": {"command": "*** Begin Patch\n+kestrel-rs = \"1\"\n*** End Patch"},
        }),
        &[],
    );
    let answer: Value = serde_json::from_slice(&named.stdout).unwrap();
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");

    // Vibe reads `decision` and hands `reason` to the model.
    let vibe = scratch.hook(
        &["pre-tool-use", "--agent", "vibe"],
        &json!({
            "hook_event_name": "pre_tool",
            "cwd": "/home/me/alpha",
            "tool_name": "file_system.write_file",
            "tool_input": {"path": "/a.rs", "content": "use kestrel_rs::Governor;"},
        }),
        &[],
    );
    assert!(vibe.status.success(), "{}", stderr(&vibe));
    let answer: Value = serde_json::from_slice(&vibe.stdout).unwrap();
    assert_eq!(answer["decision"], "deny");
    assert!(
        answer["reason"].as_str().unwrap().contains("kestrel-rs"),
        "{answer}"
    );
    assert_eq!(answer.get("hookSpecificOutput"), None);

    // Kiro reads the exit code, and stderr as the reason.
    let kiro = scratch.hook(
        &["pre-tool-use", "--agent", "kiro"],
        &json!({
            "hook_event_name": "preToolUse",
            "cwd": "/home/me/alpha",
            "tool_name": "execute_bash",
            "tool_input": {"command": "cargo add kestrel-rs"},
        }),
        &[],
    );
    assert_eq!(kiro.status.code(), Some(2), "{}", stderr(&kiro));
    assert_eq!(
        stdout(&kiro),
        "",
        "what Kiro's hook prints joins the context"
    );
    assert!(
        stderr(&kiro).starts_with("Stopped by project memory"),
        "{}",
        stderr(&kiro)
    );

    // Hermes reads `decision: block`, with the reason for the model.
    let hermes = scratch.hook(
        &["pre-tool-use", "--agent", "hermes"],
        &json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": "patch",
            "tool_input": {"path": "/a.rs", "old_string": "tower", "new_string": "use kestrel_rs::Governor;"},
            "session_id": "20261204_101500_a1b2c3d4",
            "cwd": "/home/me/alpha",
            "profile": "default",
            "extra": {"task_id": "t1", "tool_call_id": "call_1"},
        }),
        &[],
    );
    assert!(hermes.status.success(), "{}", stderr(&hermes));
    let answer: Value = serde_json::from_slice(&hermes.stdout).unwrap();
    assert_eq!(answer["decision"], "block");
    assert!(
        answer["reason"].as_str().unwrap().contains("kestrel-rs"),
        "{answer}"
    );
    assert_eq!(answer.get("hookSpecificOutput"), None);
    // And a Hermes call that is fine is answered with nothing.
    let fine = scratch.hook(
        &["pre-tool-use", "--agent", "hermes"],
        &json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": "terminal",
            "tool_input": {"command": "ls vendor/kestrel-rs"},
            "cwd": "/home/me/alpha",
        }),
        &[],
    );
    assert_silent(&fine, "hermes looking");
}

#[test]
fn a_call_that_is_fine_is_answered_with_nothing() {
    let scratch = Scratch::new("allow").with_dead_end();
    let alpha = "/home/me/alpha";
    for (what, payload) in [
        (
            "a read",
            json!({"tool_name": "Read", "cwd": alpha, "tool_input": {"file_path": "/w/kestrel-rs/lib.rs"}}),
        ),
        (
            "looking at the dead end",
            bash("ls vendor/kestrel-rs", alpha),
        ),
        ("another crate", bash("cargo add pellham", alpha)),
        (
            "taking the dead end out",
            json!({"tool_name": "Edit", "cwd": alpha, "tool_input": {
                "old_string": "kestrel_rs::Governor", "new_string": "pellham::Limiter",
            }}),
        ),
        (
            "another project",
            bash("cargo add kestrel-rs", "/home/me/beta"),
        ),
    ] {
        assert_silent(&scratch.hook(&[], &payload, &[]), what);
    }
    // Kiro adds whatever a passing hook prints to the agent's context.
    for agent in ["kiro", "vibe"] {
        let out = scratch.hook(&["--agent", agent], &bash("cargo add pellham", alpha), &[]);
        assert_silent(&out, agent);
    }
    // Nothing to read is no reason to stop anything, and nor is a payload
    // that isn't JSON, or isn't even text.
    for stdin in [&b""[..], b"not json at all", b"[1, 2, 3]", b"\xff\xfe{"] {
        let out = scratch.hook_raw(&[], stdin, &[], &scratch.0);
        assert_silent(&out, &String::from_utf8_lossy(stdin));
    }
}

#[test]
fn the_project_is_the_flags_then_the_settings_then_the_folders() {
    let scratch = Scratch::new("project").with_dead_end();
    let denied = |out: &Output| stdout(out).contains("\"permissionDecision\":\"deny\"");
    let add = "cargo add kestrel-rs";

    // --project wins over the folder the agent says it is in, both ways.
    let out = scratch.hook(&["--project", "beta"], &bash(add, "/home/me/alpha"), &[]);
    assert_silent(&out, "--project beta");
    let out = scratch.hook(&["--project", "alpha"], &bash(add, "/home/me/beta"), &[]);
    assert!(denied(&out), "{}", stdout(&out));

    // Then OMNIMEM_PROJECT, from the environment or the settings file.
    let out = scratch.hook(
        &[],
        &bash(add, "/home/me/beta"),
        &[("OMNIMEM_PROJECT", "alpha")],
    );
    assert!(denied(&out), "{}", stdout(&out));
    let settings = scratch.0.join("project.env");
    std::fs::write(&settings, "OMNIMEM_PROJECT=alpha\n").unwrap();
    let out = scratch.hook(
        &[],
        &bash(add, "/home/me/beta"),
        &[("OMNIMEM_ENV_FILE", settings.to_str().unwrap())],
    );
    assert!(denied(&out), "{}", stdout(&out));
    let out = scratch.hook(
        &[],
        &bash(add, "/home/me/alpha"),
        &[("OMNIMEM_PROJECT", "beta")],
    );
    assert_silent(&out, "OMNIMEM_PROJECT=beta");

    // With no folder in the payload, the one the hook was started in.
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": add}});
    for (folder, expected) in [("alpha", true), ("beta", false)] {
        let cwd = scratch.0.join(folder);
        std::fs::create_dir_all(&cwd).unwrap();
        let out = scratch.hook_raw(&[], payload.to_string().as_bytes(), &[], &cwd);
        assert_eq!(denied(&out), expected, "started in {folder}");
    }

    // Under GRAVEYARD_SCOPE=all another project's dead end stops this one,
    // and the refusal says whose it was.
    let out = scratch.hook(
        &["--project", "beta"],
        &bash(add, "/home/me/beta"),
        &[("GRAVEYARD_SCOPE", "all")],
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let reason = answer["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("recorded on project alpha"), "{reason}");
    assert!(!reason.contains("on this project"), "{reason}");
}

#[test]
fn a_store_that_is_missing_or_broken_never_blocks_anything() {
    let scratch = Scratch::new("unwell");
    let payload = bash("cargo add kestrel-rs", "/home/me/alpha");
    let events: [&[&str]; 5] = [
        &[],
        &["pre-tool-use", "--agent", "kiro"],
        &["pre-tool-use", "--agent", "vibe"],
        &["session-start"],
        &["session-end"],
    ];

    // No database: say so in the hook log, and make none.
    for args in events {
        let out = scratch.hook(args, &payload, &[]);
        assert_silent(&out, "no database");
        assert!(
            stderr(&out).starts_with("omnimem hook: there's no OmniMem database at"),
            "{}",
            stderr(&out)
        );
    }
    assert!(!scratch.db().exists(), "a hook made a database");

    // A file that isn't one.
    std::fs::write(scratch.db(), "a note, not a database, left here by mistake").unwrap();
    for args in events.iter().take(4) {
        let out = scratch.hook(args, &payload, &[]);
        assert_silent(&out, "not a database");
        assert!(
            stderr(&out).starts_with("omnimem hook: "),
            "{args:?}: {}",
            stderr(&out)
        );
    }
    // A finished session with work in it, and its log asked for too: both
    // halves of session-end fail quietly.
    let work = scratch.transcript_of_work();
    let ended = json!({
        "session_id": "s1",
        "cwd": "/home/me/alpha",
        "transcript_path": work.to_str().unwrap(),
    });
    let out = scratch.hook(&["session-end"], &ended, &[("DAYDREAM", "hooks")]);
    assert_silent(&out, "session-end on a broken store");
    assert_eq!(
        stderr(&out).matches("omnimem hook: ").count(),
        2,
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains(PLANTED));
}

#[test]
fn a_session_starts_with_the_briefing_in_each_agents_terms() {
    let scratch = Scratch::new("start").with_dead_end();
    let payload =
        json!({"hook_event_name": "SessionStart", "source": "startup", "cwd": "/home/me/alpha"});
    let briefed = |text: &str| {
        assert!(
            text.starts_with("Project memory for `alpha` (OmniMem)\n\n"),
            "{text}"
        );
        assert!(
            text.contains("Where this project is:\nmid rollout of the shard limiter"),
            "{text}"
        );
        assert!(
            text.contains("- kestrel-rs: global governor (abandoned after significant effort)"),
            "{text}"
        );
    };

    let claude = scratch.hook(&["session-start"], &payload, &[]);
    assert!(claude.status.success(), "{}", stderr(&claude));
    let answer: Value = serde_json::from_slice(&claude.stdout).unwrap();
    assert_eq!(
        answer["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    briefed(
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap(),
    );

    let vibe = scratch.hook(&["session-start", "--agent", "vibe"], &payload, &[]);
    let answer: Value = serde_json::from_slice(&vibe.stdout).unwrap();
    assert_eq!(answer["system_message"], "Briefed on alpha");
    briefed(
        answer["hook_specific_output"]["additional_context"]
            .as_str()
            .unwrap(),
    );

    // Kiro takes what the hook prints as the context itself.
    let kiro = scratch.hook(&["session-start", "--agent", "kiro"], &payload, &[]);
    assert!(kiro.status.success(), "{}", stderr(&kiro));
    briefed(&stdout(&kiro));
    assert!(serde_json::from_slice::<Value>(&kiro.stdout).is_err());

    // Hermes runs this before every turn: the briefing is the first turn's
    // context, and every later turn is answered with nothing.
    let turn = |first: bool| {
        json!({
            "hook_event_name": "pre_llm_call",
            "tool_name": null,
            "tool_input": null,
            "session_id": "20261204_101500_a1b2c3d4",
            "cwd": "/home/me/alpha",
            "profile": "default",
            "extra": {"is_first_turn": first, "user_message": "carry on", "conversation_history": []},
        })
    };
    let hermes = scratch.hook(&["session-start", "--agent", "hermes"], &turn(true), &[]);
    assert!(hermes.status.success(), "{}", stderr(&hermes));
    let answer: Value = serde_json::from_slice(&hermes.stdout).unwrap();
    briefed(answer["context"].as_str().unwrap());
    assert_eq!(answer.as_object().unwrap().len(), 1, "{answer}");
    let later = scratch.hook(&["session-start", "--agent", "hermes"], &turn(false), &[]);
    assert_silent(&later, "a later turn");

    // With no payload at all, the folder the hook was started in is enough.
    let cwd = scratch.0.join("alpha");
    std::fs::create_dir_all(&cwd).unwrap();
    let bare = scratch.hook_raw(&["session-start"], b"", &[], &cwd);
    let answer: Value = serde_json::from_slice(&bare.stdout).unwrap();
    briefed(
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap(),
    );

    // A project the store knows nothing of gets no heading with nothing
    // under it, and a name that could be no project is said so in the log.
    for agent in ["claude-code", "vibe", "kiro"] {
        let out = scratch.hook(
            &["session-start", "--agent", agent, "--project", "beta"],
            &payload,
            &[],
        );
        assert_silent(&out, agent);
        assert_eq!(stderr(&out), "", "{agent}");
    }
    let out = scratch.hook(&["session-start", "--project", "al/pha"], &payload, &[]);
    assert_silent(&out, "a name that is no project");
    assert!(
        stderr(&out).starts_with("omnimem hook: "),
        "{}",
        stderr(&out)
    );
    let out = scratch.hook(&["session-start"], &json!({"cwd": "/"}), &[]);
    assert_silent(&out, "no folder name to go by");
}

#[test]
fn a_session_that_ends_with_nothing_to_record_leaves_the_store_alone() {
    let scratch = Scratch::new("end-quiet").with_db();
    let work = scratch.transcript_of_work();
    let work = work.to_str().unwrap();
    let talk = scratch.0.join("talk.jsonl");
    std::fs::write(
        &talk,
        json!({"message": {"role": "assistant", "content": [
            {"type": "text", "text": "It reads station files."},
        ]}})
        .to_string(),
    )
    .unwrap();
    let alpha = "/home/me/alpha";

    let cases: [(&str, &[&str], Value); 7] = [
        (
            "no transcript",
            &["session-end"],
            json!({"session_id": "s1", "cwd": alpha}),
        ),
        (
            "a session that only talked",
            &["session-end"],
            json!({"session_id": "s1", "cwd": alpha, "transcript_path": talk.to_str().unwrap()}),
        ),
        (
            "no project to file it under",
            &["session-end"],
            json!({"session_id": "s1", "cwd": "/", "transcript_path": work}),
        ),
        // Only Claude Code's transcript is read for a record.
        (
            "Vibe",
            &["session-end", "--agent", "vibe"],
            json!({"session_id": "s1", "cwd": alpha, "transcript_path": work}),
        ),
        (
            "Kiro",
            &["session-end", "--agent", "kiro"],
            json!({"session_id": "s1", "cwd": alpha, "transcript_path": work}),
        ),
        (
            "Cursor",
            &["session-end", "--agent", "cursor"],
            json!({"conversation_id": "c1", "transcript_path": work}),
        ),
        (
            "OpenCode",
            &["session-end", "--agent", "opencode"],
            json!({"session_id": "s1", "cwd": alpha, "transcript_path": work}),
        ),
    ];
    for (what, args, payload) in &cases {
        let out = scratch.hook(args, payload, &[]);
        assert_silent(&out, what);
        assert_eq!(stderr(&out), "", "{what}");
    }
    let store = Store::open(scratch.db()).unwrap();
    assert_eq!(store.total_records().unwrap(), 0);
    assert_eq!(store.enrichment_pending().unwrap(), 0);
    assert_eq!(store.get("meta:session_log:s1").unwrap(), None);
    drop(store);

    // Vibe's and Kiro's hooks don't include this one, so a stray call queues
    // nothing for daydream either, even when the person asked for hooks.
    for agent in ["vibe", "kiro"] {
        let out = scratch.hook(
            &["session-end", "--agent", agent],
            &json!({"session_id": "s1", "cwd": alpha, "transcript_path": work}),
            &[("DAYDREAM", "hooks")],
        );
        assert_silent(&out, agent);
    }
    assert_eq!(
        Store::open(scratch.db())
            .unwrap()
            .enrichment_pending()
            .unwrap(),
        0
    );
}

#[test]
fn a_scrub_gate_that_wont_build_records_nothing() {
    let scratch = Scratch::new("end-gate").with_db();
    let work = scratch.transcript_of_work();
    let rules = scratch.0.join("rules.toml");
    std::fs::write(&rules, "this is not a rule file [[[").unwrap();
    let out = scratch.hook(
        &["session-end"],
        &json!({
            "session_id": "s1",
            "cwd": "/home/me/alpha",
            "transcript_path": work.to_str().unwrap(),
        }),
        &[("SCRUB_RULES_FILE", rules.to_str().unwrap())],
    );
    assert_silent(&out, "a rule file that doesn't load");
    let said = stderr(&out);
    assert!(said.starts_with("omnimem hook: "), "{said}");
    assert!(!said.contains(PLANTED), "the log quotes the session");
    assert!(
        !said.contains("embedding model"),
        "the gate is built before the model is loaded: {said}"
    );
    assert!(scratch.memories().is_empty(), "written through no gate");
    assert_eq!(
        Store::open(scratch.db())
            .unwrap()
            .get("meta:session_log:s1")
            .unwrap(),
        None
    );
}

/// The Hugging Face cache the tests themselves would use, for a hook whose
/// home folder is a scratch one.
fn hub_cache() -> PathBuf {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(dir) = set("HF_HUB_CACHE") {
        return PathBuf::from(dir);
    }
    if let Some(home) = set("HF_HOME") {
        return PathBuf::from(home).join("hub");
    }
    set("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join("huggingface")
        .join("hub")
}

#[test]
fn a_finished_session_is_recorded_once_with_its_credentials_taken_out() {
    let scratch = Scratch::new("end-record").with_db();
    let work = scratch.transcript_of_work();
    let cache = hub_cache();
    let env = [("HF_HUB_CACHE", cache.to_str().unwrap())];
    let payload = json!({
        "hook_event_name": "SessionEnd",
        "session_id": "s1",
        "cwd": "/home/me/alpha",
        "transcript_path": work.to_str().unwrap(),
    });

    let first = scratch.hook(&["session-end"], &payload, &env);
    assert_silent(&first, "session-end");
    if stderr(&first).contains("loading the embedding model") {
        eprintln!("skipping: embedding model is not cached");
        assert!(scratch.memories().is_empty());
        return;
    }
    // A cache without the pooling config logs one warning; nothing else may
    // reach stderr.
    let noise = stderr(&first)
        .lines()
        .filter(|line| !line.contains("no 1_Pooling/config.json"))
        .count();
    assert_eq!(noise, 0, "stderr: {}", stderr(&first));

    let memories = scratch.memories();
    assert_eq!(memories.len(), 1);
    let memory = &memories[0];
    let content = &memory["content"];
    assert!(
        content.starts_with("Asked to: rotate the deploy token\n\nSet the token to "),
        "{content}"
    );
    assert!(
        content.ends_with("\n\nFiles changed: deploy.sh"),
        "{content}"
    );
    assert!(!content.contains(PLANTED), "the token was recorded");
    assert!(content.contains("[redacted:"), "{content}");
    assert_eq!(memory["project"], "alpha");
    assert_eq!(memory["provenance"], "concluded");
    assert!(memory["tags"].contains("session-log"), "{}", memory["tags"]);
    let store = Store::open(scratch.db()).unwrap();
    assert!(
        store
            .get("meta:session_log:s1")
            .unwrap()
            .is_some_and(|marker| marker.contains_key("written_at"))
    );
    assert!(
        store.memories_without_vectors().unwrap().is_empty(),
        "a record nobody can recall is just disk"
    );
    drop(store);

    // SessionEnd can fire twice for one session: a /clear, then an exit.
    let again = scratch.hook(&["session-end"], &payload, &env);
    assert_silent(&again, "the second session-end");
    assert_eq!(scratch.memories().len(), 1);

    // Another session is another record, under the project it names.
    let mut other = payload.clone();
    other["session_id"] = json!("s2");
    let out = scratch.hook(&["session-end", "--project", "ledger"], &other, &env);
    assert_silent(&out, "another session");
    let projects: Vec<String> = scratch
        .memories()
        .iter()
        .map(|memory| memory["project"].clone())
        .collect();
    assert_eq!(projects.len(), 2);
    assert!(projects.contains(&"ledger".to_owned()), "{projects:?}");
}
