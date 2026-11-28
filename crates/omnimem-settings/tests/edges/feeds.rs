//! `/feeds`: a panel that hasn't been told where the reading list is, a
//! list that doesn't parse, and edits and uploads that are refused.

use omnimem_settings::Panel;

use crate::support::{
    get, landed, multipart, panel, post, said, scratch, text, torn_upload, upload,
};

const TWO_FEEDS: &str = "feeds:\n  - url: https://example.org/a.xml\n    name: A\n    licence: cc-by-4.0\n  - url: https://example.org/b.xml\n    name: B\n";

fn feed_form(name: &str, extra: &str) -> String {
    format!("name={name}&url=https%3A%2F%2Fexample.org%2F{name}.xml{extra}")
}

#[tokio::test]
async fn without_a_reading_list_every_feeds_route_says_so() {
    let (panel, _engine) = panel();
    let unknown = |response: axum::http::Response<Vec<u8>>| {
        assert_eq!(response.status(), 503, "{}", text(&response));
        assert!(text(&response).contains("location isn't known yet"));
    };
    unknown(get(&panel, "/feeds").await);
    unknown(get(&panel, "/feeds/0/edit").await);
    unknown(get(&panel, "/feeds/download").await);
    unknown(post(&panel, "/feeds/new", &feed_form("a", "")).await);
    unknown(post(&panel, "/feeds/0/edit", &feed_form("a", "")).await);
    unknown(post(&panel, "/feeds/0/delete", "").await);
    unknown(
        upload(
            &panel,
            "/feeds/upload",
            &[],
            Some(("file", "feeds.yml", b"feeds: []")),
        )
        .await,
    );
    // The form to add one needs no list, and no engine either.
    let blank = text(&get(&Panel::new(), "/feeds/new?error=Try+again").await);
    assert!(blank.contains("Add feed"), "{blank}");
}

#[tokio::test]
async fn a_list_that_does_not_parse_is_shown_as_broken_and_never_overwritten() {
    let dir = scratch("feeds-broken");
    let feeds = dir.0.join("feeds.yml");
    let broken = "feeds: [unclosed";
    std::fs::write(&feeds, broken).unwrap();
    let (panel, _engine) = panel();
    panel.set_feeds_path(feeds.clone());

    let list = text(&get(&panel, "/feeds").await);
    assert!(list.contains("is not valid YAML"), "{list}");

    let added = said(&post(&panel, "/feeds/new", &feed_form("a", "")).await);
    assert!(added.contains("is not valid YAML"), "{added}");
    let saved = said(&post(&panel, "/feeds/0/edit", &feed_form("a", "")).await);
    assert!(saved.contains("is not valid YAML"), "{saved}");
    let deleted = said(&post(&panel, "/feeds/0/delete", "").await);
    assert!(deleted.contains("is not valid YAML"), "{deleted}");
    assert_eq!(std::fs::read_to_string(&feeds).unwrap(), broken);

    // Its edit form finds no feed rather than failing.
    assert_eq!(get(&panel, "/feeds/0/edit").await.status(), 404);
}

#[tokio::test]
async fn edits_that_name_no_feed_or_a_bad_value_change_nothing() {
    let dir = scratch("feeds-edits");
    let feeds = dir.0.join("feeds.yml");
    std::fs::write(&feeds, TWO_FEEDS).unwrap();
    let (panel, _engine) = panel();
    panel.set_feeds_path(feeds.clone());

    // No name or address: back to the form.
    assert_eq!(
        landed(&post(&panel, "/feeds/1/edit", "name=&url=").await),
        "/feeds/1/edit"
    );
    // An index past the end goes back to the list.
    assert_eq!(
        landed(&post(&panel, "/feeds/9/edit", &feed_form("z", "")).await),
        "/feeds"
    );
    let refused = landed(
        &post(
            &panel,
            "/feeds/1/edit",
            &feed_form("b", "&skill_domain=rust&skill_influence=11"),
        )
        .await,
    );
    assert!(refused.starts_with("/feeds/1/edit?error="), "{refused}");
    let unknown_licence = landed(
        &post(
            &panel,
            "/feeds/1/edit",
            &feed_form("b", "&licence=whatever-you-like"),
        )
        .await,
    );
    assert!(
        unknown_licence.starts_with("/feeds/1/edit?error="),
        "{unknown_licence}"
    );
    assert_eq!(
        std::fs::read_to_string(&feeds).unwrap(),
        TWO_FEEDS,
        "a refused edit doesn't touch the file"
    );
    // Deleting what isn't there is not an error, and removes nothing.
    assert_eq!(landed(&post(&panel, "/feeds/9/delete", "").await), "/feeds");
    let kept = std::fs::read_to_string(&feeds).unwrap();
    assert!(
        kept.contains("https://example.org/a.xml") && kept.contains("https://example.org/b.xml"),
        "{kept}"
    );

    // A feed that declared no licence gains one, with its note.
    let form = feed_form("b", "&licence=open&licence_note=CC+BY+4.0");
    assert_eq!(
        landed(&post(&panel, "/feeds/1/edit", &form).await),
        "/feeds"
    );
    let written = std::fs::read_to_string(&feeds).unwrap();
    assert!(
        written.contains("licence: open") && written.contains("licence_note: CC BY 4.0"),
        "{written}"
    );
    assert!(written.contains("https://example.org/a.xml"), "{written}");

    // An identifier reads as its class on the form, the identifier as the note.
    let edit = text(&get(&panel, "/feeds/0/edit?error=Check+this").await);
    assert!(edit.contains(r#"<option value="open" selected>"#), "{edit}");
    assert!(edit.contains(r#"value="CC BY 4.0""#), "{edit}");
    assert!(edit.contains("Check this"), "{edit}");
}

#[tokio::test]
async fn a_download_needs_a_file_to_hand_over() {
    let dir = scratch("feeds-download");
    let (panel, _engine) = panel();
    panel.set_feeds_path(dir.0.join("feeds.yml"));
    assert_eq!(
        said(&get(&panel, "/feeds/download").await),
        "No feeds.yml file found"
    );
}

#[tokio::test]
async fn an_uploaded_list_is_checked_before_it_replaces_anything() {
    let dir = scratch("feeds-upload");
    let feeds = dir.0.join("feeds.yml");
    std::fs::write(&feeds, TWO_FEEDS).unwrap();
    let (panel, _engine) = panel();
    panel.set_feeds_path(feeds.clone());
    let send = |name: &'static str, data: &'static [u8]| {
        upload(&panel, "/feeds/upload", &[], Some(("file", name, data)))
    };

    let none = upload(&panel, "/feeds/upload", &[("note", "x")], None).await;
    assert_eq!(said(&none), "No file selected");
    assert_eq!(said(&send("", b"feeds: []").await), "No file selected");
    let torn = said(&multipart(&panel, "/feeds/upload", torn_upload()).await);
    assert!(torn.starts_with("The upload didn't arrive whole"), "{torn}");
    assert_eq!(
        said(&send("feeds", b"feeds: []").await),
        "Only .yml or .yaml files are accepted"
    );
    assert_eq!(
        said(&send("feeds.yml", b"feeds: one").await),
        "'feeds' must be a list"
    );
    assert_eq!(
        said(&send("feeds.yml", b"- just\n- a list\n").await),
        "YAML must contain a top-level 'feeds' key"
    );
    assert_eq!(
        said(
            &send(
                "feeds.yml",
                b"feeds:\n  - url: https://example.org/c.xml\n    name: C\n  - not a mapping\n"
            )
            .await
        ),
        "Feed 2: must be a mapping"
    );
    assert_eq!(
        std::fs::read_to_string(&feeds).unwrap(),
        TWO_FEEDS,
        "a refused upload leaves the list as it was"
    );

    let too_many: String = std::iter::once("feeds:\n".to_owned())
        .chain((0..501).map(|n| format!("  - url: https://example.org/{n}.xml\n    name: F{n}\n")))
        .collect();
    let refused = upload(
        &panel,
        "/feeds/upload",
        &[],
        Some(("file", "feeds.YAML", too_many.as_bytes())),
    )
    .await;
    assert_eq!(said(&refused), "At most 500 feeds can be uploaded at once");
    assert_eq!(std::fs::read_to_string(&feeds).unwrap(), TWO_FEEDS);
}

#[tokio::test]
async fn a_change_that_cannot_be_saved_is_reported_and_the_list_is_as_it_was() {
    let dir = scratch("feeds-unsaved");
    let feeds = dir.0.join("feeds.yml");
    std::fs::write(&feeds, TWO_FEEDS).unwrap();
    // The name the new file is written under is taken by a folder.
    std::fs::create_dir_all(dir.0.join("feeds.yml.partial").join("inside")).unwrap();
    let (panel, engine) = panel();
    panel.set_feeds_path(feeds.clone());

    let added = said(
        &post(
            &panel,
            "/feeds/new",
            &feed_form("c", "&skill_domain=rust&skill_influence=7"),
        )
        .await,
    );
    assert!(added.starts_with("could not write "), "{added}");
    let deleted = said(&post(&panel, "/feeds/0/delete", "").await);
    assert!(deleted.starts_with("could not write "), "{deleted}");
    assert_eq!(std::fs::read_to_string(&feeds).unwrap(), TWO_FEEDS);
    assert!(
        engine.load_feed_influences().is_empty(),
        "what wasn't saved isn't mirrored for the compiler either"
    );
}

#[tokio::test]
async fn an_upload_that_cannot_be_written_says_so() {
    let dir = scratch("feeds-unwritable");
    // A file where the list's folder should be.
    let blocker = dir.0.join("blocker");
    std::fs::write(&blocker, "in the way").unwrap();
    let (panel, _engine) = panel();
    panel.set_feeds_path(blocker.join("feeds.yml"));

    let sent = upload(
        &panel,
        "/feeds/upload",
        &[],
        Some(("file", "feeds.yml", b"feeds: []")),
    )
    .await;
    let failed = said(&sent);
    assert!(failed.starts_with("could not "), "{failed}");
    assert_eq!(std::fs::read(&blocker).unwrap(), b"in the way");
}
