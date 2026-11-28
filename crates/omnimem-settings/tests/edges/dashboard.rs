//! `/`: the charts over a store with something in every one of them, and
//! over one where nothing has moved for months.

use omnimem_store::Fields;

use crate::support::{get, panel, store_memory, text};

const DAY: f64 = 86_400.0;

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

#[tokio::test]
async fn experience_and_article_intake_are_charted() {
    let (panel, engine) = panel();
    for (n, (outcome, effort)) in [("succeeded", "2"), ("abandoned", "5"), ("pivoted", "5")]
        .iter()
        .enumerate()
    {
        store_memory(
            &engine,
            &format!("mem:episodic:01EXP{n}"),
            &[
                ("content", &format!("attempt number {n}")),
                ("project", "omnimem"),
                ("outcome", outcome),
                ("effort_score", effort),
            ],
        );
    }
    // Two articles from a feed, three days apart, and one written by hand.
    let recent = format!("{}", now() - 2.0 * DAY);
    let older = format!("{}", now() - 5.0 * DAY);
    for (key, created) in [("01ART1", &recent), ("01ART2", &older)] {
        store_memory(
            &engine,
            &format!("mem:knowledge:{key}"),
            &[
                ("content", &format!("# Article\n{key} says something")),
                ("feed_name", "Rust Blog"),
                ("project", "Rust Blog"),
                ("created_at", created),
            ],
        );
    }
    store_memory(
        &engine,
        "mem:knowledge:01NOTE",
        &[("content", "A note nobody fetched"), ("project", "omnimem")],
    );

    let dashboard = get(&panel, "/?refresh=1").await;
    let html = text(&dashboard);
    assert_eq!(dashboard.status(), 200, "{html}");
    assert!(html.contains("6 memories"), "{html}");
    // (2 + 5 + 5) / 3.
    assert!(html.contains("(average 4.0)"), "{html}");
    assert!(
        html.contains(r#"2 <span class="big-number-label">articles in 30 days</span>"#),
        "a note isn't intake: {html}"
    );
    assert!(html.contains("spark-line"), "{html}");
    // An article's feed is its label, not a project.
    assert!(html.contains("/projects/omnimem"), "{html}");
    assert!(!html.contains("/projects/Rust%20Blog"), "{html}");
    assert!(
        html.contains("Memories updated in the last 30 days, of each project&#39;s total")
            || html.contains("Memories updated in the last 30 days, of each project's total"),
        "{html}"
    );
}

#[tokio::test]
async fn a_store_nothing_has_touched_for_months_charts_totals_instead() {
    let (panel, engine) = panel();
    let long_ago = format!("{}", now() - 90.0 * DAY);
    for (n, project) in ["alpha", "alpha", "beta"].iter().enumerate() {
        store_memory(
            &engine,
            &format!("mem:episodic:01OLD{n}"),
            &[
                ("content", &format!("old work, item {n}")),
                ("project", project),
                ("created_at", &long_ago),
                ("updated_at", &long_ago),
            ],
        );
    }
    // A row with no time of its own: listed, with a dash for when.
    let undated = Fields::from([
        ("content".to_owned(), "No clock was running".to_owned()),
        ("state".to_owned(), "active".to_owned()),
    ]);
    engine
        .store()
        .upsert("mem:episodic:01UNDATED", &undated, None)
        .unwrap();

    let html = text(&get(&panel, "/?refresh=1").await);
    assert!(html.contains("Memories per project"), "{html}");
    assert!(
        html.contains("width: 100.0%") && html.contains("width: 50.0%"),
        "alpha's two fill the bar, beta's one half of it: {html}"
    );
    assert!(html.contains("No clock was running"), "{html}");
    assert!(html.contains("<time>— </time>"), "{html}");
    assert!(
        html.contains(r#"0 <span class="big-number-label">articles in 30 days</span>"#),
        "{html}"
    );
    assert!(!html.contains("(average "), "{html}");
}

#[tokio::test]
async fn the_counts_are_reused_until_asked_to_count_again() {
    let (panel, engine) = panel();
    let first = text(&get(&panel, "/").await);
    assert!(first.contains("0 memories"), "{first}");
    store_memory(
        &engine,
        "mem:episodic:01LATER",
        &[("content", "Arrived after the count")],
    );
    let cached = text(&get(&panel, "/").await);
    assert!(cached.contains("0 memories"), "{cached}");
    assert!(!cached.contains("Arrived after the count"), "{cached}");
    let recounted = text(&get(&panel, "/?refresh=1").await);
    assert!(recounted.contains("1 memories"), "{recounted}");
    assert!(recounted.contains("Arrived after the count"), "{recounted}");
}
