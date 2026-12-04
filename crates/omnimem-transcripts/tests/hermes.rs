//! The Hermes Agent adapter against a `state.db` made from Hermes's schema
//! (`fixtures/hermes/README.md` says how it was made).

mod common;

use std::path::PathBuf;

use common::{clean, database, fixtures, golden, none_planted};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Env, ErrorClass, Hermes, Input, ParseError, Role, Session, ToolKind,
    ToolStatus, detect,
};

const SESSION: &str = "20261204_101500_a1b2c3d4";
const OPEN_SESSION: &str = "20261204_110000_e5f6a7b8";

fn env() -> Env {
    Env::new("/nowhere", &[])
}

fn db(test: &str) -> PathBuf {
    database(
        &format!("hermes-{test}"),
        "state.db",
        &fixtures("hermes").join("state.sql"),
    )
}

fn sessions(test: &str) -> Vec<(Session, Report)> {
    Hermes
        .parse_path(&db(test), &env())
        .unwrap()
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

#[test]
fn the_sessions_read_as_the_golden_says() {
    let both: Vec<Session> = sessions("golden").into_iter().map(|(s, _)| s).collect();
    golden(&both, &fixtures("hermes").join("expected.json"));
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let read = sessions("exchange");
    // The session with no messages is no session.
    assert_eq!(read.len(), 2);
    let session = &read[0].0;
    assert_eq!(session.client, Client::Hermes);
    assert_eq!(session.id.as_str(), SESSION);
    assert_eq!(session.project.as_str(), "signal-box");
    assert_eq!(session.models.len(), 1);
    assert_eq!(session.models[0].as_str(), "anthropic/claude-sonnet-4.6");
    assert!(session.started_at.is_some() && session.ended_at > session.started_at);

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(
        roles,
        [
            Role::User,
            Role::Assistant,
            Role::Assistant,
            Role::Assistant,
            Role::Assistant,
            Role::User,
            Role::Assistant,
            Role::Tool,
        ],
        "the prompt, the summary, the overheard message and the copy compaction kept are not turns"
    );

    // A command that exits non-zero failed, though it ran.
    let failed = &session.turns[1].tool_calls[0];
    assert_eq!(failed.name.as_str(), "terminal");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "npm test");
    assert_eq!(failed.status, ToolStatus::Error);
    assert_eq!(failed.exit_code, Some(1));
    assert_eq!(failed.error_class, Some(ErrorClass::TestFailure));

    // A tool that answers with an error failed.
    let missing = &session.turns[2].tool_calls[0];
    assert_eq!(missing.kind, ToolKind::Read);
    assert_eq!(missing.status, ToolStatus::Error);
    assert_eq!(missing.error_class, Some(ErrorClass::NotFound));

    let edit = &session.turns[3].tool_calls[0];
    assert_eq!(edit.kind, ToolKind::Edit);
    assert_eq!(edit.input_summary.as_str(), "src/box.js");
    assert_eq!(edit.status, ToolStatus::Ok);

    let passed = &session.turns[4].tool_calls[0];
    assert_eq!(passed.status, ToolStatus::Ok);
    assert_eq!(passed.exit_code, Some(0));

    assert_eq!(
        session.turns[5].text.as_str(),
        "No, keep the old behaviour for negative numbers."
    );
    // Two calls in one message: one answered, one never.
    let last = &session.turns[6].tool_calls;
    assert_eq!(last.len(), 2);
    assert_eq!(last[0].kind, ToolKind::Write);
    assert_eq!(last[0].status, ToolStatus::Ok);
    assert_eq!(last[0].exit_code, None, "only a shell has an exit code");
    assert_eq!(last[1].status, ToolStatus::Unknown);
    // A result with no call to put it on is kept as a turn of its own.
    assert_eq!(
        session.turns[7].text.as_str(),
        "orphaned result with no call"
    );
}

#[test]
fn a_session_still_open_is_read_as_far_as_it_goes() {
    let read = sessions("open");
    let session = &read[1].0;
    assert_eq!(session.id.as_str(), OPEN_SESSION);
    assert_eq!(session.project.as_str(), "");
    assert!(session.models.is_empty());
    // Its end is its last message's time, and the empty message is no turn.
    assert_eq!(session.turns.len(), 2);
    assert!(session.ended_at > session.started_at);
    assert!(session.turns[1].tool_calls.is_empty());
}

#[test]
fn a_row_that_is_not_json_costs_that_row_only() {
    let parsed = Hermes.parse_path(&db("skipped"), &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.skipped, 1);
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let read = sessions("hashes");
    let edit = read[0].0.turns[3].tool_calls[0].file.as_ref().unwrap();
    assert_eq!(edit.path.as_str(), "src/box.js");
    let (before, after) = (edit.before.as_ref().unwrap(), edit.after.as_ref().unwrap());
    assert_ne!(before, after);
    assert!(!before.contains("return") && !after.contains("return"));
    // What a whole file was written as is nowhere in what is kept.
    let whole = serde_json::to_string(&read[0].0).unwrap();
    assert!(!whole.contains("module.exports"));
}

#[test]
fn the_planted_credentials_never_come_out() {
    let read = sessions("planted");
    let (session, report) = &read[0];
    none_planted(&serde_json::to_string(session).unwrap());
    // The prompt is in the database twice (compaction keeps a copy) and is
    // read once.
    assert_eq!(report.counts.get("stripe-key"), Some(&1));
    assert_eq!(report.counts.get("github-token"), Some(&1));
    assert!(!report.quarantined);
    assert!(
        session.turns[0]
            .text
            .as_str()
            .contains("the token is [redacted:stripe-key#")
    );
    assert!(
        session.turns[1].tool_calls[0]
            .output_excerpt
            .as_str()
            .contains("GITHUB_TOKEN=[redacted:")
    );
}

#[test]
fn reading_a_database_leaves_it_as_it_was() {
    let path = db("untouched");
    let before = std::fs::read(&path).unwrap();
    let parsed = Hermes.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.consumed as usize, before.len());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let beside: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["state.db"], "a file was left beside it");
}

#[test]
fn a_database_hermes_has_open_is_read_with_what_its_log_holds() {
    // Hermes's gateway keeps the database open in WAL mode for as long as
    // it runs. What it wrote last is in `state.db-wal`.
    let path = db("wal");
    let writer = rusqlite::Connection::open(&path).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    writer
        .execute(
            "INSERT INTO messages (session_id, role, content, timestamp) VALUES (?1, 'user', 'and one more thing', 1796382400.0)",
            [OPEN_SESSION],
        )
        .unwrap();
    let parsed = Hermes.parse_path(&path, &env()).unwrap();
    let read: Vec<Session> = parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0).0)
        .collect();
    assert_eq!(read[1].turns.len(), 3);
    assert_eq!(read[1].turns[2].text.as_str(), "and one more thing");
    // And the writer was never made to wait.
    writer
        .execute(
            "INSERT INTO messages (session_id, role, content, timestamp) VALUES (?1, 'user', 'still writing', 1796382401.0)",
            [OPEN_SESSION],
        )
        .unwrap();
}

#[test]
fn it_is_known_by_its_columns_and_read_only_where_hermes_keeps_it() {
    let path = db("detect");
    let bytes = std::fs::read(&path).unwrap();
    let input = Input::whole("state.db", &bytes);
    assert_eq!(Hermes.detect(&input), 90);
    assert_eq!(detect(&input).map(|a| a.client()), Some(Client::Hermes));
    // By its columns, whatever the file is called.
    assert_eq!(
        Hermes.detect(&Input::whole("copy-of-it.sqlite", &bytes)),
        85
    );
    assert!(matches!(
        Hermes.parse(&input),
        Err(ParseError::Unsupported(_))
    ));
    assert!(matches!(
        Hermes.parse(&Input::whole("state.db", b"not a database")),
        Err(ParseError::NotThisFormat(_))
    ));
    assert_eq!(
        Hermes.detect(&Input::whole("state.db", b"not a database")),
        0
    );
}

#[test]
fn a_database_that_is_somebody_elses_is_refused() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("hermes-other");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT); CREATE TABLE messages (id INTEGER, body TEXT);",
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        Hermes.parse_path(&path, &env()),
        Err(ParseError::NotThisFormat(_))
    ));
    // Every column Hermes's are read by but the `id` both are ordered by.
    let _ = std::fs::remove_file(&path);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (key TEXT, started_at REAL); \
         CREATE TABLE messages (session_id TEXT, role TEXT, content TEXT, \
         tool_call_id TEXT, tool_calls TEXT);",
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        Hermes.parse_path(&path, &env()),
        Err(ParseError::NotThisFormat(_))
    ));
    assert!(matches!(
        Hermes.parse_path(&dir.join("missing.db"), &env()),
        Err(ParseError::Unreadable)
    ));
}

#[test]
fn sessions_are_found_in_its_home_and_in_each_profile() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("hermes-roots");
    let _ = std::fs::remove_dir_all(&home);
    let hermes = home.join(".hermes");
    for dir in [
        "",
        "profiles/coder",
        "profiles/assistant",
        "profiles/logs-only",
    ] {
        std::fs::create_dir_all(hermes.join(dir)).unwrap();
    }
    for file in [
        "state.db",
        "profiles/coder/state.db",
        "profiles/assistant/state.db",
    ] {
        std::fs::write(hermes.join(file), b"").unwrap();
    }
    let env = Env::new(&home, &[]);
    assert_eq!(Hermes.roots(&env), std::slice::from_ref(&hermes));
    assert_eq!(
        Hermes.files(&hermes),
        [
            hermes.join("state.db"),
            hermes.join("profiles/assistant/state.db"),
            hermes.join("profiles/coder/state.db"),
        ]
    );
    // $HERMES_HOME moves it, as it moves Hermes.
    let moved = Env::new(&home, &[("HERMES_HOME", "/srv/hermes")]);
    assert_eq!(Hermes.roots(&moved), [PathBuf::from("/srv/hermes")]);
    assert!(Hermes.files(&home.join("nothing-here")).is_empty());
}
