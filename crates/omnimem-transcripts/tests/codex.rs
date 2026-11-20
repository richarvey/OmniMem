//! The Codex adapter against rollouts built from the types in Codex's source
//! (`fixtures/codex/README.md` says how).

mod common;

use std::path::PathBuf;

use common::{PLANTED, after_line_with, clean, fixtures, golden, none_planted, one, read};
use omnimem_transcripts::{
    Adapter, Client, Codex, Env, ErrorClass, Input, ParseError, Role, ToolKind, ToolStatus, detect,
};

const PAGINATED_ID: &str = "01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f";
const LEGACY_ID: &str = "019c5b62-da2c-7d33-a4c2-91e0f3a5b6c7";

fn paginated_path() -> PathBuf {
    fixtures("codex").join(format!(
        "sessions/2026/11/20/rollout-2026-11-20T10-15-02-{PAGINATED_ID}.jsonl"
    ))
}

fn legacy_path() -> PathBuf {
    fixtures("codex").join(format!(
        "sessions/2026/02/14/rollout-2026-02-14T09-02-10-{LEGACY_ID}.jsonl"
    ))
}

fn paginated() -> Vec<u8> {
    std::fs::read(paginated_path()).unwrap()
}

fn legacy() -> Vec<u8> {
    std::fs::read(legacy_path()).unwrap()
}

#[test]
fn the_sessions_read_as_the_goldens_say() {
    let (session, _) = read(&Codex, "rollout.jsonl", &paginated());
    golden(&session, &fixtures("codex").join("expected.json"));
    let (session, _) = read(&Codex, "rollout.jsonl", &legacy());
    golden(&session, &fixtures("codex").join("expected-legacy.json"));
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = read(&Codex, "rollout.jsonl", &paginated());
    assert_eq!(session.client, Client::Codex);
    assert_eq!(session.id.as_str(), PAGINATED_ID);
    assert_eq!(session.project.as_str(), "harbour-log");
    assert_eq!(session.client_version.as_str(), "0.171.0");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5.2-codex"]
    );
    // The start is the session's own, a little before its first line.
    assert_eq!(session.started_at, Some(1_795_169_702.101));
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; test (fails); patch; test again; done; the correction;
    // a file added; its test; a publish turned down; done.
    assert_eq!(roles, [U, A, A, A, A, U, A, A, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
    }

    // The model's words and the call that followed them are one turn.
    let first = &session.turns[1];
    assert_eq!(first.text.as_str(), "I'll run the parser tests first.");
    assert_eq!(first.tool_calls.len(), 1);

    // The build that failed, and the retry that didn't.
    let failed = &first.tool_calls[0];
    assert_eq!(failed.name.as_str(), "exec_command");
    assert_eq!(failed.kind, ToolKind::Shell);
    assert_eq!(
        failed.input_summary.as_str(),
        "cargo test -p harbour-parser"
    );
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(101))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::CompileError));
    // The output is the command's own, without Codex's header.
    assert!(failed.output_excerpt.as_str().starts_with("error[E0308]"));
    let retry = &session.turns[3].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );
    assert!(session.turns[3].text.is_empty());

    // What the person said, as they said it.
    assert!(
        session.turns[5]
            .text
            .as_str()
            .starts_with("no, that's not all of it: a berth can be empty too")
    );
}

#[test]
fn a_command_the_person_turned_down_is_declined() {
    let (session, _) = read(&Codex, "rollout.jsonl", &paginated());
    let declined = &session.turns[8].tool_calls[0];
    assert_eq!(
        declined.input_summary.as_str(),
        "cargo publish -p harbour-parser"
    );
    assert_eq!(declined.status, ToolStatus::Error);
    assert_eq!(declined.error_class, Some(ErrorClass::Declined));
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (session, _) = read(&Codex, "rollout.jsonl", &paginated());
    let edit = &session.turns[2].tool_calls[0];
    assert_eq!(edit.name.as_str(), "apply_patch");
    assert_eq!(edit.kind, ToolKind::Edit);
    assert_eq!(
        edit.input_summary.as_str(),
        "crates/harbour-parser/src/entry.rs"
    );
    assert_eq!((edit.status, edit.exit_code), (ToolStatus::Ok, Some(0)));
    let change = edit.file.as_ref().unwrap();
    assert_eq!(change.path.as_str(), "crates/harbour-parser/src/entry.rs");
    assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);

    let write = &session.turns[6].tool_calls[0];
    assert_eq!(write.kind, ToolKind::Write);
    let added = write.file.as_ref().unwrap();
    assert!(added.before.is_none() && added.after.is_some());

    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("fields[2].to_owned()"), "a patch was kept");
    assert!(!whole.contains("a_vessel_at_anchor_has_no_berth() {"));
}

#[test]
fn what_codex_added_is_not_a_turn() {
    let (session, _) = read(&Codex, "rollout.jsonl", &paginated());
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("environment_context"),
        "injected context was read as a turn"
    );
    assert!(
        !whole.contains("permissions instructions"),
        "a developer message was read as a turn"
    );
    assert!(!whole.contains("Running the tests"), "reasoning was kept");
    assert!(!whole.contains("You are Codex"));
    // Each thing said is there once, though the file says it two or three
    // times (the response item, its item_completed, task_complete).
    assert_eq!(whole.matches("fix whatever fails").count(), 1);
    assert_eq!(whole.matches("the three tests pass").count(), 1);
}

#[test]
fn the_planted_credentials_never_come_out() {
    let (session, report) = read(&Codex, "rollout.jsonl", &paginated());
    none_planted(&serde_json::to_string(&session).unwrap());
    assert_eq!(report.counts.get("stripe-key"), Some(&1));
    assert_eq!(report.counts.get("github-token"), Some(&1));
    assert!(!report.quarantined);
    // The words around them stay, so the turn still reads.
    assert!(
        session.turns[0]
            .text
            .as_str()
            .contains("the key is [redacted:stripe-key#")
    );
    assert!(
        session.turns[1].tool_calls[0]
            .output_excerpt
            .as_str()
            .contains("GITHUB_TOKEN=[redacted:")
    );
}

#[test]
fn the_legacy_shape_reads_the_same_way() {
    let (session, _) = read(&Codex, "rollout.jsonl", &legacy());
    assert_eq!(session.id.as_str(), LEGACY_ID);
    assert_eq!(session.client_version.as_str(), "0.100.0");
    assert_eq!(session.project.as_str(), "harbour-log");
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    assert_eq!(roles, [U, A, A, A, A]);
    assert_eq!(
        session.turns[0].text.as_str(),
        "Run the linter and fix the warning."
    );
    // No item_completed here: the exit code is in the result's text.
    let failed = &session.turns[1].tool_calls[0];
    assert_eq!(failed.name.as_str(), "shell_command");
    assert_eq!(
        (failed.kind, failed.status, failed.exit_code),
        (ToolKind::Shell, ToolStatus::Error, Some(101))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::CompileError));
    assert!(
        failed
            .output_excerpt
            .as_str()
            .starts_with("error: unused variable")
    );
    // apply_patch as a function with an `input` argument.
    let patch = &session.turns[2].tool_calls[0];
    assert_eq!((patch.kind, patch.status), (ToolKind::Edit, ToolStatus::Ok));
    assert!(patch.file.as_ref().unwrap().before.is_some());
    let retry = &session.turns[3].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!((retry.status, retry.exit_code), (ToolStatus::Ok, Some(0)));
    assert_eq!(
        session.turns[4].text.as_str(),
        "Removed the unused `tide` binding; clippy is clean."
    );
}

#[test]
fn a_half_written_last_line_costs_that_line_only() {
    let whole = paginated();
    let mut torn = whole.clone();
    torn.extend_from_slice(
        b"{\"timestamp\":\"2026-11-20T10:17:00.000Z\",\"ordinal\":46,\"type\":\"event_",
    );
    let input = |settled| Input {
        name: "rollout.jsonl",
        bytes: &torn,
        offset: 0,
        head: &torn,
        settled,
    };
    let live = Codex.parse(&input(false)).unwrap();
    assert_eq!(live.consumed as usize, whole.len());
    assert_eq!(live.skipped, 0);
    assert_eq!(live.sessions[0].turns.len(), 10);
    let done = Codex.parse(&input(true)).unwrap();
    assert_eq!(done.consumed as usize, torn.len());
    assert_eq!(done.skipped, 1);
    assert_eq!(done.sessions[0].turns.len(), 10);
}

#[test]
fn a_log_still_being_written_is_carried_on_from_a_safe_point() {
    let whole = paginated();
    let (complete, _) = read(&Codex, "rollout.jsonl", &whole);

    // Stop with the failing command issued and its result not yet written.
    let cut = after_line_with(&whole, "\"call_id\":\"call_Qm3xT8nVbK1sWfLz\"");
    let first = Codex
        .parse(&Input {
            name: "rollout.jsonl",
            bytes: &whole[..cut],
            offset: 0,
            head: &whole[..cut],
            settled: false,
        })
        .unwrap();
    let consumed = first.consumed as usize;
    assert!(
        consumed < cut,
        "it stopped before the call that has no result yet"
    );
    let first_session = first.sessions.into_iter().next().unwrap();
    assert!(
        first_session
            .turns
            .iter()
            .all(|t| t.tool_calls.iter().all(|c| c.status != ToolStatus::Unknown))
    );
    let (first_part, _) = clean(first_session, 0);
    assert_eq!(first_part.turns.len(), 1, "the prompt, and no more yet");

    // Later: the rest. The session's id, folder and version are only on the
    // file's first line, which the head still has.
    let rest = Codex
        .parse(&Input {
            name: "rollout.jsonl",
            bytes: &whole[consumed..],
            offset: consumed as u64,
            head: &whole[..4096.min(whole.len())],
            settled: true,
        })
        .unwrap();
    assert_eq!(consumed + rest.consumed as usize, whole.len());
    let (second_part, _) = clean(rest.sessions.into_iter().next().unwrap(), 1);
    assert_eq!(second_part.id, complete.id);
    assert_eq!(second_part.project, complete.project);
    assert_eq!(second_part.client_version, complete.client_version);

    let mut joined = first_part.turns;
    joined.extend(second_part.turns);
    assert_eq!(joined, complete.turns);
}

#[test]
fn every_cut_point_gives_the_same_turns_in_the_end() {
    common::every_cut_gives_the_same_turns(&Codex, &paginated());
    common::every_cut_gives_the_same_turns(&Codex, &legacy());
}

#[test]
fn a_compressed_rollout_reads_as_the_plain_one() {
    let plain = paginated();
    let packed = zstd::encode_all(&plain[..], 3).unwrap();
    assert!(packed.len() < plain.len());
    let found = detect(&Input::whole("rollout.jsonl.zst", &packed)).expect("recognised");
    assert_eq!(found.client(), Client::Codex);
    let parsed = Codex
        .parse(&Input::whole("rollout.jsonl.zst", &packed))
        .unwrap();
    assert_eq!(parsed.consumed as usize, packed.len());
    let (from_packed, _) = one(parsed, &plain);
    let (from_plain, _) = read(&Codex, "rollout.jsonl", &plain);
    assert_eq!(from_packed, from_plain);

    // A stream that breaks partway is read as far as it goes, like a log
    // with a torn last line.
    let torn = &packed[..packed.len() / 2];
    if let Ok(parsed) = Codex.parse(&Input::whole("rollout.jsonl.zst", torn)) {
        assert!(parsed.consumed as usize <= torn.len());
    }
}

#[test]
fn the_format_is_recognised_from_its_content() {
    for bytes in [paginated(), legacy()] {
        // The name says nothing: an upload is called whatever the person called it.
        let found = detect(&Input::whole("export (3).jsonl", &bytes)).expect("recognised");
        assert_eq!(found.client(), Client::Codex);
        assert!(found.append_only());
    }
    for other in [
        &b"{\"type\":\"user\",\"sessionId\":\"s\",\"message\":{}}\n"[..],
        b"{\"type\":\"session_meta\"}\n",
        b"not json at all\n",
        b"",
        b"[1,2,3]\n",
    ] {
        assert_eq!(Codex.detect(&Input::whole("x.jsonl", other)), 0);
    }
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    for body in [
        format!("token {secret}\nmore\n"),
        format!("{{\"token\":\"{secret}\"}}\n"),
    ] {
        let error = Codex
            .parse(&Input::whole("x.jsonl", body.as_bytes()))
            .unwrap_err();
        assert_eq!(error, ParseError::NotThisFormat("Codex rollout JSONL"));
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
}

#[test]
fn a_rollout_from_before_the_envelope_is_refused_as_unsupported() {
    let secret = PLANTED[1];
    let old = format!(
        "{{\"id\":\"3f1c\",\"timestamp\":\"2025-08-08T10:00:00.000Z\",\"instructions\":\"{secret}\"}}\n{{\"type\":\"message\",\"role\":\"user\",\"content\":[]}}\n{{\"record_type\":\"state\"}}\n"
    );
    let name = "rollout-2025-08-08T10-00-00-3f1c.jsonl";
    assert!(Codex.detect(&Input::whole(name, old.as_bytes())) >= 50);
    let error = Codex
        .parse(&Input::whole(name, old.as_bytes()))
        .unwrap_err();
    assert!(matches!(error, ParseError::Unsupported(_)));
    assert!(error.to_string().contains("0.44"));
    assert!(!error.to_string().contains(secret));
}

#[test]
fn sessions_are_found_where_codex_keeps_them() {
    let home = fixtures("codex");
    let env = Env::new("/nowhere", &[("CODEX_HOME", home.to_str().unwrap())]);
    let roots = Codex.roots(&env);
    assert_eq!(
        roots,
        [home.join("sessions"), home.join("archived_sessions")]
    );
    let files = Codex.files(&roots[0]);
    // A fixed order: by date.
    assert_eq!(files, [legacy_path(), paginated_path()]);
    assert!(Codex.files(&roots[1]).is_empty());
    // Without the variable it is under the home folder.
    assert_eq!(
        Codex.roots(&Env::new("/home/dev", &[])),
        [
            PathBuf::from("/home/dev/.codex/sessions"),
            PathBuf::from("/home/dev/.codex/archived_sessions")
        ]
    );
    // And a file found is a file read.
    let parsed = Codex.parse_path(&files[1], &env).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    assert!(matches!(
        Codex.parse_path(&home.join("sessions/none.jsonl"), &env),
        Err(ParseError::Unreadable)
    ));
}

#[test]
fn a_plain_rollout_wins_over_its_compressed_copy() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("codex-archived");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let plain = paginated();
    let packed = zstd::encode_all(&plain[..], 3).unwrap();
    let both = root.join(format!("rollout-2026-11-20T10-15-02-{PAGINATED_ID}.jsonl"));
    let only_packed = root.join(format!("rollout-2026-02-14T09-02-10-{LEGACY_ID}.jsonl.zst"));
    std::fs::write(&both, &plain).unwrap();
    std::fs::write(both.with_extension("jsonl.zst"), &packed).unwrap();
    std::fs::write(&only_packed, &packed).unwrap();
    std::fs::write(root.join("notes.jsonl"), b"{}\n").unwrap();
    // Archived rollouts sit flat in their folder.
    assert_eq!(Codex.files(&root), [only_packed.clone(), both]);
    let env = Env::new("/nowhere", &[]);
    assert_eq!(
        Codex.parse_path(&only_packed, &env).unwrap().sessions.len(),
        1
    );
    let _ = std::fs::remove_dir_all(&root);
}
