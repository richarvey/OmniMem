//! What `omnimem logs` says about the logs it reads: a log that grew or
//! changed, lines it couldn't read, what the gate dropped and held, where
//! the logs are and which are left out, and `logs daydream` where the
//! embedding model is cached. The sessions here are written by the tests, in
//! Claude Code's format.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use omnimem_store::Store;
use serde_json::{Value, json};

const FIRST: &str = "11111111-1111-4111-8111-111111111111";
const SECOND: &str = "22222222-2222-4222-8222-222222222222";
/// The session in the transcripts crate's fixture.
const FIXTURE: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";

/// Enough secrets on their own lines to read as a dumped `.env` file, which
/// the gate drops whole. Made up.
const ENV_FILE: &str = "DB_PASSWORD=a1\nAPI_TOKEN=b2b2\nSTRIPE_SECRET=c3c3\nACCESS_KEY=d4d4\nAWS_SECRET=e5e5\nPORT=8080\n";

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-cli-logs-report-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn db(&self) -> PathBuf {
        self.path("omnimem.db")
    }

    /// A database that exists, as one does once OmniMem has started.
    fn with_db(self) -> Self {
        drop(Store::open(self.db()).unwrap());
        self
    }

    /// The scratch folder is the home folder too, so every client's logs
    /// are looked for in it and nowhere else.
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.path("empty.env"))
            .env("HOME", &self.0)
            .env("XDG_DATA_HOME", self.path("share"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("HF_HUB_OFFLINE", "1")
            .env("NO_COLOR", "1");
        for name in [
            "OMNIMEM_DB",
            "OMNIMEM_LOG",
            "OMNIMEM_PROJECT",
            "ANTHROPIC_API_KEY",
            "MISTRAL_API_KEY",
            "DAYDREAM",
            "DAYDREAM_SOURCES",
            "DAYDREAM_MIN_SESSIONS",
            "DAYDREAM_LLM",
            "DAYDREAM_CURSOR_STORE",
            "TRANSCRIPT_RETENTION",
            "SCRUB_RULES_FILE",
            "SCRUB_QUARANTINE_BLOCKS",
            "FLATPAK_ID",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "VIBE_HOME",
            "VIBE_SESSION_LOGGING__SAVE_DIR",
            "OPENCODE_DB",
            "OD_DATA_DIR",
            "OD_PACKAGED_NAMESPACE",
            "VSCODE_APPDATA",
            "VSCODE_PORTABLE",
        ] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command
            .arg("--db")
            .arg(self.db())
            .args(args)
            .output()
            .unwrap()
    }

    /// Write a log of `lines` and return its path as text.
    fn log(&self, name: &str, lines: &[Value]) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, jsonl(lines)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn session(&self, id: &str) -> omnimem_store::TranscriptSession {
        Store::open(self.db())
            .unwrap()
            .transcript_session_lookup("claude-code", id)
            .unwrap()
            .unwrap_or_else(|| panic!("no session {id}"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn user(session: &str, text: &str) -> Value {
    json!({
        "type": "user", "sessionId": session, "parentUuid": null, "cwd": "/w/harbour",
        "message": {"role": "user", "content": text},
    })
}

fn assistant(session: &str, message: &str, text: &str) -> Value {
    json!({
        "type": "assistant", "sessionId": session, "parentUuid": "a", "cwd": "/w/harbour",
        "message": {"id": message, "role": "assistant", "content": [{"type": "text", "text": text}]},
    })
}

fn bash(session: &str, message: &str, call: &str, command: &str) -> Value {
    json!({
        "type": "assistant", "sessionId": session, "parentUuid": "a", "cwd": "/w/harbour",
        "message": {"id": message, "role": "assistant", "content": [
            {"type": "tool_use", "id": call, "name": "Bash", "input": {"command": command}},
        ]},
    })
}

/// What a call printed, which the client recorded as having worked.
fn output(session: &str, call: &str, printed: &str) -> Value {
    json!({
        "type": "user", "sessionId": session, "parentUuid": "a", "cwd": "/w/harbour",
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": call, "is_error": false, "content": printed},
        ]},
    })
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// What a command that succeeded printed.
fn shown(output: &Output) -> String {
    assert!(output.status.success(), "{}", text(output));
    text(output)
}

/// What a command printed on stdout alone, without any warning on stderr
/// (a model cache without 1_Pooling/config.json logs one).
fn stdout_only(output: &Output) -> String {
    assert!(output.status.success(), "{}", text(output));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn parsed(output: &Output) -> Value {
    assert!(output.status.success(), "{}", text(output));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn a_log_that_grew_is_carried_on_and_one_rewritten_is_read_again() {
    let scratch = Scratch::new("grew").with_db();
    let start = [
        user(FIRST, "What does the parser do?"),
        assistant(FIRST, "m1", "It reads station files."),
        user(FIRST, "And the Newlyn file?"),
    ];
    let log = scratch.log("talk.jsonl", &start);
    let first = shown(&scratch.run(&["logs", "import", &log], &[]));
    assert!(
        first.contains("read 1 file (0.0 MB): 1 session, 3 turns"),
        "{first}"
    );
    assert!(!first.contains("carried on") && !first.contains("read again"));
    assert_eq!(scratch.session(FIRST).turn_count, 3);

    let more = [
        assistant(FIRST, "m2", "That one is tab separated."),
        user(FIRST, "Take both, then."),
    ];
    let mut grown = start.to_vec();
    grown.extend(more);
    std::fs::write(&log, jsonl(&grown)).unwrap();
    let second = shown(&scratch.run(&["logs", "import", &log], &[]));
    assert!(second.contains("1 session, 2 turns"), "{second}");
    assert!(
        second.contains("  1 carried on from where they were left"),
        "{second}"
    );
    let session = scratch.session(FIRST);
    assert_eq!(session.turn_count, 5);
    assert_eq!(
        session.byte_end,
        std::fs::metadata(&log).unwrap().len(),
        "read to the end"
    );

    // No longer the file that was read: nothing is carried on from.
    scratch.log(
        "talk.jsonl",
        &[
            user(FIRST, "Start again: what reads the station files?"),
            assistant(FIRST, "m1", "The parser."),
            user(FIRST, "Good."),
        ],
    );
    let third = shown(&scratch.run(&["logs", "import", &log], &[]));
    assert!(third.contains("1 session, 3 turns"), "{third}");
    assert!(
        third.contains("  1 read again from the start (the log had changed)"),
        "{third}"
    );
    assert_eq!(scratch.session(FIRST).turn_count, 3);
}

#[test]
fn lines_that_cannot_be_read_are_skipped_and_counted() {
    let scratch = Scratch::new("skipped").with_db();
    let log = scratch.path("talk.jsonl");
    std::fs::write(
        &log,
        format!(
            "{}\nthis is not JSON\n{{\"half\": \n{}\n{}\n",
            user(FIRST, "What does the parser do?"),
            assistant(FIRST, "m1", "It reads station files."),
            user(FIRST, "Thanks."),
        ),
    )
    .unwrap();
    let log = log.to_str().unwrap();

    let scan = shown(&scratch.run(&["logs", "scan", log], &[]));
    assert!(scan.contains("1 session, 3 turns, 0 tool calls"), "{scan}");
    assert!(
        scan.contains("\n2 lines couldn't be read and were skipped\n"),
        "{scan}"
    );
    assert_eq!(
        parsed(&scratch.run(&["logs", "scan", log, "--json"], &[]))["skipped_lines"],
        2
    );

    let import = shown(&scratch.run(&["logs", "import", log], &[]));
    assert!(import.contains("1 session, 3 turns"), "{import}");
    assert!(
        import.contains("\n  2 lines couldn't be read and were skipped\n"),
        "{import}"
    );
    assert_eq!(scratch.session(FIRST).turn_count, 3);
}

#[test]
fn a_dumped_env_file_is_dropped_whole_and_enough_of_them_hold_the_session() {
    let scratch = Scratch::new("held").with_db();
    let dump = format!("Here is my env file:\n{ENV_FILE}");
    let folder = scratch.path("logs");
    let mut one = String::new();
    for id in [FIRST, SECOND] {
        one = scratch.log(
            &format!("logs/-w-harbour/{id}.jsonl"),
            &[user(id, &dump), assistant(id, "m1", "Thanks.")],
        );
    }
    let folder = folder.to_str().unwrap();
    let nothing_said = |printed: &str| {
        for value in ["b2b2", "c3c3", "d4d4", "e5e5"] {
            assert!(!printed.contains(value), "{printed}");
        }
    };

    // Dropped, and by default one of them isn't enough to hold a session.
    let scan = parsed(&scratch.run(&["logs", "scan", &one, "--json"], &[]));
    assert_eq!(
        (&scan["dropped_segments"], &scan["quarantined"]),
        (&json!(1), &json!(0)),
        "{scan}"
    );
    let both = shown(&scratch.run(&["logs", "scan", folder], &[]));
    assert!(both.contains("scanned 2 files"), "{both}");
    assert!(
        both.contains(
            "\n2 turns or tool outputs were dropped whole (a private key, or a .env file)\n"
        ),
        "{both}"
    );
    assert!(!both.contains("held"), "{both}");
    nothing_said(&both);

    let strict = [("SCRUB_QUARANTINE_BLOCKS", "1")];
    let held = shown(&scratch.run(&["logs", "scan", &one], &strict));
    assert!(
        held.contains(
            "\n1 session is held for you to look at before anything is learned from it\n"
        ),
        "{held}"
    );
    let held = shown(&scratch.run(&["logs", "scan", folder], &strict));
    assert!(
        held.contains(
            "\n2 sessions are held for you to look at before anything is learned from them\n"
        ),
        "{held}"
    );
    assert_eq!(
        Store::open(scratch.db())
            .unwrap()
            .transcript_session_count()
            .unwrap(),
        0,
        "a scan recorded something"
    );

    // Read in, they are recorded as held, and nothing is noticed in them.
    let import = shown(&scratch.run(&["logs", "import", folder], &strict));
    assert!(import.contains("2 sessions are held"), "{import}");
    nothing_said(&import);
    assert!(scratch.session(FIRST).quarantined && scratch.session(SECOND).quarantined);
    let sources = shown(&scratch.run(&["logs", "sources"], &[]));
    assert!(sources.contains("2 sessions recorded, 2 held"), "{sources}");
    let noticed = shown(&scratch.run(&["logs", "signals"], &[]));
    assert!(
        noticed.contains("0 with something noticed in them"),
        "{noticed}"
    );
}

#[test]
fn signals_says_when_a_failure_was_read_from_the_calls_own_output() {
    let scratch = Scratch::new("quiet").with_db();
    // Before anything is read there is one line and no table.
    let empty = shown(&scratch.run(&["logs", "signals"], &[]));
    assert_eq!(
        empty,
        "0 sessions read, 0 with something noticed in them. 0 suggestions made, 0 waiting for you.\n"
    );

    // The pipe took the exit status, so the client's log has a pass.
    let log = scratch.log(
        "talk.jsonl",
        &[
            user(FIRST, "Run the tests."),
            bash(FIRST, "m1", "t1", "cargo test | tail -3"),
            output(
                FIRST,
                "t1",
                "test tide::neap ... FAILED\n\ntest result: FAILED. 11 passed; 1 failed; 0 ignored\n",
            ),
            assistant(FIRST, "m2", "One test fails."),
            user(FIRST, "Leave it for now."),
        ],
    );
    shown(&scratch.run(&["logs", "import", &log], &[]));

    let counts = parsed(&scratch.run(&["logs", "signals", "--json"], &[]));
    let rows = counts["rows"].as_array().unwrap();
    assert!(!rows.is_empty(), "{counts}");
    for row in rows {
        assert_eq!(
            (&row["error_class"], &row["read_from"]),
            (&json!("test_failure"), &json!("output")),
            "{counts}"
        );
    }
    let table = shown(&scratch.run(&["logs", "signals"], &[]));
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(
        lines[0],
        "1 session read, 1 with something noticed in them. 0 suggestions made, 0 waiting for you."
    );
    assert_eq!(lines[1], "");
    assert_eq!(
        lines[2].split_whitespace().collect::<Vec<_>>().join(" "),
        "noticed why it failed known from signals sessions"
    );
    assert_eq!(lines.len(), 3 + rows.len(), "{table}");
    for line in &lines[3..] {
        assert!(
            line.contains("test_failure") && line.contains("its output"),
            "{table}"
        );
    }
    assert!(!table.contains("tide::neap"), "counts only: {table}");
}

#[test]
fn sources_says_which_folders_are_left_out_and_which_are_switched_off() {
    let scratch = Scratch::new("sources").with_db();
    scratch.log(
        &format!(".claude/projects/-w-harbour/{FIRST}.jsonl"),
        &[user(FIRST, "What does the parser do?")],
    );
    let claude_code = |sources: &Value| {
        sources
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["client"] == "claude-code")
            .cloned()
            .unwrap()
    };

    let listed = claude_code(&parsed(&scratch.run(&["logs", "sources", "--json"], &[])));
    assert_eq!(listed["label"], "Claude Code");
    assert_eq!(
        (&listed["reads_files"], &listed["allowed"]),
        (&json!(true), &json!(true))
    );
    let root = &listed["roots"][0];
    assert!(
        root["path"].as_str().unwrap().ends_with(".claude/projects"),
        "{root}"
    );
    assert_eq!(
        (&root["exists"], &root["files"], &root["enabled"]),
        (&json!(true), &json!(1), &json!(true))
    );
    assert_eq!(listed["sessions"], 0);

    let narrowed = shown(&scratch.run(&["logs", "sources"], &[("DAYDREAM_SOURCES", "codex")]));
    let line = |printed: &str, client: &str| {
        printed
            .lines()
            .find(|line| line.starts_with(client))
            .unwrap_or_else(|| panic!("{printed}"))
            .to_owned()
    };
    assert!(
        line(&narrowed, "claude-code")
            .ends_with("0 sessions recorded  (left out by DAYDREAM_SOURCES)"),
        "{narrowed}"
    );
    assert!(
        line(&narrowed, "codex").ends_with("0 sessions recorded"),
        "{narrowed}"
    );

    // Read once, the folder is a source a person can switch off.
    let read = parsed(&scratch.run(
        &["logs", "import", "--client", "claude-code", "--json"],
        &[],
    ));
    assert_eq!(read["sessions_new"], 1);
    {
        let store = Store::open(scratch.db()).unwrap();
        let sources = store.transcript_sources().unwrap();
        let folder = sources
            .iter()
            .find(|source| {
                source.client == "claude-code" && source.path.ends_with(".claude/projects")
            })
            .expect("the folder it read");
        assert!(
            store
                .transcript_source_set_enabled(folder.id, false)
                .unwrap()
        );
    }
    let off = shown(&scratch.run(&["logs", "sources"], &[]));
    assert!(
        line(&off, "claude-code").ends_with("1 session recorded"),
        "{off}"
    );
    assert!(off.contains(".claude/projects  (switched off)\n"), "{off}");
    assert!(off.contains(".codex/sessions  (not there)\n"), "{off}");
    let listed = claude_code(&parsed(&scratch.run(&["logs", "sources", "--json"], &[])));
    assert_eq!(listed["roots"][0]["enabled"], false);
    // And a second session there isn't read while it is.
    scratch.log(
        &format!(".claude/projects/-w-harbour/{SECOND}.jsonl"),
        &[user(SECOND, "And the Newlyn file?")],
    );
    let read = parsed(&scratch.run(
        &["logs", "import", "--client", "claude-code", "--json"],
        &[],
    ));
    assert_eq!(
        (&read["files"], &read["sessions_new"]),
        (&json!(0), &json!(0))
    );
}

#[test]
fn where_the_logs_are_is_listed_as_json_before_there_is_a_database() {
    let scratch = Scratch::new("no-db");
    scratch.log(
        &format!(".claude/projects/-w-harbour/{FIRST}.jsonl"),
        &[user(FIRST, "What does the parser do?")],
    );
    let sources = parsed(&scratch.run(&["logs", "sources", "--json"], &[]));
    let sources = sources.as_array().unwrap();
    let files = |client: &str| {
        let source = sources.iter().find(|s| s["client"] == client).unwrap();
        source["roots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|root| root["files"].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(files("claude-code"), 1);
    assert_eq!(files("codex"), 0);
    assert!(sources.iter().all(|s| s["sessions"] == 0));
    assert!(!scratch.db().exists(), "listing them made a database");
}

#[test]
fn import_says_when_there_is_nothing_it_can_read() {
    let scratch = Scratch::new("nothing").with_db();
    let missing = scratch.path("nowhere.jsonl");
    let out = scratch.run(&["logs", "import", missing.to_str().unwrap()], &[]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains(&format!("there's nothing at {}", missing.display())),
        "{}",
        text(&out)
    );

    let notes = scratch.path("notes.txt");
    std::fs::write(&notes, "station files are semicolon separated\n").unwrap();
    let notes = notes.to_str().unwrap();
    for args in [&["logs", "import", notes][..], &["logs", "scan", notes]] {
        let out = scratch.run(args, &[]);
        assert!(!out.status.success(), "{args:?}");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            said.contains("notes.txt: this isn't a session log in a format OmniMem knows"),
            "{said}"
        );
        assert!(said.contains("nothing could be read"), "{said}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("0 files"),
            "{}",
            text(&out)
        );
    }
    // As JSON the reason is in the answer, and it still fails.
    let out = scratch.run(&["logs", "import", notes, "--json"], &[]);
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["files"], 0);
    assert_eq!(report["errors"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(
        Store::open(scratch.db())
            .unwrap()
            .transcript_session_count()
            .unwrap(),
        0
    );
}

/// Where the tests' own environment keeps the embedding model, for a
/// command whose home folder is the scratch one.
fn model_cache() -> PathBuf {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    var("HF_HUB_CACHE")
        .or_else(|| var("HF_HOME").map(|home| home.join("hub")))
        .or_else(|| var("XDG_CACHE_HOME").map(|cache| cache.join("huggingface/hub")))
        .unwrap_or_else(|| {
            var("HOME")
                .unwrap_or_default()
                .join(".cache/huggingface/hub")
        })
}

/// True when `logs daydream` failed only for want of the embedding model,
/// which a test then skips on.
fn model_is_missing(output: &Output) -> bool {
    let missing = !output.status.success() && text(output).contains("Hugging Face cache");
    if missing {
        eprintln!("skipping: embedding model is not cached");
    }
    missing
}

#[test]
fn a_suggestion_from_a_session_with_no_folder_is_for_no_project() {
    let scratch = Scratch::new("no-project").with_db();
    // No `cwd` on any line, so there is no folder to name a project after.
    let lines = [
        user(FIRST, "Run the tests."),
        bash(FIRST, "m1", "t1", "cargo test | tail -3"),
        output(
            FIRST,
            "t1",
            "test tide::neap ... FAILED\n\ntest result: FAILED. 11 passed; 1 failed; 0 ignored\n",
        ),
        assistant(FIRST, "m2", "One test fails."),
        user(FIRST, "Leave it for now."),
    ]
    .map(|mut line| {
        line.as_object_mut().unwrap().remove("cwd");
        line
    });
    let log = scratch.log("talk.jsonl", &lines);
    shown(&scratch.run(&["logs", "import", &log], &[]));
    assert_eq!(scratch.session(FIRST).project, "");

    let cache = model_cache();
    let out = scratch.run(
        &["logs", "daydream", "--no-import"],
        &[
            ("HF_HUB_CACHE", cache.to_str().unwrap()),
            ("DAYDREAM_MIN_SESSIONS", "1"),
        ],
    );
    if model_is_missing(&out) {
        return;
    }
    let said = shown(&out);
    let (what, key) = said
        .lines()
        .find_map(|line| line.strip_prefix("suggested: "))
        .and_then(|line| line.rsplit_once("  "))
        .unwrap_or_else(|| panic!("{said}"));
    assert_eq!(
        what,
        "dead end for no project, seen in 1 session (claude-code)"
    );
    let memory = Store::open(scratch.db())
        .unwrap()
        .get(key)
        .unwrap()
        .unwrap();
    assert_eq!(memory["trust"], "candidate");
    assert!(memory.get("project").is_none_or(String::is_empty));
    assert!(!said.contains("tide::neap"), "{said}");
}

#[test]
fn daydream_reads_what_is_new_and_suggests_what_was_seen_often_enough() {
    let scratch = Scratch::new("daydream").with_db();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../omnimem-transcripts/tests/fixtures/claude-code/projects/-home-dev-projects-tide-tables")
        .join(format!("{FIXTURE}.jsonl"));
    let project = scratch.path(".claude/projects/-home-dev-projects-tide-tables");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::copy(fixture, project.join(format!("{FIXTURE}.jsonl"))).unwrap();
    let cache = model_cache();
    let cache = cache.to_str().unwrap();

    // One session isn't enough to suggest anything from.
    let first = scratch.run(&["logs", "daydream"], &[("HF_HUB_CACHE", cache)]);
    if model_is_missing(&first) {
        return;
    }
    let first = shown(&first);
    assert!(
        first.contains("read 1 file (0.0 MB): 1 session, 11 turns"),
        "{first}"
    );
    assert!(
        first.contains("3 signals found\nnothing new to suggest\n"),
        "{first}"
    );
    assert!(
        first.contains("2 patterns seen so far in too few sessions to suggest"),
        "{first}"
    );
    assert!(!first.contains("omnimem trust list"), "{first}");
    assert_eq!(scratch.session(FIXTURE).project, "tide-tables");

    // Told that once is enough, it suggests them from what it has read.
    let lenient = [("HF_HUB_CACHE", cache), ("DAYDREAM_MIN_SESSIONS", "1")];
    let second = stdout_only(&scratch.run(&["logs", "daydream", "--no-import"], &lenient));
    assert!(!second.contains("read "), "nothing was read: {second}");
    let suggested: Vec<(&str, &str)> = second
        .lines()
        .filter_map(|line| line.strip_prefix("suggested: "))
        .map(|line| line.rsplit_once("  ").unwrap())
        .collect();
    assert_eq!(
        suggested.iter().map(|(what, _)| *what).collect::<Vec<_>>(),
        [
            "experience for tide-tables, seen in 1 session (claude-code)",
            "preference for tide-tables, seen in 1 session (claude-code)",
        ],
        "{second}"
    );
    assert!(
        second.ends_with("They are candidates until you confirm them: omnimem trust list\n"),
        "{second}"
    );
    assert!(!second.contains("nothing new to suggest"), "{second}");
    {
        let store = Store::open(scratch.db()).unwrap();
        for (_, key) in &suggested {
            let memory = store.get(key).unwrap().unwrap_or_else(|| panic!("{key}"));
            assert_eq!(
                (memory["trust"].as_str(), memory["origin"].as_str()),
                ("candidate", "daydream"),
                "{key}"
            );
        }
    }

    // Asked again, as JSON: nothing is suggested twice.
    let third = parsed(&scratch.run(&["logs", "daydream", "--no-import", "--json"], &lenient));
    assert_eq!(third["suggestions"], json!([]));
    assert_eq!(third["already_suggested"], 2);
    assert!(third.get("imported").is_none(), "{third}");
}
