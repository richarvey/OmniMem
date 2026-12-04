//! `/backups`: names and uploads that are refused, a backup that carries
//! the reading list and the audit log, and restores that say what they did
//! with each.

use std::path::PathBuf;
use std::sync::Arc;

use omnimem_engine::{Engine, EngineConfig, RememberOptions};
use omnimem_settings::Panel;

use crate::support::{
    Scratch, engine_with, get, is_starting, landed, multipart, post, said, scratch, text,
    torn_upload, upload,
};

struct Fixture {
    panel: Panel,
    engine: Arc<Engine>,
    backups: PathBuf,
    feeds: PathBuf,
    _dir: Scratch,
}

/// A panel whose engine keeps backups in a scratch folder, and knows where
/// the reading list is when `reading_list` is set.
fn setup(name: &str, reading_list: bool) -> Fixture {
    let dir = scratch(name);
    let backups = dir.0.join("backups");
    let feeds = dir.0.join("feeds.yml");
    let engine = engine_with(EngineConfig {
        backup_dir: backups.clone(),
        feeds_path: reading_list.then(|| feeds.clone()),
        ..EngineConfig::default()
    });
    let panel = Panel::new();
    panel.set_engine(engine.clone());
    Fixture {
        panel,
        engine,
        backups,
        feeds,
        _dir: dir,
    }
}

fn remember(engine: &Engine, content: &str) -> String {
    engine
        .remember(
            content,
            &RememberOptions {
                project: Some("omnimem"),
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

fn only_backup(f: &Fixture) -> String {
    let mut names: Vec<String> = std::fs::read_dir(&f.backups)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    names.remove(0)
}

#[tokio::test]
async fn every_backups_route_waits_for_the_engine() {
    let panel = Panel::new();
    for uri in [
        "/backups",
        "/backups/mine.json/preview",
        "/backups/mine.json/download",
    ] {
        assert!(is_starting(&get(&panel, uri).await), "GET {uri}");
    }
    for uri in [
        "/backups/create",
        "/backups/mine.json/restore",
        "/backups/mine.json/delete",
    ] {
        assert!(is_starting(&post(&panel, uri, "").await), "POST {uri}");
    }
    let sent = upload(
        &panel,
        "/backups/upload",
        &[],
        Some(("file", "mine.json", b"{}")),
    )
    .await;
    assert!(is_starting(&sent), "{}", text(&sent));
}

#[tokio::test]
async fn a_backup_can_carry_the_reading_list_and_the_audit_log() {
    let f = setup("backups-carry", true);
    remember(&f.engine, "A memory worth keeping");
    std::fs::write(
        &f.feeds,
        "feeds:\n  - url: https://example.org/a.xml\n    name: A\n",
    )
    .unwrap();

    let created = said(&post(&f.panel, "/backups/create", "feeds=1&audit=1").await);
    assert!(
        created.starts_with("Backup created: memory_backup_"),
        "{created}"
    );
    assert!(created.contains(" and 1 feed and "), "{created}");
    assert!(
        created.ends_with(" audit row)") || created.ends_with(" audit rows)"),
        "{created}"
    );
    let name = only_backup(&f);
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(f.backups.join(&name)).unwrap()).unwrap();
    assert_eq!(written["feeds"][0]["url"], "https://example.org/a.xml");
    assert!(written["audit"].is_array(), "{written}");

    // The preview counts both, and the list shows the file with its size.
    let preview = text(&get(&f.panel, &format!("/backups/{name}/preview")).await);
    assert!(
        preview.contains("1 (added if not already listed)"),
        "{preview}"
    );
    assert!(
        preview.contains("rows (added if not already in the log)"),
        "{preview}"
    );
    let list = text(&get(&f.panel, "/backups?message=Done&error=").await);
    assert!(list.contains(&name) && list.contains("Done"), "{list}");

    // Restored onto the store it came from: nothing is new.
    let restored = said(&post(&f.panel, &format!("/backups/{name}/restore"), "").await);
    assert!(
        restored.contains(". RSS feeds: 0 added, 1 already listed"),
        "{restored}"
    );
    assert!(
        restored.contains(". Audit log: 0 rows added, "),
        "{restored}"
    );
    assert!(restored.ends_with(" already there"), "{restored}");
}

#[tokio::test]
async fn two_feeds_and_no_audit_log_are_counted_as_such() {
    let f = setup("backups-two-feeds", true);
    std::fs::write(
        &f.feeds,
        "feeds:\n  - url: https://example.org/a.xml\n    name: A\n  - url: https://example.org/b.xml\n    name: B\n",
    )
    .unwrap();
    let created = said(&post(&f.panel, "/backups/create", "feeds=1").await);
    assert!(created.ends_with("(0 keys and 2 feeds)"), "{created}");
}

#[tokio::test]
async fn the_audit_rows_a_backup_carries_are_counted_one_or_many() {
    let f = setup("backups-audit-rows", false);
    let none = said(&post(&f.panel, "/backups/create", "audit=1").await);
    assert!(none.ends_with("(0 keys and 0 audit rows)"), "{none}");
    std::fs::remove_file(f.backups.join(only_backup(&f))).unwrap();

    f.engine
        .store()
        .merge_audit(&[serde_json::json!({
            "at": 1_757_000_000.5, "actor": "panel", "action": "forget", "key": "mem:episodic:01A",
        })])
        .unwrap();
    let one = said(&post(&f.panel, "/backups/create", "audit=1").await);
    assert!(one.ends_with("(0 keys and 1 audit row)"), "{one}");
}

#[tokio::test]
async fn a_reading_list_that_does_not_parse_fails_the_backup() {
    let f = setup("backups-bad-list", true);
    std::fs::write(&f.feeds, "feeds: [unclosed").unwrap();

    let failed = landed(&post(&f.panel, "/backups/create", "feeds=1").await);
    assert!(
        failed.starts_with("/backups?error=Backup%20failed%3A%20"),
        "{failed}"
    );
    assert!(failed.contains("not%20valid%20YAML"), "{failed}");
    assert!(
        std::fs::read_dir(&f.backups).unwrap().next().is_none(),
        "no file is left behind"
    );
    // Without the box ticked the list isn't read, so the backup is made.
    let made = said(&post(&f.panel, "/backups/create", "").await);
    assert!(made.starts_with("Backup created: "), "{made}");
}

#[tokio::test]
async fn uploads_without_a_usable_file_or_name_are_refused() {
    let f = setup("backups-uploads", false);
    let send = |name: &'static str, data: &'static [u8]| {
        upload(&f.panel, "/backups/upload", &[], Some(("file", name, data)))
    };

    let none = upload(&f.panel, "/backups/upload", &[("note", "x")], None).await;
    assert_eq!(said(&none), "No file selected");
    assert_eq!(said(&send("", b"{}").await), "No file selected");
    let torn = said(&multipart(&f.panel, "/backups/upload", torn_upload()).await);
    assert!(torn.starts_with("The upload didn't arrive whole"), "{torn}");

    // The engine's rule is case-sensitive, so this page's is too.
    assert_eq!(
        said(&send("mine.JSON", b"{}").await),
        "Only .json files are allowed"
    );
    // Nothing is left of the name once the unsafe characters are gone.
    assert_eq!(said(&send("%%%.json", b"{}").await), "Invalid filename");
    assert_eq!(
        said(&send("mine.json", b"{").await),
        "File is not valid JSON"
    );
    assert!(
        !f.backups.exists() || std::fs::read_dir(&f.backups).unwrap().next().is_none(),
        "a refused upload writes nothing"
    );

    // Characters a name may not have are dropped, and the rest kept.
    assert_eq!(
        said(&send("my backup (1).json", br#"{"data": {}}"#).await),
        "Uploaded mybackup1.json"
    );
    assert_eq!(
        std::fs::read(f.backups.join("mybackup1.json")).unwrap(),
        br#"{"data": {}}"#
    );
}

#[tokio::test]
async fn an_upload_never_replaces_a_backup_that_is_there() {
    let f = setup("backups-no-replace", false);
    let first = br#"{"data": {}, "metadata": {"version": "first"}}"#;
    let sent = upload(
        &f.panel,
        "/backups/upload",
        &[],
        Some(("file", "mine.json", first)),
    )
    .await;
    assert_eq!(said(&sent), "Uploaded mine.json");

    let again = upload(
        &f.panel,
        "/backups/upload",
        &[],
        Some(("file", "mine.json", br#"{"data": {}}"#)),
    )
    .await;
    assert_eq!(
        said(&again),
        "A backup named mine.json already exists. Rename the file and upload it again."
    );
    assert_eq!(std::fs::read(f.backups.join("mine.json")).unwrap(), first);
}

#[tokio::test]
async fn an_upload_that_cannot_be_written_says_so() {
    let dir = scratch("backups-unwritable");
    // A file where the backup folder's parent should be.
    let blocker = dir.0.join("blocker");
    std::fs::write(&blocker, "in the way").unwrap();
    let panel = Panel::new();
    panel.set_engine(engine_with(EngineConfig {
        backup_dir: blocker.join("backups"),
        ..EngineConfig::default()
    }));

    let sent = upload(
        &panel,
        "/backups/upload",
        &[],
        Some(("file", "mine.json", br#"{"data": {}}"#)),
    )
    .await;
    let failed = said(&sent);
    assert!(failed.starts_with("Upload failed: "), "{failed}");
    assert_eq!(std::fs::read(&blocker).unwrap(), b"in the way");
    // And the list is empty rather than an error page.
    let list = text(&get(&panel, "/backups").await);
    assert!(list.contains("No backup files found."), "{list}");
    // Making a backup needs the folder too, and that is the error page.
    let failed = post(&panel, "/backups/create", "").await;
    assert!(
        text(&failed).contains("creating the backup folder"),
        "{}",
        text(&failed)
    );
}

#[tokio::test]
async fn names_that_are_not_plain_backups_are_refused_on_every_route() {
    let f = setup("backups-names", false);
    std::fs::create_dir_all(&f.backups).unwrap();

    // Pages answer in place; actions go back to the list with the reason.
    assert_eq!(
        get(&f.panel, "/backups/..%2Fsecrets.json/preview")
            .await
            .status(),
        400
    );
    for action in ["restore", "delete"] {
        let refused = post(&f.panel, &format!("/backups/notes.txt/{action}"), "").await;
        assert_eq!(said(&refused), "Invalid filename", "{action}");
        let missing = post(&f.panel, &format!("/backups/missing.json/{action}"), "").await;
        assert_eq!(said(&missing), "Backup file not found", "{action}");
    }
    assert_eq!(
        said(&get(&f.panel, "/backups/spaced%20name.json/download").await),
        "Invalid filename"
    );
    assert_eq!(
        said(&get(&f.panel, "/backups/missing.json/download").await),
        "Backup file not found"
    );
    // A folder with a backup's name is not a backup.
    std::fs::create_dir_all(f.backups.join("folder.json")).unwrap();
    assert_eq!(
        get(&f.panel, "/backups/folder.json/preview").await.status(),
        404
    );
    let list = text(&get(&f.panel, "/backups").await);
    assert!(!list.contains("folder.json"), "{list}");
}

#[tokio::test]
async fn a_file_that_is_not_a_backup_is_neither_previewed_nor_restored() {
    let f = setup("backups-not-one", false);
    let key = remember(&f.engine, "Still here afterwards");
    std::fs::create_dir_all(&f.backups).unwrap();
    std::fs::write(f.backups.join("list.json"), "[1, 2, 3]").unwrap();
    std::fs::write(
        f.backups.join("foreign.json"),
        r#"{"data": {"oauth:token:abc": {"type": "string", "value": "x"}}}"#,
    )
    .unwrap();

    let preview = get(&f.panel, "/backups/list.json/preview").await;
    assert_eq!(preview.status(), 400);
    assert!(text(&preview).contains("Invalid backup file."));

    let restored = said(&post(&f.panel, "/backups/list.json/restore", "").await);
    assert_eq!(restored, "Restore failed: Invalid backup format");
    let foreign = said(&post(&f.panel, "/backups/foreign.json/restore", "").await);
    assert!(
        foreign.starts_with("Restore failed: Backup contains invalid key prefix"),
        "{foreign}"
    );
    assert!(f.engine.store().get(&key).unwrap().is_some());
}

#[tokio::test]
async fn a_restore_says_what_became_of_the_feeds_and_the_audit_log() {
    let carried = r#"{
        "metadata": {"version": "7.2.0"},
        "data": {},
        "feeds": [
            {"url": "https://example.org/a.xml", "name": "A"},
            {"url": "file:///etc/passwd", "name": "Not a feed"}
        ],
        "audit": [
            {"at": 1757000000.5, "actor": "panel", "action": "forget", "key": "mem:episodic:01A"},
            {"actor": "nobody"}
        ]
    }"#;

    // With a reading list: the good feed joins it, the bad one is counted.
    let f = setup("backups-restore-feeds", true);
    std::fs::create_dir_all(&f.backups).unwrap();
    std::fs::write(f.backups.join("carried.json"), carried).unwrap();
    let restored = said(&post(&f.panel, "/backups/carried.json/restore", "").await);
    assert_eq!(
        restored,
        "Restored 0 keys from carried.json (skipped 0). RSS feeds: 1 added, 0 already listed, \
         1 invalid and skipped. Audit log: 1 rows added, 1 already there"
    );
    let list = std::fs::read_to_string(&f.feeds).unwrap();
    assert!(list.contains("https://example.org/a.xml"), "{list}");
    assert!(!list.contains("passwd"), "{list}");
    let log = f.engine.store().export_audit().unwrap();
    assert!(
        log.iter()
            .any(|row| row["action"] == "forget" && row["key"] == "mem:episodic:01A"),
        "{log:?}"
    );

    // Without one, the memories are restored and the feeds are not.
    let f = setup("backups-restore-no-list", false);
    std::fs::create_dir_all(&f.backups).unwrap();
    std::fs::write(f.backups.join("carried.json"), carried).unwrap();
    let restored = said(&post(&f.panel, "/backups/carried.json/restore", "").await);
    assert!(
        restored.contains(
            ". RSS feeds not restored: This install has no reading list to restore feeds into"
        ),
        "{restored}"
    );
    assert!(!f.feeds.exists());
}
