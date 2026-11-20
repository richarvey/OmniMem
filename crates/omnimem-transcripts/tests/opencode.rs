//! The OpenCode adapter against one conversation kept the three ways OpenCode
//! has kept sessions (`fixtures/opencode/README.md` says how they were made).

mod common;

use std::path::{Path, PathBuf};

use common::{PLANTED, clean, database, fixtures, golden, none_planted};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Env, ErrorClass, Input, OpenCode, ParseError, Parsed, Role, Session, ToolCall,
    ToolKind, ToolStatus, detect,
};

const TREE_SESSION: &str = "ses_e11d8e717ffeN7sx91tSyriVyw";
const V1_SESSION: &str = "ses_e0cb28b17ffei1OkFge1gInbTT";
const V2_SESSION: &str = "ses_e078c2f17ffeQYc1lLpQXVPOwo";
const WAITING_SESSION: &str = "ses_e2b98b317ffelByKMtz7YZt9zi";

fn env() -> Env {
    Env::new("/nowhere", &[])
}

fn tree_file() -> PathBuf {
    fixtures("opencode").join(format!(
        "legacy-json/storage/session/4b825dc642cb6eb9a060e54bf8d69288fbee4904/{TREE_SESSION}.json"
    ))
}

/// The database of one generation, built for the test that asked.
fn db(test: &str, generation: &str) -> PathBuf {
    database(
        &format!("opencode-{test}-{generation}"),
        "opencode.db",
        &fixtures("opencode").join(format!("sqlite-{generation}/opencode.sql")),
    )
}

fn scrubbed(parsed: Parsed) -> Vec<(Session, Report)> {
    parsed
        .sessions
        .into_iter()
        .map(|raw| clean(raw, 0))
        .collect()
}

fn tree() -> (Session, Report) {
    let mut sessions = scrubbed(OpenCode.parse_path(&tree_file(), &env()).unwrap());
    assert_eq!(sessions.len(), 1);
    sessions.remove(0)
}

fn v1(test: &str) -> (Session, Report) {
    let mut sessions = scrubbed(OpenCode.parse_path(&db(test, "v1"), &env()).unwrap());
    assert_eq!(sessions.len(), 1);
    sessions.remove(0)
}

fn v2(test: &str) -> Vec<(Session, Report)> {
    scrubbed(OpenCode.parse_path(&db(test, "v2"), &env()).unwrap())
}

/// A turn without its time, to compare the same conversation kept twice.
fn said(session: &Session) -> Vec<(Role, &str, &[ToolCall])> {
    session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str(), t.tool_calls.as_slice()))
        .collect()
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    golden(&tree().0, &fixtures("opencode").join("expected-json.json"));
    golden(
        &v1("golden").0,
        &fixtures("opencode").join("expected-v1.json"),
    );
    let both: Vec<Session> = v2("golden").into_iter().map(|(s, _)| s).collect();
    golden(&both, &fixtures("opencode").join("expected-v2.json"));
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = v1("exchange");
    assert_eq!(session.client, Client::OpenCode);
    assert_eq!(session.id.as_str(), V1_SESSION);
    assert_eq!(session.project.as_str(), "signal-box");
    assert_eq!(session.client_version.as_str(), "1.19.6");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["claude-sonnet-4-5"]
    );
    assert_eq!(session.started_at, Some(1_795_083_302.12));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; test (fails); a read that fails; edit; test again; done;
    // the correction; edit and test; done. Each assistant turn is one step.
    assert_eq!(roles, [U, A, A, A, A, A, U, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
    }

    // The step's words and its call are one turn.
    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the tests first.");
    assert_eq!(first.tool_calls.len(), 1);

    // The run that failed: OpenCode says "completed", the exit code says not.
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "bash");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "npm test");
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(1))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::TestFailure));
    // And the retry that didn't.
    let retry = &session.turns[4].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );

    // A tool that threw is an error with no exit code.
    let missing = &session.turns[2].tool_calls[0];
    assert_eq!(
        (missing.kind, missing.status, missing.exit_code),
        (ToolKind::Read, ToolStatus::Error, None)
    );
    assert_eq!(
        missing.input_summary.as_str(),
        "/home/dev/projects/signal-box/src/interlock.js"
    );
    assert_eq!(missing.error_class, Some(ErrorClass::NotFound));

    // Two calls in one step are one turn's two calls, in order.
    let kinds: Vec<ToolKind> = session.turns[7].tool_calls.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ToolKind::Edit, ToolKind::Shell]);

    // What the person said, as they said it.
    assert!(
        session.turns[6]
            .text
            .as_str()
            .starts_with("no, that locks every lever")
    );
}

#[test]
fn the_tree_and_the_first_database_hold_the_same_conversation() {
    let (from_tree, _) = tree();
    let (from_db, _) = v1("same");
    assert_eq!(from_tree.id.as_str(), TREE_SESSION);
    assert_eq!(from_tree.client_version.as_str(), "1.1.65");
    assert_eq!(from_tree.project, from_db.project);
    assert_eq!(from_tree.models, from_db.models);
    assert_eq!(from_tree.started_at, Some(1_794_996_902.12));
    assert_eq!(said(&from_tree), said(&from_db));
}

#[test]
fn the_second_database_reads_the_same_exchange_in_its_own_shape() {
    let sessions = v2("shape");
    let session = &sessions[0].0;
    assert_eq!(session.id.as_str(), V2_SESSION);
    assert_eq!(session.client_version.as_str(), "2.3.0");
    assert_eq!(session.project.as_str(), "signal-box");
    assert_eq!(session.models[0].as_str(), "claude-sonnet-4-5");
    let (old, _) = v1("shape");
    let roles = |s: &Session| s.turns.iter().map(|t| t.role).collect::<Vec<_>>();
    assert_eq!(roles(session), roles(&old));
    let texts = |s: &Session| {
        s.turns
            .iter()
            .map(|t| t.text.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(session), texts(&old));

    // 2.x calls the tool `shell` and gives the path as `path`.
    let failed = &session.turns[1].tool_calls[0];
    assert_eq!(failed.name.as_str(), "shell");
    assert_eq!(
        (failed.kind, failed.status, failed.exit_code),
        (ToolKind::Shell, ToolStatus::Error, Some(1))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::TestFailure));
    let retry = &session.turns[4].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!((retry.status, retry.exit_code), (ToolStatus::Ok, Some(0)));
    let missing = &session.turns[2].tool_calls[0];
    assert_eq!(
        (missing.status, missing.error_class),
        (ToolStatus::Error, Some(ErrorClass::NotFound))
    );
    // The third step has its content in the message row, not in part rows.
    let inline = &session.turns[3];
    assert_eq!(
        inline.text.as_str(),
        "There is no interlock module, so the lever has to lock itself."
    );
    assert_eq!(inline.tool_calls[0].kind, ToolKind::Edit);
    assert_eq!(
        inline.tool_calls[0].file.as_ref().unwrap().path.as_str(),
        "/home/dev/projects/signal-box/src/lever.js"
    );
}

#[test]
fn a_session_the_importer_copied_is_read_once_and_one_it_has_not_is_still_read() {
    let sessions = v2("both");
    let ids: Vec<&str> = sessions.iter().map(|(s, _)| s.id.as_str()).collect();
    // The 2.x tables first, then what is only in the 1.x ones.
    assert_eq!(ids, [V2_SESSION, WAITING_SESSION]);
    // Read from the new tables: the old rows have a different version.
    assert_eq!(sessions[0].0.client_version.as_str(), "2.3.0");
    let waiting = &sessions[1].0;
    assert_eq!(waiting.client_version.as_str(), "1.19.6");
    assert_eq!(waiting.turns.len(), 2);
    assert_eq!(
        waiting.turns[1].text.as_str(),
        "One class, `Lever`, with `pull()` and `release()`."
    );
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    for session in [tree().0, v1("files").0, v2("files").remove(0).0] {
        let edit = &session.turns[3].tool_calls[0];
        assert_eq!(edit.kind, ToolKind::Edit);
        let change = edit.file.as_ref().unwrap();
        assert_eq!(
            change.path.as_str(),
            "/home/dev/projects/signal-box/src/lever.js"
        );
        assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
        // The second edit starts from what the first one left: its line.
        let again = session.turns[7].tool_calls[0].file.as_ref().unwrap();
        assert_eq!(again.path, change.path);
        assert_ne!(again.after, change.after);
        let whole = serde_json::to_string(&session).unwrap();
        assert!(
            !whole.contains("this.route ?"),
            "an edit's strings were kept"
        );
        assert!(
            !whole.contains("this.state ="),
            "an edit's strings were kept"
        );
    }
}

#[test]
fn what_the_client_added_is_not_a_turn() {
    for session in [tree().0, v1("added").0, v2("added").remove(0).0] {
        let whole = serde_json::to_string(&session).unwrap();
        assert!(
            !whole.contains("Called the Read tool") && !whole.contains("attached README.md"),
            "the client's own text was read as a turn"
        );
        assert!(!whole.contains("`npm test` first"), "reasoning was kept");
        assert!(
            !whole.contains("The user asked for the failing test"),
            "a compaction summary was read as a turn"
        );
        assert!(
            !whole.contains("git status"),
            "a command the person ran was read as a tool call"
        );
        assert_eq!(whole.matches("fix what fails").count(), 1);
    }
}

#[test]
fn the_planted_credentials_never_come_out() {
    for (session, report) in [tree(), v1("planted"), v2("planted").remove(0)] {
        none_planted(&serde_json::to_string(&session).unwrap());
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
}

#[test]
fn reading_a_database_leaves_it_as_it_was() {
    let path = db("untouched", "v2");
    let before = std::fs::read(&path).unwrap();
    let parsed = OpenCode.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.consumed as usize, before.len());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let beside: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["opencode.db"], "a file was left beside it");
}

#[test]
fn a_database_in_wal_mode_is_read_with_what_its_log_holds() {
    // OpenCode keeps its database in WAL mode. While it is open, what was
    // written last is in `opencode.db-wal`, not yet in the file itself.
    let path = db("wal", "v1");
    let writer = rusqlite::Connection::open(&path).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    writer
        .execute_batch("PRAGMA wal_autocheckpoint = 0; UPDATE session SET version = '1.19.7';")
        .unwrap();
    assert!(path.with_extension("db-wal").is_file());
    let before = std::fs::read(&path).unwrap();
    let parsed = OpenCode.parse_path(&path, &env()).unwrap();
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert_eq!(session.client_version.as_str(), "1.19.7");
    assert_eq!(session.turns.len(), 9);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(writer);

    // With OpenCode closed the log is gone, and the file says it is in WAL
    // mode all the same.
    let listing = || {
        let mut names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(listing(), ["opencode.db"]);
    let before = std::fs::read(&path).unwrap();
    let parsed = OpenCode.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        listing(),
        ["opencode.db"],
        "reading it left files beside it"
    );
}

#[test]
fn a_row_that_is_not_json_costs_that_row_only() {
    let path = db("torn", "v1");
    let conn = rusqlite::Connection::open(&path).unwrap();
    let changed = conn
        .execute(
            "UPDATE part SET data = '{\"type\":\"tool\",\"sta' WHERE data LIKE '%\"exit\":1%'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    drop(conn);
    let parsed = OpenCode.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 1);
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    // The step is still a turn; it has lost the call that couldn't be read.
    assert_eq!(session.turns.len(), 9);
    assert!(session.turns[1].tool_calls.is_empty());
}

#[test]
fn a_database_is_read_from_its_file_and_not_from_an_upload() {
    let bytes = std::fs::read(db("upload", "v2")).unwrap();
    let found = detect(&Input::whole("backup.bin", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::OpenCode);
    assert!(!found.append_only());
    let error = OpenCode
        .parse(&Input::whole("backup.bin", &bytes))
        .unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(error.to_string().contains("OpenCode database"));

    // One file of the tree says who the session is and nothing it said.
    let info = std::fs::read(tree_file()).unwrap();
    let found = detect(&Input::whole("session.json", &info)).expect("recognised");
    assert_eq!(found.client(), Client::OpenCode);
    let error = OpenCode
        .parse(&Input::whole("session.json", &info))
        .unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(!error.to_string().contains(TREE_SESSION));
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    let body = format!("{{\"id\":\"ses_x\",\"token\":\"{secret}\"}}\n");
    let error = OpenCode
        .parse(&Input::whole("x.json", body.as_bytes()))
        .unwrap_err();
    assert_eq!(error, ParseError::NotThisFormat("OpenCode session store"));
    assert_eq!(OpenCode.detect(&Input::whole("x.json", body.as_bytes())), 0);

    // From a path too: a file that isn't a database, one that is another
    // program's, and a JSON file that isn't a session.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("opencode-nothing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let not_db = dir.join("opencode.db");
    std::fs::write(&not_db, format!("token {secret}\n")).unwrap();
    let other = dir.join("other.db");
    let conn = rusqlite::Connection::open(&other).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('{secret}');"
    ))
    .unwrap();
    drop(conn);
    let json = dir.join("ses_x.json");
    std::fs::write(&json, &body).unwrap();
    for path in [&not_db, &other, &json] {
        let error = OpenCode.parse_path(path, &env()).unwrap_err();
        assert_eq!(error, ParseError::NotThisFormat("OpenCode session store"));
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
    assert!(matches!(
        OpenCode.parse_path(&dir.join("gone.db"), &env()),
        Err(ParseError::Unreadable)
    ));
}

#[test]
fn sessions_are_found_where_opencode_keeps_them() {
    // The same folder on every OS, unless XDG_DATA_HOME moves it.
    assert_eq!(
        OpenCode.roots(&Env::new("/home/dev", &[])),
        [PathBuf::from("/home/dev/.local/share/opencode")]
    );
    assert_eq!(
        OpenCode.roots(&Env::new("/home/dev", &[("XDG_DATA_HOME", "/data")])),
        [PathBuf::from("/data/opencode")]
    );
    // OPENCODE_DB is a file name in that folder, or a path of its own.
    assert_eq!(
        OpenCode.roots(&Env::new(
            "/home/dev",
            &[("OPENCODE_DB", "opencode-dev.db")]
        )),
        [PathBuf::from(
            "/home/dev/.local/share/opencode/opencode-dev.db"
        )]
    );
    assert_eq!(
        OpenCode.roots(&Env::new(
            "/home/dev",
            &[("OPENCODE_DB", "/srv/oc/sessions.db")]
        )),
        [PathBuf::from("/srv/oc/sessions.db")]
    );
    assert!(
        OpenCode
            .roots(&Env::new("/home/dev", &[("OPENCODE_DB", ":memory:")]))
            .is_empty()
    );

    // Before 1.2 there is only the tree: each session's own file.
    let data = fixtures("opencode").join("legacy-json");
    assert_eq!(OpenCode.files(&data), [tree_file()]);

    // With a database beside it the tree is a stale copy and is left alone.
    let db = db("discovery", "v1");
    let folder = db.parent().unwrap();
    copy_tree(&data.join("storage"), &folder.join("storage"));
    assert_eq!(OpenCode.files(folder), std::slice::from_ref(&db));
    // And a root that is a file is the database OPENCODE_DB named.
    assert_eq!(OpenCode.files(&db), std::slice::from_ref(&db));
    assert!(OpenCode.files(&folder.join("nothing-here")).is_empty());
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}
