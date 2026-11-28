//! `/skills`: uploads that aren't a bundle, bundles that bring feeds or
//! nothing new, and the refusals the ordinary paths don't reach.

use std::sync::Arc;

use omnimem_engine::Engine;
use omnimem_settings::Panel;
use omnimem_store::Fields;
use serde_json::json;

use crate::support::{
    Scratch, get, is_starting, landed, multipart, panel, post, said, scratch, store_memory, text,
    torn_upload, upload,
};

const SKILL: &str = "mem:skill:gen:rust-local";
const FEED_URL: &str = "https://blog.example.org/rust.xml";

/// A compiled skill for the rust domain with one source memory.
fn compiled_skill(engine: &Engine) -> String {
    let source = "mem:episodic:01SOURCE";
    store_memory(
        engine,
        source,
        &[
            (
                "content",
                "Run clippy with warnings denied before every commit",
            ),
            ("project", "omnimem"),
        ],
    );
    let fields = Fields::from([
        ("name".to_owned(), "rust-local".to_owned()),
        (
            "description".to_owned(),
            "How rust work is done here".to_owned(),
        ),
        ("domain".to_owned(), "rust".to_owned()),
        ("user".to_owned(), "local".to_owned()),
        (
            "body".to_owned(),
            "---\nname: rust-local\n---\n\n# Rust\n\n- Run clippy\n".to_owned(),
        ),
        ("generated".to_owned(), "true".to_owned()),
        ("state".to_owned(), "active".to_owned()),
        ("contract_version".to_owned(), "1".to_owned()),
        ("compiled_at".to_owned(), "1757000000.0".to_owned()),
        ("created_at".to_owned(), "1757000000.0".to_owned()),
        ("updated_at".to_owned(), "1757000000.0".to_owned()),
        ("tags".to_owned(), r#"["rust"]"#.to_owned()),
        ("source_manifest".to_owned(), format!(r#"["{source}"]"#)),
        (
            "rule_manifest".to_owned(),
            format!(
                r#"[{{"kind": "do", "text": "Run clippy.", "sources": ["{source}"], "reinforcement": 2}}]"#
            ),
        ),
    ]);
    let vector = engine.embed_texts(&["rust-local"]).unwrap().remove(0);
    engine
        .store()
        .upsert(SKILL, &fields, Some(&vector))
        .unwrap();
    source.to_owned()
}

/// The skill's bundle as the export route hands it over.
async fn bundle(panel: &Panel) -> Vec<u8> {
    let exported = get(panel, &format!("/skills/export/{SKILL}")).await;
    assert_eq!(exported.status(), 200, "{}", text(&exported));
    exported.body().clone()
}

/// A panel whose engine has the skill and a feed influencing its domain,
/// and the bundle that export makes of them.
async fn bundle_with_a_feed() -> Vec<u8> {
    let (panel, engine) = panel();
    compiled_skill(&engine);
    engine
        .sync_feed_influences(&[json!({
            "name": "Rust Blog",
            "url": FEED_URL,
            "skills": {"rust": 8},
        })])
        .unwrap();
    bundle(&panel).await
}

fn token(preview: &str) -> String {
    preview
        .split(r#"name="token" value=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no token in {preview}"))
        .to_owned()
}

async fn import(panel: &Panel, data: &[u8]) -> String {
    text(
        &upload(
            panel,
            "/skills/import",
            &[],
            Some(("file", "rust-local.zip", data)),
        )
        .await,
    )
}

fn with_reading_list(dir: &Scratch) -> (Panel, Arc<Engine>, std::path::PathBuf) {
    let (panel, engine) = panel();
    let feeds = dir.0.join("feeds.yml");
    panel.set_feeds_path(feeds.clone());
    (panel, engine, feeds)
}

#[tokio::test]
async fn every_skills_route_waits_for_the_engine() {
    let panel = Panel::new();
    for uri in [
        "/skills",
        "/skills/candidates",
        "/skills/mem:skill:gen:rust-local",
        "/skills/export/mem:skill:gen:rust-local",
    ] {
        assert!(is_starting(&get(&panel, uri).await), "GET {uri}");
    }
    for uri in [
        "/skills/compile",
        "/skills/commit",
        "/skills/discard",
        "/skills/delete",
        "/skills/candidates/draft",
        "/skills/scan",
        "/skills/bless",
        "/skills/suggestions/accept",
        "/skills/suggestions/dismiss",
        "/skills/import/confirm",
    ] {
        assert!(
            is_starting(&post(&panel, uri, "domain=rust&key=mem%3Aepisodic%3A01A").await),
            "POST {uri}"
        );
    }
    let sent = upload(&panel, "/skills/import", &[], Some(("file", "a.zip", b"x"))).await;
    assert!(is_starting(&sent), "{}", text(&sent));
}

#[tokio::test]
async fn an_import_without_a_whole_file_is_refused_and_says_why() {
    let (panel, engine) = panel();

    let none = text(&upload(&panel, "/skills/import", &[("note", "no file")], None).await);
    assert!(none.contains("Choose a .zip bundle to upload."), "{none}");
    let unnamed = text(&upload(&panel, "/skills/import", &[], Some(("file", "", b"data"))).await);
    assert!(
        unnamed.contains("Choose a .zip bundle to upload."),
        "{unnamed}"
    );
    let torn = text(&multipart(&panel, "/skills/import", torn_upload()).await);
    assert!(torn.contains("flash-error"), "{torn}");
    assert!(
        torn.contains("The upload didn&#39;t arrive whole"),
        "{torn}"
    );

    assert!(
        engine
            .store()
            .scan_prefix("meta:skill:import:")
            .unwrap()
            .is_empty(),
        "a refused upload stashes nothing"
    );
}

#[tokio::test]
async fn a_reading_list_that_does_not_parse_stops_the_preview() {
    let dir = scratch("skills-bad-list");
    let (panel, engine, feeds) = with_reading_list(&dir);
    compiled_skill(&engine);
    let data = bundle(&panel).await;
    std::fs::write(&feeds, "feeds: [unclosed").unwrap();

    let refused = import(&panel, &data).await;
    assert!(refused.contains("flash-error"), "{refused}");
    assert!(refused.contains("is not valid YAML"), "{refused}");
    assert!(
        engine
            .store()
            .scan_prefix("meta:skill:import:")
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_bundle_that_is_all_here_already_offers_nothing_to_confirm() {
    let (panel, engine) = panel();
    let source = compiled_skill(&engine);
    let data = bundle(&panel).await;

    let preview = import(&panel, &data).await;
    assert!(preview.contains("Bundle validated"), "{preview}");
    assert!(
        preview.contains("it will <strong>not</strong> be overwritten"),
        "{preview}"
    );
    assert!(
        preview.contains("already stored here and will be left untouched"),
        "{preview}"
    );
    assert!(
        preview.contains("confirming would\n  change nothing"),
        "{preview}"
    );
    assert!(!preview.contains("Confirm Import"), "{preview}");

    // The stash is there all the same, and confirming it changes nothing.
    let stashed = engine.store().scan_prefix("meta:skill:import:").unwrap();
    assert_eq!(stashed.len(), 1, "{stashed:?}");
    let token = stashed[0].trim_start_matches("meta:skill:import:");
    let before = engine.store().get(SKILL).unwrap().unwrap();
    let confirmed = post(&panel, "/skills/import/confirm", &format!("token={token}")).await;
    let sent = confirmed.headers()["HX-Redirect"].to_str().unwrap();
    assert_eq!(
        sent,
        "/admin/skills?message=Skill%20already%20existed%20%28left%20untouched%29%3B%200%20memories%20added%3B%201%20already%20present%20%28skipped%29."
    );
    assert_eq!(engine.store().get(SKILL).unwrap().unwrap(), before);
    assert!(engine.store().get(&source).unwrap().is_some());
}

#[tokio::test]
async fn a_bundles_feed_joins_the_reading_list_on_confirm() {
    let data = bundle_with_a_feed().await;
    let dir = scratch("skills-feed-added");
    let (panel, engine, feeds) = with_reading_list(&dir);

    let preview = import(&panel, &data).await;
    assert!(
        preview.contains("<strong>Rust Blog</strong>")
            && preview.contains("will join the reading list"),
        "{preview}"
    );
    assert!(!feeds.exists(), "a preview writes nothing");

    let confirmed = post(
        &panel,
        "/skills/import/confirm",
        &format!("token={}", token(&preview)),
    )
    .await;
    let sent = confirmed.headers()["HX-Redirect"].to_str().unwrap();
    assert!(
        sent.ends_with(
            "1%20memory%20added%3B%201%20RSS%20feed%20added%20to%20the%20reading%20list."
        ),
        "{sent}"
    );
    let written = std::fs::read_to_string(&feeds).unwrap();
    assert!(written.contains(FEED_URL), "{written}");
    assert!(written.contains("rust: 8"), "{written}");
    let mirrored = engine.load_feed_influences();
    assert!(
        mirrored
            .values()
            .any(|feed| feed.url == FEED_URL && feed.skills == [("rust".to_owned(), 8)]),
        "the compiler's mirror follows the file: {mirrored:?}"
    );
}

#[tokio::test]
async fn a_feed_already_listed_only_gains_the_influence_it_lacked() {
    let data = bundle_with_a_feed().await;
    let dir = scratch("skills-feed-updated");
    let (panel, _engine, feeds) = with_reading_list(&dir);
    std::fs::write(
        &feeds,
        format!("feeds:\n  - url: {FEED_URL}\n    name: My Rust feed\n    topics: [lang]\n"),
    )
    .unwrap();

    let preview = import(&panel, &data).await;
    assert!(
        preview.contains("will gain the bundled influence entry"),
        "{preview}"
    );
    let confirmed = post(
        &panel,
        "/skills/import/confirm",
        &format!("token={}", token(&preview)),
    )
    .await;
    let sent = confirmed.headers()["HX-Redirect"].to_str().unwrap();
    assert!(
        sent.ends_with("1%20existing%20feed%20gained%20influence."),
        "{sent}"
    );
    let written = std::fs::read_to_string(&feeds).unwrap();
    assert!(
        written.contains("name: My Rust feed") && written.contains("lang"),
        "nothing else about the feed changes: {written}"
    );
    assert!(written.contains("rust: 8"), "{written}");
    assert_eq!(written.matches(FEED_URL).count(), 1, "{written}");
}

#[tokio::test]
async fn without_a_reading_list_a_bundles_feeds_are_left_out() {
    let data = bundle_with_a_feed().await;
    let (panel, engine) = panel();

    let preview = import(&panel, &data).await;
    let confirmed = post(
        &panel,
        "/skills/import/confirm",
        &format!("token={}", token(&preview)),
    )
    .await;
    assert_eq!(
        confirmed.headers()["HX-Redirect"],
        "/admin/skills?message=Skill%20imported%3B%201%20memory%20added."
    );
    assert!(engine.store().get(SKILL).unwrap().is_some());
    assert!(engine.load_feed_influences().is_empty());
}

#[tokio::test]
async fn a_stash_that_cannot_be_read_back_is_refused_and_spent() {
    let (panel, engine) = panel();
    let stash = "meta:skill:import:01HBROKENSTASH";
    engine
        .store()
        .string_set(stash, r#"{"skill_key": 7}"#, None)
        .unwrap();

    let refused = text(&post(&panel, "/skills/import/confirm", "token=01HBROKENSTASH").await);
    assert!(
        refused.contains("The stored import bundle is unreadable"),
        "{refused}"
    );
    assert!(
        engine.store().string_get(stash).unwrap().is_none(),
        "the token is spent either way"
    );
    assert!(engine.store().scan_prefix("mem:").unwrap().is_empty());

    let short = text(&post(&panel, "/skills/import/confirm", "token=abc").await);
    assert!(short.contains("Invalid import token."), "{short}");
}

#[tokio::test]
async fn a_candidate_with_a_skill_already_is_not_drafted_again() {
    let (panel, engine) = panel();
    compiled_skill(&engine);

    let refused = said(&post(&panel, "/skills/candidates/draft", "domain=rust").await);
    assert_eq!(refused, "There's already a skill for rust.");
    assert!(
        engine
            .store()
            .hash_get_all("meta:skill:proposal:rust-local")
            .unwrap()
            .is_none()
    );
    let missing = landed(&post(&panel, "/skills/candidates/draft", "domain=").await);
    assert!(missing.starts_with("/skills?error=Missing"), "{missing}");

    // Nothing tagged ruby: the compiler's own reason is passed on.
    let nothing = said(&post(&panel, "/skills/candidates/draft", "domain=ruby").await);
    assert!(
        nothing.starts_with("ruby couldn't be drafted: "),
        "{nothing}"
    );
    assert!(
        !nothing.ends_with("the compiler gave no reason"),
        "{nothing}"
    );
}

#[tokio::test]
async fn suggestions_and_blessings_for_what_is_not_there_are_refused() {
    let (panel, engine) = panel();
    compiled_skill(&engine);

    let gone = said(&post(&panel, "/skills/bless", "key=mem%3Aepisodic%3A01GONE").await);
    assert_eq!(gone, "That memory has gone.");

    let missing = said(
        &post(
            &panel,
            "/skills/suggestions/accept",
            "domain=rust&key=mem%3Aknowledge%3A01GONE",
        )
        .await,
    );
    assert!(missing.contains("Key not found"), "{missing}");
    assert!(
        engine
            .store()
            .hash_get_all("meta:skill:proposal:rust-local")
            .unwrap()
            .is_none(),
        "nothing is drafted for an article that isn't there"
    );

    let no_domain = said(
        &post(
            &panel,
            "/skills/suggestions/accept",
            "key=mem%3Aknowledge%3A01X",
        )
        .await,
    );
    assert_eq!(no_domain, "Missing domain.");
    let not_an_article = said(
        &post(
            &panel,
            "/skills/suggestions/dismiss",
            "domain=rust&key=mem%3Aepisodic%3A01X",
        )
        .await,
    );
    assert_eq!(not_an_article, "That suggestion isn't a knowledge article.");
    let bad_domain = said(
        &post(
            &panel,
            "/skills/suggestions/dismiss",
            "domain=Not+Valid%21&key=mem%3Aknowledge%3A01X",
        )
        .await,
    );
    assert!(bad_domain.contains("Invalid domain"), "{bad_domain}");

    // Delete takes skill keys only, whatever else the form names.
    let source = "mem:episodic:01SOURCE";
    assert_eq!(
        post(&panel, "/skills/delete", "key=mem%3Aepisodic%3A01SOURCE")
            .await
            .status(),
        404
    );
    assert!(engine.store().get(source).unwrap().is_some());
}

/// The same lesson in three projects, which clears the scan's bar.
fn three_lessons(engine: &Engine, domain: &str, lesson: &str) {
    for (n, project) in ["alpha", "beta", "gamma"].iter().enumerate() {
        store_memory(
            engine,
            &format!("mem:episodic:01{}{n}", domain.to_uppercase()),
            &[
                ("content", &format!("{domain} work on {project}")),
                ("tags", &format!(r#"["{domain}"]"#)),
                ("project", project),
                ("outcome", "succeeded"),
                ("effort_score", "3"),
                ("lesson", lesson),
            ],
        );
    }
}

#[tokio::test]
async fn a_scan_says_which_domains_it_drafted() {
    let (panel, engine) = panel();
    three_lessons(
        &engine,
        "python",
        "always use boring queues for background work",
    );

    let scanned = said(&post(&panel, "/skills/scan", "").await);
    assert_eq!(
        scanned,
        "Drafted python. It's waiting in Pending proposals."
    );
    assert!(
        engine
            .store()
            .hash_get_all("meta:skill:proposal:python-local")
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .store()
            .get("mem:skill:gen:python-local")
            .unwrap()
            .is_none(),
        "a scan only drafts"
    );
    let list = text(&get(&panel, "/skills").await);
    assert!(list.contains(r#"id="pending-proposals""#), "{list}");

    // Two domains ready at once are both named.
    let (panel, engine) = crate::support::panel();
    three_lessons(
        &engine,
        "python",
        "always use boring queues for background work",
    );
    three_lessons(&engine, "docker", "pin every base image by its digest");
    let scanned = said(&post(&panel, "/skills/scan", "").await);
    assert!(scanned.starts_with("Drafted "), "{scanned}");
    assert!(
        scanned.contains("python") && scanned.contains("docker"),
        "{scanned}"
    );
    assert!(
        scanned.ends_with(". They're waiting in Pending proposals."),
        "{scanned}"
    );
}

#[tokio::test]
async fn a_skills_page_says_when_it_was_last_recalled_and_copes_with_a_bare_record() {
    let (panel, engine) = panel();
    compiled_skill(&engine);
    let never = text(&get(&panel, &format!("/skills/{SKILL}")).await);
    assert!(never.contains(">Never<"), "{never}");

    engine
        .store()
        .set_fields(
            SKILL,
            &Fields::from([
                ("last_recalled".to_owned(), "1757000000.0".to_owned()),
                ("recall_count".to_owned(), " 12 ".to_owned()),
            ]),
        )
        .unwrap();
    let recalled = text(&get(&panel, &format!("/skills/{SKILL}")).await);
    assert!(!recalled.contains(">Never<"), "{recalled}");
    assert!(recalled.contains("2025-09-0"), "{recalled}");
    assert!(
        recalled.contains(r#"<div class="meta-value">12</div>"#),
        "{recalled}"
    );

    // A skill stored with next to nothing still has a page and a row, under
    // the end of its key, with manifests that aren't lists read as empty.
    let bare = "mem:skill:gen:bare-local";
    let vector = engine.embed_texts(&["bare"]).unwrap().remove(0);
    engine
        .store()
        .upsert(
            bare,
            &Fields::from([
                ("body".to_owned(), "# Bare\n".to_owned()),
                ("rule_manifest".to_owned(), r#"{"kind": "do"}"#.to_owned()),
                ("source_manifest".to_owned(), "not json".to_owned()),
                ("state".to_owned(), "archived".to_owned()),
            ]),
            Some(&vector),
        )
        .unwrap();
    let page = get(&panel, &format!("/skills/{bare}")).await;
    assert_eq!(page.status(), 200, "{}", text(&page));
    assert!(text(&page).contains("bare-local"), "{}", text(&page));
    let list = text(&get(&panel, "/skills").await);
    assert!(
        list.contains(r#"title="bare-local">bare-local</a>"#),
        "{list}"
    );
    assert!(
        list.contains("1 active") && list.contains("1 archived"),
        "{list}"
    );
}

#[tokio::test]
async fn accepting_a_proposal_for_a_domain_that_is_not_one_is_refused_in_place() {
    let (panel, engine) = panel();
    let missing = text(&post(&panel, "/skills/commit", "domain=").await);
    assert!(missing.contains("Missing domain."), "{missing}");
    let invalid = text(&post(&panel, "/skills/commit", "domain=Not+Valid%21").await);
    assert!(invalid.contains("Invalid domain"), "{invalid}");
    assert!(engine.store().scan_prefix("mem:skill:").unwrap().is_empty());
}
