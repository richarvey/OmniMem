//! The session log index through the engine's backup and restore: it travels
//! once there is something to carry, and it comes back through the gate.

use std::path::PathBuf;
use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_scrub::{CleanText, RawText};
use omnimem_store::{NewSession, Origin, Store, StoredTurn};
use serde_json::{Value, json};

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        let mut v = vec![0.0f32; VECTOR_DIM];
        v[0] = 1.0;
        Ok(texts.iter().map(|_| v.clone()).collect())
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-daydream-backup-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn engine(dir: &std::path::Path) -> Engine {
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig {
            backup_dir: dir.to_owned(),
            ..EngineConfig::default()
        },
    )
}

#[test]
fn a_backup_carries_the_session_log_index_once_there_is_one() {
    let dir = scratch("carry");
    let source = engine(&dir);

    // Nothing read yet: the backup is the one every 6.x and 7.1 reader knows.
    source.dump_to_file(Some("before.json")).unwrap();
    let before = std::fs::read_to_string(dir.join("before.json")).unwrap();
    assert!(!before.contains("daydream"));
    assert!(
        source
            .restore_from_file("before.json", false)
            .unwrap()
            .get("daydream")
            .is_none()
    );

    let gate = source.scrub_gate().unwrap();
    let mut scan = gate.session();
    let id = scan.scan(&RawText::from("session-one"));
    let empty = scan.scan(&RawText::from(""));
    let report = scan.finish();
    source
        .store()
        .transcript_session_put(&NewSession {
            client: "claude-code",
            session_id: &id,
            client_version: &empty,
            models: &[],
            project: &empty,
            origin: Origin::Disk,
            started_at: None,
            ended_at: None,
            source_path: "s.jsonl",
            source_sha256: "sha",
            byte_start: 0,
            byte_end: 1,
            turn_count: 3,
            report: &report,
            gate: &gate,
            retain: Some((
                &[StoredTurn {
                    index: 0,
                    role: "user".into(),
                    ts: None,
                    text: CleanText::from_static("a blue circle"),
                    tool_calls: vec![],
                }],
                f64::MAX,
            )),
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap();

    source.dump_to_file(Some("after.json")).unwrap();
    let preview = source.restore_from_file("after.json", true).unwrap();
    assert_eq!(preview["daydream_in_backup"]["sessions"], 1);

    let fresh = engine(&dir);
    let restored = fresh.restore_from_file("after.json", false).unwrap();
    assert_eq!(restored["daydream"]["sessions"], 1);
    assert_eq!(fresh.store().transcript_session_count().unwrap(), 1);
    let session = fresh
        .store()
        .transcript_session_lookup("claude-code", "session-one")
        .unwrap()
        .unwrap();
    assert!(
        !session.retained,
        "the destination's default retention keeps no words"
    );
    assert!(
        !fresh
            .store()
            .dump_daydream()
            .unwrap()
            .unwrap()
            .to_string()
            .contains("a blue circle")
    );
    let again = fresh.restore_from_file("after.json", false).unwrap();
    assert_eq!(again["daydream"]["sessions"], 0);
    assert_eq!(again["daydream"]["sessions_already_present"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_backup_with_a_malformed_section_is_refused_whole() {
    let dir = scratch("malformed");
    let e = engine(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("bad.json"),
        json!({"metadata": {}, "data": {}, "daydream": ["not", "an", "object"]}).to_string(),
    )
    .unwrap();
    let result: Value = e.restore_from_file("bad.json", false).unwrap();
    assert_eq!(result["status"], "error");
    assert_eq!(result["message"], "Invalid backup daydream format");
    let _ = std::fs::remove_dir_all(&dir);
}
