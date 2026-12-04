//! Duplicates, contradictions and suppressions: scans that are refused or
//! have gone stale, pairs settled behind the page's back, and the menu's
//! counts.

use omnimem_engine::{Engine, MemoryState, RememberOptions};
use omnimem_settings::Panel;

use crate::support::{get, is_starting, panel, post, said, text};

fn remember(engine: &Engine, content: &str, project: &str) -> String {
    engine
        .remember(
            content,
            &RememberOptions {
                project: Some(project),
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn link(engine: &Engine, a: &str, b: &str, explanation: &str) {
    engine
        .store()
        .set_field(
            a,
            "contradictions",
            &format!(r#"[{{"key": "{b}", "explanation": "{explanation}"}}]"#),
        )
        .unwrap();
    engine
        .store()
        .set_field(b, "contradictions", &format!(r#"[{{"key": "{a}"}}]"#))
        .unwrap();
}

fn encode(text: &str) -> String {
    text.replace(':', "%3A").replace('|', "%7C")
}

/// A pair as the page posts it: the two keys in the order the engine lists
/// them.
fn pair(a: &str, b: &str) -> String {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    format!("pair={}", encode(&format!("{lo}|{hi}")))
}

fn state_of(engine: &Engine, key: &str) -> String {
    engine
        .store()
        .get(key)
        .unwrap()
        .unwrap()
        .get("state")
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn every_review_route_waits_for_the_engine() {
    let panel = Panel::new();
    for uri in [
        "/duplicates",
        "/duplicates/scan",
        "/contradictions",
        "/suppressions",
    ] {
        assert!(is_starting(&get(&panel, uri).await), "GET {uri}");
    }
    for uri in [
        "/duplicates/keep",
        "/contradictions/dismiss-wording",
        "/contradictions/resolve",
        "/contradictions/accept",
        "/contradictions/discard",
        "/suppressions/add",
        "/suppressions/remove",
    ] {
        assert!(
            is_starting(&post(&panel, uri, "topic=kubernetes").await),
            "POST {uri}"
        );
    }
    // The menu's counts are a fragment: nothing, rather than a page.
    let counts = get(&panel, "/nav-counts").await;
    assert_eq!(counts.status(), 200);
    assert_eq!(text(&counts), "");
}

#[tokio::test]
async fn a_scan_the_engine_refuses_finds_nothing_rather_than_failing() {
    let (panel, engine) = panel();
    remember(&engine, "Twins share a length: one", "omnimem");
    remember(&engine, "Twins share a length: two", "omnimem");

    // A project name no project can have.
    let refused = get(&panel, "/duplicates/scan?namespace=episodic&project=a%2Fb").await;
    assert_eq!(refused.status(), 200);
    assert!(
        text(&refused).contains("No duplicates found in episodic."),
        "{}",
        text(&refused)
    );
    // A namespace the page doesn't scan reads as episodic.
    let other = text(&get(&panel, "/duplicates/scan?namespace=skill").await);
    assert!(
        other.contains("1 cluster of near-identical episodic memories"),
        "{other}"
    );
    // On the page itself a made-up project doesn't narrow the scan.
    let page = text(&get(&panel, "/duplicates?scan=1&project=a%2Fb").await);
    assert!(
        page.contains("1 cluster of near-identical episodic memories"),
        "{page}"
    );
}

#[tokio::test]
async fn keeping_a_copy_that_was_archived_since_the_scan_archives_nothing() {
    let (panel, engine) = panel();
    let first = remember(&engine, "Twins share a length: one", "omnimem");
    let second = remember(&engine, "Twins share a length: two", "omnimem");
    let third = remember(&engine, "Twins share a length: six", "omnimem");
    let scan = text(&get(&panel, "/duplicates?namespace=episodic&scan=1").await);
    assert!(scan.contains("Keep this one"), "{scan}");

    // One copy is archived from its own page after the scan.
    engine
        .transition(&third, MemoryState::Archived, Some("from its own page"))
        .unwrap();
    let kept = post(
        &panel,
        "/duplicates/keep",
        &format!("key={}&next=%2F%2Fevil.example", encode(&third)),
    )
    .await;
    assert_eq!(
        kept.headers()["x-omnimem-redirect"],
        "/duplicates?error=The%20copy%20to%20keep%20is%20no%20longer%20active%2C%20so%20nothing%20was%20archived.",
        "and a way back that names another site is not followed"
    );
    assert_eq!(state_of(&engine, &first), "active");
    assert_eq!(state_of(&engine, &second), "active");

    // Keeping a live one archives only what is still live beside it.
    let kept = post(
        &panel,
        "/duplicates/keep",
        &format!("key={}", encode(&first)),
    )
    .await;
    assert_eq!(said(&kept), "Kept one, archived 1.");
    assert_eq!(state_of(&engine, &second), "archived");
    assert_eq!(state_of(&engine, &first), "active");
}

#[tokio::test]
async fn the_whole_namespace_scan_speaks_for_a_project_scoped_one() {
    let (panel, engine) = panel();
    remember(&engine, "Twins share a length: one", "omnimem");
    remember(&engine, "Twins share a length: two", "omnimem");
    remember(&engine, "Pairs match in length, a", "elsewhere");
    remember(&engine, "Pairs match in length, b", "elsewhere");

    let scoped = text(
        &get(
            &panel,
            "/duplicates?namespace=episodic&scan=1&project=omnimem",
        )
        .await,
    );
    assert!(scoped.contains("1 cluster of"), "{scoped}");
    let counts = text(&get(&panel, "/nav-counts").await);
    assert!(
        counts.contains(r#"title="1 duplicate cluster from your last scan">1</span>"#),
        "{counts}"
    );

    let whole = text(&get(&panel, "/duplicates?namespace=episodic&scan=1").await);
    assert!(whole.contains("2 clusters of"), "{whole}");
    // Both scans are remembered; the menu counts the namespace once.
    let counts = text(&get(&panel, "/nav-counts").await);
    assert!(
        counts.contains(r#"title="2 duplicate clusters from your last scan">2</span>"#),
        "{counts}"
    );
    // Scanning the project again doesn't take the count back to its one.
    get(
        &panel,
        "/duplicates?namespace=episodic&scan=1&project=omnimem&fresh=1",
    )
    .await;
    let counts = text(&get(&panel, "/nav-counts").await);
    assert!(counts.contains(">2</span>"), "{counts}");
    let dashboard = text(&get(&panel, "/?refresh=1").await);
    assert!(
        dashboard.contains("duplicate clusters</span>"),
        "{dashboard}"
    );
}

#[tokio::test]
async fn the_menus_counts_are_reused_for_a_short_while() {
    let (panel, engine) = panel();
    let before = text(&get(&panel, "/nav-counts").await);
    assert!(!before.contains("nav-count\""), "{before}");

    let a = remember(&engine, "Always squash merge", "omnimem");
    let b = remember(&engine, "Never squash merge", "omnimem");
    link(&engine, &a, &b, "A model read both: they disagree");
    assert_eq!(
        text(&get(&panel, "/nav-counts").await),
        before,
        "a change made behind the panel's back waits for the cache"
    );

    // An action taken in the panel forgets the cached counts.
    post(&panel, "/contradictions/discard", "key_a=x&key_b=y").await;
    let after = text(&get(&panel, "/nav-counts").await);
    assert!(
        after.contains(r#"title="1 contradiction to settle">1</span>"#),
        "{after}"
    );
}

#[tokio::test]
async fn dismissing_says_what_had_gone_and_what_was_left_alone() {
    let (panel, engine) = panel();
    let (a, b) = (
        remember(&engine, "Always rebase", "omnimem"),
        remember(&engine, "Never rebase", "omnimem"),
    );
    let (c, d) = (
        remember(&engine, "Always tag releases", "omnimem"),
        remember(&engine, "Never tag releases", "omnimem"),
    );
    let (e, f) = (
        remember(&engine, "Ship on Fridays", "omnimem"),
        remember(&engine, "Don't ship on Fridays", "omnimem"),
    );
    link(&engine, &a, &b, omnimem_store::HEURISTIC_LINK_EXPLANATION);
    link(&engine, &c, &d, omnimem_store::HEURISTIC_LINK_EXPLANATION);
    link(&engine, &e, &f, "A model read both: they disagree");

    // The page showed all three; one is settled elsewhere before the click.
    let shown = format!("{}&{}&{}", pair(&a, &b), pair(&c, &d), pair(&e, &f));
    let settled = format!("key_a={}&key_b={}&choice=not", encode(&c), encode(&d));
    assert_eq!(
        said(&post(&panel, "/contradictions/resolve", &settled).await),
        "Resolved."
    );

    let done = said(&post(&panel, "/contradictions/dismiss-wording", &shown).await);
    assert_eq!(
        done,
        "Dismissed 1 wording-only pair. 1 had already been settled. 1 changed since the page \
         was shown and were left alone."
    );
    let open = engine.open_contradictions().unwrap();
    assert_eq!(open.len(), 1, "only the model's pair is left: {open:?}");

    // With nothing posted, nothing is dismissed.
    let none = said(&post(&panel, "/contradictions/dismiss-wording", "").await);
    assert_eq!(none, "Dismissed 0 wording-only pairs.");
}

#[tokio::test]
async fn acting_on_a_pair_that_is_not_there_is_said_on_the_page() {
    let (panel, engine) = panel();
    let a = remember(&engine, "Always squash merge", "omnimem");
    let b = remember(&engine, "Never squash merge", "omnimem");
    let keys = format!("key_a={}&key_b={}", encode(&a), encode(&b));

    // Two memories nothing has linked can't both stand as a settled pair.
    let unlinked = said(
        &post(
            &panel,
            "/contradictions/resolve",
            &format!("{keys}&choice=both"),
        )
        .await,
    );
    assert!(unlinked.contains("aren't linked"), "{unlinked}");
    let missing = said(
        &post(
            &panel,
            "/contradictions/resolve",
            &format!(
                "key_a={}&key_b=mem%3Aepisodic%3A01GONE&choice=a",
                encode(&a)
            ),
        )
        .await,
    );
    assert_eq!(missing, "Memory key not found: mem:episodic:01GONE");
    assert!(engine.open_contradictions().unwrap().is_empty());
    assert_eq!(state_of(&engine, &a), "active");

    let gone = said(&post(&panel, "/contradictions/discard", &keys).await);
    assert_eq!(gone, "That proposal had already gone.");
    let page = text(&get(&panel, "/contradictions?error=Try+again").await);
    assert!(
        page.contains("No contradictions detected.") && page.contains("Try again"),
        "{page}"
    );
}

#[tokio::test]
async fn a_topic_too_short_to_suppress_is_left_off_the_list() {
    let (panel, engine) = panel();
    let page = post(&panel, "/suppressions/add", "topic=ab").await;
    assert_eq!(page.status(), 200);
    assert!(
        text(&page).contains("No topics are currently suppressed."),
        "{}",
        text(&page)
    );
    assert!(
        engine.list_suppressions().unwrap()["suppressed_topics"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // Releasing nothing, or what was never suppressed, is the same page.
    for form in ["topic=", "topic=never-suppressed"] {
        let page = post(&panel, "/suppressions/remove", form).await;
        assert!(
            text(&page).contains("No topics are currently suppressed."),
            "{form}"
        );
    }
}

#[tokio::test]
async fn the_newest_tidy_up_with_a_real_time_is_the_one_noted() {
    let (panel, engine) = panel();
    let ran = |project: &str, pairs: &[(&str, &str)]| {
        let fields: omnimem_store::Fields = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        engine
            .store()
            .hash_set(&format!("meta:maintenance:{project}"), &fields)
            .unwrap();
    };
    // Counted briefings but never a pass, a time that isn't one, and two
    // real passes of which the later one is noted.
    ran("counting", &[("briefing_count", "3")]);
    ran(
        "broken",
        &[
            ("last_maintenance_at", "NaN"),
            ("last_maintenance_summary", "{}"),
        ],
    );
    ran("garbled", &[("last_maintenance_at", "last tuesday")]);
    ran(
        "earlier",
        &[
            ("last_maintenance_at", "1757000000.0"),
            (
                "last_maintenance_summary",
                r#"{"duplicates_archived": 9, "contradictions_found": 9}"#,
            ),
        ],
    );
    ran(
        "later",
        &[
            ("last_maintenance_at", "1757090000.0"),
            ("last_maintenance_summary", "not json"),
        ],
    );

    let duplicates = text(&get(&panel, "/duplicates").await);
    assert!(duplicates.contains("05 Sep 2025 16:33 UTC"), "{duplicates}");
    assert!(
        duplicates.contains("project later,\n  0 duplicates archived"),
        "a summary that can't be read counts nothing: {duplicates}"
    );
    assert!(!duplicates.contains("project earlier"), "{duplicates}");
    let contradictions = text(&get(&panel, "/contradictions").await);
    assert!(
        contradictions.contains("project later: 0 pairs found in that run"),
        "{contradictions}"
    );

    // With no pass on record there is no note at all.
    let (fresh, _engine) = crate::support::panel();
    let page = text(&get(&fresh, "/duplicates").await);
    assert!(!page.contains("Last automatic tidy-up"), "{page}");
}
