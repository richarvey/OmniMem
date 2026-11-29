//! Backup import and export against 6.x-shaped data.

use std::path::PathBuf;

use omnimem_core::{EmbeddingError, Namespace, TextEmbedder, VECTOR_DIM};
use omnimem_scrub::{CleanText, RawText};
use omnimem_store::{
    BackupFile, Fields, NewSession, Origin, ScrubRuleKind, SearchFilter, Store, StoreError,
    discovery_text, read_backup, write_backup,
};
use serde_json::json;

/// Deterministic bag-of-words vectors, so tests can predict nearest neighbours.
struct Fake;

fn fake_vector(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; VECTOR_DIM];
    for word in text.split_whitespace() {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in word.to_lowercase().bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        v[(h % VECTOR_DIM as u64) as usize] += 1.0;
    }
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in &mut v {
            *x /= n;
        }
    } else {
        v[0] = 1.0;
    }
    v
}

impl TextEmbedder for Fake {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|t| fake_vector(t)).collect())
    }
}

struct WrongSize;

impl TextEmbedder for WrongSize {
    fn dimension(&self) -> usize {
        768
    }
    fn embed_texts(&self, _: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        unreachable!()
    }
}

fn fields(pairs: &[(&str, &str)]) -> Fields {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A backup exactly as 6.5 would have written it: strings everywhere, no
/// licence, provenance or v7 fields.
fn legacy_backup() -> BackupFile {
    let recent = now() - 3600.0;
    BackupFile::from_value(json!({
        "metadata": {"exported_at": "2026-07-01T00:00:00Z", "total_keys": 8, "version": "6.5.1"},
        "data": {
            "mem:episodic:01A": {"content": "valkey search tag filters", "state": "active", "updated_at": "100.0", "tags": "[\"valkey\"]"},
            "mem:knowledge:art": {"content": "an article about rust", "feed_name": "This Week in Rust", "updated_at": "100.0"},
            "mem:knowledge:fact": {"content": "a fact", "enriched_from": "mem:episodic:01A", "updated_at": "100.0"},
            "mem:skill:gen:python-local": {"name": "python-local", "description": "Python work", "domain": "python", "body": "---", "updated_at": "100.0"},
            "topics:suppressed": {"_type": "set", "members": ["alpine"]},
            "meta:tool_metrics:recall": {"call_count": "12"},
            (format!("log:recall:{recent}")): {"query": "q", "timestamp": recent.to_string()},
            "log:recall:1000.0": {"query": "ancient", "timestamp": "1000.0"},
            "secret:nope": {"x": "y"}
        }
    }))
    .unwrap()
}

#[test]
fn a_legacy_backup_imports_migrates_and_embeds() {
    let store = Store::open_in_memory().unwrap();
    let mut calls = Vec::new();
    let report = store
        .restore_backup(&legacy_backup(), Some(&Fake), &mut |done, total| {
            calls.push((done, total));
        })
        .unwrap();

    assert_eq!(report.memories, 4);
    assert_eq!(report.sets, 1);
    assert_eq!(
        report.other_records, 2,
        "tool metrics and the recent recall log"
    );
    assert_eq!(report.skipped_expired, 1);
    assert_eq!(report.skipped_invalid, 1);
    assert_eq!(report.embedded, 4, "skills embed their discovery text");
    assert_eq!(calls.last(), Some(&(4, 4)));

    let episodic = store.get("mem:episodic:01A").unwrap().unwrap();
    assert_eq!(episodic["licence"], "own");
    assert_eq!(episodic["provenance"], "concluded");
    assert_eq!(episodic["epoch"], "1");
    let article = store.get("mem:knowledge:art").unwrap().unwrap();
    assert_eq!(article["licence"], "unknown");
    assert_eq!(article["provenance"], "retrieved");
    assert_eq!(article["project"], "RSS");
    assert_eq!(
        store.get("mem:knowledge:fact").unwrap().unwrap()["licence"],
        "own"
    );

    assert_eq!(store.set_members("topics:suppressed").unwrap(), ["alpine"]);
    assert_eq!(
        store
            .hash_get_all("meta:tool_metrics:recall")
            .unwrap()
            .unwrap()["call_count"],
        "12"
    );

    let skill_vector = store
        .get_vectors_multi(&["mem:skill:gen:python-local".to_owned()])
        .remove(0)
        .unwrap();
    assert_eq!(
        skill_vector,
        fake_vector(&discovery_text("python-local", "Python work", "python"))
    );

    let hits = store
        .search(
            Namespace::Episodic,
            &fake_vector("valkey search tag filters"),
            3,
            &SearchFilter::default(),
            None,
        )
        .unwrap();
    assert_eq!(hits[0].key, "mem:episodic:01A");
    assert!(hits[0].similarity() > 0.999);
}

/// A 6.x store can hold a memory no search returns, even for its own
/// content: the hash is there, but its vector is missing or stale (found on
/// a `mem:project:` ULID memory, the kind `remember(namespace="project")`
/// writes). Import never takes a vector from the file, it embeds the
/// content, so such a memory recalls normally once it's here.
#[test]
fn an_imported_memory_is_found_by_its_own_content_whatever_vector_it_had() {
    let store = Store::open_in_memory().unwrap();
    let key = "mem:project:01KMRTDCHH64ZNSKKZTGHEWQ05".to_owned();
    let content = "omnimem desktop app ships a tray icon and a settings window";
    let backup = BackupFile::from_value(json!({
        "metadata": {"exported_at": "2026-10-19T00:00:00Z", "total_keys": 2, "version": "6.7.1"},
        "data": {
            (key.clone()): {"content": content, "project": "omnimem", "state": "active", "updated_at": "100.0", "vector": "AAAA"},
            "mem:project:01KMRTDCHH64ZNSKKZTGHEWQ06": {"content": "an unrelated note about feeds", "project": "omnimem", "state": "active", "updated_at": "100.0"}
        }
    }))
    .unwrap();
    let report = store
        .restore_backup(&backup, Some(&Fake), &mut |_, _| {})
        .unwrap();
    assert_eq!(report.embedded, 2);

    assert!(!store.get(&key).unwrap().unwrap().contains_key("vector"));
    assert_eq!(
        store
            .get_vectors_multi(std::slice::from_ref(&key))
            .remove(0),
        Some(fake_vector(content))
    );
    let hits = store
        .search(
            Namespace::Project,
            &fake_vector(content),
            5,
            &SearchFilter::default(),
            None,
        )
        .unwrap();
    assert_eq!(hits[0].key, key);
    assert!(hits[0].similarity() > 0.999);
}

#[test]
fn newer_records_in_the_store_win() {
    let store = Store::open_in_memory().unwrap();
    store
        .set_fields(
            "mem:episodic:01A",
            &fields(&[("content", "edited since"), ("updated_at", "500.0")]),
        )
        .unwrap();
    store
        .set_fields(
            "mem:knowledge:art",
            &fields(&[("content", "stale"), ("updated_at", "50.0")]),
        )
        .unwrap();
    let report = store
        .restore_backup(&legacy_backup(), None, &mut |_, _| {})
        .unwrap();
    assert_eq!(report.skipped_older, 1);
    assert_eq!(
        store.get("mem:episodic:01A").unwrap().unwrap()["content"],
        "edited since"
    );
    assert_eq!(
        store.get("mem:knowledge:art").unwrap().unwrap()["content"],
        "an article about rust"
    );
    assert_eq!(report.embedded, 0, "no embedder, no vectors");
}

#[test]
fn suppression_reasons_travel_in_a_backup() {
    let source = Store::open_in_memory().unwrap();
    source
        .hash_set(
            "topics:suppressed:reasons",
            &Fields::from([("alpine".to_owned(), "musl trouble".to_owned())]),
        )
        .unwrap();
    let dump = source.dump().unwrap();
    assert_eq!(
        dump.data["topics:suppressed:reasons"],
        json!({"alpine": "musl trouble"})
    );

    let target = Store::open_in_memory().unwrap();
    target
        .restore_backup(&dump, Some(&Fake), &mut |_, _| {})
        .unwrap();
    assert_eq!(
        target
            .hash_get_all("topics:suppressed:reasons")
            .unwrap()
            .unwrap()["alpine"],
        "musl trouble"
    );
}

#[test]
fn export_then_import_round_trips() {
    let source = Store::open_in_memory().unwrap();
    source
        .restore_backup(&legacy_backup(), Some(&Fake), &mut |_, _| {})
        .unwrap();
    let dump = source.dump().unwrap();
    assert_eq!(dump.metadata["namespaces"]["episodic"], 1);
    assert_eq!(dump.metadata["namespaces"]["skill"], 1);
    assert_eq!(
        dump.data["topics:suppressed"],
        json!({"_type": "set", "members": ["alpine"]})
    );
    assert!(dump.data.keys().all(|k| !k.starts_with("secret:")));

    let path = std::env::temp_dir().join(format!(
        "omnimem-backup-roundtrip-{}.json",
        std::process::id()
    ));
    write_backup(&path, &dump).unwrap();
    let read = read_backup(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(read.data, dump.data);

    let target = Store::open_in_memory().unwrap();
    target
        .restore_backup(&read, Some(&Fake), &mut |_, _| {})
        .unwrap();
    for key in source.scan_prefix("mem:").unwrap() {
        let mut expected = source.get(&key).unwrap().unwrap();
        let mut actual = target.get(&key).unwrap().unwrap();
        // Identity travels with the record; nothing else may change either.
        assert_eq!(
            expected.remove("origin_id"),
            actual.remove("origin_id"),
            "{key}"
        );
        assert_eq!(expected, actual, "{key}");
    }
    assert_eq!(target.vector_count(Namespace::Knowledge), 2);
}

#[test]
fn an_embedder_of_the_wrong_size_is_refused_before_writing() {
    let store = Store::open_in_memory().unwrap();
    assert!(matches!(
        store.restore_backup(&legacy_backup(), Some(&WrongSize), &mut |_, _| {}),
        Err(StoreError::DimensionMismatch {
            expected: 384,
            got: 768
        })
    ));
    assert!(store.scan_prefix("mem:").unwrap().is_empty());
}

#[test]
fn feeds_travel_in_a_backup_only_when_it_has_them() {
    let dir = std::env::temp_dir().join(format!("omnimem-store-feeds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut with = BackupFile::from_value(json!({"metadata": {}, "data": {}})).unwrap();
    assert_eq!(with.feeds, None, "a 6.x backup has no feeds");
    let without = with.clone();
    with.feeds = Some(vec![json!({"url": "https://a.example/rss", "name": "A"})]);

    write_backup(&dir.join("with.json"), &with).unwrap();
    write_backup(&dir.join("without.json"), &without).unwrap();
    assert_eq!(read_backup(&dir.join("with.json")).unwrap(), with);
    assert_eq!(read_backup(&dir.join("without.json")).unwrap(), without);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("without.json")).unwrap()).unwrap();
    assert!(
        raw.get("feeds").is_none(),
        "no feeds key unless there are feeds"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_backups_are_reported() {
    assert!(matches!(
        BackupFile::from_value(json!({"data": {}, "feeds": "not a list"})),
        Err(StoreError::Backup(_))
    ));
    assert!(matches!(
        BackupFile::from_value(json!([1, 2])),
        Err(StoreError::Backup(_))
    ));
    assert!(matches!(
        BackupFile::from_value(json!({"metadata": {}})),
        Err(StoreError::Backup(_))
    ));
}

/// #39: a restore may lower a memory's trust but never raise it, and a new
/// extracted fact that says it is accepted comes in as a candidate.
#[test]
fn a_restore_never_raises_trust() {
    let store = Store::open_in_memory().unwrap();
    store.set_audit_level(omnimem_store::AuditLevel::Lifecycle);
    let seed = [
        (
            "mem:knowledge:cand",
            vec![
                ("content", "a fact"),
                ("enriched_from", "mem:episodic:src"),
                ("updated_at", "100.0"),
            ],
        ),
        (
            "mem:knowledge:implicit",
            vec![
                ("content", "a second fact"),
                ("enriched_from", "mem:episodic:source"),
                ("updated_at", "100.0"),
            ],
        ),
        (
            "mem:episodic:disp",
            vec![
                ("content", "disputed"),
                ("trust", "disputed"),
                ("trust_prior", ""),
                ("updated_at", "100.0"),
            ],
        ),
        (
            "mem:episodic:rej",
            vec![
                ("content", "wrong"),
                ("trust", "rejected"),
                ("retired_at", "90.0"),
                ("updated_at", "100.0"),
            ],
        ),
        (
            "mem:episodic:ok",
            vec![("content", "believed"), ("updated_at", "100.0")],
        ),
    ];
    for (key, f) in &seed {
        store.set_fields(key, &fields(f)).unwrap();
    }
    let backup = BackupFile::from_value(json!({
        "metadata": {"version": "7.0.11"},
        "data": {
            // Each newer than the store's, each offering a higher trust.
            "mem:knowledge:cand": {"content": "a fact, edited", "enriched_from": "mem:episodic:src", "trust": "accepted", "updated_at": "200.0"},
            // Candidate was implicit. Clearing the extraction source would
            // make its implicit trust accepted without ever spelling it.
            "mem:knowledge:implicit": {"enriched_from": "", "updated_at": "200.0"},
            "mem:episodic:disp": {"content": "disputed", "trust": "accepted", "updated_at": "200.0"},
            "mem:episodic:rej": {"content": "wrong", "trust": "candidate", "retired_at": "", "updated_at": "200.0"},
            // A lower trust is applied.
            "mem:episodic:ok": {"content": "believed", "trust": "rejected", "updated_at": "200.0"},
            // New to the store: an extracted fact is capped at candidate,
            // anything else keeps what its row says.
            "mem:knowledge:newfact": {"content": "new fact", "enriched_from": "mem:episodic:src", "trust": "accepted", "updated_at": "200.0"},
            "mem:episodic:newnote": {"content": "new note", "trust": "accepted", "updated_at": "200.0"}
        }
    }))
    .unwrap();
    let report = store.restore_backup(&backup, None, &mut |_, _| {}).unwrap();
    let trust = |key: &str| omnimem_store::trust_of(&store.get(key).unwrap().unwrap()).to_owned();
    assert_eq!(trust("mem:knowledge:cand"), "candidate");
    assert_eq!(trust("mem:knowledge:implicit"), "candidate");
    assert_eq!(trust("mem:episodic:disp"), "disputed");
    assert_eq!(trust("mem:episodic:rej"), "rejected");
    assert_eq!(
        store.get("mem:episodic:rej").unwrap().unwrap()["retired_at"],
        "90.0"
    );
    assert_eq!(
        trust("mem:episodic:ok"),
        "rejected",
        "a lower trust is applied"
    );
    assert_eq!(trust("mem:knowledge:newfact"), "candidate");
    assert_eq!(trust("mem:episodic:newnote"), "accepted");
    assert_eq!((report.trust_kept, report.trust_capped), (4, 1));
    // The rest of a refused row still lands.
    assert_eq!(
        store.get("mem:knowledge:cand").unwrap().unwrap()["content"],
        "a fact, edited"
    );

    // Each refusal is in the audit log.
    let rows = store
        .audit_entries(&omnimem_store::AuditQuery {
            action: Some("restore_trust_refused".to_owned()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), 4);
    let disp = rows.iter().find(|r| r.key == "mem:episodic:disp").unwrap();
    assert_eq!(
        (disp.to["trust"].as_str(), disp.to["trust_offered"].as_str()),
        (Some("disputed"), Some("accepted"))
    );
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-store-backup-tests-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Records the 6.x store would never write still arrive in a file: each is
/// counted or converted, and none aborts the restore.
#[test]
fn odd_records_are_counted_converted_or_skipped() {
    let store = Store::open_in_memory().unwrap();
    store
        .set_add("meta:clash", &["already-a-set".to_owned()])
        .unwrap();
    let recent = now() - 60.0;
    let backup = BackupFile::from_value(json!({
        "metadata": {},
        "data": {
            "meta:not-an-object": 42,
            "mem:episodic:set": {"_type": "set", "members": ["a"]},
            "meta:mixed": {"n": 5, "b": true, "gone": null, "arr": [1], "s": "x"},
            "meta:all-null": {"gone": null},
            "topics:mixed": {"_type": "set", "members": [1, null, "a"]},
            "topics:empty": {"_type": "set"},
            "meta:clash": {"n": "1"},
            "mem:episodic:nodate": {"content": "no timestamp"},
            "log:recall:not-a-stamp": {"query": "q"},
            "log:recall:1000.5": {"timestamp": "soon"},
            "log:recall:3": {"query": "q", "timestamp": "NaN"},
            (format!("log:recall:{recent}")): {"query": "fresh", "timestamp": recent.to_string()},
        }
    }))
    .unwrap();
    let report = store.restore_backup(&backup, None, &mut |_, _| {}).unwrap();
    assert_eq!(
        report.skipped_invalid, 4,
        "a scalar, a set under mem:, a hash over a set, a NaN log"
    );
    assert_eq!(report.memories, 1, "the memory with no updated_at lands");
    assert_eq!(report.other_records, 3);
    assert_eq!(report.skipped_expired, 1);
    assert_eq!(report.sets, 1, "an empty member list writes nothing");

    // Non-string fields become their JSON text; a null drops the field, and
    // a record of only nulls writes nothing at all.
    let mixed = store.hash_get_all("meta:mixed").unwrap().unwrap();
    assert_eq!(mixed["n"], "5");
    assert_eq!(mixed["b"], "true");
    assert_eq!(mixed["arr"], "[1]");
    assert_eq!(mixed["s"], "x");
    assert!(!mixed.contains_key("gone"));
    assert!(store.hash_get_all("meta:all-null").unwrap().is_none());

    // Set members go through the same conversion.
    assert_eq!(store.set_members("topics:mixed").unwrap(), ["1", "a"]);
    assert!(store.set_members("topics:empty").unwrap().is_empty());
    assert_eq!(
        store.set_members("meta:clash").unwrap(),
        ["already-a-set"],
        "the hash that clashed left the set alone"
    );

    assert_eq!(
        store.get("mem:episodic:nodate").unwrap().unwrap()["content"],
        "no timestamp"
    );
    // A recall log whose stamp isn't a number gets no expiry; a fresh one
    // does, and a past one is dropped.
    assert!(
        store
            .hash_get_all("log:recall:not-a-stamp")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .hash_get_all(&format!("log:recall:{recent}"))
            .unwrap()
            .is_some()
    );
    assert!(store.hash_get_all("log:recall:1000.5").unwrap().is_none());
    assert!(store.hash_get_all("log:recall:3").unwrap().is_none());
}

/// An embedder that returns the wrong shape fails the embed, after the rows
/// have committed (a re-run repairs them, as the unit test above shows).
struct ShortOutput;

impl TextEmbedder for ShortOutput {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .take(texts.len().saturating_sub(1))
            .map(|_| vec![1.0; VECTOR_DIM])
            .collect())
    }
}

struct WrongDimVector;

impl TextEmbedder for WrongDimVector {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|_| vec![0.0; 3]).collect())
    }
}

#[test]
fn an_embedder_returning_the_wrong_shape_fails_the_embed() {
    let data = json!({
        "mem:episodic:a": {"content": "alpha", "updated_at": "10"},
        "mem:episodic:b": {"content": "beta", "updated_at": "10"},
    });
    let backup = || BackupFile::from_value(json!({"metadata": {}, "data": data.clone()})).unwrap();

    let store = Store::open_in_memory().unwrap();
    let err = store
        .restore_backup(&backup(), Some(&ShortOutput), &mut |_, _| {})
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::Embedding(m) if m.contains("asked for 2 vectors, got 1")),
        "{err}"
    );
    assert_eq!(store.vector_count(Namespace::Episodic), 0);

    let store = Store::open_in_memory().unwrap();
    let err = store
        .restore_backup(&backup(), Some(&WrongDimVector), &mut |_, _| {})
        .unwrap_err();
    assert!(
        matches!(
            &err,
            StoreError::DimensionMismatch {
                expected: 384,
                got: 3
            }
        ),
        "{err}"
    );
}

#[test]
fn memories_without_text_are_counted_not_embedded() {
    let store = Store::open_in_memory().unwrap();
    let backup = BackupFile::from_value(json!({
        "metadata": {},
        "data": {
            "mem:episodic:bare": {"note": "no content", "updated_at": "10"},
            "mem:skill:gen:bare": {"body": "---", "updated_at": "10"},
            "mem:skill:gen:named": {"name": "just-a-name", "updated_at": "10"},
            "mem:episodic:real": {"content": "has words", "updated_at": "10"},
        }
    }))
    .unwrap();
    let report = store
        .restore_backup(&backup, Some(&Fake), &mut |_, _| {})
        .unwrap();
    assert_eq!(report.memories, 4);
    assert_eq!(
        report.not_embedded, 2,
        "no content, and a skill with no name"
    );
    assert_eq!(
        report.embedded, 2,
        "the content memory, and the skill's discovery text"
    );
    assert_eq!(store.vector_count(Namespace::Skill), 1);
    assert_eq!(
        store
            .get_vectors_multi(&["mem:skill:gen:named".to_owned()])
            .remove(0),
        Some(fake_vector(&discovery_text("just-a-name", "", "")))
    );
}

/// The dump carries the hash and set families, and nothing else: a string kv
/// is not a record, and neither is a key outside the backup families.
#[test]
fn a_dump_carries_hashes_and_sets_but_not_strings_or_foreign_families() {
    let store = Store::open_in_memory().unwrap();
    store.hash_set("topics:h", &fields(&[("a", "1")])).unwrap();
    store.set_add("topics:s", &["m".to_owned()]).unwrap();
    store.string_set("meta:session", "abc", None).unwrap();
    store.string_set("qexp:cache", "v", None).unwrap();
    store.set_add("queue:enrich", &["j".to_owned()]).unwrap();
    let dump = store.dump().unwrap();
    assert_eq!(dump.data["topics:h"], json!({"a": "1"}));
    assert_eq!(
        dump.data["topics:s"],
        json!({"_type": "set", "members": ["m"]})
    );
    for key in ["meta:session", "qexp:cache", "queue:enrich"] {
        assert!(!dump.data.contains_key(key), "{key} is not a backup record");
    }
}

#[test]
fn read_backup_reports_a_missing_file_and_bad_json() {
    let dir = scratch("read");
    std::fs::create_dir_all(&dir).unwrap();
    let err = read_backup(&dir.join("nope.json")).unwrap_err();
    assert!(
        matches!(&err, StoreError::Io { path, .. } if path.contains("nope.json")),
        "{err}"
    );
    let bad = dir.join("bad.json");
    std::fs::write(&bad, "{not json").unwrap();
    let err = read_backup(&bad).unwrap_err();
    assert!(
        matches!(&err, StoreError::Backup(m) if m.contains("is not valid JSON")),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_top_level_sections_are_refused() {
    assert!(matches!(
        BackupFile::from_value(json!({"data": {}, "audit": 42})),
        Err(StoreError::Backup(m)) if m.contains("`audit` is not a list")
    ));
    assert!(matches!(
        BackupFile::from_value(json!({"data": {}, "daydream": [1]})),
        Err(StoreError::Backup(m)) if m.contains("`daydream` is not an object")
    ));
    // An explicit null is the same as an absent key.
    let file =
        BackupFile::from_value(json!({"data": {}, "feeds": null, "audit": null, "daydream": null}))
            .unwrap();
    assert!(file.feeds.is_none() && file.audit.is_none() && file.daydream.is_none());
}

/// `write_backup` fails cleanly when the file can't be started, and leaves
/// no partial behind.
#[test]
fn a_write_that_cannot_start_fails_without_leaving_a_partial() {
    let dir = scratch("write-fails");
    std::fs::create_dir_all(&dir).unwrap();
    let empty = BackupFile::from_value(json!({"metadata": {}, "data": {}})).unwrap();

    // A regular file where a directory is needed: create_dir_all fails.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let err = write_backup(&blocker.join("sub/b.json"), &empty).unwrap_err();
    assert!(
        matches!(&err, StoreError::Io { path, .. } if path.contains("blocker")),
        "{err}"
    );

    // The would-be partial name already exists (as a directory), so the
    // exclusive create fails after the parent check passed.
    let path = dir.join("c.json");
    for n in 0..256 {
        std::fs::create_dir(
            path.with_extension(format!("json.{}.{n}.partial", std::process::id())),
        )
        .unwrap();
    }
    let err = write_backup(&path, &empty).unwrap_err();
    assert!(
        matches!(&err, StoreError::Io { path: p, .. } if p.contains("c.json")),
        "{err}"
    );
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A path with no directory part skips the parent creation entirely.
#[test]
fn a_backup_can_be_written_to_a_bare_filename() {
    let path = PathBuf::from(format!("omnimem-backup-bare-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let file =
        BackupFile::from_value(json!({"metadata": {}, "data": {"meta:a": {"n": "1"}}})).unwrap();
    write_backup(&path, &file).unwrap();
    assert_eq!(read_backup(&path).unwrap(), file);
    let _ = std::fs::remove_file(&path);
}

/// A row whose stored JSON is corrupt fails the dump (or the restore that
/// touches it) with the key named, and a failed restore writes nothing.
#[test]
fn a_corrupt_row_fails_the_dump_or_the_restore_that_touches_it() {
    let dir = scratch("corrupt");
    let path = dir.join("store.db");
    let store = Store::open(&path).unwrap();
    store
        .set_fields(
            "mem:episodic:a",
            &fields(&[("content", "x"), ("updated_at", "1")]),
        )
        .unwrap();
    store.hash_set("meta:x", &fields(&[("n", "1")])).unwrap();
    store.set_add("topics:bad", &["m".to_owned()]).unwrap();
    store.hash_set("meta:bad", &fields(&[("n", "1")])).unwrap();

    // kv CHECKs json_valid(value), so the corrupt rows are planted with that
    // check off on the writing connection; the store's own reads are what
    // notice. (memories.fields cannot be corrupted this way: created_at is a
    // virtual generated column that re-parses fields on every write.)
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();

    raw.execute("UPDATE kv SET value = 'nope' WHERE key = 'meta:x'", [])
        .unwrap();
    let err = store.dump().unwrap_err();
    assert!(
        matches!(&err, StoreError::CorruptRecord { key, .. } if key == "meta:x"),
        "{err}"
    );

    raw.execute("UPDATE kv SET value = 'nope' WHERE key = 'topics:bad'", [])
        .unwrap();
    raw.execute("UPDATE kv SET value = 'nope' WHERE key = 'meta:bad'", [])
        .unwrap();
    let with_set = BackupFile::from_value(json!({
        "metadata": {},
        "data": {
            "meta:ok": {"n": "3"},
            "topics:bad": {"_type": "set", "members": ["x"]},
        }
    }))
    .unwrap();
    let err = store
        .restore_backup(&with_set, None, &mut |_, _| {})
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::CorruptRecord { key, .. } if key == "topics:bad"),
        "{err}"
    );
    assert!(
        store.hash_get_all("meta:ok").unwrap().is_none(),
        "the failed transaction wrote nothing"
    );

    let with_hash = BackupFile::from_value(json!({
        "metadata": {},
        "data": {"meta:bad": {"n": "2"}}
    }))
    .unwrap();
    let err = store
        .restore_backup(&with_hash, None, &mut |_, _| {})
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::CorruptRecord { key, .. } if key == "meta:bad"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The daydream section travels in the file whole, but `restore_backup`
/// leaves it alone: only `restore_daydream`, through the gate, merges it,
/// with rules switched off and the session quarantined for a person.
#[test]
fn daydream_travels_in_a_backup_and_returns_only_through_the_gate() {
    let dir = scratch("daydream");
    let source = Store::open_in_memory().unwrap();
    source
        .scrub_rule_add(
            ScrubRuleKind::Rules,
            "house.toml",
            "[[rules]]\nid = \"house-token\"\nregex = '''\\bomm_[a-z0-9]{12}\\b'''\nblockAt = 1\n",
        )
        .unwrap();
    // One blocked segment is enough here: the gate is built with a quarantine
    // threshold of one.
    let gate = source
        .gate_builder()
        .unwrap()
        .quarantine_blocks(1)
        .build()
        .unwrap();
    let mut scan = gate.session();
    let session_id = scan.scan(&RawText::from("s1"));
    let empty = scan.scan(&RawText::from(""));
    // One blocked segment reaches the threshold of one.
    let _blocked = scan.scan(&RawText::from("omm_aaaaaaaaaaaa"));
    let report = scan.finish();
    assert!(
        report.quarantined,
        "the planted token blocks the session: {report:?}"
    );
    source
        .transcript_session_put(&NewSession {
            client: "claude-code",
            session_id: &session_id,
            client_version: &empty,
            models: &[],
            project: &empty,
            origin: Origin::Disk,
            started_at: Some(1.0),
            ended_at: None,
            source_path: "s.jsonl",
            source_sha256: "sha-1",
            byte_start: 0,
            byte_end: 3,
            turn_count: 1,
            report: &report,
            gate: &gate,
            retain: None,
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap();

    let mut file = source.dump().unwrap();
    let section = file.daydream.clone().unwrap();
    assert_eq!(section["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(section["scrub_rules"].as_array().unwrap().len(), 1);
    file.feeds = Some(vec![json!({"url": "https://a.example/rss", "name": "A"})]);

    // Written and read back whole, feeds and daydream both present.
    let path = dir.join("with-daydream.json");
    write_backup(&path, &file).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"daydream\"") && raw.contains("\"feeds\""));
    let read = read_backup(&path).unwrap();
    // The whole file round-trips, apart from the wall-clock floats the dump
    // stamps (exported_at, imported_at, created_at), which a JSON writer
    // without float_roundtrip can lose a last digit on.
    let strip = |value: &mut serde_json::Value| {
        for stamp in ["exported_at", "imported_at", "created_at"] {
            if let Some(o) = value.as_object_mut() {
                o.remove(stamp);
            }
            if let Some(d) = value.get_mut("daydream").and_then(|d| d.as_object_mut()) {
                for key in ["sessions", "scrub_rules"] {
                    if let Some(rows) = d.get_mut(key).and_then(|a| a.as_array_mut()) {
                        for row in rows.iter_mut() {
                            if let Some(o) = row.as_object_mut() {
                                o.remove(stamp);
                            }
                        }
                    }
                }
            }
        }
    };
    let mut left = json!({ "metadata": read.metadata, "data": read.data, "feeds": read.feeds, "audit": read.audit, "daydream": read.daydream });
    let mut right = json!({ "metadata": file.metadata, "data": file.data.clone(), "feeds": file.feeds.clone(), "audit": file.audit.clone(), "daydream": file.daydream.clone() });
    strip(&mut left);
    strip(&mut right);
    assert_eq!(left, right);

    // restore_backup merges the records and leaves the section alone.
    let target = Store::open_in_memory().unwrap();
    target.restore_backup(&read, None, &mut |_, _| {}).unwrap();
    assert!(
        target.dump_daydream().unwrap().is_none(),
        "only restore_daydream merges the daydream section"
    );

    // Through the gate it lands: the session quarantined, the rule switched
    // off whatever the file said, and a second merge adds nothing.
    let target_gate = target.gate_builder().unwrap().build().unwrap();
    let merged = target
        .restore_daydream(read.daydream.as_ref().unwrap(), &target_gate, None)
        .unwrap();
    assert_eq!(
        (
            merged.sessions,
            merged.scrub_rules,
            merged.scrub_rules_switched_off
        ),
        (1, 1, 1)
    );
    let rules = target.scrub_rules().unwrap();
    assert_eq!(rules.len(), 1);
    assert!(!rules[0].enabled, "a rule from a file arrives switched off");
    let session = target
        .transcript_session_lookup("claude-code", "s1")
        .unwrap()
        .unwrap();
    assert!(session.quarantined, "a restored session waits for a person");
    let again = target
        .restore_daydream(read.daydream.as_ref().unwrap(), &target_gate, None)
        .unwrap();
    assert_eq!((again.sessions, again.sessions_already_present), (0, 1));
    assert_eq!(target.scrub_rules().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
