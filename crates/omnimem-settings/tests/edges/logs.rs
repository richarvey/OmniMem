//! `/daydream`: forms that arrive torn or name nothing the page knows, the caps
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
    said(&post(panel, "/daydream/rules", form).await)
}

/// Register a typed secret and give back what the page will say.
async fn register(panel: &Panel, label: &str, value: &str) -> String {
    let fields = [("label", label), ("value", value)];
    said(&upload(panel, "/daydream/secrets", &fields, None).await)
}

#[tokio::test]
async fn every_logs_route_waits_for_the_engine() {
    let panel = Panel::new();
    for uri in ["/daydream", "/daydream/gate.json"] {
        assert!(is_starting(&get(&panel, uri).await), "GET {uri}");
    }
    for uri in [
        "/daydream/import",
        "/daydream/now",
        "/daydream/source",
        "/daydream/after",
        "/daydream/session",
        "/daydream/rules",
        "/daydream/rules/test",
    ] {
        assert!(
            is_starting(&post(&panel, uri, "client=claude-code&id=1").await),
            "POST {uri}"
        );
    }
    for uri in ["/daydream/upload", "/daydream/secrets"] {
        let sent = upload(&panel, uri, &[("label", "x")], None).await;
        assert!(is_starting(&sent), "POST {uri}");
    }
}

#[tokio::test]
async fn a_form_that_arrives_torn_is_refused_on_the_tab_it_came_from() {
    let (panel, engine) = panel();
    let upload_torn = multipart(&panel, "/daydream/upload", torn_upload()).await;
    assert!(
        said(&upload_torn).starts_with("The upload didn't arrive whole"),
        "{}",
        said(&upload_torn)
    );
    assert!(
        upload_torn.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/daydream?tab=upload&error="),
    );
    let secret_torn = multipart(&panel, "/daydream/secrets", torn_upload()).await;
    assert!(
        secret_torn.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/daydream?tab=rules&error=The%20upload"),
    );
    // A text field cut short is the form's failure, said as such.
    let field_torn = multipart(
        &panel,
        "/daydream/secrets",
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
        "/daydream/upload",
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
            .starts_with("/daydream?tab=sessions&message="),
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
        "/daydream/upload",
        &[("client", "codex")],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    let reason = said(&wrong);
    assert!(
        wrong.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/daydream?tab=upload&error="),
        "{reason}"
    );
    assert!(!reason.contains("station file"), "{reason}");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn reading_with_no_client_allowed_reads_nothing_and_says_so() {
    let (panel, engine) = panel_reading_no_folders(2);

    // Every client's logs: none is allowed, so none is opened.
    let all = said(&post(&panel, "/daydream/import", "").await);
    assert_eq!(all, "Read 0 sessions and 0 turns");
    // A chat client keeps no files to read.
    let chat = post(&panel, "/daydream/import", "client=claude-ai").await;
    assert!(
        said(&chat).contains("doesn't read claude.ai's files"),
        "{}",
        said(&chat)
    );
    assert!(
        chat.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/daydream?tab=sources&error="),
    );

    let nothing = said(&post(&panel, "/daydream/now", "").await);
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
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(
        said(&post(&panel, "/daydream/now", "").await),
        "Read 0 sessions and 0 turns. Nothing new to suggest: 2 patterns seen so far in too \
         few sessions"
    );
    assert_eq!(engine.store().count_unconfirmed().unwrap(), 0);

    // Asked to suggest from a single session, it does, as candidates.
    let (panel, engine) = panel_reading_no_folders(1);
    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(
        said(&post(&panel, "/daydream/now", "").await),
        "Read 0 sessions and 0 turns. 2 suggestions for you to confirm or reject under \
         Unconfirmed"
    );
    assert_eq!(engine.store().count_unconfirmed().unwrap(), 2);
    let page = text(&get(&panel, "/daydream").await);
    assert!(page.contains("2 waiting for you"), "{page}");
    // Asked again, there is nothing it hasn't said already.
    assert_eq!(
        said(&post(&panel, "/daydream/now", "").await),
        "Read 0 sessions and 0 turns. Nothing new to suggest"
    );
}

/// The overview counts what has been read and found, and every count is a
/// link to the things it counts. Nothing on it is a session's words.
#[tokio::test]
async fn the_overview_counts_and_each_count_leads_to_what_it_counts() {
    let (panel, engine) = panel_reading_no_folders(1);
    // Before anything is read, it says how to give it something.
    let empty = text(&get(&panel, "/daydream").await);
    assert!(empty.contains("Nothing has been read yet"), "{empty}");
    assert!(empty.contains(r#"href="/admin/daydream?tab=upload""#));

    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    post(&panel, "/daydream/now", "").await;
    let page = text(&get(&panel, "/daydream").await);
    for link in [
        r#"href="/admin/daydream?tab=sessions""#,
        r#"href="/admin/daydream?tab=sessions&amp;found=1""#,
        r#"href="/admin/memories?origin=daydream""#,
        r#"href="/admin/unconfirmed""#,
        r#"href="/admin/daydream?tab=sessions&amp;client=claude-code""#,
        r#"href="/admin/daydream?tab=sessions&amp;project=tide-tables""#,
        r#"href="/admin/daydream?tab=rules""#,
    ] {
        assert!(page.contains(link), "no {link} in {page}");
    }
    for said in [
        "session read",
        "Sessions by week",
        "What it noticed",
        "Why calls failed",
        "Failed calls",
        "Claude Code",
    ] {
        assert!(page.contains(said), "no {said} in {page}");
    }
    // The fixture's planted key, and the sentence it sits in, never reach it.
    assert!(!page.contains("sk_live_"), "{page}");
    assert!(!page.contains("station file parser"), "{page}");
    // The chart has its figures as a table too.
    assert!(page.contains("<summary>Show data</summary>"), "{page}");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 1);
}

/// A session has a page of its own: where it came from, what the gate took
/// out by rule, what was noticed at which turn, and the suggestions it
/// counted towards, which lead to the memory and back again.
#[tokio::test]
async fn a_session_has_a_page_that_leads_to_its_suggestions_and_back() {
    let (panel, engine) = panel_reading_no_folders(1);
    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    post(&panel, "/daydream/now", "").await;
    let id = engine.store().transcript_sessions(10, 0).unwrap()[0].id;

    // The list's row is a link to it.
    let list = text(&get(&panel, "/daydream?tab=sessions").await);
    assert!(
        list.contains(&format!(
            r#"class="row-link" href="/admin/daydream/session/{id}?back="#
        )),
        "{list}"
    );

    let page = text(&get(&panel, &format!("/daydream/session/{id}")).await);
    for said in [
        "Claude Code",
        "tide-tables",
        "Turn by turn",
        "What was noticed",
        "What the gate took out",
        "Suggestions it counted towards",
        "Uploaded",
        SESSION_ID,
    ] {
        assert!(page.contains(said), "no {said} in {page}");
    }
    assert!(!page.contains("sk_live_"), "{page}");
    // No turn's words: the person's request in the fixture isn't on the page.
    assert!(!page.contains("Fix the station file parser"), "{page}");

    // Its suggestions are links to memories, and each memory links back.
    let suggested = engine.daydream_suggested().unwrap();
    assert_eq!(suggested.len(), 2);
    for suggestion in &suggested {
        assert_eq!(suggestion.standing, "waiting");
        assert!(
            page.contains(&format!("/admin/memory/{}?back=", suggestion.key)),
            "{page}"
        );
        let memory = text(&get(&panel, &format!("/memory/{}", suggestion.key)).await);
        assert!(memory.contains("Where daydream saw this"), "{memory}");
        assert!(
            memory.contains(&format!("/admin/daydream/session/{id}?back=")),
            "{memory}"
        );
    }
    // A memory nobody daydreamed says nothing of sessions.
    let other = engine
        .remember("Ports are named in lower case", &Default::default())
        .unwrap();
    let key = other["key"].as_str().unwrap();
    assert!(!text(&get(&panel, &format!("/memory/{key}")).await).contains("Where daydream saw"));

    // A session that isn't there is a 404 with a way back, not an error.
    for missing in ["/daydream/session/999999", "/daydream/session/not-a-number"] {
        let gone = get(&panel, missing).await;
        assert_eq!(
            gone.status(),
            axum::http::StatusCode::NOT_FOUND,
            "{missing}"
        );
        assert!(text(&gone).contains(r#"href="/admin/daydream?tab=sessions""#));
    }

    // Deleted, the memory still names it, as a session OmniMem no longer has.
    post(
        &panel,
        "/daydream/session",
        &format!("id={id}&action=delete"),
    )
    .await;
    let memory = text(&get(&panel, &format!("/memory/{}", suggested[0].key)).await);
    assert!(
        memory.contains("a session OmniMem no longer has"),
        "{memory}"
    );
}

/// The sessions list narrows by client, project, what was found and what is
/// held, and says when nothing matches.
#[tokio::test]
async fn the_sessions_list_filters_and_says_when_nothing_matches() {
    let (panel, _engine) = panel_reading_no_folders(2);
    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "keys.jsonl", &session_pasting_keys())),
    )
    .await;
    let rows = |html: &str| html.matches(r#"class="row-link""#).count();
    assert_eq!(rows(&text(&get(&panel, "/daydream?tab=sessions").await)), 2);
    let held = text(&get(&panel, "/daydream?tab=sessions&held=1").await);
    assert_eq!(rows(&held), 1);
    assert!(held.contains("1 session of 2"), "{held}");
    // The pager and the way back keep the filter.
    assert!(held.contains("held%3D1"), "{held}");
    assert_eq!(
        rows(&text(&get(&panel, "/daydream?tab=sessions&found=1").await)),
        1
    );
    assert_eq!(
        rows(&text(
            &get(
                &panel,
                "/daydream?tab=sessions&client=claude-code&project=tide-tables"
            )
            .await
        )),
        2
    );
    let none = text(&get(&panel, "/daydream?tab=sessions&client=codex").await);
    assert_eq!(rows(&none), 0);
    assert!(none.contains("No session matches."), "{none}");
    // The overview and the menu say a session is waiting to be looked at.
    let overview = text(&get(&panel, "/daydream").await);
    assert!(overview.contains("1 session is held."), "{overview}");
    let counts = text(&get(&panel, "/nav-counts").await);
    assert!(
        counts.contains(r#"id="nav-count-daydream" hx-swap-oob="true"><span class="nav-count" title="1 session held for you to look at">1</span>"#),
        "{counts}"
    );
}

/// The page was `/logs` until 7.2.0-rc2: an old link or bookmark lands on
/// the tab it meant.
#[tokio::test]
async fn the_old_logs_address_leads_to_the_tab_it_meant() {
    let (panel, _engine) = panel();
    for (old, new) in [
        ("/logs", "/daydream?tab=sources"),
        ("/logs?tab=history", "/daydream?tab=sessions"),
        ("/logs?tab=rules", "/daydream?tab=rules"),
        ("/logs?tab=upload", "/daydream?tab=upload"),
        ("/logs?tab=elsewhere", "/daydream?tab=sources"),
    ] {
        let moved = get(&panel, old).await;
        assert_eq!(moved.headers()["x-omnimem-redirect"], new, "{old}");
    }
}

#[tokio::test]
async fn a_session_that_pasted_keys_is_held_until_a_person_releases_it() {
    let (panel, engine) = panel();
    let done = upload(
        &panel,
        "/daydream/upload",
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
    let history = text(&get(&panel, "/daydream?tab=sessions&page=0").await);
    assert!(history.contains("held"), "{history}");
    assert!(!history.contains("PRIVATE KEY"), "{history}");

    let id = engine
        .store()
        .transcript_sessions(10, 0)
        .unwrap()
        .first()
        .map(|s| s.id)
        .unwrap();
    // Its own page says why it is held, and nothing is looked for in it yet.
    let held = text(&get(&panel, &format!("/daydream/session/{id}")).await);
    assert!(held.contains("This session is held."), "{held}");
    assert!(held.contains("A held session isn't looked at until you release it."));
    assert!(!held.contains("PRIVATE KEY"), "{held}");
    assert_eq!(
        said(
            &post(
                &panel,
                "/daydream/session",
                &format!("id={id}&action=release")
            )
            .await
        ),
        "Released. It counts from the next daydream"
    );
    assert!(!engine.store().transcript_sessions(10, 0).unwrap()[0].quarantined);

    // What isn't a session, or is one no longer, is said.
    assert_eq!(
        said(&post(&panel, "/daydream/session", "id=first&action=release").await),
        "That isn't a session"
    );
    assert_eq!(
        said(&post(&panel, "/daydream/session", "id=987654&action=delete").await),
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

    let page = text(&get(&panel, "/daydream?tab=rules").await);
    assert!(page.contains("No log can be read at the moment."), "{page}");

    let tested = text(&post(&panel, "/daydream/rules/test", "sample=anything+at+all").await);
    assert!(tested.contains("The rules couldn't be run: "), "{tested}");
    assert!(
        !tested.contains("anything at all"),
        "the sample isn't echoed"
    );

    let refused = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert!(
        refused.headers()["x-omnimem-redirect"]
            .to_str()
            .unwrap()
            .starts_with("/daydream?tab=upload&error="),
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
        "/daydream/secrets",
        &[("label", "from a file")],
        Some(("file", "secret.txt", &big)),
    )
    .await;
    assert_eq!(said(&from_file), "That file is too large to be a secret");
    assert!(engine.store().scrub_fingerprints().unwrap().is_empty());

    // A file's bytes are the secret; a file field left empty is not one.
    let from_file = upload(
        &panel,
        "/daydream/secrets",
        &[("label", "deploy token")],
        Some(("file", "token.txt", b"made-up-deploy-token-0001")),
    )
    .await;
    assert_eq!(said(&from_file), "Registered. Only its fingerprint is kept");
    let unnamed = upload(
        &panel,
        "/daydream/secrets",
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
    let gone = upload(&panel, "/daydream/secrets", &[("delete", "987654")], None).await;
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
                "/daydream/source",
                "client=netscape&path=%2Ftmp&enabled=1"
            )
            .await
        ),
        unknown
    );
    assert_eq!(
        said(&post(&panel, "/daydream/source", "client=claude-code").await),
        unknown
    );
    assert_eq!(
        said(&post(&panel, "/daydream/after", "client=netscape&on=1").await),
        "That client can't say when a session ends"
    );
    let named = upload(
        &panel,
        "/daydream/upload",
        &[("client", "netscape")],
        Some(("file", "session.jsonl", &fixture())),
    )
    .await;
    assert_eq!(said(&named), "That isn't a client OmniMem knows");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);

    // An unknown tab is the first one, and a page number that isn't one the first page.
    let page = get(&panel, "/daydream?tab=nowhere&page=minus-one").await;
    assert_eq!(page.status(), 200, "{}", text(&page));
}
