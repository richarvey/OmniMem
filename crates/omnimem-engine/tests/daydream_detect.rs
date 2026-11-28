//! The daydream detectors over synthetic digests. `detect` is deterministic
//! over `TurnDigest`s — no clock, no randomness — so each detector is driven
//! directly with hand-built digests and no words, and a signal about a turn
//! `Words` doesn't hold comes out with an empty excerpt.

use omnimem_engine::daydream::{
    CallDigest, GUARD_HIT, Goal, RETRY_LOOP, REVERT, TOOL_ERROR, TurnDigest, USER_CORRECTION,
    Words, detect,
};
use omnimem_store::{Detail, NewSignal, Store};

fn gate() -> omnimem_scrub::Scrubber {
    omnimem_engine::scrub_gate(&Store::open_in_memory().unwrap()).unwrap()
}

fn call(name: &str, kind: &str, input: &str, status: &str) -> CallDigest {
    CallDigest {
        name: name.to_owned(),
        kind: kind.to_owned(),
        input: input.to_owned(),
        status: status.to_owned(),
        exit_code: None,
        error_class: None,
        failure: None,
        goal: None,
        path: None,
        before: None,
        after: None,
        restores: false,
        quiet: false,
    }
}

fn turn(index: u32, calls: Vec<CallDigest>) -> TurnDigest {
    TurnDigest {
        index,
        role: "assistant".to_owned(),
        ts: None,
        correction: None,
        thanks: false,
        calls,
    }
}

fn found(signals: &[NewSignal]) -> Vec<(&'static str, u32, String)> {
    signals
        .iter()
        .map(|s| (s.detector, s.turn_index, s.signal_key.clone()))
        .collect()
}

#[test]
fn failures_are_guard_hits_tool_errors_or_ignored() {
    let gate = gate();
    let mut guard = call("Bash", "shell", "h1", "error");
    guard.error_class = Some("omnimem_guard".to_owned());
    guard.failure = Some("denied".to_owned());
    let mut plain = call("Bash", "shell", "h2", "error");
    plain.failure = Some("boom".to_owned());
    let mut classified = call("Bash", "shell", "h3", "error");
    classified.error_class = Some("test_failure".to_owned());
    classified.failure = Some("assert failed".to_owned());
    let mut declined = call("Bash", "shell", "h4", "error");
    declined.error_class = Some("declined".to_owned());
    declined.failure = Some("no".to_owned());
    let mut passed = call("Read", "read", "h5", "ok");
    passed.failure = Some("unused".to_owned()); // status ok: not a failure

    // A later turn that works, so the failures are not "the session ended on
    // them" and no abandoned signal joins the list.
    let signals = detect(
        &[
            turn(1, vec![guard, plain, classified, declined, passed]),
            turn(9, vec![call("Read", "read", "h9", "ok")]),
        ],
        &Words::default(),
        &gate,
    );
    assert_eq!(
        found(&signals),
        vec![
            (GUARD_HIT, 1, "guard_hit:denied".to_owned()),
            (TOOL_ERROR, 1, "tool_error:shell:other:boom".to_owned()),
            (
                TOOL_ERROR,
                1,
                "tool_error:shell:test_failure:assert failed".to_owned()
            ),
        ],
        "the guard's refusal and a decline are not tool errors: {signals:?}"
    );
    assert_eq!(
        signals[1].error_class, "",
        "an unclassified failure has no class name"
    );
    assert_eq!(signals[2].error_class, "test_failure");

    assert!(detect(&[], &Words::default(), &gate).is_empty());
}

#[test]
fn the_same_call_failing_again_is_a_retry_loop() {
    let gate = gate();
    let failing = || {
        let mut c = call("Bash", "shell", "cargo test", "error");
        c.failure = Some("fail".to_owned());
        c
    };
    let digests = vec![
        turn(1, vec![failing()]),
        turn(2, vec![failing()]),
        turn(3, vec![failing()]),
    ];
    let signals = detect(&digests, &Words::default(), &gate);
    let retry = signals.iter().find(|s| s.detector == RETRY_LOOP).unwrap();
    assert_eq!(retry.turn_index, 3, "the last of the window: {signals:?}");
    assert_eq!(retry.signal_key, "retry_loop:shell:cargo test");
    assert_eq!(retry.detail.get("times"), Some(&Detail::Number(3)));
}

#[test]
fn a_ci_check_among_the_uses_is_asking_how_the_run_went_not_a_retry() {
    let gate = gate();
    let failed_run = || {
        let mut c = call("gh", "mcp", "run 7", "error");
        c.failure = Some("ci failed".to_owned());
        c
    };
    let mut watch = call("gh", "mcp", "run 7", "ok");
    watch.goal = Some(Goal::Ci);
    let digests = vec![
        turn(1, vec![failed_run()]),
        turn(2, vec![failed_run()]),
        turn(3, vec![failed_run()]),
        turn(4, vec![watch]),
    ];
    let signals = detect(&digests, &Words::default(), &gate);
    assert!(
        signals.iter().all(|s| s.detector != RETRY_LOOP),
        "a CI goal in the uses means polling, not retrying: {signals:?}"
    );
}

#[test]
fn a_correction_is_a_signal_keyed_by_what_was_said() {
    let gate = gate();
    let mut t = turn(2, vec![]);
    t.correction = Some("abc123".to_owned());
    let signals = detect(&[t], &Words::default(), &gate);
    assert_eq!(
        found(&signals),
        vec![(USER_CORRECTION, 2, "user_correction:abc123".to_owned())]
    );
    assert!(
        signals[0].excerpt.is_empty(),
        "no words for the turn, so no excerpt"
    );
}

#[test]
fn restoring_files_after_a_change_is_a_vcs_revert() {
    let gate = gate();
    let mut edit = call("Edit", "edit", "p", "ok");
    edit.path = Some("src/lib.rs".to_owned());
    edit.after = Some("aaa".to_owned());
    let mut restore = call("Bash", "shell", "git checkout -- .", "ok");
    restore.restores = true;

    let signals = detect(
        &[turn(1, vec![edit]), turn(2, vec![restore])],
        &Words::default(),
        &gate,
    );
    assert_eq!(
        found(&signals),
        vec![(REVERT, 2, "revert:vcs".to_owned())],
        "{signals:?}"
    );
}

#[test]
fn writing_a_file_back_to_an_earlier_state_is_a_revert_of_that_path() {
    let gate = gate();
    let edit = |before: Option<&str>, after: &str| {
        let mut c = call("Edit", "edit", "p", "ok");
        c.path = Some("src/lib.rs".to_owned());
        c.before = before.map(str::to_owned);
        c.after = Some(after.to_owned());
        c
    };
    let digests = vec![
        turn(1, vec![edit(None, "aaa")]),
        turn(2, vec![edit(Some("aaa"), "bbb")]),
        turn(3, vec![edit(Some("bbb"), "aaa")]),
    ];
    let signals = detect(&digests, &Words::default(), &gate);
    let reverts: Vec<&NewSignal> = signals.iter().filter(|s| s.detector == REVERT).collect();
    assert_eq!(reverts.len(), 1, "{signals:?}");
    assert_eq!(reverts[0].turn_index, 3);
    assert_eq!(reverts[0].signal_key, "revert:src/lib.rs");
}
