//! The Copilot adapter against VS Code chat sessions built from the types in
//! VS Code's source (`fixtures/copilot/README.md` says how).

mod common;

use std::path::{Path, PathBuf};

use common::{PLANTED, clean, fixtures, golden, none_planted, read};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Copilot, Env, ErrorClass, Input, ParseError, Role, Session, ToolCall,
    ToolKind, ToolStatus, detect,
};

const WORKSPACE: &str = "3f2a9c1d8e7b4a6f5d0c1b2a3e4f5a6b";
const LOG_SESSION: &str = "a7d4e2b9-13f6-4b0a-8c55-9e1d3f7a2c40";
const FLAT_SESSION: &str = "5b1f0c3e-6a52-4c8e-9d1b-2f7a4e9c0d11";
const EMPTY_SESSION: &str = "e2c8f4a6-71b3-4d9e-b0a5-3c6d8e1f2a47";

fn user() -> PathBuf {
    fixtures("copilot").join("user-data/User")
}

fn sessions_dir() -> PathBuf {
    user()
        .join("workspaceStorage")
        .join(WORKSPACE)
        .join("chatSessions")
}

fn log_file() -> PathBuf {
    sessions_dir().join(format!("{LOG_SESSION}.jsonl"))
}

fn flat_file() -> PathBuf {
    sessions_dir().join(format!("{FLAT_SESSION}.json"))
}

fn empty_window_file() -> PathBuf {
    user()
        .join("globalStorage/emptyWindowChatSessions")
        .join(format!("{EMPTY_SESSION}.jsonl"))
}

fn export_file() -> PathBuf {
    fixtures("copilot").join("chat-export.json")
}

fn env() -> Env {
    Env::new("/nowhere", &[])
}

fn from_path(path: &Path) -> (Session, Report) {
    let parsed = Copilot.parse_path(path, &env()).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    assert_eq!(parsed.skipped, 0);
    clean(parsed.sessions.into_iter().next().unwrap(), 0)
}

/// A turn without its time, to compare a session kept two ways.
fn said(session: &Session) -> Vec<(Role, &str, &[ToolCall])> {
    session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str(), t.tool_calls.as_slice()))
        .collect()
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    golden(
        &from_path(&log_file()).0,
        &fixtures("copilot").join("expected.json"),
    );
    golden(
        &from_path(&flat_file()).0,
        &fixtures("copilot").join("expected-flat.json"),
    );
    golden(
        &from_path(&export_file()).0,
        &fixtures("copilot").join("expected-export.json"),
    );
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = from_path(&log_file());
    assert_eq!(session.client, Client::Copilot);
    assert_eq!(session.id.as_str(), LOG_SESSION);
    // From workspace.json, beside chatSessions.
    assert_eq!(session.project.as_str(), "chart-room");
    // The Copilot Chat extension's version: VS Code's own isn't stored.
    assert_eq!(session.client_version.as_str(), "0.76.0");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-4.1"]
    );
    assert_eq!(session.started_at, Some(1_795_172_400.0));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; test (fails); install and test (fails); read, edit and
    // test; done; the correction; edit, test and a publish turned down;
    // done; and an answer to something VS Code asked on its own.
    assert_eq!(roles, [U, A, A, A, A, U, A, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
        assert!(turn.ts.is_some());
    }

    // Words, then the call that followed them, are one turn; the words
    // after the call start the next.
    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the test suite first.");
    assert_eq!(first.tool_calls.len(), 1);

    // The run that failed: the exit code is the terminal's.
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "run_in_terminal");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(failed.input_summary.as_str(), "npm test");
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(127))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::NotFound));
    let second = &session.turns[2].tool_calls[0];
    assert_eq!(
        (second.status, second.exit_code, second.error_class),
        (ToolStatus::Error, Some(1), Some(ErrorClass::TestFailure))
    );
    // And the retry that didn't, after a read and an edit in the same turn.
    let kinds: Vec<ToolKind> = session.turns[3].tool_calls.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ToolKind::Read, ToolKind::Edit, ToolKind::Shell]);
    let retry = &session.turns[3].tool_calls[2];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );
    // A link in the middle of a sentence reads as its name.
    assert_eq!(
        session.turns[4].text.as_str(),
        "The fix is in bearing.ts: all 96 tests pass now."
    );

    // What the person said, as they said it.
    assert!(
        session.turns[5]
            .text
            .as_str()
            .starts_with("no, don't subtract: a bearing of 360")
    );
}

#[test]
fn a_command_the_person_turned_down_is_declined() {
    let (session, _) = from_path(&log_file());
    let declined = &session.turns[6].tool_calls[2];
    assert_eq!(declined.input_summary.as_str(), "npm publish");
    assert_eq!(
        (declined.status, declined.exit_code),
        (ToolStatus::Error, None)
    );
    assert_eq!(declined.error_class, Some(ErrorClass::Declined));
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (session, _) = from_path(&log_file());
    let read = &session.turns[3].tool_calls[0];
    assert_eq!(read.name.as_str(), "copilot_readFile");
    assert_eq!(
        read.input_summary.as_str(),
        "/home/dev/projects/chart-room/src/bearing.ts"
    );
    assert!(read.file.is_none());
    let edit = &session.turns[3].tool_calls[1];
    assert_eq!(edit.name.as_str(), "copilot_replaceString");
    let change = edit.file.as_ref().unwrap();
    assert_eq!(
        change.path.as_str(),
        "/home/dev/projects/chart-room/src/bearing.ts"
    );
    assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
    let again = session.turns[6].tool_calls[0].file.as_ref().unwrap();
    assert_eq!(again.path, change.path);
    assert_ne!(again.after, change.after);
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("bearing % 360"), "an edit was kept");
    assert!(!whole.contains("bearing - 360"), "an edit was kept");
}

#[test]
fn what_vs_code_added_is_not_a_turn() {
    let (session, _) = from_path(&log_file());
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("read the failure before"),
        "thinking was kept"
    );
    assert!(
        !whole.contains("Explain why the last terminal command"),
        "a request nobody typed was read as the person's"
    );
    // Its answer is still what the model said.
    assert_eq!(session.turns[8].role, Role::Assistant);
    assert!(!whole.contains("stale copy"));
    assert!(!whole.contains("Replace String in File"));
    // Each thing said is there once, though Copilot's own record of its
    // rounds says it again.
    assert_eq!(whole.matches("fix whatever is stopping it").count(), 1);
    assert_eq!(whole.matches("I'll run the test suite first").count(), 1);
}

#[test]
fn the_planted_credentials_never_come_out() {
    for path in [log_file(), export_file()] {
        let (session, report) = from_path(&path);
        none_planted(&serde_json::to_string(&session).unwrap());
        assert_eq!(report.counts.get("stripe-key"), Some(&1));
        assert_eq!(report.counts.get("github-token"), Some(&1));
        assert!(!report.quarantined);
        assert!(
            session.turns[0]
                .text
                .as_str()
                .contains("the registry token is [redacted:stripe-key#")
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
fn an_export_holds_the_same_exchange_under_an_id_made_for_it() {
    let (exported, _) = from_path(&export_file());
    let (logged, _) = from_path(&log_file());
    // An export has no session id: one is made from the file.
    assert!(exported.id.as_str().starts_with("export-"));
    assert_eq!(exported.id.as_str().len(), "export-".len() + 16);
    assert_eq!(said(&exported), said(&logged));
    // Nor a creation date: the first request's time stands in.
    assert_eq!(exported.started_at, Some(1_795_172_402.0));
    // And no workspace.json: the terminal's folder is all there is.
    assert_eq!(exported.project.as_str(), "chart-room");
}

#[test]
fn a_flat_session_from_an_older_vs_code_reads_too() {
    let (session, _) = from_path(&flat_file());
    assert_eq!(session.id.as_str(), FLAT_SESSION);
    assert_eq!(session.project.as_str(), "chart-room");
    assert_eq!(session.models[0].as_str(), "gpt-4o");
    assert_eq!(session.client_version.as_str(), "");
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    assert_eq!(roles, [U, A, A]);
    // A response part that is a bare string, and the old terminal shape,
    // which has the command and nothing about how it ended.
    assert_eq!(session.turns[1].text.as_str(), "I'll look.");
    let call = &session.turns[1].tool_calls[0];
    assert_eq!(call.input_summary.as_str(), "grep -n export src/bearing.ts");
    assert_eq!(
        (call.kind, call.status, call.exit_code),
        (ToolKind::Shell, ToolStatus::Ok, None)
    );
    assert_eq!(session.turns[2].text.as_str(), "One function, `normalise`.");
}

#[test]
fn a_window_with_no_folder_has_no_project() {
    let (session, _) = from_path(&empty_window_file());
    assert_eq!(session.id.as_str(), EMPTY_SESSION);
    assert!(session.project.is_empty());
    assert_eq!(session.turns.len(), 2);
}

#[test]
fn a_log_torn_at_its_last_line_is_read_up_to_it() {
    let whole = std::fs::read(log_file()).unwrap();
    let (complete, _) = read(&Copilot, "s.jsonl", &whole);
    let mut torn = whole.clone();
    torn.extend_from_slice(b"{\"kind\":1,\"k\":[\"requests\",2,\"vo");
    let input = |settled| Input {
        name: "s.jsonl",
        bytes: &torn,
        offset: 0,
        head: &torn,
        settled,
    };
    // Still being written: the torn line is left alone.
    let live = Copilot.parse(&input(false)).unwrap();
    assert_eq!(live.skipped, 0);
    assert_eq!(
        clean(live.sessions.into_iter().next().unwrap(), 0).0.turns,
        complete.turns
    );
    // Finished with: it is a line that can't be read, and that is all.
    let done = Copilot.parse(&input(true)).unwrap();
    assert_eq!(done.skipped, 1);
    assert_eq!(
        clean(done.sessions.into_iter().next().unwrap(), 0).0.turns,
        complete.turns
    );

    // Every prefix of the log is a state VS Code once saved: each reads.
    let mut most = 0;
    for (at, _) in whole.iter().enumerate().filter(|(_, b)| **b == b'\n') {
        let part = &whole[..=at];
        let parsed = Copilot.parse(&Input::whole("s.jsonl", part)).unwrap();
        assert_eq!(parsed.consumed as usize, part.len());
        most = most.max(parsed.sessions.first().map_or(0, |s| s.turns.len()));
    }
    assert_eq!(most, complete.turns.len());
}

#[test]
fn a_log_that_never_starts_is_malformed_not_someone_elses() {
    let log = b"{\"kind\":1,\"k\":[\"customTitle\"],\"v\":\"x\"}\n{\"kind\":2,\"k\":[\"requests\"],\"v\":[]}\n";
    assert_eq!(
        Copilot.parse(&Input::whole("s.jsonl", log)).unwrap_err(),
        ParseError::Malformed("VS Code chat session log")
    );
}

#[test]
fn the_format_is_recognised_from_its_content() {
    for path in [log_file(), flat_file(), empty_window_file(), export_file()] {
        let bytes = std::fs::read(&path).unwrap();
        // The name says nothing: an upload is called whatever the person called it.
        let found = detect(&Input::whole("upload.bin", &bytes)).expect("recognised");
        assert_eq!(found.client(), Client::Copilot);
        // The log is replaced whole from time to time, and needs its first
        // line to be read at all: never carried on from an offset.
        assert!(!found.append_only());
    }
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    for body in [
        format!("token {secret}\nmore\n"),
        format!("{{\"token\":\"{secret}\"}}\n"),
        format!("{{\"requests\":\"{secret}\",\"responderUsername\":1}}"),
        format!("{{\"kind\":0,\"v\":{{\"token\":\"{secret}\"}}}}\n"),
        format!("{{\"kind\":0,\"v\":\"{secret}\"}}\n{{\"kind\":1,\"k\":[\"a\"],\"v\":1}}\n"),
        format!("[\"{secret}\"]"),
    ] {
        let error = Copilot
            .parse(&Input::whole("x.json", body.as_bytes()))
            .unwrap_err();
        assert_eq!(error, ParseError::NotThisFormat("VS Code chat session"));
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
}

#[test]
fn sessions_are_found_where_vs_code_keeps_them() {
    // A portable install has one user data folder; the fixture is laid out
    // as one.
    let home = fixtures("copilot");
    let env = Env::new("/nowhere", &[("VSCODE_PORTABLE", home.to_str().unwrap())]);
    let roots = Copilot.roots(&env);
    assert_eq!(
        roots,
        [
            user().join("workspaceStorage"),
            user().join("globalStorage/emptyWindowChatSessions")
        ]
    );
    // A fixed order. The flat file beside the log of the same session is
    // the stale copy VS Code leaves behind, and isn't listed.
    assert_eq!(Copilot.files(&roots[0]), [flat_file(), log_file()]);
    assert!(sessions_dir().join(format!("{LOG_SESSION}.json")).is_file());
    assert_eq!(Copilot.files(&roots[1]), [empty_window_file()]);

    // Stable and Insiders, each with both places.
    let roots = Copilot.roots(&Env::new("/home/dev", &[("VSCODE_APPDATA", "/data")]));
    let names: Vec<String> = roots
        .iter()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        names,
        [
            "/data/Code/User/workspaceStorage",
            "/data/Code/User/globalStorage/emptyWindowChatSessions",
            "/data/Code - Insiders/User/workspaceStorage",
            "/data/Code - Insiders/User/globalStorage/emptyWindowChatSessions",
        ]
    );
}
