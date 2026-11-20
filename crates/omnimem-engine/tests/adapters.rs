//! Every adapter's fixture through the whole import: found on disk, read by
//! its adapter (by bytes, or for a folder or a database by path), scrubbed,
//! recorded and daydreamed over. The adapters' own tests check what each
//! reads; this checks the engine can drive each one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::logs::{ImportOptions, scan_gate, scan_path};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_store::{Origin, Store};
use omnimem_transcripts::Client;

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

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../omnimem-transcripts/tests/fixtures")
}

/// Each client's fixture as its adapter would find it on a machine: the
/// folder its sessions are under.
fn roots() -> Vec<(Client, PathBuf)> {
    let f = fixtures();
    vec![
        (Client::ClaudeCode, f.join("claude-code/projects")),
        (Client::Codex, f.join("codex/sessions")),
        (Client::OpenCode, f.join("opencode/legacy-json")),
        (Client::Vibe, f.join("vibe/logs/session")),
        (
            Client::Copilot,
            f.join("copilot/user-data/User/workspaceStorage"),
        ),
        (Client::Cursor, f.join("cursor/projects")),
    ]
}

/// The made-up credentials the fixtures plant, by their starts, put
/// together here so the repository's own secret scan passes this file.
fn planted() -> Vec<String> {
    let rest = ["Zq8L", "kP0v", "Xa9T"].concat();
    ["sk_live_", "ghp_", "sk-ant-"]
        .iter()
        .map(|start| format!("{start}{rest}"))
        .collect()
}

#[test]
fn every_adapters_fixture_goes_through_the_whole_import() {
    for (client, root) in roots() {
        assert!(root.exists(), "{client}: no fixture at {}", root.display());
        let e = Engine::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(Flat),
            EngineConfig::default(),
        );
        let options = ImportOptions {
            client: Some(client),
            settled: true,
            ..ImportOptions::new(Origin::Disk)
        };
        let done = e.import_log_path(&root, &options).unwrap();
        assert!(done.errors.is_empty(), "{client}: {:?}", done.errors);
        assert!(
            done.files >= 1 && done.sessions_new >= 1 && done.turns >= 3,
            "{client}: {done:?}"
        );
        let counts = e.store().transcript_session_counts().unwrap();
        assert_eq!(counts[client.id()].0, done.sessions_new, "{client}");
        for session in e.store().transcript_sessions(100, 0).unwrap() {
            assert!(
                session.daydreamed_at.is_some(),
                "{client}: a session wasn't daydreamed over"
            );
            assert!(
                !session.source_sha256.is_empty(),
                "{client}: a session has nothing to be known by"
            );
        }

        // Nothing planted in the fixture is anywhere in the store.
        let dump = e.store().dump().unwrap();
        let all = format!(
            "{}{}",
            serde_json::to_string(&dump.data).unwrap(),
            serde_json::to_string(&dump.daydream).unwrap()
        );
        for secret in planted() {
            assert!(
                !all.contains(&secret),
                "{client}: a planted credential reached the store"
            );
        }
        assert!(
            done.findings.values().sum::<u64>() >= 1,
            "{client}: the gate found nothing in a fixture that plants two"
        );

        // Again, and nothing is new: by size and time for a file, by what a
        // session says for a folder or a database.
        let again = e.import_log_path(&root, &options).unwrap();
        assert_eq!(
            again.sessions_new + again.sessions_updated + again.sessions_appended,
            0,
            "{client}: {again:?}"
        );
        assert_eq!(
            e.store().transcript_session_counts().unwrap()[client.id()].0,
            done.sessions_new,
            "{client}"
        );

        // And a dry run finds the same sessions, writing nothing.
        let scan = scan_path(&root, Some(client), &scan_gate().unwrap());
        assert!(scan.errors.is_empty(), "{client}: {:?}", scan.errors);
        assert_eq!(scan.sessions, done.sessions_new, "{client}");
    }
}

#[test]
fn a_folder_of_several_clients_logs_is_read_each_by_its_own_adapter() {
    // No client named: each adapter finds its own files under the folder.
    let e = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    );
    let options = ImportOptions {
        settled: true,
        ..ImportOptions::new(Origin::Disk)
    };
    for (_, root) in roots() {
        let done = e.import_log_path(&root, &options).unwrap();
        assert!(
            done.errors.is_empty(),
            "{}: {:?}",
            root.display(),
            done.errors
        );
    }
    let counts = e.store().transcript_session_counts().unwrap();
    for (client, _) in roots() {
        assert!(
            counts.get(client.id()).is_some_and(|c| c.0 >= 1),
            "{client} read nothing: {counts:?}"
        );
    }
}

#[test]
fn cursors_own_store_is_not_replaced_by_its_thinner_transcript() {
    // Cursor keeps a conversation twice under one id: a transcript file,
    // which has no tool results, and its own store, which has them.
    const ID: &str = "7c1d9e42-5b3a-4f0e-9a61-2d8c4e6f1b07";
    let dir = std::env::temp_dir().join(format!("omnimem-cursor-both-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = dir.join("globalStorage/state.vscdb");
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    rusqlite::Connection::open(&store)
        .unwrap()
        .execute_batch(&std::fs::read_to_string(fixtures().join("cursor/store/state.sql")).unwrap())
        .unwrap();
    let transcript = dir.join(format!(
        "projects/home-dev-projects-ledger/agent-transcripts/{ID}/{ID}.jsonl"
    ));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::copy(
        fixtures().join("cursor/projects/home-dev-projects-ledger/agent-transcripts/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c.jsonl"),
        &transcript,
    )
    .unwrap();

    let e = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    );
    let options = ImportOptions {
        client: Some(Client::Cursor),
        settled: true,
        ..ImportOptions::new(Origin::Disk)
    };
    let read = e.import_log_path(&store, &options).unwrap();
    assert!(read.errors.is_empty(), "{:?}", read.errors);
    assert_eq!(read.sessions_new, 4);
    let from_store = e
        .store()
        .transcript_session_lookup("cursor", ID)
        .unwrap()
        .unwrap();
    assert!(from_store.source_path.ends_with("state.vscdb"));

    // The transcript of the same conversation, read afterwards: left alone.
    let thin = e.import_log_path(&transcript, &options).unwrap();
    assert!(thin.errors.is_empty(), "{:?}", thin.errors);
    assert_eq!(
        (
            thin.sessions_new,
            thin.sessions_updated,
            thin.sessions_unchanged
        ),
        (0, 0, 1)
    );
    let still = e
        .store()
        .transcript_session_lookup("cursor", ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        (still.source_path, still.turn_count),
        (from_store.source_path, from_store.turn_count)
    );

    // The other way round, the store's fuller account takes the place of
    // the transcript's.
    let e = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    );
    assert_eq!(
        e.import_log_path(&transcript, &options)
            .unwrap()
            .sessions_new,
        1
    );
    let read = e.import_log_path(&store, &options).unwrap();
    assert_eq!((read.sessions_new, read.sessions_updated), (3, 1));
    // And a store that hasn't changed isn't opened again.
    assert_eq!(
        e.import_log_path(&store, &options).unwrap().files_unchanged,
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}
