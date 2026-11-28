//! The reading list on disk and the checks a feed from outside goes
//! through: `feeds_file`'s load/save, `validate_feed`'s form rules and the
//! merge a backup's feeds go through on restore.

use omnimem_engine::feeds_file::{
    Feed, MAX_IMPORTED_FEEDS, is_web_url, load, merge, save, scalar, validate_feed,
};
use serde_json::{Value, json};

fn feed(value: &Value) -> Feed {
    value.as_object().cloned().unwrap()
}

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "omnimem-feeds-test-{tag}-{}",
        ulid::Ulid::generate()
    ))
}

#[test]
fn load_reads_only_the_feed_mappings_and_reports_a_read_error() {
    let dir = tmp_dir("load");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("feeds.yml");

    std::fs::write(&path, "feeds: 42\n").unwrap();
    assert!(
        load(&path).unwrap().is_empty(),
        "a non-list feeds key is empty"
    );

    std::fs::write(
        &path,
        "feeds:\n  - https://a.example/rss\n  - url: https://b.example/rss\n    name: B\nother: true\n",
    )
    .unwrap();
    let loaded = load(&path).unwrap();
    assert_eq!(loaded.len(), 1, "only mappings are feeds");
    assert_eq!(loaded[0]["url"], "https://b.example/rss");

    // A path that isn't a readable file is an error, not an empty list.
    let err = load(&dir).unwrap_err();
    assert!(err.contains("could not read"), "{err}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn save_creates_the_folder_but_refuses_one_it_cannot() {
    let dir = tmp_dir("save");
    std::fs::create_dir_all(&dir).unwrap();

    let nested = dir.join("deep/nest/feeds.yml");
    save(&nested, &[feed(&json!({"url": "https://a.example/rss"}))]).unwrap();
    assert_eq!(load(&nested).unwrap().len(), 1);

    // A file where the folder would go: create_dir_all fails, the error says so.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "a file").unwrap();
    let err = save(&blocker.join("feeds.yml"), &[]).unwrap_err();
    assert!(err.contains("could not create"), "{err}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn scalars_read_like_python_str() {
    assert_eq!(scalar(&json!(true)), "True");
    assert_eq!(scalar(&json!(false)), "False");
    assert_eq!(scalar(&json!(null)), "");
    assert_eq!(scalar(&json!(42)), "42");
    assert_eq!(scalar(&json!("x")), "x");

    let f = validate_feed(&feed(
        &json!({"url": "https://a.example/rss", "name": true}),
    ))
    .unwrap();
    assert_eq!(f["name"], "True");
    let f = validate_feed(&feed(
        &json!({"url": "https://a.example/rss", "name": null}),
    ))
    .unwrap();
    assert!(!f.contains_key("name"), "a null name is empty, so dropped");
    let f = validate_feed(&feed(
        &json!({"url": "https://a.example/rss", "project": 7}),
    ))
    .unwrap();
    assert_eq!(f["project"], "7");
    // A number where a URL belongs is str() of it, and not a web URL.
    assert!(validate_feed(&feed(&json!({"url": 42}))).is_err());
    let f = validate_feed(&feed(
        &json!({"url": "https://a.example/rss", "topics": [true, null, 7, "x"]}),
    ))
    .unwrap();
    assert_eq!(f["topics"], json!(["True", "", "7", "x"]));
}

#[test]
fn validate_feed_applies_the_forms_rules() {
    let long = "x".repeat(201);
    let err = validate_feed(&feed(&json!({"url": "https://a/rss", "name": long}))).unwrap_err();
    assert!(err.contains("200 characters"), "{err}");
    let err = validate_feed(&feed(&json!({"url": "https://a/rss", "project": long}))).unwrap_err();
    assert!(err.contains("200 characters"), "{err}");
    let err = validate_feed(&feed(&json!({"url": "https://a/rss", "topics": "rust"}))).unwrap_err();
    assert!(err.contains("must be a list"), "{err}");
    let err = validate_feed(&feed(
        &json!({"url": "https://a/rss", "mode": "everything"}),
    ))
    .unwrap_err();
    assert!(err.contains("summary or digest"), "{err}");
    let err = validate_feed(&feed(&json!({"url": "https://a/rss", "mode": true}))).unwrap_err();
    assert!(err.contains("summary or digest"), "{err}");
    assert!(validate_feed(&feed(&json!({"url": "https://a/rss", "licence": "bogus"}))).is_err());
    let err = validate_feed(&feed(
        &json!({"url": "https://a/rss", "licence_note": "n".repeat(201)}),
    ))
    .unwrap_err();
    assert!(err.contains("200 characters"), "{err}");
    let err = validate_feed(&feed(&json!({"url": "https://a/rss", "skills": "rust"}))).unwrap_err();
    assert!(err.contains("mapping"), "{err}");
    let err = validate_feed(&feed(
        &json!({"url": "https://a/rss", "skills": {"rust": 99}}),
    ))
    .unwrap_err();
    assert!(err.contains("between 1 and 10"), "{err}");

    // A full feed keeps only the keys the list uses, trimmed.
    let f = validate_feed(&feed(&json!({
        "url": " https://a.example/rss ",
        "name": " A ",
        "topics": ["rust"],
        "mode": "digest",
        "project": "alpha",
        "licence": "cc-by-4.0",
        "licence_note": " CC BY 4.0 ",
        "skills": {"rust": 3},
        "extra": "dropped"
    })))
    .unwrap();
    assert_eq!(f["url"], "https://a.example/rss");
    assert_eq!(f["name"], "A");
    assert_eq!(f["licence"], "cc-by-4.0");
    assert_eq!(f["licence_note"], "CC BY 4.0");
    assert_eq!(f["skills"], json!({"rust": 3}));
    assert!(!f.contains_key("extra"));
}

#[test]
fn web_urls_are_http_and_https_only() {
    assert!(is_web_url("https://example.com/rss"));
    assert!(is_web_url("HTTP://example.com"));
    assert!(!is_web_url("https://"), "an empty rest is not a URL");
    assert!(!is_web_url("ftp://example.com"));
    assert!(!is_web_url("example.com"));
    assert!(
        !is_web_url("https://exa\tmple.com"),
        "control characters are not"
    );
}

#[test]
fn a_backup_past_the_import_cap_counts_the_rest_invalid() {
    let incoming: Vec<Value> = (0..=MAX_IMPORTED_FEEDS)
        .map(|i| json!({"url": format!("https://e{i}.example/rss")}))
        .collect();
    let (merged, report) = merge(&[], &incoming);
    assert_eq!(report.in_backup, MAX_IMPORTED_FEEDS + 1);
    assert_eq!(report.added, MAX_IMPORTED_FEEDS);
    assert_eq!(report.invalid, 1, "the feed past the cap is never checked");
    assert_eq!(merged.len(), MAX_IMPORTED_FEEDS);
}
