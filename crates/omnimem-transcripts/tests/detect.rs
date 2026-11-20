//! Every fixture against every adapter: a file is claimed by the adapter it
//! belongs to and by no other.

mod common;

use std::path::PathBuf;

use common::fixtures;
use omnimem_transcripts::{Client, Input, MIN_CONFIDENCE, adapters, detect};

/// Each client's session files in the fixtures, as discovery would hand them
/// over.
fn all() -> Vec<(Client, PathBuf)> {
    let claude = fixtures("claude-code").join("projects/-home-dev-projects-tide-tables");
    let codex = fixtures("codex").join("sessions");
    vec![
        (
            Client::ClaudeCode,
            claude.join("dba0082e-c68e-42d4-afa9-26dcc91fb9b0.jsonl"),
        ),
        (
            Client::ClaudeCode,
            claude.join(
                "dba0082e-c68e-42d4-afa9-26dcc91fb9b0/subagents/agent-a1b2c3d4e5f60718.jsonl",
            ),
        ),
        (
            Client::Codex,
            codex.join(
                "2026/11/20/rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl",
            ),
        ),
        (
            Client::Codex,
            codex.join(
                "2026/02/14/rollout-2026-02-14T09-02-10-019c5b62-da2c-7d33-a4c2-91e0f3a5b6c7.jsonl",
            ),
        ),
    ]
}

#[test]
fn only_a_files_own_adapter_claims_it() {
    let files = all();
    // Every adapter has a fixture here, so none is left out of the check.
    for adapter in adapters() {
        assert!(
            files.iter().any(|(client, _)| *client == adapter.client()),
            "no fixture for {}",
            adapter.client()
        );
    }
    for (client, path) in files {
        let bytes = std::fs::read(&path).unwrap();
        let name = path.to_string_lossy();
        // By its path, as discovery sees it, and by a name that says nothing,
        // as an upload is.
        for name in [name.as_ref(), "upload.bin"] {
            let input = Input::whole(name, &bytes);
            for adapter in adapters() {
                let confidence = adapter.detect(&input);
                if adapter.client() == client {
                    assert!(
                        confidence >= MIN_CONFIDENCE,
                        "{client} didn't claim its own {}",
                        path.display()
                    );
                } else {
                    assert_eq!(
                        confidence,
                        0,
                        "{} claimed {client}'s {}",
                        adapter.client(),
                        path.display()
                    );
                }
            }
            assert_eq!(detect(&input).map(|a| a.client()), Some(client));
        }
    }
}
