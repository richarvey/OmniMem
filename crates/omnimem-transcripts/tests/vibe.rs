//! The Mistral Vibe adapter against one conversation kept the three ways Vibe
//! has kept sessions (`fixtures/vibe/README.md` says how they were made).

mod common;

use std::path::{Path, PathBuf};

use common::{PLANTED, clean, fixtures, golden, none_planted, read};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Env, ErrorClass, Input, ParseError, Role, Session, ToolKind, ToolStatus, Vibe,
    detect,
};

const V1_ID: &str = "8c1e5b2a-77f0-4d19-a3b6-5e2c9d4f1a07";
const V2_ID: &str = "3f9c2a7e-51d0-4c8b-9e62-7a1b04d5c3f8";
const UNIFIED_ID: &str = "d41f7a06-93be-4c15-8a2e-5b7c9d0e1f23";

fn save_dir() -> PathBuf {
    fixtures("vibe").join("logs/session")
}

fn v1_file() -> PathBuf {
    save_dir().join("session_20260110_101502_8c1e5b2a.json")
}

fn v2_file() -> PathBuf {
    save_dir().join("session_20261005_101502_3f9c2a7e/messages.jsonl")
}

fn unified_dir() -> PathBuf {
    save_dir().join("unified").join(UNIFIED_ID)
}

fn env() -> Env {
    Env::new("/nowhere", &[])
}

fn from_path(path: &Path) -> (Session, Report) {
    let parsed = Vibe.parse_path(path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    assert_eq!(parsed.skipped, 0);
    clean(parsed.sessions.into_iter().next().unwrap(), 0)
}

fn v1() -> (Session, Report) {
    from_path(&v1_file())
}

fn v2() -> (Session, Report) {
    from_path(&v2_file())
}

fn unified() -> (Session, Report) {
    from_path(&unified_dir().join("CURRENT"))
}

/// A copy of the Unified fixture to break in some way.
fn unified_copy(test: &str) -> PathBuf {
    let to = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("vibe-{test}"))
        .join(UNIFIED_ID);
    let _ = std::fs::remove_dir_all(&to);
    copy_tree(&unified_dir(), &to);
    to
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

const ROLES: [Role; 9] = {
    use Role::{Assistant as A, User as U};
    // The prompt; test (fails); edit; test again; done; the correction; a
    // file written; test; done.
    [U, A, A, A, A, U, A, A, A]
};

#[test]
fn the_sessions_read_as_the_goldens_say() {
    golden(&v1().0, &fixtures("vibe").join("expected-v1.json"));
    golden(&v2().0, &fixtures("vibe").join("expected-v2.json"));
    golden(
        &unified().0,
        &fixtures("vibe").join("expected-unified.json"),
    );
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = v2();
    assert_eq!(session.client, Client::Vibe);
    assert_eq!(session.id.as_str(), V2_ID);
    assert_eq!(session.project.as_str(), "lock-keeper");
    // Vibe doesn't record its version, and 2.x gives the model's alias.
    assert_eq!(session.client_version.as_str(), "");
    assert_eq!(session.models[0].as_str(), "devstral-2");
    assert_eq!(session.started_at, Some(1_791_195_302.12));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, ROLES);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
        assert!(turn.ts.is_none(), "2.x has no time for a message");
    }

    // The message's words and its call are one turn.
    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the tests first.");
    assert_eq!(first.tool_calls.len(), 1);

    // The run that failed: its exit code is only in the error's text.
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "bash");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "pytest -q");
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(1))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::TestFailure));
    assert!(
        failed
            .output_excerpt
            .as_str()
            .starts_with("bash failed: Command failed: 'pytest -q'\nReturn code: 1")
    );
    // And the retry that didn't: its output is what the command printed.
    let retry = &session.turns[3].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );
    assert!(
        retry
            .output_excerpt
            .as_str()
            .ends_with("3 passed in 0.11s\n")
    );
    assert!(!retry.output_excerpt.as_str().contains("returncode"));

    // What the person said, as they said it.
    assert!(
        session.turns[5]
            .text
            .as_str()
            .starts_with("no, that's not enough: a gate must stay shut")
    );
}

#[test]
fn the_single_file_of_1x_holds_the_same_conversation() {
    let (session, _) = v1();
    assert_eq!(session.id.as_str(), V1_ID);
    assert_eq!(session.project.as_str(), "lock-keeper");
    assert_eq!(session.models[0].as_str(), "devstral-2");
    // 1.x wrote local time with no zone: it is read as UTC.
    assert_eq!(session.started_at, Some(1_768_040_102.12));
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, ROLES);
    let (later, _) = v2();
    for (old, new) in session.turns.iter().zip(&later.turns) {
        assert_eq!(old.text, new.text);
    }
    let failed = &session.turns[1].tool_calls[0];
    assert_eq!(
        (failed.status, failed.exit_code, failed.error_class),
        (ToolStatus::Error, Some(1), Some(ErrorClass::TestFailure))
    );
    // A result that isn't an error exited 0, whatever else 1.x says of it.
    let retry = &session.turns[3].tool_calls[0];
    assert_eq!((retry.status, retry.exit_code), (ToolStatus::Ok, Some(0)));
    // 1.x's edit tool, and its `path` where 2.x says `file_path`.
    let edit = &session.turns[2].tool_calls[0];
    assert_eq!(edit.name.as_str(), "search_replace");
    assert_eq!(edit.kind, ToolKind::Edit);
    let write = &session.turns[6].tool_calls[0];
    assert_eq!(write.kind, ToolKind::Write);
    assert_eq!(
        write.file.as_ref().unwrap().path.as_str(),
        "/home/dev/projects/lock-keeper/tests/test_boat.py"
    );
}

#[test]
fn the_unified_store_is_the_snapshot_with_its_journal_folded_in() {
    let (session, _) = unified();
    assert_eq!(session.id.as_str(), UNIFIED_ID);
    assert_eq!(session.project.as_str(), "lock-keeper");
    // The provider's name for the model, and the one it was changed to.
    let models: Vec<&str> = session.models.iter().map(|m| m.as_str()).collect();
    assert_eq!(models, ["devstral-latest", "devstral-medium-latest"]);
    assert_eq!(session.started_at, Some(1_795_080_131.1));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // Seven turns, where the older shapes have nine: 3.x doesn't say where
    // one step of the model ends, so a run of effects with no reasoning or
    // words between them is one turn.
    assert_eq!(roles, [U, A, A, A, U, A, A]);
    assert!(session.turns.iter().all(|t| t.ts.is_some()));

    // A command that exits non-zero has "completed" in 3.x: the code says.
    let failed = &session.turns[1].tool_calls[0];
    assert_eq!(failed.name.as_str(), "file_system.bash");
    assert_eq!(
        (failed.kind, failed.status, failed.exit_code),
        (ToolKind::Shell, ToolStatus::Error, Some(1))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::TestFailure));
    let kinds: Vec<ToolKind> = session.turns[2].tool_calls.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ToolKind::Edit, ToolKind::Shell]);
    let retry = &session.turns[2].tool_calls[1];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!((retry.status, retry.exit_code), (ToolStatus::Ok, Some(0)));

    // The second exchange is only in the journal. The file written there
    // was first recorded as running, and then replaced by how it ended.
    assert!(
        session.turns[4]
            .text
            .as_str()
            .starts_with("no, that's not enough")
    );
    let write = &session.turns[5].tool_calls[0];
    assert_eq!(
        (write.kind, write.status),
        (ToolKind::Write, ToolStatus::Ok)
    );
    assert_eq!(session.turns[5].tool_calls.len(), 2);
    assert_eq!(
        session.turns[6].text.as_str(),
        "There is a test for a boat in the chamber now. It passes with the others."
    );
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (two, _) = v2();
    let (three, _) = unified();
    let edits = [&two.turns[2].tool_calls[0], &three.turns[2].tool_calls[0]];
    for edit in edits {
        assert_eq!(edit.kind, ToolKind::Edit);
        let change = edit.file.as_ref().unwrap();
        assert_eq!(
            change.path.as_str(),
            "/home/dev/projects/lock-keeper/lock_keeper/lock.py"
        );
        assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
    }
    // The same edit is the same hashes, whichever generation kept it.
    assert_eq!(edits[0].file, edits[1].file);
    let writes = [&two.turns[6].tool_calls[0], &three.turns[5].tool_calls[0]];
    assert_eq!(writes[0].file, writes[1].file);
    assert!(writes[0].file.as_ref().unwrap().before.is_none());
    for session in [v1().0, two, three] {
        let whole = serde_json::to_string(&session).unwrap();
        assert!(!whole.contains("self.level == 0"), "an edit was kept");
        assert!(!whole.contains("boat=True"), "a written file was kept");
    }
}

#[test]
fn what_vibe_added_is_not_a_turn() {
    for session in [v1().0, v2().0, unified().0] {
        let whole = serde_json::to_string(&session).unwrap();
        assert!(
            !whole.contains("You are Vibe"),
            "the system prompt was read"
        );
        assert!(
            !whole.contains("vibe_warning"),
            "Vibe's own words were read as a turn"
        );
        assert!(
            !whole.contains("git status"),
            "a command the person ran was read as a turn"
        );
        assert!(!whole.contains("pytest is the first"), "reasoning was kept");
        assert!(
            !whole.contains("change the gate again") && !whole.contains("Hook pre_agent"),
            "a discarded answer or a notice was read as a turn"
        );
        assert_eq!(whole.matches("fix what fails").count(), 1);
    }
}

#[test]
fn the_planted_credentials_never_come_out() {
    for (session, report) in [v1(), v2(), unified()] {
        none_planted(&serde_json::to_string(&session).unwrap());
        assert_eq!(report.counts.get("stripe-key"), Some(&1));
        assert_eq!(report.counts.get("github-token"), Some(&1));
        assert!(!report.quarantined);
        assert!(
            session.turns[0]
                .text
                .as_str()
                .contains("the index token is [redacted:stripe-key#")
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
fn a_journal_torn_at_its_last_line_loses_that_record_only() {
    let root = unified_copy("torn");
    let journal = root.join("journal/0000000000000022.jsonl");
    let mut bytes = std::fs::read(&journal).unwrap();
    // The last record is the final answer. Without its newline it is a
    // write that didn't finish, and Vibe's own reader leaves it too.
    bytes.pop();
    std::fs::write(&journal, &bytes).unwrap();
    let (session, _) = from_path(&root.join("CURRENT"));
    assert_eq!(session.turns.len(), 6);
    assert_eq!(session.turns[5].tool_calls.len(), 2);

    // And with no journal at all it is the snapshot: the first exchange.
    std::fs::remove_file(&journal).unwrap();
    let (session, _) = from_path(&root.join("CURRENT"));
    assert_eq!(session.turns.len(), 4);
}

#[test]
fn a_store_this_cannot_read_is_refused_and_says_why() {
    // A newer store format than this knows.
    let root = unified_copy("newer");
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    assert!(current.contains("\"store_format_minor\":10"));
    std::fs::write(
        root.join("CURRENT"),
        current.replace("\"store_format_minor\":10", "\"store_format_minor\":11"),
    )
    .unwrap();
    let error = Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(error.to_string().contains("newer Vibe"));

    // A chunk the manifest names that isn't there.
    let root = unified_copy("chunk");
    let chunks = root.join("chunks");
    let first = std::fs::read_dir(&chunks).unwrap().next().unwrap().unwrap();
    std::fs::remove_file(first.path()).unwrap();
    assert_eq!(
        Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
        ParseError::Malformed("Vibe Unified session store")
    );

    // One file of the folder, uploaded on its own.
    let pointer = std::fs::read(unified_dir().join("CURRENT")).unwrap();
    let found = detect(&Input::whole("CURRENT", &pointer)).expect("recognised");
    assert_eq!(found.client(), Client::Vibe);
    let error = Vibe.parse(&Input::whole("CURRENT", &pointer)).unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(!error.to_string().contains(UNIFIED_ID));
}

#[test]
fn a_name_in_the_store_cannot_lead_out_of_it() {
    // Something worth reaching, outside the session's folder.
    let root = unified_copy("escape");
    let outside = root.parent().unwrap().join("outside");
    copy_tree(
        &unified_dir().join("generations/0000000000000021"),
        &outside,
    );
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    for generation in ["../../outside", "/etc", "0000000000000021/..", ""] {
        std::fs::write(
            root.join("CURRENT"),
            current.replace("0000000000000021", generation),
        )
        .unwrap();
        assert_eq!(
            Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
            ParseError::Malformed("Vibe Unified session store")
        );
    }
    // The same for the names a manifest gives.
    std::fs::write(root.join("CURRENT"), &current).unwrap();
    let manifest_path = root.join("generations/0000000000000021/manifest.json");
    let manifest = std::fs::read_to_string(&manifest_path).unwrap();
    for (from, to) in [
        (
            "\"path\":\"projection-state.json\"",
            "\"path\":\"../../../outside/projection-state.json\"",
        ),
        ("\"chunks\":[\"", "\"chunks\":[\"../../outside/x\",\""),
    ] {
        assert!(manifest.contains(from));
        std::fs::write(&manifest_path, manifest.replace(from, to)).unwrap();
        assert_eq!(
            Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
            ParseError::Malformed("Vibe Unified session store")
        );
    }
    // A journal named anywhere else is not read; the snapshot still is.
    std::fs::write(
        &manifest_path,
        manifest.replace(
            "journal/0000000000000022.jsonl",
            "journal/../../outside/j.jsonl",
        ),
    )
    .unwrap();
    let (session, _) = from_path(&root.join("CURRENT"));
    assert_eq!(session.turns.len(), 4);
}

#[test]
fn an_upload_is_read_when_it_is_one_file_that_holds_a_session() {
    // 1.x: the whole session.
    let bytes = std::fs::read(v1_file()).unwrap();
    let found = detect(&Input::whole("export (2).json", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::Vibe);
    assert!(!found.append_only(), "Vibe rewrites its files");
    let (session, _) = read(&Vibe, "export (2).json", &bytes);
    assert_eq!(session.id.as_str(), V1_ID);

    // 2.x: the messages, with nothing to say whose they are but the folder.
    let bytes = std::fs::read(v2_file()).unwrap();
    let found = detect(&Input::whole("upload.bin", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::Vibe);
    let (session, _) = read(
        &Vibe,
        "session_20261005_101502_3f9c2a7e/messages.jsonl",
        &bytes,
    );
    assert_eq!(session.id.as_str(), "session_20261005_101502_3f9c2a7e");
    assert_eq!(session.turns.len(), 9);
    assert!(session.project.is_empty() && session.models.is_empty());
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    for body in [
        format!("token {secret}\nmore\n"),
        format!("{{\"token\":\"{secret}\"}}\n"),
        format!("{{\"role\":\"user\",\"type\":\"user\",\"content\":\"{secret}\"}}\n"),
        format!("{{\"role\":\"user\",\"message\":{{\"content\":\"{secret}\"}}}}\n"),
        format!("{{\"metadata\":\"{secret}\",\"messages\":[]}}"),
    ] {
        let input = Input::whole("x.jsonl", body.as_bytes());
        assert_eq!(Vibe.detect(&input), 0);
        let error = Vibe.parse(&input).unwrap_err();
        assert_eq!(error, ParseError::NotThisFormat("Mistral Vibe session"));
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
}

#[test]
fn sessions_are_found_where_vibe_keeps_them() {
    let home = fixtures("vibe");
    let env = Env::new("/nowhere", &[("VIBE_HOME", home.to_str().unwrap())]);
    let roots = Vibe.roots(&env);
    assert_eq!(roots, [save_dir()]);
    // All three generations can sit in one folder after upgrades: the 1.x
    // file, the 2.x folder's messages, the Unified store's pointer.
    assert_eq!(
        Vibe.files(&roots[0]),
        [v1_file(), v2_file(), unified_dir().join("CURRENT"),]
    );
    for file in Vibe.files(&roots[0]) {
        assert_eq!(Vibe.parse_path(&file, &env).unwrap().sessions.len(), 1);
    }
    // Without the variable it is under the home folder.
    assert_eq!(
        Vibe.roots(&Env::new("/home/dev", &[])),
        [PathBuf::from("/home/dev/.vibe/logs/session")]
    );
}

#[test]
fn the_save_folder_can_be_moved_by_the_config_file_or_the_environment() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("vibe-config");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "active_model = \"devstral-2\"\n\n[session_logging]\nsave_dir = \"~/vibe-sessions\"\nenabled = true\n",
    )
    .unwrap();
    let vibe_home = ("VIBE_HOME", home.to_str().unwrap());
    assert_eq!(
        Vibe.roots(&Env::new("/home/dev", &[vibe_home])),
        [PathBuf::from("/home/dev/vibe-sessions")]
    );
    // The environment is over the file.
    assert_eq!(
        Vibe.roots(&Env::new(
            "/home/dev",
            &[vibe_home, ("VIBE_SESSION_LOGGING__SAVE_DIR", "/srv/vibe")]
        )),
        [PathBuf::from("/srv/vibe")]
    );
    // An empty setting, or a file that isn't TOML, is the default.
    for config in [
        "[session_logging]\nsave_dir = \"\"\n",
        "not = toml = at all",
    ] {
        std::fs::write(home.join("config.toml"), config).unwrap();
        assert_eq!(
            Vibe.roots(&Env::new("/home/dev", &[vibe_home])),
            [home.join("logs/session")]
        );
    }
}
