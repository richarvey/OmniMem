//! Session logs through the engine: the adapter, the gate, the store and the
//! detectors, against the Claude Code fixture.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::logs::{
    ImportOptions, MAX_LOG_BYTES, MAX_ZIP_ENTRY_BYTES, discover_log_sources, queue_session_log,
    scan_gate, scan_path,
};
use omnimem_engine::{DaydreamMode, Engine, EngineConfig};
use omnimem_store::{Origin, SourceKind, SourceState, Store};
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
fn a_growing_copy_cannot_append_to_another_files_session() {
    let dir = scratch("copies");
    let a = dir.join("a.jsonl");
    let b = dir.join("b.jsonl");
    let whole = fixture();
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    std::fs::write(&a, &whole[..cut]).unwrap();
    // Two files with the same session id and a different first part.
    let other = std::str::from_utf8(&whole[..cut])
        .unwrap()
        .replace("station files first", "other files instead");
    assert_ne!(other.as_bytes(), &whole[..cut]);
    std::fs::write(&b, other).unwrap();
    let e = engine_with(EngineConfig {
        transcript_retention_days: Some(30),
        ..EngineConfig::default()
    });
    assert_eq!(e.import_log_path(&a, &disk()).unwrap().sessions_new, 1);
    assert_eq!(e.import_log_path(&b, &disk()).unwrap().sessions_updated, 1);
    std::fs::write(&a, &whole).unwrap();
    let done = e.import_log_path(&a, &disk()).unwrap();
    assert!(done.errors.is_empty(), "{:?}", done.errors);
    assert_eq!(
        (done.sessions_updated, done.sessions_appended, done.turns),
        (1, 0, 11)
    );
    let row = e
        .store()
        .transcript_session(done.session_ids[0])
        .unwrap()
        .unwrap();
    assert_eq!(row.source_path, a.to_str().unwrap());
    assert_eq!(row.byte_end, whole.len() as u64);
    assert!(!everything(&e).contains("other files instead"));
    assert!(everything(&e).contains("station files first"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_checkpoint_retry_neither_duplicates_turns_nor_loses_signals() {
    let dir = scratch("checkpoint-retry");
    let path = dir.join("session.jsonl");
    let db = dir.join("store.sqlite");
    let e = Engine::new(
        Arc::new(Store::open(&db).unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    );
    let sql = rusqlite::Connection::open(&db).unwrap();
    let whole = fixture();
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    std::fs::write(&path, &whole[..cut]).unwrap();
    let first = e.import_log_path(&path, &disk()).unwrap();
    let id = first.session_ids[0];
    let row = || e.store().transcript_session(id).unwrap().unwrap();
    let prefix = row();
    std::fs::write(&path, &whole).unwrap();

    // Failing to store a signal rolls back the append too.
    sql.execute_batch(
        "CREATE TRIGGER fail_signal BEFORE INSERT ON daydream_signals
                       BEGIN SELECT RAISE(ABORT, 'signal write failed'); END",
    )
    .unwrap();
    assert_eq!(e.import_log_path(&path, &disk()).unwrap().errors.len(), 1);
    assert_eq!(row(), prefix);
    sql.execute_batch("DROP TRIGGER fail_signal").unwrap();

    // The row and signals committed, but the file checkpoint did not.
    sql.execute_batch(
        "CREATE TRIGGER fail_checkpoint BEFORE UPDATE OF byte_offset ON transcript_sources
                       BEGIN SELECT RAISE(ABORT, 'checkpoint failed'); END",
    )
    .unwrap();
    assert_eq!(e.import_log_path(&path, &disk()).unwrap().errors.len(), 1);
    let finished = row();
    assert_eq!(finished.turn_count, 11);
    let expected = signals(&e);
    assert_eq!(expected.len(), 3);
    let replay = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!((replay.sessions_unchanged, replay.turns), (1, 0));
    assert_eq!(row(), finished);
    assert_eq!(signals(&e), expected);
    sql.execute_batch("DROP TRIGGER fail_checkpoint").unwrap();

    // Before imports committed the signals with the row, a crash could
    // leave just the row. A retry must also recover the excerpts and indices.
    sql.execute_batch(
        "DELETE FROM daydream_signals;
                       UPDATE transcript_sessions SET daydreamed_at = NULL",
    )
    .unwrap();
    let replay = e.import_log_path(&path, &disk()).unwrap();
    assert!(replay.errors.is_empty(), "{:?}", replay.errors);
    assert_eq!(
        (replay.sessions_unchanged, replay.turns, replay.signals),
        (1, 0, 3)
    );
    assert_eq!(signals(&e), expected);
    let gate = e.scrub_gate().unwrap();
    let found = e.store().daydream_signals_of(id).unwrap();
    let error = found.iter().find(|s| s.detector == "tool_error").unwrap();
    assert!(
        gate.scan(&error.excerpt)
            .0
            .as_str()
            .contains("error[E0308]")
    );
    assert_eq!(row().findings, finished.findings);
    assert_eq!(
        e.import_log_path(&path, &disk()).unwrap().files_unchanged,
        1
    );
    drop(sql);
    drop(e);
    let _ = std::fs::remove_dir_all(dir);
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
fn a_pathless_opencode_job_honours_a_later_opt_out() {
    // Give the worker its own process environment so even a regression
    // cannot open the developer's real OpenCode database.
    const CHILD: &str = "OMNIMEM_TEST_PATHLESS_OPT_OUT";
    if std::env::var_os(CHILD).is_none() {
        let dir = scratch("pathless");
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_pathless_opencode_job_honours_a_later_opt_out"])
            .env(CHILD, "1")
            .env("HOME", &dir)
            .env("XDG_DATA_HOME", &dir)
            .env("OPENCODE_DB", dir.join("fixture.db"))
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        return;
    }
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(e.enqueue_session_log(Client::OpenCode, None, None).unwrap());
    e.set_reads_after_sessions(Client::OpenCode, false).unwrap();
    assert!(e.process_next_enrichment().unwrap());
    // Even a missing root would have been recorded by import_client_logs.
    assert!(e.store().transcript_sources().unwrap().is_empty());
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
    assert_eq!(sources.len(), 14);
    let hermes = sources.iter().find(|s| s.client == "hermes").unwrap();
    assert!(hermes.reads_files && !hermes.allowed);
    let claude = sources.iter().find(|s| s.client == "claude-code").unwrap();
    assert!(claude.reads_files && claude.allowed);
    assert_eq!(claude.roots.len(), 1);
    let lumo = sources.iter().find(|s| s.client == "lumo").unwrap();
    assert!(!lumo.reads_files && !lumo.allowed && lumo.roots.is_empty());
}

/// Run one of these tests again in a child process with its own environment,
/// so a setting can be given without touching this process's, and so nothing
/// reads the developer's real client folders.
fn in_a_child(test: &str, env: &[(&str, &str)]) -> std::process::Output {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test]);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn child_succeeded(out: &std::process::Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A zip of entries and folders, in memory, like the settings tests build.
fn zip_of(entries: &[(&str, &[u8])], folders: &[&str]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for folder in folders {
        writer.add_directory(*folder, options).unwrap();
    }
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// A codex rollout with its `session_meta` line taken off: with no id in the
/// events, the id comes from the file's name alone.
fn codex_rollout_without_its_meta_line() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../omnimem-transcripts/tests/fixtures/codex/sessions/2026/11/20/\
         rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl",
    );
    let text = std::fs::read_to_string(path).unwrap();
    let first_line = text.find('\n').unwrap();
    text.as_bytes()[first_line + 1..].to_vec()
}

/// A Cursor transcript: a whole file read again when it is saved again.
fn cursor_transcript() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../omnimem-transcripts/tests/fixtures/cursor/projects/home-dev-projects-ledger/\
             agent-transcripts/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c/\
             7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c.jsonl",
    ))
    .unwrap()
}

/// A private key block drops its whole segment; three of them hold a session
/// for review. In pieces so the repository's own secret scan passes this file.
const PEM: &str = concat!("-----BEGIN ", "PRIVATE KEY-----");

#[test]
fn naming_a_client_whose_files_omnimem_does_not_read_is_refused() {
    let e = engine();
    let options = ImportOptions {
        client: Some(Client::Lumo),
        ..ImportOptions::new(Origin::Upload)
    };
    let err = e
        .import_log_bytes("x.jsonl", &fixture(), &options)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("OmniMem doesn't read Lumo's files"),
        "{err}"
    );
}

#[test]
fn a_client_omnimem_reads_no_files_for_cannot_be_queued_either() {
    let dir = scratch("queue-lumo");
    let env = claude_home(&dir);
    let path = dir.join("x.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(
        !e.enqueue_session_log_in(&env, Client::Lumo, path.to_str(), None)
            .unwrap()
    );
    assert_eq!(e.store().enrichment_pending().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_queued_log_from_a_client_omnimem_reads_no_files_for_is_only_reported() {
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(queue_session_log(e.store(), Client::Lumo, Some("/no/such/log.jsonl"), None).unwrap());
    assert!(e.process_next_enrichment().unwrap());
    assert_eq!(e.store().enrichment_pending().unwrap(), 0);
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
}

#[test]
fn a_queued_log_under_a_folder_the_person_switched_off_is_dropped() {
    use omnimem_transcripts::Env;
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    // The root as this process sees it, switched off in the store. The job
    // is dropped before the file is ever looked at, so it needn't exist.
    let root = omnimem_transcripts::adapters()
        .into_iter()
        .find(|a| a.client() == Client::ClaudeCode)
        .unwrap()
        .roots(&Env::from_process())
        .remove(0);
    let shown = root.to_string_lossy().into_owned();
    let source = e
        .store()
        .transcript_source_upsert("claude-code", &shown, SourceKind::Root, SourceState::Found)
        .unwrap();
    e.store()
        .transcript_source_set_enabled(source.id, false)
        .unwrap();
    let path = format!("{shown}/-p/session.jsonl");
    assert!(queue_session_log(e.store(), Client::ClaudeCode, Some(&path), None).unwrap());
    assert!(e.process_next_enrichment().unwrap());
    assert_eq!(e.store().enrichment_pending().unwrap(), 0);
    assert_eq!(
        e.store().transcript_session_count().unwrap(),
        0,
        "nothing under a switched-off folder is read"
    );
}

#[test]
fn a_pathless_queued_job_reads_the_clients_whole_folder() {
    // Its own process environment, so even a regression cannot open the
    // developer's real OpenCode database.
    const CHILD: &str = "OMNIMEM_TEST_PATHLESS_PROCESS";
    if std::env::var_os(CHILD).is_none() {
        let dir = scratch("pathless-process");
        let out = in_a_child(
            "a_pathless_queued_job_reads_the_clients_whole_folder",
            &[
                (CHILD, "1"),
                ("HOME", dir.to_str().unwrap()),
                ("XDG_DATA_HOME", dir.to_str().unwrap()),
                ("XDG_CONFIG_HOME", dir.to_str().unwrap()),
                ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
                ("OPENCODE_DB", dir.join("fixture.db").to_str().unwrap()),
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
        child_succeeded(&out);
        return;
    }
    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(e.enqueue_session_log(Client::OpenCode, None, None).unwrap());
    assert!(e.process_next_enrichment().unwrap(), "the job ran");
    assert!(!e.process_next_enrichment().unwrap(), "it was removed");
    // With no path the whole client is read: its root was recorded, even
    // though it is missing, and nothing was read from it.
    let sources = e.store().transcript_sources().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].client, "opencode");
    assert_eq!(sources[0].state, SourceState::Missing);
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
}

#[test]
fn a_session_with_no_id_anywhere_is_skipped_not_recorded() {
    let e = engine();
    // The file's name ends in the id, and "rollout-" alone has none, so the
    // session would be every other such session too.
    let options = ImportOptions {
        client: Some(Client::Codex),
        ..ImportOptions::new(Origin::Upload)
    };
    let done = e
        .import_log_bytes(
            "rollout-.jsonl",
            &codex_rollout_without_its_meta_line(),
            &options,
        )
        .unwrap();
    assert_eq!((done.sessions_new, done.skipped_lines), (0, 1));
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
}

#[test]
fn a_report_from_a_client_left_out_of_the_sources_is_refused() {
    let e = engine_with(EngineConfig {
        daydream_sources: Some(vec!["codex".to_owned()]),
        ..EngineConfig::default()
    });
    let err = e
        .submit_session_log(
            "claude-code",
            Some("s1"),
            None,
            None,
            &[serde_json::json!({"role": "user", "text": "hi"})],
        )
        .unwrap_err();
    assert!(err.to_string().contains("aren't being read"), "{err}");
}

#[test]
fn a_held_report_cannot_be_replaced_by_a_later_one_with_the_same_id() {
    let e = engine();
    let turns = [
        serde_json::json!({"role": "user", "text": PEM}),
        serde_json::json!({"role": "assistant", "text": PEM}),
        serde_json::json!({"role": "user", "text": PEM}),
    ];
    let held = e
        .submit_session_log("claude-ai", Some("held-1"), None, None, &turns)
        .unwrap();
    assert!(held["held_for_review"].as_bool().unwrap());
    let row = || {
        e.store()
            .transcript_session_lookup("claude-ai", "held-1")
            .unwrap()
            .unwrap()
    };
    assert!(row().quarantined);
    let again = e.submit_session_log(
        "claude-ai",
        Some("held-1"),
        None,
        None,
        &[serde_json::json!({"role": "user", "text": "something else"})],
    );
    let err = again.unwrap_err();
    assert!(
        err.to_string().contains("isn't the agent's to replace"),
        "{err}"
    );
    assert_eq!(row().turn_count, 3);
    assert!(row().quarantined);
}

#[test]
fn a_store_that_fails_mid_import_reports_it_and_a_report_passes_it_through() {
    let dir = scratch("store-fail");
    let db = dir.join("store.sqlite");
    let e = Engine::new(
        Arc::new(Store::open(&db).unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    );
    let sql = rusqlite::Connection::open(&db).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER fail_session BEFORE INSERT ON transcript_sessions
                        BEGIN SELECT RAISE(ABORT, 'no session writes'); END",
    )
    .unwrap();

    // An upload whose session can't be written is that upload's error.
    let options = ImportOptions {
        settled: true,
        ..ImportOptions::new(Origin::Upload)
    };
    assert!(e.import_log_bytes("x.jsonl", &fixture(), &options).is_err());

    // A report's is passed through as it came, when it isn't a field's fault.
    let err = e
        .submit_session_log(
            "claude-ai",
            Some("s1"),
            None,
            None,
            &[serde_json::json!({"role": "user", "text": "hi"})],
        )
        .unwrap_err();
    assert!(
        !err.to_string().contains("isn't the agent's to replace"),
        "{err}"
    );

    sql.execute_batch("DROP TRIGGER fail_session").unwrap();
    assert_eq!(
        e.import_log_bytes("x.jsonl", &fixture(), &options)
            .unwrap()
            .sessions_new,
        1
    );
    assert_eq!(
        e.submit_session_log(
            "claude-ai",
            Some("s1"),
            None,
            None,
            &[serde_json::json!({"role": "user", "text": "hi"})],
        )
        .unwrap()["status"],
        "recorded"
    );
    drop(sql);
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_oversized_log_is_refused_without_being_read() {
    let dir = scratch("oversized");
    let path = dir.join("session.jsonl");
    {
        // A sparse file: the size is there, the bytes aren't.
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&fixture()[..8192]).unwrap();
        file.set_len(MAX_LOG_BYTES + 1).unwrap();
    }
    // A scan says what it would find and reads none of it.
    let scan = scan_path(&path, None, &scan_gate().unwrap());
    assert_eq!((scan.files, scan.errors.len()), (0, 1));
    assert!(
        scan.errors[0].message.contains("too large"),
        "{}",
        scan.errors[0].message
    );
    // And an import reports it as that file's failure.
    let e = engine();
    let done = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(done.bytes_read, 0, "nothing was read");
    assert_eq!(done.errors.len(), 1);
    assert!(
        done.errors[0]
            .message
            .contains("too large to be a session log"),
        "{}",
        done.errors[0].message
    );
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_socket_is_neither_scanned_nor_imported() {
    use std::os::unix::net::UnixListener;
    let dir = scratch("socket");
    let sock = dir.join("s.jsonl");
    let _listener = UnixListener::bind(&sock).unwrap();
    // A scan sizes it as nothing and can't open it.
    let scan = scan_path(&sock, None, &scan_gate().unwrap());
    assert_eq!((scan.files, scan.errors.len()), (0, 1));
    assert!(
        scan.errors[0].message.contains("can't be read"),
        "{}",
        scan.errors[0].message
    );
    // An import refuses it before opening anything.
    let e = engine();
    let done = e.import_log_path(&sock, &disk()).unwrap();
    assert_eq!(done.errors.len(), 1);
    assert_eq!(done.errors[0].message, "isn't a file or a folder");
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_scan_reports_a_file_that_wont_parse_and_quotes_nothing() {
    let dir = scratch("scan-bad");
    let path = dir.join("bad.jsonl");
    std::fs::write(&path, b"this is not json\n").unwrap();
    let scan = scan_path(&path, Some(Client::ClaudeCode), &scan_gate().unwrap());
    assert_eq!((scan.files, scan.errors.len()), (0, 1));
    assert!(
        scan.errors[0].message.contains("doesn't look like"),
        "{}",
        scan.errors[0].message
    );
    assert!(!scan.errors[0].message.contains("this is not json"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_whole_file_saved_again_after_the_last_read_is_read_again() {
    let dir = scratch("whole-again");
    let path = dir.join("t.jsonl");
    let bytes = cursor_transcript();
    std::fs::write(&path, &bytes).unwrap();
    let e = engine();
    let first = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(
        (first.files, first.sessions_new),
        (1, 1),
        "{:?}",
        first.errors
    );

    // The same bytes saved again: the same size, but newer than the last
    // read, so it is read once more rather than taken as unchanged. The
    // mtime is set explicitly: a filesystem with whole-second timestamps
    // could otherwise leave it at or below the recorded read time.
    std::fs::write(&path, &bytes).unwrap();
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(future)
        .unwrap();
    let second = e.import_log_path(&path, &disk()).unwrap();
    assert_eq!(
        (
            second.files,
            second.files_unchanged,
            second.sessions_unchanged
        ),
        (1, 0, 1),
        "read again, and the same session from the same bytes"
    );
    assert_eq!(e.store().transcript_session_count().unwrap(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_zip_skips_folder_entries_and_reports_an_entry_that_wont_import() {
    let archive = zip_of(
        &[("good.jsonl", &fixture()), ("bad.jsonl", b"hello\n")],
        &["export/"],
    );
    let e = engine();
    let options = ImportOptions {
        client: Some(Client::ClaudeCode),
        settled: true,
        ..ImportOptions::new(Origin::Upload)
    };
    let done = e
        .import_log_upload("export.zip", &archive, &options)
        .unwrap();
    assert_eq!((done.files, done.sessions_new), (1, 1));
    assert_eq!(done.errors.len(), 1);
    assert_eq!(done.errors[0].path, "bad.jsonl");
    assert!(
        done.errors[0].message.contains("doesn't look like"),
        "{}",
        done.errors[0].message
    );
    assert!(!done.errors[0].message.contains("hello"));
}

#[test]
fn a_zip_entry_declaring_more_than_will_be_read_is_refused() {
    let mut archive = zip_of(&[("big.jsonl", b"tiny")], &[]);
    // A crafted zip lies about an entry's unpacked size in both its headers;
    // they must agree or the archive won't open at all.
    let lie = u32::try_from(MAX_ZIP_ENTRY_BYTES + 1).unwrap();
    for (sig, at) in [
        (b"PK\x03\x04".as_slice(), 22usize),
        (b"PK\x01\x02".as_slice(), 24),
    ] {
        let header = archive.windows(4).position(|w| w == sig).unwrap();
        archive[header + at..header + at + 4].copy_from_slice(&lie.to_le_bytes());
    }
    let e = engine();
    let err = e
        .import_log_upload("big.zip", &archive, &disk())
        .unwrap_err();
    assert!(
        err.to_string().contains("more than OmniMem will read"),
        "{err}"
    );
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
}

#[test]
fn a_log_still_growing_when_its_job_runs_is_waited_on_until_it_stops() {
    let dir = scratch("growing-job");
    let env = claude_home(&dir);
    let path = dir.join("projects/-p/session.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let whole = fixture();
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    std::fs::write(&path, &whole[..cut]).unwrap();

    let e = engine_with(EngineConfig {
        daydream: DaydreamMode::Hooks,
        ..EngineConfig::default()
    });
    assert!(
        e.enqueue_session_log_in(&env, Client::ClaudeCode, path.to_str(), None)
            .unwrap()
    );

    // Keep appending while the worker waits for the file to stop growing.
    let writer_path = path.clone();
    let rest = whole[cut..].to_vec();
    let writer = std::thread::spawn(move || {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&writer_path)
            .unwrap();
        for chunk in rest.chunks(2048) {
            file.write_all(chunk).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    assert!(e.process_next_enrichment().unwrap());
    writer.join().unwrap();

    let session = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!((session.origin, session.turn_count), (Origin::Hook, 11));
    assert_eq!(signals(&e).len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cursor_store_is_a_source_only_when_the_setting_says_so() {
    const CHILD: &str = "OMNIMEM_TEST_CURSOR_STORE";
    if std::env::var_os(CHILD).is_none() {
        let dir = scratch("cursor-store");
        let out = in_a_child(
            "the_cursor_store_is_a_source_only_when_the_setting_says_so",
            &[
                (CHILD, "1"),
                ("HOME", dir.to_str().unwrap()),
                ("XDG_CONFIG_HOME", dir.to_str().unwrap()),
                ("XDG_DATA_HOME", dir.to_str().unwrap()),
                ("DAYDREAM_CURSOR_STORE", "on"),
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
        child_succeeded(&out);
        return;
    }
    let cursor = discover_log_sources()
        .into_iter()
        .find(|s| s.client == "cursor")
        .unwrap();
    assert_eq!(cursor.roots.len(), 2, "its projects, and its store");
    assert!(cursor.roots[1].path.ends_with("globalStorage"));
}

#[test]
fn a_scan_will_not_run_when_its_rule_file_cannot_be_read() {
    const CHILD: &str = "OMNIMEM_TEST_SCAN_GATE";
    if std::env::var_os(CHILD).is_none() {
        let dir = scratch("scan-gate");
        let missing = dir.join("no-such-rules.toml");
        let out = in_a_child(
            "a_scan_will_not_run_when_its_rule_file_cannot_be_read",
            &[
                (CHILD, "1"),
                ("SCRUB_RULES_FILE", missing.to_str().unwrap()),
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
        child_succeeded(&out);
        return;
    }
    let err = scan_gate().unwrap_err();
    let text = err.to_string();
    assert!(text.contains("the scrub gate couldn't be built"), "{text}");
    assert!(text.contains("SCRUB_RULES_FILE"), "{text}");
}

#[test]
fn a_generated_report_id_the_gate_would_redact_is_refused() {
    const CHILD: &str = "OMNIMEM_TEST_REPORT_ID";
    if std::env::var_os(CHILD).is_none() {
        let dir = scratch("report-id");
        let rules = dir.join("rules.toml");
        std::fs::write(
            &rules,
            r#"
title = "test rules"

[[rules]]
id = "no-generated-report-ids"
description = "A test rule: a generated report id is redacted"
regex = '''reported-[0-9a-f]{32}'''
keywords = ["reported-"]
"#,
        )
        .unwrap();
        let out = in_a_child(
            "a_generated_report_id_the_gate_would_redact_is_refused",
            &[(CHILD, "1"), ("SCRUB_RULES_FILE", rules.to_str().unwrap())],
        );
        let _ = std::fs::remove_dir_all(&dir);
        child_succeeded(&out);
        return;
    }
    let e = engine();
    let err = e
        .submit_session_log(
            "claude-ai",
            None,
            None,
            None,
            &[serde_json::json!({"role": "user", "text": "hello"})],
        )
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("do not allow a generated report id"),
        "{err}"
    );
}

#[test]
fn a_rewrite_that_keeps_the_same_size_is_read_from_the_start_too() {
    let whole = fixture();
    let dir = scratch("same-size");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, &whole).unwrap();
    let e = engine();
    e.import_log_path(&path, &disk()).unwrap();
    let read_to = e
        .store()
        .transcript_source("claude-code", path.to_str().unwrap())
        .unwrap()
        .unwrap()
        .byte_offset;
    assert!(read_to > 0);

    // The same bytes with the first line moved to the end: still the same
    // size, but the window before the offset no longer hashes to what it did.
    let first_line = whole.iter().position(|b| *b == b'\n').unwrap() + 1;
    let mut rotated = whole[first_line..].to_vec();
    rotated.extend_from_slice(&whole[..first_line]);
    assert_eq!(rotated.len(), whole.len());
    std::fs::write(&path, &rotated).unwrap();
    // The mtime is set explicitly: a filesystem with whole-second timestamps
    // could otherwise leave it at or below the recorded read time.
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(future)
        .unwrap();

    let again = e.import_log_path(&path, &disk()).unwrap();
    assert!(again.errors.is_empty(), "{:?}", again.errors);
    assert_eq!(
        again.bytes_read,
        rotated.len() as u64,
        "all of it, since the window before the offset no longer matches"
    );
    assert_eq!((again.sessions_updated, again.sessions_appended), (1, 0));
    assert_eq!(e.store().transcript_session_count().unwrap(), 1);
    assert_eq!(signals(&e).len(), 3, "found again, once");
    assert_eq!(
        e.store()
            .transcript_session_lookup("claude-code", SESSION_ID)
            .unwrap()
            .unwrap()
            .turn_count,
        11
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_report_cannot_replace_a_session_that_was_read_from_a_file() {
    let dir = scratch("report-vs-file");
    let path = dir.join("session.jsonl");
    std::fs::write(&path, fixture()).unwrap();
    let e = engine();
    assert_eq!(e.import_log_path(&path, &disk()).unwrap().sessions_new, 1);

    let err = e
        .submit_session_log(
            "claude-code",
            Some(SESSION_ID),
            None,
            None,
            &[serde_json::json!({"role": "user", "text": "something else entirely"})],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("isn't the agent's to replace"),
        "{err}"
    );
    let row = e
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!((row.origin, row.turn_count), (Origin::Disk, 11));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_zip_entry_whose_checksum_is_wrong_is_refused() {
    let mut archive = zip_of(&[("bad.jsonl", b"hello\n")], &[]);
    // The central directory's checksum for the entry is wrong: the read
    // fails at the end of the entry, and the whole upload is refused.
    let header = archive
        .windows(4)
        .position(|w| w == b"PK\x01\x02".as_slice())
        .unwrap();
    archive[header + 16..header + 20].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    let e = engine();
    let options = ImportOptions {
        client: Some(Client::ClaudeCode),
        settled: true,
        ..ImportOptions::new(Origin::Upload)
    };
    let err = e
        .import_log_upload("broken.zip", &archive, &options)
        .unwrap_err();
    assert!(err.to_string().contains("the zip can't be read"), "{err}");
    assert!(!err.to_string().contains("hello"), "{err}");
    assert_eq!(e.store().transcript_session_count().unwrap(), 0);
}
