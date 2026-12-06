//! The Logs page through `Panel::handle`: sources, an upload read through
//! the gate, the rules and secrets a person adds, and the history.

use std::io::Write;
use std::sync::Arc;

use axum::http::{Request, Response};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{DaydreamMode, Engine, EngineConfig};
use omnimem_scrub::RawText;
use omnimem_settings::Panel;
use omnimem_store::Store;
use omnimem_transcripts::Client;

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";
/// Planted in the fixture. In pieces so the repository's own secret scan
/// passes this file; made up, never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0.0f32; VECTOR_DIM];
                v[t.len() % VECTOR_DIM] = 1.0;
                v
            })
            .collect())
    }
}

fn setup_with(config: EngineConfig) -> (Panel, Arc<Engine>) {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        config,
    ));
    let panel = Panel::new();
    panel.set_engine(engine.clone());
    (panel, engine)
}

fn setup() -> (Panel, Arc<Engine>) {
    setup_with(EngineConfig::default())
}

fn fixture() -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../omnimem-transcripts/tests/fixtures/claude-code/projects/-home-dev-projects-tide-tables")
            .join(format!("{SESSION_ID}.jsonl")),
    )
    .unwrap()
}

async fn get(panel: &Panel, uri: &str) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::get(format!("omnimem://localhost{uri}"))
                .body(Vec::new())
                .unwrap(),
        )
        .await
}

async fn post(panel: &Panel, uri: &str, form: &str) -> Response<Vec<u8>> {
    panel
        .handle(
            Request::post(format!("omnimem://localhost{uri}"))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form.as_bytes().to_vec())
                .unwrap(),
        )
        .await
}

/// A multipart form: text fields, and one file.
async fn upload(
    panel: &Panel,
    uri: &str,
    fields: &[(&str, &str)],
    file: Option<(&str, &str, &[u8])>,
) -> Response<Vec<u8>> {
    let mut body = Vec::new();
    for (name, value) in fields {
        write!(
            body,
            "--XBOUNDARY\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .unwrap();
    }
    if let Some((field, filename, data)) = file {
        write!(
            body,
            "--XBOUNDARY\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .unwrap();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--XBOUNDARY--\r\n");
    panel
        .handle(
            Request::post(format!("omnimem://localhost{uri}"))
                .header("content-type", "multipart/form-data; boundary=XBOUNDARY")
                .body(body)
                .unwrap(),
        )
        .await
}

/// The page, with the apostrophes a template escapes put back, so a policy
/// reads as the browser reads it.
fn text(response: &Response<Vec<u8>>) -> String {
    String::from_utf8_lossy(response.body()).replace("&#39;", "'")
}

fn location(response: &Response<Vec<u8>>) -> String {
    assert_eq!(response.status(), 303, "{}", text(response));
    response.headers()["x-omnimem-redirect"]
        .to_str()
        .unwrap()
        .to_owned()
}

/// A redirect's message, as the page will show it.
fn said(response: &Response<Vec<u8>>) -> String {
    let location = location(response);
    let encoded = location
        .split_once("message=")
        .or_else(|| location.split_once("error="))
        .map_or("", |(_, m)| m);
    let mut out = Vec::new();
    let bytes = encoded.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(&encoded[i + 1..i + 3], 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[tokio::test]
async fn the_page_lists_every_client_and_only_its_upload_tab_may_run_webassembly() {
    let (panel, _) = setup();
    let page = get(&panel, "/daydream?tab=sources").await;
    assert_eq!(page.status(), 200, "{}", text(&page));
    let html = text(&page);
    // Each client is named somewhere on the tab: as a card when its sessions
    // are on this machine, in a list of the others when they aren't.
    for client in ["Claude Code", "Lumo", "GitHub Copilot", "Mistral Le Chat"] {
        assert!(html.contains(client), "{client} isn't listed");
    }
    assert!(html.contains("Daydream now"));
    assert!(
        html.contains("submit_session_log"),
        "a chat client's row says what to tell its agent"
    );
    assert!(!html.contains("<script>"), "no inline script");

    // The upload tab loads the scan script and has a policy of its own, in
    // the page and on the response for the layer that writes the header.
    let upload_tab = text(&get(&panel, "/daydream?tab=upload").await);
    assert!(
        upload_tab.contains("/static/logs.js?v=") && upload_tab.contains("/static/scrub.wasm?v=")
    );
    assert!(upload_tab.contains("aria-live=\"polite\""));
    assert!(
        upload_tab.contains("script-src 'self' 'wasm-unsafe-eval';"),
        "the upload tab allows WebAssembly"
    );
    // No other tab does, and no other page.
    for other in [
        "/daydream",
        "/daydream?tab=sources",
        "/daydream?tab=rules",
        "/backups",
    ] {
        let other = text(&get(&panel, other).await);
        assert!(other.contains("script-src 'self';") && !other.contains("wasm-unsafe-eval"));
        assert!(!other.contains("/static/logs.js"));
        // A browser logs an error for a frame-ancestors it finds in a meta.
        assert!(!other.contains("frame-ancestors"));
    }
    // And the gate itself is served, as WebAssembly.
    let wasm = get(&panel, "/static/scrub.wasm").await;
    assert_eq!(wasm.status(), 200);
    assert_eq!(wasm.headers()["content-type"], "application/wasm");
    assert_eq!(&wasm.body()[..4], b"\0asm");
}

#[tokio::test]
async fn an_upload_is_read_through_the_gate_and_shows_in_the_history() {
    let (panel, engine) = setup();
    let done = upload(
        &panel,
        "/daydream/upload",
        &[("client", "auto"), ("project", "harmonics")],
        Some(("file", "my session.jsonl", &fixture())),
    )
    .await;
    let message = said(&done);
    assert!(
        location(&done).starts_with("/daydream?tab=sessions&message="),
        "{}",
        location(&done)
    );
    assert!(message.contains("Read 1 session and 11 turns"), "{message}");
    assert!(message.contains("The scrub gate took out 2"), "{message}");

    let session = engine
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        (session.origin, session.project.as_str()),
        (omnimem_store::Origin::Upload, "harmonics")
    );
    assert_eq!(engine.store().daydream_signal_count().unwrap(), 3);

    let history = text(&get(&panel, "/daydream?tab=sessions").await);
    assert!(
        history.contains("harmonics")
            && history.contains("upload")
            && history.contains("3 signals"),
        "{history}"
    );
    for secret in PLANTED {
        assert!(!history.contains(secret) && !message.contains(secret));
    }
    let dump = engine.store().dump().unwrap();
    let all = format!(
        "{}{}",
        serde_json::to_string(&dump.data).unwrap(),
        serde_json::to_string(&dump.daydream).unwrap()
    );
    for secret in PLANTED {
        assert!(
            !all.contains(secret),
            "an uploaded credential reached the store"
        );
    }

    // The same file again changes nothing.
    let again = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "again.jsonl", &fixture())),
    )
    .await;
    assert!(said(&again).starts_with("Nothing new"), "{}", said(&again));
}

#[tokio::test]
async fn uploads_that_are_not_logs_are_refused_cleanly() {
    let (panel, engine) = setup();
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("notes.pdf", b"%PDF-1.7".to_vec(), "isn't a kind of file"),
        (
            "photo.jsonl",
            vec![0xff, 0xd8, 0xff, 0xe0, 0, 16, b'J', b'F', b'I', b'F'],
            "isn't a session log",
        ),
        (
            "words.jsonl",
            b"just some words\n".to_vec(),
            "isn't a session log",
        ),
        (
            "empty.zip",
            zip_of(&[("readme.md", b"hello")]),
            "no session log in that zip",
        ),
        (
            "broken.zip",
            b"PK\x03\x04 and then nothing a zip has".to_vec(),
            "zip can't be read",
        ),
    ];
    for (name, data, expected) in cases {
        let refused = upload(&panel, "/daydream/upload", &[], Some(("file", name, &data))).await;
        assert!(
            location(&refused).starts_with("/daydream?tab=upload&error="),
            "{name}: {}",
            location(&refused)
        );
        assert!(
            said(&refused).contains(expected),
            "{name}: {}",
            said(&refused)
        );
    }
    let none = upload(&panel, "/daydream/upload", &[("client", "auto")], None).await;
    assert_eq!(said(&none), "No file selected");
    let unknown = upload(
        &panel,
        "/daydream/upload",
        &[("client", "netscape")],
        Some(("file", "a.jsonl", &fixture())),
    )
    .await;
    assert!(said(&unknown).contains("isn't a client"));
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn a_compressed_codex_rollout_is_read_and_a_truncated_one_refused() {
    let (panel, engine) = setup();
    let rollout = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../omnimem-transcripts/tests/fixtures/codex/sessions/2026/11/20")
            .join("rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl"),
    )
    .unwrap();
    let packed = zstd::stream::encode_all(&rollout[..], 3).unwrap();
    let name = "rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl.zst";

    // Cut short, it is refused and nothing of it is kept.
    let cut = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", name, &packed[..packed.len() / 2])),
    )
    .await;
    assert!(
        location(&cut).starts_with("/daydream?tab=upload&error="),
        "{}",
        location(&cut)
    );
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);

    let done = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", name, &packed)),
    )
    .await;
    assert!(said(&done).contains("Read 1 session"), "{}", said(&done));
    assert_eq!(
        engine.store().transcript_session_counts().unwrap()["codex"].0,
        1
    );
}

#[tokio::test]
async fn a_zip_is_read_entry_by_entry_and_its_names_go_nowhere() {
    let (panel, engine) = setup();
    let log = fixture();
    // A traversing name, a file that isn't a log, and the log itself.
    let archive = zip_of(&[
        ("../../../etc/cron.d/owned.jsonl", &log),
        ("export/users.json", br#"[{"name":"someone"}]"#),
        ("export/notes.md", b"not looked at"),
    ]);
    let done = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "export.zip", &archive)),
    )
    .await;
    assert!(said(&done).contains("Read 1 session"), "{}", said(&done));
    let session = engine
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    // The entry's name is a label and nothing else: nothing was written.
    assert_eq!(session.source_path, "../../../etc/cron.d/owned.jsonl");
    assert!(!std::path::Path::new("/etc/cron.d/owned.jsonl").exists());
}

#[tokio::test]
async fn a_zip_that_unpacks_to_too_much_is_refused_not_unpacked() {
    let (panel, engine) = setup();
    // Too many entries to be a folder of logs.
    let names: Vec<String> = (0..omnimem_engine::logs::MAX_ZIP_ENTRIES + 1)
        .map(|n| format!("{n}.jsonl"))
        .collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"{}"[..])).collect();
    let many = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "many.zip", &zip_of(&entries))),
    )
    .await;
    assert!(said(&many).contains("too many files"), "{}", said(&many));
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn nothing_is_read_while_daydream_is_off_and_the_page_says_so() {
    let (panel, engine) = setup_with(EngineConfig {
        daydream: DaydreamMode::Off,
        ..EngineConfig::default()
    });
    assert!(text(&get(&panel, "/daydream").await).contains("Daydream is switched off"));
    let refused = upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "a.jsonl", &fixture())),
    )
    .await;
    assert!(
        said(&refused).contains("DAYDREAM is off"),
        "{}",
        said(&refused)
    );
    assert!(said(&post(&panel, "/daydream/now", "").await).contains("DAYDREAM is off"));
    assert!(
        said(&post(&panel, "/daydream/import", "client=claude-code").await)
            .contains("DAYDREAM is off")
    );
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
}

#[tokio::test]
async fn a_persons_secret_is_kept_as_a_fingerprint_and_shown_only_by_its_label() {
    let (panel, engine) = setup();
    let short = upload(
        &panel,
        "/daydream/secrets",
        &[("label", "pin"), ("value", "1234")],
        None,
    )
    .await;
    assert!(said(&short).contains("at least 8 characters"));
    let unnamed = upload(
        &panel,
        "/daydream/secrets",
        &[("label", " "), ("value", "plain-lowercase-words")],
        None,
    )
    .await;
    assert!(said(&unnamed).contains("Give the secret a label"));

    let added = upload(
        &panel,
        "/daydream/secrets",
        &[
            ("label", "staging database"),
            ("value", "plain-lowercase-words"),
        ],
        None,
    )
    .await;
    assert!(said(&added).starts_with("Registered"), "{}", said(&added));
    let from_file = upload(
        &panel,
        "/daydream/secrets",
        &[("label", "deploy key")],
        Some(("file", "key.txt", b"another-plain-secret\n")),
    )
    .await;
    assert!(said(&from_file).starts_with("Registered"));

    let page = text(&get(&panel, "/daydream?tab=rules").await);
    assert!(
        page.contains("staging database")
            && page.contains("21 characters")
            && page.contains("deploy key")
    );
    assert!(!page.contains("plain-lowercase-words") && !page.contains("another-plain-secret"));
    // The gate now takes both out.
    let gate = engine.scrub_gate().unwrap();
    let clean = gate
        .scan(&RawText::from(
            "psql plain-lowercase-words and another-plain-secret",
        ))
        .0;
    assert!(
        !clean.as_str().contains("plain-lowercase") && !clean.as_str().contains("another-plain")
    );

    let id = engine.store().scrub_fingerprints().unwrap()[0]
        .id
        .to_string();
    upload(&panel, "/daydream/secrets", &[("delete", &id)], None).await;
    assert_eq!(engine.store().scrub_fingerprints().unwrap().len(), 1);
}

#[tokio::test]
async fn rules_that_do_not_compile_are_refused_at_the_door() {
    let (panel, engine) = setup();
    let bad = post(&panel, "/daydream/rules", "action=add_rules&label=mine&body=%5B%5Brules%5D%5D%0Aid+%3D+%22x%22%0Aregex+%3D+%27%27%27(%27%27%27").await;
    assert!(
        said(&bad).starts_with("Those rules can't be used"),
        "{}",
        said(&bad)
    );
    assert!(engine.store().scrub_rules().unwrap().is_empty());

    let good = "action=add_rules&label=house&body=%5B%5Brules%5D%5D%0Aid+%3D+%22house-token%22%0Aregex+%3D+%27%27%27omm_%5Ba-z0-9%5D%7B12%7D%27%27%27";
    assert!(said(&post(&panel, "/daydream/rules", good).await).starts_with("Rules added"));
    let page = text(&get(&panel, "/daydream?tab=rules").await);
    assert!(
        page.contains("house-token"),
        "the new rule is in the list of rules in force"
    );
    assert!(page.contains("house, 1 rule"));
    assert!(
        !page.contains("omm_["),
        "a rule file is shown by its size, not printed"
    );

    // The allowlist, and a pattern that isn't one.
    assert!(
        said(
            &post(
                &panel,
                "/daydream/rules",
                "action=add_allow&kind=regex&body=("
            )
            .await
        )
        .starts_with("That entry can't be used")
    );
    assert!(
        said(
            &post(
                &panel,
                "/daydream/rules",
                "action=add_allow&kind=stopword&body=hunter2&rule=password-assignment"
            )
            .await
        )
        .starts_with("Added")
    );
    let gate = engine.scrub_gate().unwrap();
    assert_eq!(
        gate.scan(&RawText::from("password: hunter2correcthorse"))
            .0
            .as_str(),
        "password: hunter2correcthorse"
    );

    // Off, then gone.
    let id = engine.store().scrub_rules().unwrap()[0].id;
    post(
        &panel,
        "/daydream/rules",
        &format!("action=disable&id={id}"),
    )
    .await;
    assert!(
        !text(&get(&panel, "/daydream?tab=rules").await)
            .contains("<th scope=\"row\" class=\"mono\">house-token</th>")
    );
    post(&panel, "/daydream/rules", &format!("action=delete&id={id}")).await;
    assert_eq!(engine.store().scrub_rules().unwrap().len(), 1);
}

#[tokio::test]
async fn the_test_box_says_which_rules_match_and_keeps_nothing() {
    let (panel, engine) = setup();
    let secret = PLANTED[1];
    let page = post(
        &panel,
        "/daydream/rules/test",
        &format!("sample=export+GITHUB_TOKEN%3D{secret}"),
    )
    .await;
    assert_eq!(page.status(), 200);
    let html = text(&page);
    assert!(
        html.contains("Matched.") && html.contains("github-token"),
        "{html}"
    );
    assert!(
        !html.contains(secret),
        "the sample was written back into the page"
    );
    assert!(
        html.contains("script-src 'self';") && !html.contains("wasm-unsafe-eval"),
        "the rules tab runs no WebAssembly"
    );
    let none = text(&post(&panel, "/daydream/rules/test", "sample=nothing+to+see+here").await);
    assert!(none.contains("No match."));
    // Nothing of it is anywhere afterwards.
    let dump = engine.store().dump().unwrap();
    assert!(!format!("{:?}{:?}", dump.data, dump.daydream).contains(secret));
    assert!(engine.store().export_audit().unwrap().is_empty());
}

#[tokio::test]
async fn a_held_session_can_be_released_or_deleted_from_the_history() {
    let (panel, engine) = setup();
    upload(
        &panel,
        "/daydream/upload",
        &[],
        Some(("file", "a.jsonl", &fixture())),
    )
    .await;
    let id = engine
        .store()
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap()
        .id;
    // Not held, so there is nothing to release.
    assert!(
        said(
            &post(
                &panel,
                "/daydream/session",
                &format!("id={id}&action=release")
            )
            .await
        )
        .contains("isn't there any more")
    );
    let gone = post(
        &panel,
        "/daydream/session",
        &format!("id={id}&action=delete"),
    )
    .await;
    assert!(said(&gone).starts_with("Deleted"));
    assert_eq!(engine.store().transcript_session_count().unwrap(), 0);
    assert_eq!(engine.store().daydream_signal_count().unwrap(), 0);
    assert!(
        text(&get(&panel, "/daydream?tab=sessions").await).contains("No session has been read yet")
    );
}

#[tokio::test]
async fn the_browser_is_told_the_rules_to_scan_with_and_never_a_secret() {
    let (panel, engine) = setup();
    upload(
        &panel,
        "/daydream/secrets",
        &[("label", "db"), ("value", "plain-lowercase-words")],
        None,
    )
    .await;
    engine
        .store()
        .scrub_rule_add(
            omnimem_store::ScrubRuleKind::Rules,
            "house",
            "[[rules]]\nid = \"house-token\"\nregex = '''omm_[a-z0-9]{12}'''\n",
        )
        .unwrap();
    let settings = get(&panel, "/daydream/gate.json").await;
    assert_eq!(settings.status(), 200);
    let json: serde_json::Value = serde_json::from_slice(settings.body()).unwrap();
    assert_eq!(json["rules"].as_array().unwrap().len(), 1);
    assert!(json["rules"][0].as_str().unwrap().contains("house-token"));
    assert_eq!(json["pii"], "off");
    let whole = text(&settings);
    assert!(
        !whole.contains("plain-lowercase") && !whole.contains("salt") && !whole.contains("hash")
    );
}

#[tokio::test]
async fn one_clients_sessions_can_be_left_unread_as_they_end() {
    let (panel, engine) = setup();
    // Only a client with a hook that says a session ended has the switch.
    let refused = post(&panel, "/daydream/after", "client=codex&on=0").await;
    assert!(
        location(&refused).contains("error="),
        "{}",
        location(&refused)
    );
    let off = post(&panel, "/daydream/after", "client=claude-code&on=0").await;
    assert!(said(&off).contains("only when you ask"), "{}", said(&off));
    assert!(!engine.reads_after_sessions(Client::ClaudeCode).unwrap());
    assert!(engine.reads_after_sessions(Client::Cursor).unwrap());
    let on = post(&panel, "/daydream/after", "client=claude-code&on=1").await;
    assert!(said(&on).contains("as each one ends"), "{}", said(&on));
    assert!(engine.reads_after_sessions(Client::ClaudeCode).unwrap());

    // The page says how long Claude Code keeps sessions, whatever that is here.
    let page = text(&get(&panel, "/daydream?tab=sources").await);
    assert!(
        page.contains("cleanupPeriodDays"),
        "the retention line is missing"
    );
}

#[tokio::test]
async fn a_folder_can_be_switched_off_and_only_a_known_one() {
    let (panel, engine) = setup();
    let unknown = post(
        &panel,
        "/daydream/source",
        "client=claude-code&path=%2Fetc&enabled=0",
    )
    .await;
    assert!(said(&unknown).contains("isn't a source"));
    assert!(engine.store().transcript_sources().unwrap().is_empty());
    let sources = engine.log_sources().unwrap();
    let root = &sources
        .iter()
        .find(|s| s.client == "claude-code")
        .unwrap()
        .roots[0]
        .path;
    let encoded: String = root.bytes().map(|b| format!("%{b:02X}")).collect();
    let off = post(
        &panel,
        "/daydream/source",
        &format!("client=claude-code&path={encoded}&enabled=0"),
    )
    .await;
    assert_eq!(said(&off), "Switched off");
    assert!(!engine.store().transcript_sources().unwrap()[0].enabled);
}
