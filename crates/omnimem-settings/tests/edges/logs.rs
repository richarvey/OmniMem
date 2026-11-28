//! `/logs`: forms that arrive torn or name nothing the page knows, the caps
//! on rules and secrets, a gate that can't be built, and a session held for
//! a person to look at.

use std::sync::Arc;

use omnimem_engine::{Engine, EngineConfig};
use omnimem_settings::Panel;
use omnimem_store::ScrubRuleKind;

use crate::support::{
    engine_with, get, is_starting, multipart, panel, post, said, text, torn_upload, upload,
};

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";

/// The Claude Code session the adapter's own tests read.
fn fixture() -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../omnimem-transcripts/tests/fixtures/claude-code/projects/-home-dev-projects-tide-tables")
            .join(format!("{SESSION_ID}.jsonl")),
    )
    .unwrap()
}

/// A panel that reads nothing from this machine's own folders: no client is
/// in `DAYDREAM_SOURCES`, so only what a test uploads is ever read.
fn panel_reading_no_folders(min_sessions: u32) -> (Panel, Arc<Engine>) {
    let engine = engine_with(EngineConfig {
        daydream_sources: Some(Vec::new()),
        daydream_min_sessions: min_sessions,
        ..EngineConfig::default()
    });
    let panel = Panel::new();
    panel.set_engine(engine.clone());
    (panel, engine)
}

/// A rule file whose one regex doesn't compile.
const BROKEN_RULES: &str = "[[rules]]\nid = \"broken\"\nregex = '''('''";

/// A made-up session of three messages, each pasting a private key block:
/// enough dropped segments for the gate to hold the session. The marker is
/// in pieces so the repository's own secret scan passes this file.
fn session_pasting_keys() -> Vec<u8> {
    let block = [
        concat!("-----BEGIN RSA PRIV", "ATE KEY-----"),
        "bWFkZSB1cCwgbmV2ZXIgYSBrZXk=",
        concat!("-----END RSA PRIV", "ATE KEY-----"),
    ]
    .join("\n");
    let mut out = Vec::new();
    for n in 0..3 {
        let line = serde_json::json!({
            "type": "user",
            "sessionId": "0f0e0d0c-0b0a-4000-8000-000000000001",
            "uuid": format!("0f0e0d0c-0b0a-4000-8000-00000000010{n}"),
            "timestamp": format!("2026-11-18T10:00:0{n}.000Z"),
            "cwd": "/home/dev/projects/tide-tables",
            "isSidechain": false,
            "message": {"role": "user", "content": format!("Here is the deploy key again:\n{block}")},
        });
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

/// Post the rules form and give back what the page will say.
async fn rules(panel: &Panel, form: &str) -> String {
    said(&post(panel, "/logs/rules", form).await)
}

/// Register a typed secret and give back what the page will say.
async fn register(panel: &Panel, label: &str, value: &str) -> String {
    let fields = [("label", label), ("value", value)];
    said(&upload(panel, "/logs/secrets", &fields, None).await)
}

#[tokio::test]
async fn every_logs_route_waits_for_the_engine() {
    let panel = Panel::new();
    for uri in ["/logs", "/logs/gate.json"] {
        assert!(is_starting(&get(&panel, uri).await), "GET {uri}");
    }
    for uri in [
        "/logs/import",
        "/logs/daydream",
        "/logs/source",
        "/logs/after",
        "/logs/session",
        "/logs/rules",
        "/logs/rules/test",
    ] {
        assert!(
            is_starting(&post(&panel, uri, "client=claude-code&id=1").await),
            "POST {uri}"
        );
    }
    for uri in ["/logs/upload", "/logs/secrets"] {
        let sent = upload(&panel, uri, &[("label", "x")], None).await;
        assert!(is_starting(&sent), "POST {uri}");
    }
}

#[tokio::test]
async fn a_form_that_arrives_torn_is_refused_on_the_tab_it_came_from() {
    let (panel, engine) = panel();
    let upload_torn = multipart(&panel, "/logs/upload", torn_upload()).await;
    assert!(
        said(&upload_torn).starts_with("The upload didn't arrive whole"),
        "{}",
        said(&upload_torn)
    );
    assert!(
        upload_torn.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=upload&error="),
    );
    let secret_torn = multipart(&panel, "/logs/secrets", torn_upload()).await;
    assert!(
        secret_torn.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=rules&error=The%20upload"),
    );
    // A text field cut short is the form's failure, said as such.
    let field_torn = multipart(
        &panel,
        "/logs/secrets",
        b"--XBOUNDARY\r\nContent-Disposition: form-data; name=\"label\"\r\n\r\nhalf a lab".to_vec(),
    )
    .await;
    assert!(
        said(&field_torn).starts_with("The form didn't arrive whole"),
        "{}",
        said(&field_torn)
    );
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
    assert!(engine.store().scrub_fingerprints().unwrap().is_empty());
}

#[tokio::test]
async fn an_upload_can_say_whose_log_it_is_and_which_project() {
    let (panel, engine) = panel();
    let done = upload(
        &panel,
        "/logs/upload",
        &[("client", "claude-code"), ("project", " tide-tables ")],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert!(
        said(&done).starts_with("Read 1 session and "),
        "{}",
        said(&done)
    );
    assert!(
        done.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=history&message="),
    );
    let session = engine
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(session.project, "tide-tables");

    // Read as another client's, the same file is refused without a word of it.
    let (panel, engine) = crate::support::panel();
    let wrong = upload(
        &panel,
        "/logs/upload",
        &[("client", "codex")],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    let reason = said(&wrong);
    assert!(
        wrong.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=upload&error="),
        "{reason}"
    );
    assert!(!reason.contains("station file"), "{reason}");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn reading_with_no_client_allowed_reads_nothing_and_says_so() {
    let (panel, engine) = panel_reading_no_folders(2);

    // Every client's logs: none is allowed, so none is opened.
    let all = said(&post(&panel, "/logs/import", "").await);
    assert_eq!(all, "Read 0 sessions and 0 turns");
    // A chat client keeps no files to read.
    let chat = post(&panel, "/logs/import", "client=claude-ai").await;
    assert!(
        said(&chat).contains("doesn't read claude.ai's files"),
        "{}",
        said(&chat)
    );
    assert!(
        chat.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=sources&error="),
    );

    let nothing = said(&post(&panel, "/logs/daydream", "").await);
    assert_eq!(
        nothing,
        "Read 0 sessions and 0 turns. Nothing new to suggest"
    );
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn a_daydream_says_what_it_suggests_or_what_is_still_waiting() {
    // One session isn't enough for a suggestion by default.
    let (panel, engine) = panel_reading_no_folders(2);
    upload(
        &panel,
        "/logs/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(
        said(&post(&panel, "/logs/daydream", "").await),
        "Read 0 sessions and 0 turns. Nothing new to suggest: 2 patterns seen so far in too \
         few sessions"
    );
    assert_eq!(engine.store().count_unconfirmed().unwrap(), 0);

    // Asked to suggest from a single session, it does, as candidates.
    let (panel, engine) = panel_reading_no_folders(1);
    upload(
        &panel,
        "/logs/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(
        said(&post(&panel, "/logs/daydream", "").await),
        "Read 0 sessions and 0 turns. 2 suggestions for you to confirm or reject under \
         Unconfirmed"
    );
    assert_eq!(engine.store().count_unconfirmed().unwrap(), 2);
    let page = text(&get(&panel, "/logs").await);
    assert!(page.contains("2 suggestions waiting for you."), "{page}");
    // Asked again, there is nothing it hasn't said already.
    assert_eq!(
        said(&post(&panel, "/logs/daydream", "").await),
        "Read 0 sessions and 0 turns. Nothing new to suggest"
    );
}

#[tokio::test]
async fn a_session_that_pasted_keys_is_held_until_a_person_releases_it() {
    let (panel, engine) = panel();
    let done = upload(
        &panel,
        "/logs/upload",
        &[],
        Some(("file", "keys.jsonl", &session_pasting_keys())),
    )
    .await;
    let summary = said(&done);
    assert!(
        summary.starts_with("Read 1 session and 3 turns"),
        "{summary}"
    );
    assert!(summary.contains("The scrub gate took out "), "{summary}");
    assert!(
        summary.ends_with("1 session is held for you to look at"),
        "{summary}"
    );
    let history = text(&get(&panel, "/logs?tab=history&page=0").await);
    assert!(history.contains("held"), "{history}");
    assert!(!history.contains("PRIVATE KEY"), "{history}");

    let id = engine
        .store()
        .transcript_sessions(10, 0)
        .unwrap()
        .first()
        .map(|s| s.id)
        .unwrap();
    assert_eq!(
        said(&post(&panel, "/logs/session", &format!("id={id}&action=release")).await),
        "Released. It counts from the next daydream"
    );
    assert!(!engine.store().transcript_sessions(10, 0).unwrap()[0].quarantined);

    // What isn't a session, or is one no longer, is said.
    assert_eq!(
        said(&post(&panel, "/logs/session", "id=first&action=release").await),
        "That isn't a session"
    );
    assert_eq!(
        said(&post(&panel, "/logs/session", "id=987654&action=delete").await),
        "That session isn't there any more"
    );
    assert_eq!(engine.store().transcript_session_count().unwrap(), 1);
}

#[tokio::test]
async fn rules_and_allowlist_entries_have_caps_and_the_page_does_nothing_else() {
    let (panel, engine) = panel();
    assert_eq!(
        rules(&panel, "action=rename&id=1").await,
        "That isn't something this page does"
    );
    // Switching or deleting needs to say which.
    assert_eq!(
        rules(&panel, "action=enable").await,
        "That isn't something this page does"
    );
    let needs = "A rule file needs its rules, and a label of 100 characters at most";
    assert_eq!(
        rules(&panel, "action=add_rules&label=mine&body=").await,
        needs
    );
    assert_eq!(
        rules(
            &panel,
            &format!("action=add_rules&label={}&body=x", "l".repeat(101))
        )
        .await,
        needs
    );
    let entry = "An allowlist entry needs a value of 500 characters at most";
    assert_eq!(rules(&panel, "action=add_allow&body=++").await, entry);
    assert_eq!(
        rules(
            &panel,
            &format!("action=add_allow&body={}", "v".repeat(501))
        )
        .await,
        entry
    );
    assert_eq!(
        rules(
            &panel,
            &format!("action=add_allow&body=fine&rule={}", "r".repeat(65))
        )
        .await,
        entry
    );
    assert!(engine.store().scrub_rules().unwrap().is_empty());

    // The rule an entry is for is kept in lower case, as rule ids are.
    assert_eq!(
        rules(
            &panel,
            "action=add_allow&kind=regex&body=%5Eexample-&rule=Generic-API-Key"
        )
        .await,
        "Added to the allowlist"
    );
    let kept = engine.store().scrub_rules().unwrap();
    assert_eq!(
        (kept[0].kind, kept[0].rule.as_str(), kept[0].body.as_str()),
        (ScrubRuleKind::AllowRegex, "generic-api-key", "^example-")
    );

    // Two hundred entries is the most the gate is asked to compile.
    for n in 1..200 {
        engine
            .store()
            .scrub_rule_add(ScrubRuleKind::AllowStopword, "", &format!("stopword-{n}"))
            .unwrap();
    }
    let full = "That is as many rule files and allowlist entries as can be kept. Remove one first";
    assert_eq!(rules(&panel, "action=add_allow&body=one-more").await, full);
    assert_eq!(
        rules(&panel, "action=add_rules&label=more&body=x").await,
        full
    );
    assert_eq!(engine.store().scrub_rules().unwrap().len(), 200);
    // Removing one is still allowed, and makes room.
    let id = kept[0].id;
    assert_eq!(
        rules(&panel, &format!("action=delete&id={id}")).await,
        "Deleted"
    );
    assert_eq!(
        rules(&panel, "action=add_allow&body=one-more").await,
        "Added to the allowlist"
    );
}

#[tokio::test]
async fn an_entry_that_came_in_switched_off_is_checked_before_it_is_switched_on() {
    let (panel, engine) = panel();
    let store = engine.store();
    // As a restore leaves them: there, and off.
    let mut ids = Vec::new();
    for (kind, body) in [
        (ScrubRuleKind::Rules, BROKEN_RULES),
        (ScrubRuleKind::AllowRegex, "("),
        (ScrubRuleKind::AllowRegex, "^example-"),
        (ScrubRuleKind::AllowStopword, "hunter2"),
        (
            ScrubRuleKind::Rules,
            "[[rules]]\nid = \"house-token\"\nregex = '''omm_[a-z0-9]{12}'''",
        ),
    ] {
        let row = store.scrub_rule_add(kind, "restored", body).unwrap();
        store.scrub_rule_set_enabled(row.id, false).unwrap();
        ids.push(row.id);
    }
    for broken in &ids[..2] {
        let refused = rules(&panel, &format!("action=enable&id={broken}")).await;
        assert!(
            refused.starts_with("That can't be switched on: "),
            "{refused}"
        );
    }
    for good in &ids[2..] {
        assert_eq!(
            rules(&panel, &format!("action=enable&id={good}")).await,
            "Switched on"
        );
    }
    let enabled: Vec<bool> = store
        .scrub_rules()
        .unwrap()
        .iter()
        .map(|r| r.enabled)
        .collect();
    assert_eq!(enabled, [false, false, true, true, true]);
    assert!(engine.scrub_gate().is_ok(), "the gate still builds");

    // An id that names nothing switches nothing, and isn't an error.
    assert_eq!(
        rules(&panel, "action=enable&id=987654").await,
        "Switched on"
    );
    assert_eq!(
        rules(&panel, &format!("action=disable&id={}", ids[2])).await,
        "Switched off"
    );
}

#[tokio::test]
async fn a_gate_that_cannot_be_built_is_said_on_the_page_and_in_the_test_box() {
    let (panel, engine) = panel();
    // Enabled, as a rule file put there before this check existed would be.
    engine
        .store()
        .scrub_rule_add(ScrubRuleKind::Rules, "old", BROKEN_RULES)
        .unwrap();

    let page = text(&get(&panel, "/logs?tab=rules").await);
    assert!(page.contains("No log can be read at the moment."), "{page}");

    let tested = text(&post(&panel, "/logs/rules/test", "sample=anything+at+all").await);
    assert!(tested.contains("The rules couldn't be run: "), "{tested}");
    assert!(
        !tested.contains("anything at all"),
        "the sample isn't echoed"
    );

    let refused = upload(
        &panel,
        "/logs/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert!(
        refused.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/logs?tab=upload&error="),
    );
    assert_eq!(
        engine.store().transcript_session_count().unwrap(),
        0,
        "nothing is read with fewer rules than were asked for"
    );
}

#[tokio::test]
async fn secrets_need_a_label_a_sensible_length_and_room() {
    let (panel, engine) = panel();
    assert_eq!(
        register(&panel, "  ", "correct-horse-battery").await,
        "Give the secret a label, so you know which it is later"
    );
    assert_eq!(
        register(&panel, "short", "seven77").await,
        "A secret has to be at least 8 characters, or it would match half of everything"
    );
    assert!(
        register(&panel, "long", &"k".repeat(513))
            .await
            .starts_with("That is too long to register: 512 characters at most"),
    );
    let big = vec![b'k'; 513];
    let from_file = upload(
        &panel,
        "/logs/secrets",
        &[("label", "from a file")],
        Some(("file", "secret.txt", &big)),
    )
    .await;
    assert_eq!(said(&from_file), "That file is too large to be a secret");
    assert!(engine.store().scrub_fingerprints().unwrap().is_empty());

    // A file's bytes are the secret; a file field left empty is not one.
    let from_file = upload(
        &panel,
        "/logs/secrets",
        &[("label", "deploy token")],
        Some(("file", "token.txt", b"made-up-deploy-token-0001")),
    )
    .await;
    assert_eq!(said(&from_file), "Registered. Only its fingerprint is kept");
    let unnamed = upload(
        &panel,
        "/logs/secrets",
        &[("label", "typed"), ("value", "made-up-typed-token-0002")],
        Some(("file", "", b"")),
    )
    .await;
    assert_eq!(said(&unnamed), "Registered. Only its fingerprint is kept");
    let kept = engine.store().scrub_fingerprints().unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].label, "deploy token");

    // Sixty-four is the most that can be registered.
    for n in 2..64 {
        engine
            .store()
            .scrub_fingerprint_add(&format!("made up {n}"), &format!("made-up-secret-{n:04}"))
            .unwrap();
    }
    assert_eq!(
        register(&panel, "one too many", "made-up-secret-9999").await,
        "That is as many secrets as can be registered. Remove one first"
    );
    assert_eq!(engine.store().scrub_fingerprints().unwrap().len(), 64);
    // A delete that names nothing is still answered.
    let gone = upload(&panel, "/logs/secrets", &[("delete", "987654")], None).await;
    assert_eq!(said(&gone), "Deleted");
    assert_eq!(engine.store().scrub_fingerprints().unwrap().len(), 64);
}

#[tokio::test]
async fn a_source_or_client_the_page_does_not_know_is_refused() {
    let (panel, engine) = panel();
    let unknown = "That isn't a source OmniMem knows";
    assert_eq!(
        said(
            &post(
                &panel,
                "/logs/source",
                "client=netscape&path=%2Ftmp&enabled=1"
            )
            .await
        ),
        unknown
    );
    assert_eq!(
        said(&post(&panel, "/logs/source", "client=claude-code").await),
        unknown
    );
    assert_eq!(
        said(&post(&panel, "/logs/after", "client=netscape&on=1").await),
        "That client can't say when a session ends"
    );
    let named = upload(
        &panel,
        "/logs/upload",
        &[("client", "netscape")],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(said(&named), "That isn't a client OmniMem knows");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);

    // An unknown tab is the first one, and a page number that isn't one the first page.
    let page = get(&panel, "/logs?tab=nowhere&page=minus-one").await;
    assert_eq!(page.status(), 200, "{}", text(&page));
}
