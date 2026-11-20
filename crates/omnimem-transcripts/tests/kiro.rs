//! The Kiro adapter against a database and a saved conversation in the form
//! Amazon Q Developer CLI, Kiro CLI's ancestor, gave them
//! (`fixtures/kiro/README.md` says how they were made).

mod common;

use std::path::PathBuf;

use common::{PLANTED, clean, database, fixtures, golden, none_planted, read};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Env, ErrorClass, Input, Kiro, ParseError, Role, Session, ToolCall, ToolKind,
    ToolStatus, detect,
};

const ID: &str = "f2946a26-3735-4b08-8d05-c928010302d5";
const OTHER_ID: &str = "0b6f4f0e-6f6c-4d0f-8a55-0d4c2f1f6a11";

fn env() -> Env {
    Env::new("/nowhere", &[])
}

/// The database, built for the test that asked.
fn db(test: &str) -> PathBuf {
    database(
        &format!("kiro-{test}/amazon-q"),
        "data.sqlite3",
        &fixtures("kiro").join("amazon-q/data.sql"),
    )
}

fn saved_file() -> PathBuf {
    fixtures("kiro").join("saved-conversation.json")
}

fn sessions(test: &str) -> Vec<(Session, Report)> {
    let parsed = Kiro.parse_path(&db(test), &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

/// The fixture's main conversation, from the database.
fn main_session(test: &str) -> (Session, Report) {
    sessions(test).remove(0)
}

fn said(session: &Session) -> Vec<(Role, &str, &[ToolCall])> {
    session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str(), t.tool_calls.as_slice()))
        .collect()
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    let all: Vec<Session> = sessions("golden").into_iter().map(|(s, _)| s).collect();
    golden(&all, &fixtures("kiro").join("expected.json"));
    let bytes = std::fs::read(saved_file()).unwrap();
    golden(
        &read(&Kiro, "saved-conversation.json", &bytes).0,
        &fixtures("kiro").join("expected-saved.json"),
    );
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = main_session("exchange");
    assert_eq!(session.client, Client::Kiro);
    assert_eq!(session.id.as_str(), ID);
    // The row's key is the folder the chat ran in.
    assert_eq!(session.project.as_str(), "pilot-book");
    assert_eq!(session.client_version.as_str(), "");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["claude-sonnet-4.5"]
    );
    // 09:14:02.118 at +01:00.
    assert_eq!(session.started_at, Some(1_776_672_842.118));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; test (fails); read; edit; test again; done; the
    // correction; a file the person won't have; what they said instead; an
    // insert; test; done.
    assert_eq!(roles, [U, A, A, A, A, A, U, A, U, A, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
    }

    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the tests first.");
    assert_eq!(first.tool_calls.len(), 1);

    // The run that failed: the tool "succeeded", the command didn't, and
    // the exit status is a number in a string.
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "execute_bash");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "cargo test");
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(101))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::CompileError));
    assert!(failed.output_excerpt.as_str().starts_with("error[E0425]"));
    // And the retry that didn't.
    let retry = &session.turns[4].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );

    // What the person said, as they said it.
    assert!(
        session.turns[6]
            .text
            .as_str()
            .starts_with("no, don't rename the call")
    );
}

#[test]
fn a_tool_use_the_person_answered_with_a_message_is_declined() {
    let (session, _) = main_session("declined");
    let declined = &session.turns[7].tool_calls[0];
    assert_eq!(declined.kind, ToolKind::Write);
    assert_eq!(declined.status, ToolStatus::Error);
    assert_eq!(declined.error_class, Some(ErrorClass::Declined));
    // Their message is a turn of its own, after the call it answered.
    assert_eq!(
        session.turns[8].text.as_str(),
        "not a new file: put the alias in tides.rs itself."
    );
    assert_eq!(session.turns[8].role, Role::User);
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (session, _) = main_session("files");
    let read = &session.turns[2].tool_calls[0];
    assert_eq!(read.name.as_str(), "fs_read");
    assert_eq!(read.kind, ToolKind::Read);
    assert_eq!(
        read.input_summary.as_str(),
        "/home/dev/projects/pilot-book/src/tides.rs"
    );
    // `fs_write`'s `command` is the kind of write, never a shell command.
    let edit = &session.turns[3].tool_calls[0];
    assert_eq!(edit.name.as_str(), "fs_write");
    assert_eq!(edit.kind, ToolKind::Edit);
    assert_eq!(
        edit.input_summary.as_str(),
        "/home/dev/projects/pilot-book/src/passage.rs"
    );
    let change = edit.file.as_ref().unwrap();
    assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
    let create = session.turns[7].tool_calls[0].file.as_ref().unwrap();
    assert!(create.before.is_none() && create.after.is_some());
    let insert = &session.turns[9].tool_calls[0];
    assert_eq!(
        (insert.kind, insert.status),
        (ToolKind::Edit, ToolStatus::Ok)
    );
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("tides::next_high_water(&port"),
        "an edit was kept"
    );
    assert!(
        !whole.contains("pub use crate::tides"),
        "a written file was kept"
    );
}

#[test]
fn what_the_client_added_is_not_a_turn() {
    let (session, _) = main_session("added");
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("Probably a rename"),
        "the thinking tool was kept"
    );
    assert!(!whole.contains("thinking"));
    // The second turn asked for two tools and keeps the one that did something.
    assert_eq!(session.turns[2].tool_calls.len(), 1);
    assert!(
        !whole.contains("[Tool uses:"),
        "the transcript list was read"
    );
    assert!(
        !whole.contains("PILOT_BOOK_ENV"),
        "environment variables were read"
    );
    assert!(!whole.contains("Execute the specified bash command"));
    assert_eq!(whole.matches("fix what fails").count(), 1);
}

#[test]
fn the_planted_credentials_never_come_out_and_the_credentials_table_is_never_read() {
    let (session, report) = main_session("planted");
    let whole = serde_json::to_string(&session).unwrap();
    none_planted(&whole);
    assert_eq!(report.counts.get("stripe-key"), Some(&1));
    // Once: in the failing command's output. The same made-up token is in
    // the database's `auth_kv` table, which is never queried.
    assert_eq!(report.counts.get("github-token"), Some(&1));
    assert!(!whole.contains("made-up-and-never-read"));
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
fn the_database_holds_one_conversation_for_each_folder() {
    let all = sessions("folders");
    let ids: Vec<&str> = all.iter().map(|(s, _)| s.id.as_str()).collect();
    // In the order of their folders.
    assert_eq!(ids, [ID, OTHER_ID]);
    let other = &all[1].0;
    assert_eq!(other.project.as_str(), "tide-clock");
    // An older conversation: no request metadata, and the model in the
    // field that later versions stopped using.
    assert_eq!(other.models[0].as_str(), "claude-3.7-sonnet");
    assert_eq!(other.turns.len(), 2);
    assert_eq!(other.started_at, other.ended_at);
}

#[test]
fn a_saved_conversation_is_the_same_object_in_a_file() {
    let bytes = std::fs::read(saved_file()).unwrap();
    let found = detect(&Input::whole("upload.bin", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::Kiro);
    assert!(!found.append_only());
    let (saved, _) = read(&Kiro, "saved-conversation.json", &bytes);
    let (stored, _) = main_session("saved");
    assert_eq!(saved.id, stored.id);
    assert_eq!(said(&saved), said(&stored));
    // No row key in a file: the folder is the one its messages name.
    assert_eq!(saved.project.as_str(), "pilot-book");
}

#[test]
fn reading_the_database_leaves_it_as_it_was() {
    let path = db("untouched");
    let before = std::fs::read(&path).unwrap();
    let parsed = Kiro.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.consumed as usize, before.len());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let beside: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["data.sqlite3"], "a file was left beside it");
}

#[test]
fn a_row_that_is_not_a_conversation_costs_that_row_only() {
    let path = db("torn");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations (key, value) VALUES ('/home/dev/a', '{\"conversation_id\":');
         INSERT INTO conversations (key, value) VALUES ('/home/dev/b', NULL);
         INSERT INTO conversations (key, value) VALUES ('/home/dev/c', '{\"something\":\"else\"}');",
    )
    .unwrap();
    drop(conn);
    let parsed = Kiro.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 3);
    assert_eq!(parsed.sessions.len(), 2);
}

#[test]
fn what_has_no_published_schema_is_refused_and_not_guessed() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kiro-unsupported");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Kiro CLI 2.x's table, which no source or document describes.
    let later = dir.join("data.sqlite3");
    let conn = rusqlite::Connection::open(&later).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversations_v2 (key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO conversations_v2 VALUES ('/home/dev/a', '{}');",
    )
    .unwrap();
    drop(conn);
    let error = Kiro.parse_path(&later, &env()).unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(error.to_string().contains("2.x"));

    // A database uploaded rather than found.
    let bytes = std::fs::read(db("upload")).unwrap();
    let found = detect(&Input::whole("backup.bin", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::Kiro);
    let error = Kiro.parse(&Input::whole("backup.bin", &bytes)).unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    for body in [
        format!("token {secret}\nmore\n"),
        format!("{{\"token\":\"{secret}\"}}\n"),
        format!("{{\"conversation_id\":\"{secret}\"}}"),
        format!("{{\"conversation_id\":1,\"history\":[\"{secret}\"]}}"),
    ] {
        let error = Kiro
            .parse(&Input::whole("x.json", body.as_bytes()))
            .unwrap_err();
        assert_eq!(
            error,
            ParseError::NotThisFormat("Amazon Q CLI conversation")
        );
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
    // From a path too: another program's database, and one with a table of
    // the same name that holds something else.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kiro-nothing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, sql) in [
        (
            "other.sqlite3",
            format!("CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('{secret}');"),
        ),
        (
            "same-name.sqlite3",
            format!(
                "CREATE TABLE conversations (key TEXT, value TEXT); INSERT INTO conversations VALUES ('k', '{secret}');"
            ),
        ),
        (
            "columns.sqlite3",
            format!(
                "CREATE TABLE conversations (id TEXT, body TEXT); INSERT INTO conversations VALUES ('k', '{secret}');"
            ),
        ),
    ] {
        let path = dir.join(name);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(&sql).unwrap();
        drop(conn);
        let error = Kiro.parse_path(&path, &env()).unwrap_err();
        assert_eq!(
            error,
            ParseError::NotThisFormat("Amazon Q CLI conversation")
        );
        assert!(!error.to_string().contains(secret));
    }
    assert!(matches!(
        Kiro.parse_path(&dir.join("gone.sqlite3"), &env()),
        Err(ParseError::Unreadable)
    ));
}

#[test]
fn the_database_is_found_where_the_cli_keeps_it() {
    let path = db("discovery");
    let data = path.parent().unwrap().parent().unwrap();
    // The data folder moves with XDG_DATA_HOME on Linux; on the others the
    // variable isn't read (the folder rules are tested where they live).
    let env = Env::new("/nowhere", &[("XDG_DATA_HOME", data.to_str().unwrap())]);
    let roots = Kiro.roots(&env);
    assert_eq!(roots.len(), 2);
    if cfg!(target_os = "linux") {
        assert_eq!(roots, [data.join("amazon-q"), data.join("kiro-cli")]);
        assert_eq!(Kiro.files(&roots[0]), std::slice::from_ref(&path));
        assert!(Kiro.files(&roots[1]).is_empty());
        assert_eq!(
            Kiro.roots(&Env::new("/home/dev", &[]))[0],
            PathBuf::from("/home/dev/.local/share/amazon-q")
        );
    }
    assert_eq!(Kiro.files(path.parent().unwrap()), [path]);
}
