//! Session logs through the engine: the adapter, the gate, the store and the
//! detectors, against the Claude Code fixture.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::logs::{ImportOptions, scan_gate, scan_path};
use omnimem_engine::{DaydreamMode, Engine, EngineConfig};
use omnimem_store::{Origin, Store};
use omnimem_transcripts::Client;

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";
/// The credentials planted in the fixture, in pieces so the repository's own
/// secret scan passes this file. Made up; never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        let mut v = vec![0.0f32; VECTOR_DIM];
        v[0] = 1.0;
        Ok(texts.iter().map(|_| v.clone()).collect())
    }
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../omnimem-transcripts/tests/fixtures/claude-code/projects")
}

fn fixture() -> Vec<u8> {
    std::fs::read(fixture_root().join(format!("-home-dev-projects-tide-tables/{SESSION_ID}.jsonl")))
        .unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omnimem-logs-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn engine_with(config: EngineConfig) -> Engine {
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        config,
    )
}

fn engine() -> Engine {
    engine_with(EngineConfig::default())
}

fn disk() -> ImportOptions<'static> {
    ImportOptions::new(Origin::Disk)
}

/// (detector, turn) of every signal, in the order the store gives them.
fn signals(e: &Engine) -> Vec<(String, u32)> {
    e.store()
        .daydream_signals()
        .unwrap()
        .into_iter()
        .map(|s| (s.detector, s.turn_index))
        .collect()
}

/// Everything the store holds that a session's words could have reached.
fn everything(e: &Engine) -> String {
    let dump = e.store().dump().unwrap();
    format!(
        "{}\n{}\n{}",
        serde_json::to_string(&dump.data).unwrap(),
        serde_json::to_string(&dump.daydream).unwrap(),
        serde_json::to_string(&e.store().export_audit().unwrap()).unwrap()
    )
}

/// The byte offset just after the first line containing `needle`.
fn after_line_with(bytes: &[u8], needle: &str) -> usize {
    let text = std::str::from_utf8(bytes).unwrap();
    let at = text.find(needle).unwrap();
    at + text[at..].find('\n').unwrap() + 1
}

#[test]
fn a_log_is_read_scrubbed_recorded_and_daydreamed_over() {
    let dir = scratch("whole");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let e = engine();
    let done = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!((done.files, done.sessions_new, done.turns), (1, 1, 11));
    assert!(done.errors.is_empty(), "{:?}", done.errors);
    assert_eq!(done.findings.get("stripe-key"), Some(&1));
    assert_eq!(done.findings.get("github-token"), Some(&1));
    assert_eq!(done.quarantined, 0);

    let session = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        (session.project.as_str(), session.turn_count, session.origin),
        ("tide-tables", 11, Origin::Disk)
    );
    assert!(session.daydreamed_at.is_some());
    assert!(!session.retained, "no turn text is kept by default");

    // The build that failed, that it was put right, and the correction.
    assert_eq!(
        signals(&e),
        [("recovery", 3), ("tool_error", 3), ("user_correction", 7)]
            .map(|(d, t)| (d.to_owned(), t))
    );
    let found = e.store().daydream_signals().unwrap();
    let error = found.iter().find(|s| s.detector == "tool_error").unwrap();
    assert_eq!(error.error_class, "compile_error");
    assert!(
        error
            .signal_key
            .starts_with("tool_error:shell:compile_error:")
    );
    let gate = e.scrub_gate().unwrap();
    assert_eq!(
        gate.scan(&error.excerpt).0.as_str(),
        "cargo test -p tide-parser → error[E0308]: mismatched types"
    );
    let correction = found
        .iter()
        .find(|s| s.detector == "user_correction")
        .unwrap();
    assert!(
        gate.scan(&correction.excerpt)
            .0
            .as_str()
            .starts_with("no, that's wrong: the Newlyn file")
    );
    let recovery = found.iter().find(|s| s.detector == "recovery").unwrap();
    assert_eq!(recovery.detail["fixed_at"], 5);
    assert_eq!(recovery.detail["edits"], 1);
    assert!(
        recovery.detail["then"]
            .as_str()
            .unwrap()
            .starts_with("The parser now reads")
    );

    // And none of it holds what was planted.
    let all = everything(&e);
    for secret in PLANTED {
        assert!(
            !all.contains(secret),
            "a planted credential reached the store"
        );
        assert!(
            !all.contains(&secret[8..24]),
            "part of a planted credential reached the store"
        );
    }
    // Nor the conversation: the digest has names, outcomes and hashes.
    assert!(
        !all.contains("station files first"),
        "an assistant turn's words were kept"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_has_not_grown_is_not_opened_again() {
    let dir = scratch("unchanged");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let e = engine();
    e.import_log_path(&path, &disk()).unwrap();
    let again = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(
        (again.files, again.files_unchanged, again.bytes_read),
        (0, 1, 0)
    );
    assert_eq!(
        again.sessions_new + again.sessions_updated + again.sessions_appended,
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_log_that_grew_is_read_from_where_it_was_left() {
    let whole = fixture();
    let dir = scratch("grew");
    let path = dir.join("session.jsonl");

    // First while the failing command is still running: its call is in the
    // file and its result isn't.
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    std::fs::write(&path, &whole[..cut]).unwrap();
    let e = engine();
    let first = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(first.sessions_new, 1);
    let read_to = e
        .store()
        .transcript_source("claude-code", path.to_str().unwrap())
        .unwrap()
        .unwrap()
        .byte_offset;
    assert!(
        (read_to as usize) < cut,
        "it stopped before the call with no result yet"
    );
    assert_eq!(signals(&e), [], "nothing has failed yet as far as was read");

    // Then the rest of the session.
    std::fs::write(&path, &whole).unwrap();
    let second = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!((second.sessions_new, second.sessions_appended), (0, 1));
    assert_eq!(
        second.bytes_read,
        whole.len() as u64 - read_to,
        "only the new bytes were read"
    );
    assert_eq!(first.turns + second.turns, 11);

    // Read in two goes or one, it comes to the same session and signals.
    let once = engine();
    let other = dir.join("whole.jsonl");
    std::fs::write(&other, &whole).unwrap();
    once.import_log_path(&other, &disk()).unwrap();
    assert_eq!(signals(&e), signals(&once));
    let session = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(session.turn_count, 11);
    assert_eq!(session.findings["counts"]["stripe-key"], 1);
    assert_eq!(session.findings["counts"]["github-token"], 1);
    // What the second read quoted is there, with the first read's turns counted in.
    let found = e.store().daydream_signals().unwrap();
    let gate = e.scrub_gate().unwrap();
    let error = found.iter().find(|s| s.detector == "tool_error").unwrap();
    assert!(
        gate.scan(&error.excerpt)
            .0
            .as_str()
            .contains("error[E0308]")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_was_rewritten_is_read_from_the_start() {
    let whole = fixture();
    let dir = scratch("rewritten");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, &whole).unwrap();
    let e = engine();
    e.import_log_path(&path, &disk()).unwrap();
    // The same session, saved again with its first line gone and more at the end.
    let first_line = whole.iter().position(|b| *b == b'\n').unwrap() + 1;
    let mut rewritten = whole[first_line..].to_vec();
    rewritten.extend_from_slice(&whole[..first_line]);
    rewritten.extend_from_slice(&whole[..first_line]);
    assert!(rewritten.len() > whole.len());
    std::fs::write(&path, &rewritten).unwrap();
    let again = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(
        again.bytes_read,
        rewritten.len() as u64,
        "all of it, since it no longer starts the same"
    );
    assert_eq!((again.sessions_updated, again.sessions_appended), (1, 0));
    assert_eq!(e.store().transcript_session_count().unwrap(), 1);
    assert_eq!(signals(&e).len(), 3, "found again, once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_is_read_file_by_file_and_a_file_that_is_not_a_log_is_only_that() {
    let dir = scratch("folder");
    let project = dir.join("-home-dev-projects-tide-tables");
    std::fs::create_dir_all(project.join(format!("{SESSION_ID}/subagents"))).unwrap();
    let source = fixture_root().join("-home-dev-projects-tide-tables");
    std::fs::copy(
        source.join(format!("{SESSION_ID}.jsonl")),
        project.join(format!("{SESSION_ID}.jsonl")),
    )
    .unwrap();
    std::fs::copy(
        source.join(format!(
            "{SESSION_ID}/subagents/agent-a1b2c3d4e5f60718.jsonl"
        )),
        project.join(format!(
            "{SESSION_ID}/subagents/agent-a1b2c3d4e5f60718.jsonl"
        )),
    )
    .unwrap();
    std::fs::write(project.join("notes.jsonl"), b"this is not a session log\n").unwrap();
    let e = engine();
    // With nobody saying whose folder it is, a file is read only if its
    // content says what it is: the one that isn't a log is passed over.
    let done = e.import_log_path(&dir, &disk()).unwrap();
    assert_eq!((done.files, done.sessions_new), (2, 2));
    assert!(done.errors.is_empty(), "{:?}", done.errors);

    // Told it is Claude Code's folder, the file that can't be read is
    // reported, and only it.
    let named = ImportOptions {
        client: Some(Client::ClaudeCode),
        ..disk()
    };
    let again = e.import_log_path(&dir, &named).unwrap();
    // (A log written a moment ago may have its last lines still to be read,
    // so not both of them need be unchanged.)
    assert_eq!(again.errors.len(), 1);
    assert_eq!(again.sessions_new, 0);
    assert!(again.errors[0].path.ends_with("notes.jsonl"));
    assert!(
        !again.errors[0].message.contains("not a session log\n"),
        "an error never quotes the file"
    );
    let counts = e.store().transcript_session_counts().unwrap();
    assert_eq!(counts["claude-code"], (2, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_upload_is_a_whole_log_and_the_same_one_twice_is_once() {
    let e = engine();
    let options = ImportOptions {
        settled: true,
        ..ImportOptions::new(Origin::Upload)
    };
    let done = e
        .import_log_bytes("my export (2).jsonl", &fixture(), &options)
        .unwrap();
    assert_eq!((done.sessions_new, done.turns), (1, 11));
    let session = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        (session.origin, session.source_path.as_str()),
        (Origin::Upload, "my export (2).jsonl")
    );
    let again = e
        .import_log_bytes("renamed.jsonl", &fixture(), &options)
        .unwrap();
    assert_eq!((again.sessions_new, again.sessions_unchanged), (0, 1));
    assert!(e.import_log_bytes("x.txt", b"hello", &options).is_err());
    // A person can say which project it belongs to.
    let other = engine();
    let named = ImportOptions {
        project: Some("harmonics"),
        ..options
    };
    other
        .import_log_bytes("x.jsonl", &fixture(), &named)
        .unwrap();
    assert_eq!(
        other
            .store()
            .transcript_session_lookup("claude-code", SESSION_ID)
            .unwrap()
            .unwrap()
            .project,
        "harmonics"
    );
}

#[test]
fn retention_keeps_scrubbed_turns_across_reads_and_only_when_asked() {
    let whole = fixture();
    let dir = scratch("retention");
    let path = dir.join("session.jsonl");
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    std::fs::write(&path, &whole[..cut]).unwrap();
    let e = engine_with(EngineConfig {
        transcript_retention_days: Some(30),
        ..EngineConfig::default()
    });
    e.import_log_path(&path, &disk()).unwrap();
    std::fs::write(&path, &whole).unwrap();
    e.import_log_path(&path, &disk()).unwrap();
    let session = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert!(session.retained);
    let turns = e
        .store()
        .transcript_session_turns(session.id)
        .unwrap()
        .unwrap();
    assert_eq!(turns.len(), 11);
    assert_eq!(
        turns.iter().map(|t| t.index).collect::<Vec<_>>(),
        (0..11).collect::<Vec<_>>()
    );
    let all = everything(&e);
    for secret in PLANTED {
        assert!(
            !all.contains(secret),
            "kept turns hold a planted credential"
        );
    }
    assert!(
        all.contains("station files first"),
        "the scrubbed words are kept when retention is on"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_is_read_while_daydream_is_off() {
    let dir = scratch("off");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Off,
        ..EngineConfig::default()
    });
    assert!(e.import_log_path(&path, &disk()).is_err());
    assert!(e.import_all_logs(&disk()).is_err());
    assert!(e.import_log_bytes("x.jsonl", &fixture(), &disk()).is_err());
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An environment in which `dir` is Claude Code's own folder and the home
/// folder, so its `projects` is where Claude Code's sessions are and
/// `.cursor/projects` where Cursor's are.
fn claude_home(dir: &std::path::Path) -> omnimem_transcripts::Env {
    omnimem_transcripts::Env::new(dir, &[("CLAUDE_CONFIG_DIR", dir.to_str().unwrap())])
}

#[test]
fn inside_a_flatpak_other_programs_data_is_looked_for_where_it_really_is() {
    use omnimem_engine::logs::outside_the_sandbox;
    use omnimem_transcripts::{Adapter, Env, OpenCode};
    let sandbox = [
        ("FLATPAK_ID", "com.squarecows.OmniMem"),
        (
            "XDG_DATA_HOME",
            "/home/dev/.var/app/com.squarecows.OmniMem/data",
        ),
        (
            "XDG_CONFIG_HOME",
            "/home/dev/.var/app/com.squarecows.OmniMem/config",
        ),
    ];
    // The app's own data folder is not where OpenCode keeps anything.
    let inside = outside_the_sandbox(Env::new("/home/dev", &sandbox));
    assert_eq!(inside.var("XDG_DATA_HOME"), Some("/home/dev/.local/share"));
    assert_eq!(inside.var("XDG_CONFIG_HOME"), Some("/home/dev/.config"));
    if cfg!(target_os = "linux") {
        assert_eq!(
            OpenCode.roots(&inside)[0],
            std::path::Path::new("/home/dev/.local/share/opencode")
        );
    }
    // Where the machine has them somewhere else, Flatpak says where.
    let mut moved = sandbox.to_vec();
    moved.push(("HOST_XDG_DATA_HOME", "/srv/data"));
    let inside = outside_the_sandbox(Env::new("/home/dev", &moved));
    assert_eq!(inside.var("XDG_DATA_HOME"), Some("/srv/data"));
    // Outside a Flatpak nothing is changed.
    let plain = outside_the_sandbox(Env::new("/home/dev", &[("XDG_DATA_HOME", "/data")]));
    assert_eq!(plain.var("XDG_DATA_HOME"), Some("/data"));
}

#[test]
fn a_hook_can_only_queue_a_file_in_its_clients_own_folder() {
    let dir = scratch("queue-where");
    let env = claude_home(&dir);
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    let queued = |path: &std::path::Path| {
        e.enqueue_session_log_in(&env, Client::ClaudeCode, path.to_str(), None)
            .unwrap()
    };
    let inside = dir.join("projects/-p/session.jsonl");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    std::fs::write(&inside, fixture()).unwrap();
    assert!(queued(&inside));

    // A file somewhere else, however it is spelt.
    let outside = dir.join("elsewhere.jsonl");
    std::fs::write(&outside, fixture()).unwrap();
    assert!(!queued(&outside));
    assert!(!queued(&dir.join("projects/-p/../../elsewhere.jsonl")));
    assert!(!queued(std::path::Path::new("/etc/hostname")));
    // Not a file: a folder, or nothing at all.
    assert!(!queued(&dir.join("projects/-p")));
    assert!(!queued(&dir.join("projects/-p/missing.jsonl")));
    // A link inside the folder to a file outside it is where it points.
    #[cfg(unix)]
    {
        let link = dir.join("projects/-p/link.jsonl");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(!queued(&link));
    }
    // Another client's folder is not this one's.
    assert!(
        !e.enqueue_session_log_in(&env, Client::Cursor, inside.to_str(), None)
            .unwrap()
    );
    assert_eq!(e.store().enrichment_pending().unwrap(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hook_hands_a_log_to_the_queue_only_when_asked_to() {
    // The scratch folder as Claude Code's own, where its sessions are.
    let dir = scratch("queue");
    let env = claude_home(&dir);
    let path = dir.join("projects/-p/session.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, fixture()).unwrap();
    let shown = path.to_str().unwrap();

    // The default is manual: a hook queues nothing.
    let manual = engine();
    assert!(
        !manual
            .enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), None)
            .unwrap()
    );
    assert_eq!(manual.store().enrichment_pending().unwrap(), 0);

    // Not for a client the person left out.
    let narrowed = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        daydream_sources: Some(vec!["codex".to_owned()]),
        ..EngineConfig::default()
    });
    assert!(
        !narrowed
            .enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), None)
            .unwrap()
    );

    let hooks = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(
        hooks
            .enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), Some("harmonics"))
            .unwrap()
    );
    assert_eq!(
        hooks.store().transcript_session_count().unwrap(),
        0,
        "the hook only queued it"
    );
    assert!(hooks.process_next_enrichment().unwrap());
    let session = hooks
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        (session.origin, session.project.as_str(), session.turn_count),
        (Origin::Hook, "harmonics", 11)
    );
    assert!(
        !hooks.process_next_enrichment().unwrap(),
        "the job was removed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_person_can_stop_one_clients_sessions_being_read_as_they_end() {
    let dir = scratch("after-sessions");
    let env = claude_home(&dir);
    let path = dir.join("projects/-p/session.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, fixture()).unwrap();
    let shown = path.to_str().unwrap();
    // And a Cursor transcript, in Cursor's own folder.
    let cursor = dir.join(".cursor/projects/p/agent-transcripts/t.jsonl");
    std::fs::create_dir_all(cursor.parent().unwrap()).unwrap();
    std::fs::write(&cursor, b"{}\n").unwrap();
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    // On for every client until a person says otherwise.
    assert!(e.reads_after_sessions(Client::ClaudeCode).unwrap());
    let claude = |e: &Engine| {
        e.log_sources()
            .unwrap()
            .into_iter()
            .find(|s| s.client == "claude-code")
            .unwrap()
    };
    assert!(claude(&e).after_sessions && claude(&e).reports_session_end);
    assert!(
        claude(&e).keeps_days.is_some(),
        "Claude Code deletes old sessions"
    );

    // Queued, and then switched off before the worker got to it: not read.
    assert!(
        e.enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), None)
            .unwrap()
    );
    e.set_reads_after_sessions(Client::ClaudeCode, false)
        .unwrap();
    assert!(!claude(&e).after_sessions);
    assert!(e.process_next_enrichment().unwrap());
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);

    // Off for that client alone, and nothing more is queued for it.
    assert!(
        !e.enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), None)
            .unwrap()
    );
    assert!(e.reads_after_sessions(Client::Cursor).unwrap());
    assert!(
        e.enqueue_session_log_in(&env, Client::Cursor, cursor.to_str(), None)
            .unwrap()
    );
    // A person can still read it themselves.
    assert_eq!(e.import_log_path(&path, &disk()).unwrap().sessions_new, 1);

    // And on again.
    e.set_reads_after_sessions(Client::ClaudeCode, true)
        .unwrap();
    assert!(e.reads_after_sessions(Client::ClaudeCode).unwrap());
    assert!(
        e.enqueue_session_log_in(&env, Client::ClaudeCode, Some(shown), Some("x"))
            .unwrap()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_codes_retention_is_read_from_its_settings_and_nowhere_else() {
    use omnimem_engine::logs::{claude_code_cleanup_days, claude_code_settings_path};
    use omnimem_transcripts::Env;
    let dir = scratch("claude-code-keeps");
    assert_eq!(
        claude_code_settings_path(&Env::new("/home/dev", &[])).unwrap(),
        std::path::Path::new("/home/dev/.claude/settings.json")
    );
    assert_eq!(
        claude_code_settings_path(&Env::new(
            "/home/dev",
            &[("CLAUDE_CONFIG_DIR", "/srv/claude")]
        ))
        .unwrap(),
        std::path::Path::new("/srv/claude/settings.json")
    );
    let settings = dir.join("settings.json");
    assert_eq!(claude_code_cleanup_days(&settings), None, "no file");
    std::fs::write(&settings, r#"{"model": "x"}"#).unwrap();
    assert_eq!(claude_code_cleanup_days(&settings), None, "not said");
    std::fs::write(&settings, r#"{"cleanupPeriodDays": 90}"#).unwrap();
    assert_eq!(claude_code_cleanup_days(&settings), Some(90));
    std::fs::write(&settings, "not json").unwrap();
    assert_eq!(claude_code_cleanup_days(&settings), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_scan_says_what_an_import_would_find_and_writes_nothing() {
    let dir = scratch("scan");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let before: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    let scan = scan_path(&path, None, &scan_gate().unwrap());
    assert_eq!(
        (scan.files, scan.sessions, scan.turns, scan.tool_calls),
        (1, 1, 11, 7)
    );
    assert_eq!(scan.formats.get("claude-code"), Some(&1));
    assert_eq!(scan.findings.get("stripe-key"), Some(&1));
    assert_eq!(scan.findings.get("github-token"), Some(&1));
    let report = serde_json::to_string(&scan).unwrap();
    for secret in PLANTED {
        assert!(!report.contains(secret));
    }
    // No store was opened, so nothing was made beside the file.
    let after: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
    let nothing = scan_path(&dir.join("missing.jsonl"), None, &scan_gate().unwrap());
    assert_eq!((nothing.files, nothing.errors.len()), (0, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sources_list_every_guide_client() {
    let e = engine_with(EngineConfig {
        daydream_sources: Some(vec!["claude-code".to_owned()]),
        ..EngineConfig::default()
    });
    let sources = e.log_sources().unwrap();
    assert_eq!(sources.len(), 13);
    let claude = sources.iter().find(|s| s.client == "claude-code").unwrap();
    assert!(claude.reads_files && claude.allowed);
    assert_eq!(claude.roots.len(), 1);
    let lumo = sources.iter().find(|s| s.client == "lumo").unwrap();
    assert!(!lumo.reads_files && !lumo.allowed && lumo.roots.is_empty());
}
