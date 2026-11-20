//! The Cursor adapter against transcripts in the shape Cursor's are reported
//! to have (`fixtures/cursor/README.md` says where that comes from, and how
//! little of it is certain).

mod common;

use std::path::{Path, PathBuf};

use common::{PLANTED, clean, fixtures, golden, none_planted, read};
use omnimem_scrub::Report;
use omnimem_transcripts::{
    Adapter, Client, Cursor, Env, Input, ParseError, Role, Session, ToolKind, ToolStatus, detect,
};

const ID: &str = "7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c";

fn transcripts() -> PathBuf {
    fixtures("cursor").join("projects/home-dev-projects-ledger/agent-transcripts")
}

fn session_file() -> PathBuf {
    transcripts().join(ID).join(format!("{ID}.jsonl"))
}

fn subagent_file() -> PathBuf {
    transcripts().join(ID).join("subagents/explore-1.jsonl")
}

fn text_file() -> PathBuf {
    transcripts().join("earlier-session.txt")
}

fn from_path(path: &Path) -> (Session, Report) {
    let parsed = Cursor.parse_path(path, &Env::new("/nowhere", &[])).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    clean(parsed.sessions.into_iter().next().unwrap(), 0)
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    golden(
        &from_path(&session_file()).0,
        &fixtures("cursor").join("expected.json"),
    );
    golden(
        &from_path(&text_file()).0,
        &fixtures("cursor").join("expected-text.json"),
    );
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = from_path(&session_file());
    assert_eq!(session.client, Client::Cursor);
    // The file's name is all that says which session it is.
    assert_eq!(session.id.as_str(), ID);
    // Neither the model nor the version is in the file.
    assert!(session.models.is_empty());
    assert_eq!(session.client_version.as_str(), "");
    // The only times are the ones on the person's messages, to the minute.
    assert_eq!(session.started_at, Some(1_795_166_040.0));
    assert_eq!(session.ended_at, Some(1_795_166_340.0));

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; test; read; edit; test again; done; the correction; three
    // calls in one message; two more; done. A line is a turn.
    assert_eq!(roles, [U, A, A, A, A, A, U, A, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
        assert_eq!(turn.ts.is_some(), turn.role == Role::User);
    }

    // The prompt, out of its wrapping.
    assert!(
        session.turns[0]
            .text
            .as_str()
            .starts_with("The ledger tests are failing on CI.")
    );
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("user_query") && !whole.contains("<timestamp>"));
    assert!(!whole.contains("turn_ended"));

    let first = &session.turns[1];
    assert_eq!(
        first.text.as_str(),
        "I'll run the test suite first to see the failure."
    );
    assert_eq!(first.tool_calls[0].name.as_str(), "Shell");
    assert_eq!(first.tool_calls[0].kind, ToolKind::Shell);
    assert_eq!(
        first.tool_calls[0].input_summary.as_str(),
        "cargo test -p ledger"
    );
    let kinds: Vec<ToolKind> = session.turns[7].tool_calls.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ToolKind::Edit, ToolKind::Search, ToolKind::Agent]);
    assert_eq!(
        session.turns[7].tool_calls[1].input_summary.as_str(),
        "**/money.rs"
    );

    // What the person said, as they said it.
    assert!(
        session.turns[6]
            .text
            .as_str()
            .starts_with("no, don't change the call site")
    );
}

#[test]
fn a_command_that_failed_and_its_retry_are_two_calls_and_nothing_more() {
    let (session, _) = from_path(&session_file());
    // Cursor's transcript has no results. The run that failed and the run
    // that passed look the same: the same command, twice.
    let failed = &session.turns[1].tool_calls[0];
    let retry = &session.turns[4].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    for turn in &session.turns {
        for call in &turn.tool_calls {
            assert_eq!(call.status, ToolStatus::Unknown);
            assert!(call.exit_code.is_none() && call.error_class.is_none());
            assert!(call.output_excerpt.is_empty());
        }
    }
}

#[test]
fn the_project_is_the_folder_a_path_in_the_transcript_confirms() {
    // `home-dev-projects-ledger` doesn't say where its name starts. A file
    // the agent read does: /home/dev/projects/ledger/src/money.rs.
    let (session, _) = from_path(&session_file());
    assert_eq!(session.project.as_str(), "ledger");
    // The subagent only searched above the folder, so nothing confirms it.
    let (subagent, _) = from_path(&subagent_file());
    assert!(subagent.project.is_empty());
    // And an upload has no folder to check against.
    let bytes = std::fs::read(session_file()).unwrap();
    let (uploaded, _) = read(&Cursor, "transcript.jsonl", &bytes);
    assert!(uploaded.project.is_empty());
    assert!(uploaded.id.as_str().starts_with("upload-"));
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (session, _) = from_path(&session_file());
    let edit = &session.turns[3].tool_calls[0];
    assert_eq!(edit.name.as_str(), "StrReplace");
    assert_eq!(edit.kind, ToolKind::Edit);
    let change = edit.file.as_ref().unwrap();
    assert_eq!(
        change.path.as_str(),
        "/home/dev/projects/ledger/src/total.rs"
    );
    assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
    // The second edit puts back what the first took out.
    let undo = session.turns[7].tool_calls[0].file.as_ref().unwrap();
    assert_eq!(undo.before, change.after);
    assert_eq!(undo.after, change.before);
    let write = &session.turns[8].tool_calls[0];
    assert_eq!(write.kind, ToolKind::Write);
    assert_eq!(
        write.file.as_ref().unwrap().path.as_str(),
        "/home/dev/projects/ledger/src/alias.rs"
    );
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("half_even(sum)"), "an edit was kept");
    assert!(!whole.contains("pub use crate::money"), "a file was kept");
}

#[test]
fn the_planted_credentials_never_come_out() {
    let (session, report) = from_path(&session_file());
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
    // There is no tool output in a Cursor transcript: what the failing
    // command printed is only in what the model said about it.
    assert!(
        session.turns[2]
            .text
            .as_str()
            .contains("GITHUB_TOKEN=[redacted:")
    );
}

#[test]
fn a_subagents_transcript_is_a_session_of_its_own() {
    let (session, _) = from_path(&subagent_file());
    assert_eq!(session.id.as_str(), format!("{ID}/agent-explore-1"));
    assert_eq!(session.turns.len(), 3);
    assert_eq!(session.turns[1].tool_calls[0].kind, ToolKind::Search);
    assert_eq!(
        session.turns[1].tool_calls[0].input_summary.as_str(),
        "rounding::half_even"
    );
    // No timestamp on its prompt: it has no times at all.
    assert!(session.started_at.is_none());
}

#[test]
fn the_older_text_form_is_read_by_its_markers() {
    let (session, _) = from_path(&text_file());
    assert_eq!(session.id.as_str(), "earlier-session");
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    assert_eq!(roles, [U, A, A, U, A, A]);
    assert_eq!(
        session.turns[0].text.as_str(),
        "Which module rounds the totals?"
    );
    assert_eq!(session.turns[1].text.as_str(), "I'll search for it.");
    // A call's lines are kept as they are: how they are laid out isn't known.
    let call = &session.turns[1].tool_calls[0];
    assert_eq!(call.name.as_str(), "Grep");
    assert_eq!(
        (call.kind, call.status),
        (ToolKind::Search, ToolStatus::Unknown)
    );
    assert_eq!(
        call.input_summary.as_str(),
        "pattern: fn round\npath: /home/dev/projects/ledger/src"
    );
    assert!(session.turns[4].text.is_empty());
    assert_eq!(session.turns[4].tool_calls[0].kind, ToolKind::Shell);
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("Search for the rounding helpers"),
        "thinking was kept"
    );
    assert!(
        !whole.contains("pub fn round_half_even"),
        "a result was kept"
    );
    assert!(!whole.contains("[Tool"));
}

#[test]
fn a_half_written_last_line_costs_that_line_only() {
    let whole = std::fs::read(session_file()).unwrap();
    let (complete, _) = read(&Cursor, "s.jsonl", &whole);
    let mut torn = whole.clone();
    torn.extend_from_slice(b"{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"te");
    let parsed = Cursor.parse(&Input::whole("s.jsonl", &torn)).unwrap();
    assert_eq!(parsed.skipped, 1);
    assert_eq!(parsed.consumed as usize, torn.len());
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert_eq!(session.turns, complete.turns);
}

#[test]
fn the_format_is_recognised_from_its_content() {
    for path in [session_file(), subagent_file(), text_file()] {
        let bytes = std::fs::read(&path).unwrap();
        // The name says nothing: an upload is called whatever the person called it.
        let found = detect(&Input::whole("upload.bin", &bytes)).expect("recognised");
        assert_eq!(found.client(), Client::Cursor);
        // Read whole each time: there is nothing in a line to carry on by.
        assert!(!found.append_only());
    }
    for other in [
        &b"{\"type\":\"user\",\"sessionId\":\"s\",\"message\":{\"content\":[]}}\n"[..],
        b"{\"role\":\"user\",\"content\":\"hi\"}\n",
        b"{\"role\":\"user\",\"message\":\"hi\"}\n",
        b"{\"type\":\"turn_ended\",\"status\":\"success\"}\n",
        b"user: hello\nA: hi\n",
        b"not json at all\n",
        b"",
    ] {
        assert_eq!(Cursor.detect(&Input::whole("x.jsonl", other)), 0);
    }
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    for body in [
        format!("token {secret}\nmore\n"),
        format!("{{\"token\":\"{secret}\"}}\n"),
        format!("{{\"role\":\"user\",\"content\":\"{secret}\"}}\n"),
    ] {
        let error = Cursor
            .parse(&Input::whole("x.jsonl", body.as_bytes()))
            .unwrap_err();
        assert_eq!(error, ParseError::NotThisFormat("Cursor agent transcript"));
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
}

#[test]
fn sessions_are_found_where_cursor_is_reported_to_keep_them() {
    assert_eq!(
        Cursor.roots(&Env::new("/home/dev", &[])),
        [PathBuf::from("/home/dev/.cursor/projects")]
    );
    let root = fixtures("cursor").join("projects");
    // A fixed order: a session, its subagents, then the older text files.
    assert_eq!(
        Cursor.files(&root),
        [session_file(), subagent_file(), text_file()]
    );
}
