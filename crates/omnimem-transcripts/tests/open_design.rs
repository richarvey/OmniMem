//! The Open Design adapter against a database and an export in the form its
//! source gives them (`fixtures/open-design/README.md` says how they were
//! made). Neither came from a real install.

mod common;

use std::path::PathBuf;

use common::{PLANTED, clean, database, fixtures, golden, none_planted};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Env, Input, OpenDesign, ParseError, Role, Session, ToolKind, ToolStatus,
    detect,
};

const HERO: &str = "9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22";
const HEADLINE: &str = "5d1b8c33-2e4f-4a61-b7d9-6f0a1c2e3b44";
const FONTS: &str = "c7e2a9f0-1b3d-4c5e-8f60-a1b2c3d4e5f6";

fn env() -> Env {
    Env::new("/nowhere", &[])
}

/// The database, built for the test that asked.
fn db(test: &str) -> PathBuf {
    database(
        &format!("open-design-{test}/data"),
        "app.sqlite",
        &fixtures("open-design").join("store/app.sql"),
    )
}

fn sessions(test: &str) -> Vec<(Session, Report)> {
    let parsed = OpenDesign.parse_path(&db(test), &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

fn export() -> Vec<(Session, Report)> {
    let bytes = std::fs::read(fixtures("open-design").join("transcript.jsonl")).unwrap();
    let parsed = OpenDesign
        .parse(&Input::whole(".transcript.jsonl", &bytes))
        .unwrap();
    assert_eq!(parsed.skipped, 0);
    assert_eq!(parsed.consumed as usize, bytes.len());
    parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    let stored: Vec<Session> = sessions("golden").into_iter().map(|(s, _)| s).collect();
    golden(&stored, &fixtures("open-design").join("expected.json"));
    let exported: Vec<Session> = export().into_iter().map(|(s, _)| s).collect();
    golden(
        &exported,
        &fixtures("open-design").join("expected-export.json"),
    );
}

#[test]
fn it_is_the_conversation_that_was_written() {
    let all = sessions("exchange");
    // The hero conversation and the one the bundled agent answered. The one
    // Codex answered is Codex's own rollout's to tell, and the empty one is
    // nothing.
    let ids: Vec<&str> = all.iter().map(|(s, _)| s.id.as_str()).collect();
    assert_eq!(ids, [HERO, FONTS]);
    assert!(!ids.contains(&HEADLINE));

    let (session, _) = &all[0];
    assert_eq!(session.client, Client::OpenDesign);
    assert_eq!(session.project.as_str(), "Ledger landing page");
    assert_eq!(session.client_version.as_str(), "");
    let models: Vec<&str> = session.models.iter().map(|m| m.as_str()).collect();
    assert_eq!(models, ["qwen3-coder-plus"]);
    assert_eq!(session.started_at, Some(1_795_166_040.0));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    use Role::{Assistant as A, User as U};
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [U, A, U, A]);

    // One assistant row is one turn: its words, and its calls in order.
    let first = &session.turns[1];
    assert!(
        first
            .text
            .as_str()
            .starts_with("I'll build the page first to see where it stands.")
    );
    let calls = &first.tool_calls;
    assert_eq!(calls.len(), 3);
    let failed = &calls[0];
    assert_eq!(failed.name.as_str(), "Bash");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "npm run build");
    // The store says a call failed and nothing of how: no exit code.
    assert_eq!((failed.status, failed.exit_code), (ToolStatus::Error, None));
    // Classified from its scrubbed output, like any other failure.
    assert!(failed.error_class.is_some());
    let wrote = &calls[1];
    assert_eq!(wrote.kind, ToolKind::Write);
    assert_eq!(wrote.input_summary.as_str(), "src/hero.css");
    let file = wrote.file.as_ref().unwrap();
    assert_eq!(file.path.as_str(), "src/hero.css");
    assert!(file.before.is_none() && file.after.is_some());
    let retry = &calls[2];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!((retry.status, retry.error_class), (ToolStatus::Ok, None));

    // What the person said, as they said it.
    assert_eq!(
        session.turns[2].text.as_str(),
        "No, use rem for the spacing, not px."
    );
}

#[test]
fn a_run_cut_short_is_read_from_the_batches_it_left() {
    let (session, _) = sessions("batches").remove(0);
    // The row itself has the edit's use; its result, the build after it and
    // the last words are still in message_event_batches.
    let last = &session.turns[3];
    assert_eq!(last.tool_calls.len(), 2);
    let edit = &last.tool_calls[0];
    assert_eq!((edit.kind, edit.status), (ToolKind::Edit, ToolStatus::Ok));
    let file = edit.file.as_ref().unwrap();
    assert!(file.before.is_some() && file.after.is_some());
    assert_ne!(file.before, file.after);
    let build = &last.tool_calls[1];
    assert_eq!(
        (build.kind, build.status),
        (ToolKind::Shell, ToolStatus::Ok)
    );
    // An event kind nobody has heard of is passed over, not an error.
    assert_eq!(session.turns.len(), 4);
}

#[test]
fn nothing_planted_comes_out_the_other_side() {
    for (what, all) in [("database", sessions("planted")), ("export", export())] {
        let mut found = 0;
        for (session, report) in &all {
            none_planted(&serde_json::to_string(session).unwrap());
            found += report.counts.values().sum::<u64>();
        }
        assert!(found >= 2, "{what}: the gate found only {found}");
        let whole = serde_json::to_string(&all.iter().map(|(s, _)| s).collect::<Vec<_>>()).unwrap();
        assert!(whole.contains("[redacted:"), "{what}");
    }
    // The fixture does hold them.
    let sql = std::fs::read_to_string(fixtures("open-design").join("store/app.sql")).unwrap();
    for secret in PLANTED {
        assert!(sql.contains(secret));
    }
}

#[test]
fn the_export_says_the_same_things_without_saying_who_answered() {
    let exported = export();
    // Nothing in an export says which agent answered, so all three
    // conversations with messages are read, the one Codex answered too.
    let ids: Vec<&str> = exported.iter().map(|(s, _)| s.id.as_str()).collect();
    assert_eq!(ids, [HERO, HEADLINE, FONTS]);
    let stored = sessions("same");
    let words = |session: &Session| -> Vec<(Role, usize)> {
        session
            .turns
            .iter()
            .map(|t| (t.role, t.tool_calls.len()))
            .collect()
    };
    assert_eq!(words(&exported[0].0), words(&stored[0].0));
    // It has no project name or model in it.
    assert_eq!(exported[0].0.project.as_str(), "");
    assert!(exported[0].0.models.is_empty());

    let bytes = std::fs::read(fixtures("open-design").join("transcript.jsonl")).unwrap();
    let found = detect(&Input::whole("upload.bin", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::OpenDesign);
    assert!(!found.append_only());
}

#[test]
fn reading_the_database_leaves_it_as_it_was() {
    let path = db("untouched");
    let before = std::fs::read(&path).unwrap();
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.consumed as usize, before.len());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let beside: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["app.sqlite"], "a file was left beside it");
}

#[test]
fn only_the_chat_tables_are_read() {
    // `app_settings` holds a value the fixture says is never read.
    let all = sessions("settings");
    let whole = serde_json::to_string(&all.iter().map(|(s, _)| s).collect::<Vec<_>>()).unwrap();
    assert!(!whole.contains("never-read-by-omnimem"));
}

#[test]
fn a_store_that_is_not_open_designs_is_refused() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("open-design-other");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Another program's database with a table of the same name.
    let other = dir.join("app.sqlite");
    rusqlite::Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE conversations (key TEXT, value TEXT); CREATE TABLE notes (x);")
        .unwrap();
    assert!(matches!(
        OpenDesign.parse_path(&other, &env()),
        Err(ParseError::NotThisFormat(_))
    ));
    // The right tables with a column this adapter needs missing.
    let old = dir.join("old.sqlite");
    rusqlite::Connection::open(&old)
        .unwrap()
        .execute_batch(
            "CREATE TABLE projects (id TEXT, name TEXT);
             CREATE TABLE conversations (id TEXT, project_id TEXT, created_at INTEGER);
             CREATE TABLE messages (id TEXT, conversation_id TEXT, role TEXT, content TEXT);",
        )
        .unwrap();
    assert!(matches!(
        OpenDesign.parse_path(&old, &env()),
        Err(ParseError::NotThisFormat(_))
    ));
    // And a file that isn't the export.
    assert!(matches!(
        OpenDesign.parse(&Input::whole("x.jsonl", b"{\"kind\":\"message\"}\n")),
        Err(ParseError::NotThisFormat(_))
    ));
}

#[test]
fn rows_that_are_not_what_they_should_be_cost_only_themselves() {
    let path = db("torn");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at)
           VALUES ('m-torn', '{HERO}', 'assistant', 'A last word.', 'qwen', '[{{\"kind\":\"tool_use\"', 9, 1795166999000);
         INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at)
           VALUES ('m-odd', '{HERO}', 'narrator', 'Not a role the store writes.', NULL, NULL, 10, 1795166999500);
         INSERT INTO message_event_batches (id, message_id, events_json, created_at)
           VALUES (99, 'm-torn', 'not json', 1795166999100);"
    ))
    .unwrap();
    drop(conn);
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    // The torn events are nothing; the row's words are still its words.
    let last = session.turns.last().unwrap();
    assert_eq!(last.text.as_str(), "A last word.");
    assert!(last.tool_calls.is_empty());
    assert_eq!(session.turns.len(), 5);
}

#[test]
fn the_store_is_found_where_the_app_keeps_it() {
    let data = db("found").parent().unwrap().to_owned();
    assert_eq!(OpenDesign.files(&data), [data.join("app.sqlite")]);
    assert!(OpenDesign.files(&data.join("nowhere")).is_empty());
    let moved = Env::new("/home/dev", &[("OD_DATA_DIR", data.to_str().unwrap())]);
    assert_eq!(OpenDesign.roots(&moved)[0], data);
    // By its content, whatever it is called.
    let bytes = std::fs::read(data.join("app.sqlite")).unwrap();
    let found = detect(&Input::whole("renamed.db", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::OpenDesign);
}
