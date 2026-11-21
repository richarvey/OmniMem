//! `omnimem logs` and the hooks that feed it, on a real database file.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use omnimem_store::Store;
use serde_json::{Value, json};

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";
/// Planted in the fixture; in pieces so the repository's own secret scan
/// passes this file. Made up; never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("omnimem-cli-logs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("omnimem.db")
    }

    /// A database that exists, as one does once OmniMem has started.
    fn with_db(self) -> Self {
        drop(Store::open(self.db()).unwrap());
        self
    }

    fn command(&self, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.0.join("empty.env"))
            .env("HOME", &self.0)
            .env_remove("OMNIMEM_DB")
            .env_remove("OMNIMEM_PROJECT")
            .env_remove("DAYDREAM")
            .env_remove("CLAUDE_CONFIG_DIR");
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(env)
            .arg("--db")
            .arg(self.db())
            .args(args)
            .output()
            .unwrap()
    }

    /// Run a hook with `payload` on stdin.
    fn hook(&self, args: &[&str], payload: &Value, env: &[(&str, &str)]) -> Output {
        let mut child = self
            .command(env)
            .arg("--db")
            .arg(self.db())
            .arg("hook")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn fixture(&self) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../omnimem-transcripts/tests/fixtures/claude-code/projects/-home-dev-projects-tide-tables")
            .join(format!("{SESSION_ID}.jsonl"));
        let path = self.0.join("session.jsonl");
        std::fs::copy(source, &path).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn scan_shows_the_findings_and_needs_no_database() {
    let scratch = Scratch::new("scan");
    let log = scratch.fixture();
    let out = scratch.run(&["logs", "scan", log.to_str().unwrap()], &[]);
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(
        shown.contains("1 session, 11 turns, 7 tool calls"),
        "{shown}"
    );
    assert!(
        shown.contains("github-token") && shown.contains("stripe-key"),
        "{shown}"
    );
    assert!(shown.contains("nothing was imported"), "{shown}");
    for secret in PLANTED {
        assert!(!shown.contains(secret), "a scan printed what it found");
    }
    assert!(!scratch.db().exists(), "a scan made a database");

    let json = scratch.run(&["logs", "scan", log.to_str().unwrap(), "--json"], &[]);
    let parsed: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(parsed["findings"]["github-token"], 1);
    assert_eq!(parsed["sessions"], 1);

    let missing = scratch.run(&["logs", "scan", "/nowhere/at/all.jsonl"], &[]);
    assert!(!missing.status.success());
}

#[test]
fn import_reads_a_log_once_and_says_what_it_did() {
    let scratch = Scratch::new("import").with_db();
    let log = scratch.fixture();
    let first = scratch.run(&["logs", "import", log.to_str().unwrap()], &[]);
    assert!(first.status.success(), "{}", text(&first));
    let shown = text(&first);
    assert!(
        shown.contains("read 1 file") && shown.contains("1 session, 11 turns"),
        "{shown}"
    );
    assert!(shown.contains("3 signals found"), "{shown}");
    for secret in PLANTED {
        assert!(!shown.contains(secret));
    }

    let again = scratch.run(&["logs", "import", log.to_str().unwrap()], &[]);
    assert!(
        text(&again).contains("hadn't changed and were left alone"),
        "{}",
        text(&again)
    );

    let store = Store::open(scratch.db()).unwrap();
    let session = store
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(session.project, "tide-tables");
    assert_eq!(store.daydream_signal_count().unwrap(), 3);
}

#[test]
fn import_takes_a_project_a_client_and_refuses_what_makes_no_sense() {
    let scratch = Scratch::new("options").with_db();
    let log = scratch.fixture();
    let named = scratch.run(
        &[
            "logs",
            "import",
            log.to_str().unwrap(),
            "--project",
            "harmonics",
            "--json",
        ],
        &[],
    );
    assert!(named.status.success(), "{}", text(&named));
    let done: Value = serde_json::from_slice(&named.stdout).unwrap();
    assert_eq!(done["sessions_new"], 1);
    let store = Store::open(scratch.db()).unwrap();
    assert_eq!(
        store
            .transcript_session_lookup("claude-code", SESSION_ID)
            .unwrap()
            .unwrap()
            .project,
        "harmonics"
    );
    drop(store);

    let nothing = scratch.run(&["logs", "import"], &[]);
    assert!(!nothing.status.success());
    assert!(text(&nothing).contains("a path, --client <name> or --all"));
    let unknown = scratch.run(&["logs", "import", "--client", "netscape"], &[]);
    assert!(
        text(&unknown).contains("isn't a client OmniMem knows"),
        "{}",
        text(&unknown)
    );
    let no_files = scratch.run(&["logs", "import", "--client", "lumo"], &[]);
    assert!(
        text(&no_files).contains("doesn't read Lumo's files"),
        "{}",
        text(&no_files)
    );
    let off = scratch.run(
        &["logs", "import", log.to_str().unwrap()],
        &[("DAYDREAM", "off")],
    );
    assert!(!off.status.success());
    assert!(text(&off).contains("DAYDREAM is off"), "{}", text(&off));
}

#[test]
fn where_the_logs_are_needs_no_database() {
    // Before OmniMem has ever run here: nothing to open, and nothing made.
    let scratch = Scratch::new("no-db");
    let project = scratch
        .0
        .join(".claude/projects/-home-dev-projects-tide-tables");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::copy(
        scratch.fixture(),
        project.join(format!("{SESSION_ID}.jsonl")),
    )
    .unwrap();
    let sources = scratch.run(&["logs", "sources"], &[]);
    assert!(
        sources.status.success(),
        "{}",
        String::from_utf8_lossy(&sources.stderr)
    );
    let shown = text(&sources);
    assert!(
        shown.contains("claude-code") && shown.contains(".claude/projects  (1 log)"),
        "{shown}"
    );
    assert!(shown.contains("0 sessions recorded"), "{shown}");
    assert!(
        !scratch.db().exists(),
        "asking where the logs are made a database"
    );

    // Reading them does need one, and says so.
    let import = scratch.run(&["logs", "import", "--client", "claude-code"], &[]);
    assert!(!import.status.success());
    assert!(
        String::from_utf8_lossy(&import.stderr).contains("start OmniMem once first"),
        "{}",
        String::from_utf8_lossy(&import.stderr)
    );
}

#[test]
fn a_clients_own_folder_is_found_and_read() {
    let scratch = Scratch::new("client").with_db();
    // HOME is the scratch folder, so this is where Claude Code would keep them.
    let project = scratch
        .0
        .join(".claude/projects/-home-dev-projects-tide-tables");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::copy(
        scratch.fixture(),
        project.join(format!("{SESSION_ID}.jsonl")),
    )
    .unwrap();

    let sources = scratch.run(&["logs", "sources"], &[]);
    let shown = text(&sources);
    assert!(
        shown.contains("claude-code") && shown.contains("(1 log)"),
        "{shown}"
    );
    assert!(
        shown.contains("lumo") && shown.contains("no files to read"),
        "{shown}"
    );

    let done = scratch.run(
        &["logs", "import", "--client", "claude-code", "--json"],
        &[],
    );
    assert!(done.status.success(), "{}", text(&done));
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(
        (report["files"].as_u64(), report["sessions_new"].as_u64()),
        (Some(1), Some(1))
    );

    // What was noticed in it, as counts and nothing else.
    let noticed = scratch.run(&["logs", "signals", "--json"], &[]);
    assert!(noticed.status.success(), "{}", text(&noticed));
    let counts: Value = serde_json::from_slice(&noticed.stdout).unwrap();
    assert_eq!(counts["sessions"].as_u64(), Some(1));
    let rows = counts["rows"].as_array().unwrap();
    assert!(!rows.is_empty(), "{counts}");
    for row in rows {
        assert!(row["detector"].is_string() && row["signals"].as_u64() >= Some(1));
        assert!(matches!(row["read_from"].as_str(), Some("log" | "output")));
    }
    let table = text(&scratch.run(&["logs", "signals"], &[]));
    assert!(
        table.starts_with("1 session read, 1 with something noticed in them."),
        "{table}"
    );
    assert!(
        table.contains("known from") && table.contains("the log"),
        "{table}"
    );
    for secret in PLANTED {
        assert!(!table.contains(secret) && !text(&noticed).contains(secret));
    }

    let all = scratch.run(&["logs", "import", "--all", "--json"], &[]);
    let report: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(
        (report["files"].as_u64(), report["files_unchanged"].as_u64()),
        (Some(0), Some(1))
    );
    // Left out by DAYDREAM_SOURCES, --all doesn't read it.
    std::fs::write(
        project.join("another.jsonl"),
        std::fs::read(scratch.fixture()).unwrap(),
    )
    .unwrap();
    let narrowed = scratch.run(
        &["logs", "import", "--all", "--json"],
        &[("DAYDREAM_SOURCES", "codex")],
    );
    let report: Value = serde_json::from_slice(&narrowed.stdout).unwrap();
    assert_eq!(
        (report["files"].as_u64(), report["files_unchanged"].as_u64()),
        (Some(0), Some(0))
    );
}

#[test]
fn the_session_end_hook_queues_the_log_only_when_daydream_is_set_to_hooks() {
    let scratch = Scratch::new("hook").with_db();
    // A session that changed no files, so the hook's other job (the record a
    // finished session leaves) has nothing to write and queues nothing of
    // its own.
    // Where Claude Code keeps its sessions: HOME is the scratch folder.
    let log = scratch.0.join(".claude/projects/-w/talk.jsonl");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(
        &log,
        concat!(
            r#"{"type":"user","sessionId":"dba0082e-c68e-42d4-afa9-26dcc91fb9b0","parentUuid":null,"cwd":"/w","message":{"role":"user","content":"What does the parser do?"}}"#,
            "\n",
            r#"{"type":"assistant","sessionId":"dba0082e-c68e-42d4-afa9-26dcc91fb9b0","parentUuid":"a","cwd":"/w","message":{"id":"m","role":"assistant","content":[{"type":"text","text":"It reads station files."}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let payload = json!({
        "hook_event_name": "SessionEnd",
        "session_id": SESSION_ID,
        "transcript_path": log.to_str().unwrap(),
        "cwd": "/home/dev/projects/tide-tables",
    });
    let pending = |scratch: &Scratch| {
        Store::open(scratch.db())
            .unwrap()
            .enrichment_pending()
            .unwrap()
    };

    // The default: nothing is queued.
    scratch.hook(&["session-end"], &payload, &[]);
    assert_eq!(pending(&scratch), 0);

    scratch.hook(&["session-end"], &payload, &[("DAYDREAM", "hooks")]);
    assert_eq!(pending(&scratch), 1);
    // Again while it waits is still one job.
    scratch.hook(&["session-end"], &payload, &[("DAYDREAM", "hooks")]);
    assert_eq!(pending(&scratch), 1);
    let job = Store::open(scratch.db())
        .unwrap()
        .next_enrichment()
        .unwrap()
        .unwrap()
        .1;
    assert_eq!(job["kind"], "session_log");
    assert_eq!(job["client"], "claude-code");
    assert_eq!(job["path"], log.to_str().unwrap());
    assert!(
        job["project"].is_null(),
        "no project unless a person named one"
    );

    // Cursor's stop hook, with and without a transcript.
    let transcript = scratch
        .0
        .join(".cursor/projects/w/agent-transcripts/t.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, b"{}\n").unwrap();
    // A path that isn't in Cursor's own folder is not queued, whoever says it.
    let elsewhere = json!({"hook_event_name": "stop", "conversation_id": "c0", "workspace_roots": ["/w"], "transcript_path": "/etc/hostname"});
    scratch.hook(
        &["session-end", "--agent", "cursor"],
        &elsewhere,
        &[("DAYDREAM", "hooks")],
    );
    assert_eq!(pending(&scratch), 1);
    let cursor = json!({"hook_event_name": "stop", "conversation_id": "c1", "workspace_roots": ["/w"], "transcript_path": transcript.to_str().unwrap()});
    let out = scratch.hook(
        &["session-end", "--agent", "cursor", "--project", "ledger"],
        &cursor,
        &[("DAYDREAM", "hooks")],
    );
    assert!(
        out.status.success() && out.stdout.is_empty(),
        "a stop hook answers nothing: {}",
        text(&out)
    );
    assert_eq!(pending(&scratch), 2);
    let off = json!({"hook_event_name": "stop", "conversation_id": "c2", "transcript_path": null});
    scratch.hook(
        &["session-end", "--agent", "cursor"],
        &off,
        &[("DAYDREAM", "hooks")],
    );
    assert_eq!(pending(&scratch), 2, "no transcript, nothing to read");

    // OpenCode has no file to name.
    let idle = json!({"hook_event_name": "SessionEnd", "session_id": "s", "cwd": "/w"});
    scratch.hook(
        &["session-end", "--agent", "opencode"],
        &idle,
        &[("DAYDREAM", "hooks")],
    );
    assert_eq!(pending(&scratch), 3);
    // And a client the person left out queues nothing.
    scratch.hook(
        &["session-end", "--agent", "opencode"],
        &json!({"session_id": "other"}),
        &[("DAYDREAM", "hooks"), ("DAYDREAM_SOURCES", "claude-code")],
    );
    assert_eq!(pending(&scratch), 3);
}

#[test]
fn install_hooks_writes_cursors_stop_hook() {
    let scratch = Scratch::new("cursor");
    let dry = scratch.run(&["install-hooks", "--cursor", "--dry-run"], &[]);
    assert!(
        text(&dry).contains("would add") && text(&dry).contains("stop"),
        "{}",
        text(&dry)
    );
    assert!(!scratch.0.join(".cursor/hooks.json").exists());
    let done = scratch.run(&["install-hooks", "--cursor"], &[]);
    assert!(done.status.success(), "{}", text(&done));
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(scratch.0.join(".cursor/hooks.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(config["version"], 1);
    let command = config["hooks"]["stop"][0]["command"].as_str().unwrap();
    assert!(
        command.ends_with("hook session-end --agent cursor"),
        "{command}"
    );
    assert!(
        command.contains("--db"),
        "the hook keeps using the database it was installed for: {command}"
    );
    let again = scratch.run(&["install-hooks", "--cursor"], &[]);
    assert!(text(&again).contains("already there"), "{}", text(&again));
}
