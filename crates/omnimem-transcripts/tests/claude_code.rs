//! The Claude Code adapter against a session with the shape of a real one
//! (`fixtures/claude-code/README.md` says how it was made).

use std::path::{Path, PathBuf};

use omnimem_scrub::{Report, Scrubber};
use omnimem_transcripts::{
    Adapter, ClaudeCode, Client, Env, ErrorClass, Input, Role, Session, ToolKind, ToolStatus,
    detect, scrub, sha256_hex,
};

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";
/// The two credentials planted in the fixture, in pieces so the repository's
/// own secret scan passes this file. Made up; never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code")
}

fn session_path() -> PathBuf {
    fixtures().join(format!(
        "projects/-home-dev-projects-tide-tables/{SESSION_ID}.jsonl"
    ))
}

fn gate() -> Scrubber {
    Scrubber::builder()
        .placeholder_key([4; 32])
        .build()
        .unwrap()
}

/// Parse and scrub a whole, settled file, expecting one session.
fn read(bytes: &[u8]) -> (Session, Report) {
    let parsed = ClaudeCode
        .parse(&Input::whole("session.jsonl", bytes))
        .unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    let mut raw = parsed.sessions.into_iter().next().unwrap();
    raw.source.sha256 = sha256_hex(bytes);
    raw.source.byte_end = bytes.len() as u64;
    scrub(raw, &gate(), 0, None)
}

#[test]
fn the_session_reads_as_the_golden_says() {
    let bytes = std::fs::read(session_path()).unwrap();
    let (session, _) = read(&bytes);
    let got = serde_json::to_string_pretty(&session).unwrap() + "\n";
    let expected = fixtures().join("expected.json");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&expected, &got).unwrap();
    }
    let want = std::fs::read_to_string(&expected).unwrap_or_default();
    // Not printed whole on a mismatch; the first line that differs says enough.
    let differs = got.lines().zip(want.lines()).position(|(g, w)| g != w);
    assert!(
        got == want,
        "the session no longer reads as expected.json says (first difference at line {:?}; {} lines against {})",
        differs.map(|l| l + 1),
        got.lines().count(),
        want.lines().count()
    );
}

#[test]
fn it_is_the_exchange_that_was_written() {
    let (session, _) = read(&std::fs::read(session_path()).unwrap());
    assert_eq!(session.client, Client::ClaudeCode);
    assert_eq!(session.id.as_str(), SESSION_ID);
    assert_eq!(session.project.as_str(), "tide-tables");
    assert_eq!(session.client_version.as_str(), "2.1.322");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["claude-opus-5-5"]
    );
    assert!(session.started_at.unwrap() < session.ended_at.unwrap());

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant as A, User as U};
    // The prompt; look; write; test (fails); fix; test again; done; the
    // correction; edit; test; done. The context line before the prompt is
    // an isMeta event, as it was in the real session, and isn't a turn.
    assert_eq!(roles, [U, A, A, A, A, A, A, U, A, A, A]);
    for (index, turn) in session.turns.iter().enumerate() {
        assert_eq!(turn.index as usize, index);
    }

    // Blocks of one assistant message are one turn: its words and its call.
    let look = &session.turns[1];
    assert_eq!(look.text.as_str(), "I'll look at the station files first.");
    assert_eq!(look.tool_calls.len(), 1);
    assert_eq!(look.tool_calls[0].kind, ToolKind::Shell);
    assert_eq!(
        look.tool_calls[0].input_summary.as_str(),
        "ls stations/ && head -3 stations/dover.csv"
    );
    assert_eq!(
        (look.tool_calls[0].status, look.tool_calls[0].exit_code),
        (ToolStatus::Ok, Some(0))
    );
    assert!(look.tool_calls[0].error_class.is_none());

    // The build that failed, and the retry that didn't.
    let failed = &session.turns[3].tool_calls[0];
    assert_eq!(
        (failed.status, failed.exit_code),
        (ToolStatus::Error, Some(101))
    );
    assert_eq!(failed.error_class, Some(ErrorClass::CompileError));
    assert!(
        failed
            .output_excerpt
            .as_str()
            .starts_with("Exit code 101\nerror[E0308]")
    );
    let retry = &session.turns[5].tool_calls[0];
    assert_eq!(retry.input_summary, failed.input_summary);
    assert_eq!(
        (retry.status, retry.exit_code, retry.error_class),
        (ToolStatus::Ok, Some(0), None)
    );

    // What the person said, as they said it.
    assert!(
        session.turns[7]
            .text
            .as_str()
            .starts_with("no, that's wrong: the Newlyn file")
    );
}

#[test]
fn file_changes_are_hashes_and_never_the_content() {
    let (session, _) = read(&std::fs::read(session_path()).unwrap());
    let write = session.turns[2].tool_calls[0].file.as_ref().unwrap();
    let rewrite = session.turns[4].tool_calls[0].file.as_ref().unwrap();
    assert_eq!(session.turns[2].tool_calls[0].kind, ToolKind::Write);
    assert_eq!(
        write.path.as_str(),
        "/home/dev/projects/tide-tables/src/station.rs"
    );
    assert_eq!(write.path, rewrite.path);
    assert!(write.before.is_none());
    assert_ne!(
        write.after, rewrite.after,
        "different content, different hash"
    );
    let edit = &session.turns[8].tool_calls[0];
    assert_eq!(edit.kind, ToolKind::Edit);
    let change = edit.file.as_ref().unwrap();
    assert!(change.before.is_some() && change.after.is_some() && change.before != change.after);
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("parts.next()"),
        "a written file's content was kept"
    );
    assert!(!whole.contains("line.split"), "an edit's strings were kept");
}

#[test]
fn what_the_client_added_is_not_a_turn() {
    let (session, _) = read(&std::fs::read(session_path()).unwrap());
    let whole = serde_json::to_string(&session).unwrap();
    assert!(
        !whole.contains("local-command-caveat"),
        "an isMeta event was read as a turn"
    );
    assert!(
        !whole.contains("overnight harmonics job"),
        "an isMeta event was read as a turn"
    );
    assert!(
        !whole.contains("being continued from a previous conversation"),
        "a compaction summary was read as a turn"
    );
    assert!(
        !whole.contains("this is a repeat"),
        "an api-request-blob was read as a turn"
    );
    assert_eq!(whole.matches("no, that's wrong").count(), 1);
}

#[test]
fn the_planted_credentials_never_come_out() {
    let (session, report) = read(&std::fs::read(session_path()).unwrap());
    let whole = serde_json::to_string(&session).unwrap();
    for secret in PLANTED {
        assert!(!whole.contains(secret), "a planted credential survived");
        assert!(
            !whole.contains(&secret[8..24]),
            "part of a planted credential survived"
        );
    }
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
        session.turns[3].tool_calls[0]
            .output_excerpt
            .as_str()
            .contains("GITHUB_TOKEN=[redacted:")
    );
}

#[test]
fn a_half_written_last_line_costs_that_line_only() {
    let whole = std::fs::read(session_path()).unwrap();
    let mut torn = whole.clone();
    torn.extend_from_slice(
        b"{\"type\":\"user\",\"sessionId\":\"dba0082e-c68e-42d4-afa9-26dcc91fb9b0\",\"mess",
    );
    let input = |settled| Input {
        name: "s.jsonl",
        bytes: &torn,
        offset: 0,
        head: &torn,
        settled,
    };
    // Still being written: everything before the torn line is read, and the
    // next read starts at it.
    let live = ClaudeCode.parse(&input(false)).unwrap();
    assert_eq!(live.consumed as usize, whole.len());
    assert_eq!(live.skipped, 0);
    assert_eq!(live.sessions[0].turns.len(), 11);
    // Finished with: the torn line is a line that can't be read, and that is all.
    let done = ClaudeCode.parse(&input(true)).unwrap();
    assert_eq!(done.consumed as usize, torn.len());
    assert_eq!(done.skipped, 1);
    assert_eq!(done.sessions[0].turns.len(), 11);
}

/// The byte offset just after the first line containing `needle`.
fn after_line_with(bytes: &[u8], needle: &str) -> usize {
    let text = std::str::from_utf8(bytes).unwrap();
    let at = text.find(needle).unwrap();
    at + text[at..].find('\n').unwrap() + 1
}

#[test]
fn a_log_still_being_written_is_carried_on_from_a_safe_point() {
    let whole = std::fs::read(session_path()).unwrap();
    let gate = gate();
    let (complete, _) = read(&whole);

    // Stop in the middle of an exchange: the failing command has been issued
    // and its result hasn't arrived.
    let cut = after_line_with(&whole, "\"description\":\"Run the parser tests\"");
    let first = ClaudeCode
        .parse(&Input {
            name: "s.jsonl",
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
    let (first_part, _) = scrub(first_session, &gate, 0, None);

    // Later: the rest, from where the first read stopped, and only that.
    let rest = ClaudeCode
        .parse(&Input {
            name: "s.jsonl",
            bytes: &whole[consumed..],
            offset: consumed as u64,
            head: &whole[..4096.min(whole.len())],
            settled: true,
        })
        .unwrap();
    assert_eq!(consumed + rest.consumed as usize, whole.len());
    let next_index = first_part.turns.len() as u32;
    let (second_part, _) = scrub(
        rest.sessions.into_iter().next().unwrap(),
        &gate,
        next_index,
        None,
    );
    assert_eq!(second_part.id, complete.id);

    // Read in two goes or one, the turns are the same turns.
    let mut joined = first_part.turns;
    joined.extend(second_part.turns);
    assert_eq!(joined, complete.turns);
}

#[test]
fn every_cut_point_gives_the_same_turns_in_the_end() {
    let whole = std::fs::read(session_path()).unwrap();
    let gate = gate();
    let (complete, _) = read(&whole);
    let line_ends: Vec<usize> = whole
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    for &cut in &line_ends {
        let first = ClaudeCode
            .parse(&Input {
                name: "s.jsonl",
                bytes: &whole[..cut],
                offset: 0,
                head: &whole[..cut],
                settled: false,
            })
            .unwrap();
        let consumed = first.consumed as usize;
        assert!(consumed <= cut);
        let mut turns = Vec::new();
        for raw in first.sessions {
            turns.extend(scrub(raw, &gate, 0, None).0.turns);
        }
        let rest = ClaudeCode
            .parse(&Input {
                name: "s.jsonl",
                bytes: &whole[consumed..],
                offset: consumed as u64,
                head: &whole,
                settled: true,
            })
            .unwrap();
        for raw in rest.sessions {
            let next = turns.len() as u32;
            turns.extend(scrub(raw, &gate, next, None).0.turns);
        }
        assert!(
            turns == complete.turns,
            "cutting at byte {cut} changed what was read"
        );
    }
}

#[test]
fn a_subagents_log_is_a_session_of_its_own() {
    let path = fixtures().join(format!(
        "projects/-home-dev-projects-tide-tables/{SESSION_ID}/subagents/agent-a1b2c3d4e5f60718.jsonl"
    ));
    let (session, _) = read(&std::fs::read(path).unwrap());
    assert_eq!(
        session.id.as_str(),
        format!("{SESSION_ID}/agent-a1b2c3d4e5f60718")
    );
    assert_eq!(session.models[0].as_str(), "claude-haiku-5-5");
    assert_eq!(session.turns.len(), 3);
    assert_eq!(session.turns[1].tool_calls[0].kind, ToolKind::Search);
    assert_eq!(session.turns[1].tool_calls[0].status, ToolStatus::Ok);
}

#[test]
fn the_format_is_recognised_from_its_content() {
    let bytes = std::fs::read(session_path()).unwrap();
    // The name says nothing: an upload is called whatever the person called it.
    let found = detect(&Input::whole("export (3).jsonl", &bytes)).expect("recognised");
    assert_eq!(found.client(), Client::ClaudeCode);
    assert!(found.append_only());
    for other in [
        &b"{\"type\":\"session_meta\",\"payload\":{}}\n"[..],
        b"not json at all\n",
        b"",
        b"[1,2,3]\n",
    ] {
        assert!(detect(&Input::whole("x.jsonl", other)).is_none());
    }
}

#[test]
fn a_file_that_is_nothing_like_it_is_refused_without_quoting_it() {
    let secret = PLANTED[1];
    let error = ClaudeCode
        .parse(&Input::whole(
            "x.jsonl",
            format!("token {secret}\nmore\n").as_bytes(),
        ))
        .unwrap_err();
    assert!(!error.to_string().contains(secret));
    assert!(!format!("{error:?}").contains(secret));
}

#[test]
fn sessions_are_found_where_claude_code_keeps_them() {
    let env = Env::new(
        "/nowhere",
        &[("CLAUDE_CONFIG_DIR", fixtures().to_str().unwrap())],
    );
    let roots = ClaudeCode.roots(&env);
    assert_eq!(roots, [fixtures().join("projects")]);
    let files = ClaudeCode.files(&roots[0]);
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            f.strip_prefix(&roots[0])
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    // A fixed order: a session's subagents, then the session.
    assert_eq!(
        names,
        [
            format!(
                "-home-dev-projects-tide-tables/{SESSION_ID}/subagents/agent-a1b2c3d4e5f60718.jsonl"
            ),
            format!("-home-dev-projects-tide-tables/{SESSION_ID}.jsonl"),
        ]
    );
    // Without the variable it is under the home folder.
    assert_eq!(
        ClaudeCode.roots(&Env::new("/home/dev", &[])),
        [PathBuf::from("/home/dev/.claude/projects")]
    );
}
