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
