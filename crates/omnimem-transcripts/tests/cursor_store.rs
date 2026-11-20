//! Cursor's own store, `state.vscdb`, in the layouts the open-source tools
//! that read it describe (`fixtures/cursor/README.md` says how the fixture
//! was made). Read only when asked for, and never in a way that could get in
//! Cursor's way.

mod common;

use std::path::PathBuf;

use common::{clean, database, fixtures, golden, none_planted};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, CURSOR_STORE_SETTING, Client, Cursor, Env, Input, ParseError, Role, Session, ToolKind,
    ToolStatus, detect,
};

const MAIN: &str = "7c1d9e42-5b3a-4f0e-9a61-2d8c4e6f1b07";
const OLDER: &str = "2b6f0a18-9c4d-4e7a-8f31-5d0c7e9a1b23";
const LEGACY: &str = "9e3d5c71-0a2b-4c6d-9e8f-1a3b5c7d9e0f";
const SUB: &str = "4d8a2c6e-1f3b-4a5c-9d7e-8b0a2c4e6f81";

fn env() -> Env {
    Env::new("/nowhere", &[])
}

/// The store, built for the test that asked.
fn db(test: &str) -> PathBuf {
    database(
        &format!("cursor-store-{test}/globalStorage"),
        "state.vscdb",
        &fixtures("cursor").join("store/state.sql"),
    )
}

fn sessions(test: &str) -> Vec<(Session, Report)> {
    let parsed = Cursor.parse_path(&db(test), &env()).unwrap();
    // The conversation in a layout nothing describes, and the one with a
    // page of its headers missing.
    assert_eq!(parsed.skipped, 2);
    parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

fn by_id<'a>(all: &'a [(Session, Report)], id: &str) -> &'a Session {
    &all.iter()
        .find(|(s, _)| s.id.as_str() == id)
        .unwrap_or_else(|| panic!("no session {id}"))
        .0
}

#[test]
fn the_sessions_read_as_the_golden_says() {
    let all: Vec<Session> = sessions("golden").into_iter().map(|(s, _)| s).collect();
    golden(&all, &fixtures("cursor").join("expected-store.json"));
}

#[test]
fn a_conversation_is_read_from_its_paged_headers_in_order() {
    let all = sessions("paged");
    let session = by_id(&all, MAIN);
    assert_eq!(session.client, Client::Cursor);
    assert_eq!(session.project.as_str(), "ledger");
    let models: Vec<&str> = session.models.iter().map(|m| m.as_str()).collect();
    assert_eq!(models, ["example-model-1"]);
    assert_eq!(session.started_at, Some(1_795_170_000.0));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    use Role::{Assistant as A, User as U};
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    // The prompt; "I'll run it" with the failing run and the read; what it
    // found, with the edit and the passing run; "it passes"; the person's
    // correction; the push they declined; the last word.
    assert_eq!(roles, [U, A, A, A, U, A, A]);

    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the rounding test first.");
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "run_terminal_command_v2");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(
        failed.input_summary.as_str(),
        "cargo test -p ledger rounding"
    );
    // What the transcript files don't have: the tool said "completed", the
    // exit code says it failed, and the output says how.
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(101))
    );
    assert!(
        failed
            .output_excerpt
            .as_str()
            .contains("test result: FAILED")
    );
    assert!(failed.error_class.is_some());
    // A file that was read: its path, and none of it.
    let read = &first.tool_calls[1];
    assert_eq!((read.kind, read.status), (ToolKind::Read, ToolStatus::Ok));
    assert_eq!(read.output_excerpt.as_str(), "");

    let fix = &session.turns[2];
    let edit = &fix.tool_calls[0];
    assert_eq!(edit.kind, ToolKind::Edit);
    assert!(
        edit.file
            .as_ref()
            .unwrap()
            .path
            .as_str()
            .ends_with("rounding.rs")
    );
    let retry = &fix.tool_calls[1];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!((retry.status, retry.exit_code), (ToolStatus::Ok, Some(0)));

    assert!(
        session.turns[4]
            .text
            .as_str()
            .starts_with("No, keep the old name")
    );
    // A command the person wouldn't allow.
    let declined = &session.turns[5].tool_calls[0];
    assert_eq!(declined.status, ToolStatus::Error);
    assert!(
        declined
            .output_excerpt
            .as_str()
            .starts_with("[declined by the user]")
    );
}

#[test]
fn older_layouts_read_too_and_a_subagents_chat_goes_under_its_parent() {
    let all = sessions("older");
    let ids: Vec<&str> = all.iter().map(|(s, _)| s.id.as_str()).collect();
    assert_eq!(ids.len(), 4, "{ids:?}");
    // Headers inline, times in timingInfo, arguments an object, and an exit
    // code that is only there because it isn't 0.
    let older = by_id(&all, OLDER);
    assert_eq!(older.project.as_str(), "invoices");
    let call = &older.turns[1].tool_calls[0];
    assert_eq!(call.input_summary.as_str(), "make lint");
    assert_eq!((call.status, call.exit_code), (ToolStatus::Error, Some(2)));
    assert!(older.started_at.is_some());
    // The messages in the conversation's own row.
    let legacy = by_id(&all, LEGACY);
    assert_eq!(legacy.turns.len(), 2);
    assert_eq!(
        legacy.turns[1].text.as_str(),
        "Any line that starts with a date."
    );
    // A sub-agent's chat is named as its transcript would be, so the two
    // count as one piece of work.
    let sub = by_id(&all, &format!("{MAIN}/agent-{SUB}"));
    assert_eq!(sub.turns.len(), 2);
    // "default" is the picker's Auto, not a model: the model is the one its
    // messages name.
    let models: Vec<&str> = sub.models.iter().map(|m| m.as_str()).collect();
    assert_eq!(models, ["example-model-1"]);
}

#[test]
fn nothing_planted_comes_out_and_nothing_that_is_not_the_conversation_is_read() {
    let all = sessions("planted");
    let whole = serde_json::to_string(&all.iter().map(|(s, _)| s).collect::<Vec<_>>()).unwrap();
    none_planted(&whole);
    assert!(whole.contains("[redacted:"));
    let found: u64 = all
        .iter()
        .map(|(_, r)| r.counts.values().sum::<u64>())
        .sum();
    assert!(found >= 2, "the gate found only {found}");
    // The sign-in token, file contents, what was sent to the model,
    // attached context, thinking, an edit's code, an unsent draft, the
    // encryption key, and the two conversations that weren't readable.
    assert!(!whole.contains("never-read"), "{}", {
        let at = whole.find("never-read").unwrap();
        &whole[at..(at + 40).min(whole.len())]
    });
    // The fixture does hold all of that.
    let sql = std::fs::read_to_string(fixtures("cursor").join("store/state.sql")).unwrap();
    assert!(sql.matches("never-read").count() >= 15);
}

#[test]
fn reading_the_store_leaves_it_and_its_folder_as_they_were() {
    let path = db("untouched");
    let before = std::fs::read(&path).unwrap();
    let parsed = Cursor.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 4);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let beside: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["state.vscdb"], "a file was left beside it");
}

#[test]
fn a_store_cursor_is_writing_to_in_journal_mode_is_left_for_later() {
    // In rollback-journal mode a reader's lock can fail one of Cursor's
    // writes, so while a journal says a write is under way it isn't opened.
    let path = db("journal");
    let journal = PathBuf::from(format!("{}-journal", path.display()));
    std::fs::write(&journal, b"a write in flight").unwrap();
    assert_eq!(
        Cursor.parse_path(&path, &env()).unwrap_err(),
        ParseError::Busy
    );
    std::fs::remove_file(&journal).unwrap();
    assert!(Cursor.parse_path(&path, &env()).is_ok());
}

#[test]
fn a_store_in_wal_mode_is_read_through_the_log_cursor_already_has() {
    let path = db("wal");
    // Cursor, with the store open in WAL mode and a write not yet folded
    // back into the file.
    let owner = rusqlite::Connection::open(&path).unwrap();
    owner
        .query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap();
    owner
        .execute_batch("PRAGMA wal_autocheckpoint = 0; UPDATE cursorDiskKV SET value = value WHERE key LIKE 'composerData:%';")
        .unwrap();
    let folder = path.parent().unwrap();
    let names = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = names();
    assert_eq!(
        before,
        ["state.vscdb", "state.vscdb-shm", "state.vscdb-wal"]
    );
    let parsed = Cursor.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 4);
    assert_eq!(names(), before);
    // And the owner can still write while and after it was read.
    owner
        .execute(
            "UPDATE cursorDiskKV SET value = value WHERE key = 'composerData:empty-state-draft'",
            [],
        )
        .unwrap();

    // A log with no index beside it: opening would make one, so it waits.
    drop(owner);
    let lone = db("wal-lone");
    let conn = rusqlite::Connection::open(&lone).unwrap();
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })
    .unwrap();
    drop(conn);
    std::fs::write(format!("{}-wal", lone.display()), b"").unwrap();
    assert_eq!(
        Cursor.parse_path(&lone, &env()).unwrap_err(),
        ParseError::Busy
    );
    assert!(!PathBuf::from(format!("{}-shm", lone.display())).exists());
}

#[test]
fn a_store_whose_every_conversation_is_in_an_unknown_layout_is_refused() {
    let path = db("future");
    let conn = rusqlite::Connection::open(&path).unwrap();
    // Every conversation rewritten as a version nothing describes.
    conn.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(CAST(value AS TEXT), '$._v', 40)
         WHERE key LIKE 'composerData:%' AND value IS NOT NULL AND json_valid(CAST(value AS TEXT));",
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        Cursor.parse_path(&path, &env()),
        Err(ParseError::Unsupported(_))
    ));
    // A database that isn't Cursor's store at all.
    let other = path.with_file_name("other.vscdb");
    rusqlite::Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE ItemTable (key TEXT, value BLOB);")
        .unwrap();
    assert!(matches!(
        Cursor.parse_path(&other, &env()),
        Err(ParseError::NotThisFormat(_))
    ));
}

#[test]
fn the_store_is_only_looked_for_when_a_person_has_asked() {
    let path = db("asked");
    let folder = path.parent().unwrap();
    let config = folder.parent().unwrap().join("config");
    let user = config.join("Cursor/User/globalStorage");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::copy(&path, user.join("state.vscdb")).unwrap();
    let home = config.to_str().unwrap();
    // Off, which is the default: only the transcripts' folder.
    let off = Env::new("/home/dev", &[("XDG_CONFIG_HOME", home)]);
    assert_eq!(
        Cursor.roots(&off),
        [PathBuf::from("/home/dev/.cursor/projects")]
    );
    let on = off.with(CURSOR_STORE_SETTING, "on");
    let roots = Cursor.roots(&on);
    if cfg!(target_os = "linux") {
        assert_eq!(
            roots,
            [PathBuf::from("/home/dev/.cursor/projects"), user.clone()]
        );
        assert_eq!(Cursor.files(&user), [user.join("state.vscdb")]);
    } else {
        assert_eq!(roots.len(), 2);
    }
    // VS Code's own state.vscdb has no such table and is nobody's.
    let bytes = std::fs::read(&path).unwrap();
    let found = detect(&Input::whole("renamed.db", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::Cursor);
    // And it can't come in as an upload.
    assert!(matches!(
        Cursor.parse(&Input::whole("state.vscdb", &bytes)),
        Err(ParseError::Unsupported(_))
    ));
}
