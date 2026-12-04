//! Every fixture against every adapter: a file is claimed by the adapter it
//! belongs to and by no other.

mod common;

use common::{database, fixtures};
use omnimem_transcripts::{Client, Input, MIN_CONFIDENCE, adapters, detect};

/// A session file as discovery would hand it over: whose it is, its path,
/// and its bytes.
type Fixture = (Client, String, Vec<u8>);

fn file(client: Client, fixture: &str, path: &str) -> Fixture {
    let path = fixtures(fixture).join(path);
    let bytes = std::fs::read(&path).unwrap();
    (client, path.to_string_lossy().into_owned(), bytes)
}

/// A database fixture, which is kept as SQL and built here.
fn built(client: Client, fixture: &str, sql: &str, name: &str) -> Fixture {
    let folder = format!("detect-{}", sql.replace(['/', '.'], "-"));
    let path = database(&folder, name, &fixtures(fixture).join(sql));
    let bytes = std::fs::read(&path).unwrap();
    (client, path.to_string_lossy().into_owned(), bytes)
}

fn all() -> Vec<Fixture> {
    vec![
        file(
            Client::ClaudeCode,
            "claude-code",
            "projects/-home-dev-projects-tide-tables/dba0082e-c68e-42d4-afa9-26dcc91fb9b0.jsonl",
        ),
        file(
            Client::ClaudeCode,
            "claude-code",
            "projects/-home-dev-projects-tide-tables/dba0082e-c68e-42d4-afa9-26dcc91fb9b0/subagents/agent-a1b2c3d4e5f60718.jsonl",
        ),
        file(
            Client::Codex,
            "codex",
            "sessions/2026/11/20/rollout-2026-11-20T10-15-02-01a1f873-d0d5-7c41-9f0e-3a6b1c2d4e5f.jsonl",
        ),
        file(
            Client::Codex,
            "codex",
            "sessions/2026/02/14/rollout-2026-02-14T09-02-10-019c5b62-da2c-7d33-a4c2-91e0f3a5b6c7.jsonl",
        ),
        file(
            Client::OpenCode,
            "opencode",
            "legacy-json/storage/session/4b825dc642cb6eb9a060e54bf8d69288fbee4904/ses_e11d8e717ffeN7sx91tSyriVyw.json",
        ),
        built(
            Client::OpenCode,
            "opencode",
            "sqlite-v1/opencode.sql",
            "opencode.db",
        ),
        built(
            Client::OpenCode,
            "opencode",
            "sqlite-v2/opencode.sql",
            "opencode.db",
        ),
        file(
            Client::Vibe,
            "vibe",
            "logs/session/session_20260110_101502_8c1e5b2a.json",
        ),
        file(
            Client::Vibe,
            "vibe",
            "logs/session/session_20261005_101502_3f9c2a7e/messages.jsonl",
        ),
        file(
            Client::Vibe,
            "vibe",
            "logs/session/unified/d41f7a06-93be-4c15-8a2e-5b7c9d0e1f23/CURRENT",
        ),
        file(
            Client::Copilot,
            "copilot",
            "user-data/User/workspaceStorage/3f2a9c1d8e7b4a6f5d0c1b2a3e4f5a6b/chatSessions/a7d4e2b9-13f6-4b0a-8c55-9e1d3f7a2c40.jsonl",
        ),
        file(
            Client::Copilot,
            "copilot",
            "user-data/User/workspaceStorage/3f2a9c1d8e7b4a6f5d0c1b2a3e4f5a6b/chatSessions/5b1f0c3e-6a52-4c8e-9d1b-2f7a4e9c0d11.json",
        ),
        file(
            Client::Copilot,
            "copilot",
            "user-data/User/globalStorage/emptyWindowChatSessions/e2c8f4a6-71b3-4d9e-b0a5-3c6d8e1f2a47.jsonl",
        ),
        file(Client::Copilot, "copilot", "chat-export.json"),
        file(
            Client::Cursor,
            "cursor",
            "projects/home-dev-projects-ledger/agent-transcripts/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c.jsonl",
        ),
        file(
            Client::Cursor,
            "cursor",
            "projects/home-dev-projects-ledger/agent-transcripts/7c2e9b14-5a3d-4f68-b0c1-9d8e7f6a5b4c/subagents/explore-1.jsonl",
        ),
        file(
            Client::Cursor,
            "cursor",
            "projects/home-dev-projects-ledger/agent-transcripts/earlier-session.txt",
        ),
        built(Client::Kiro, "kiro", "amazon-q/data.sql", "data.sqlite3"),
        file(Client::Kiro, "kiro", "saved-conversation.json"),
        built(Client::Hermes, "hermes", "state.sql", "state.db"),
        built(
            Client::OpenDesign,
            "open-design",
            "store/app.sql",
            "app.sqlite",
        ),
        file(Client::OpenDesign, "open-design", "transcript.jsonl"),
    ]
}

#[test]
fn only_a_files_own_adapter_claims_it() {
    let files = all();
    // Every adapter has a fixture here, so none is left out of the check.
    for adapter in adapters() {
        assert!(
            files.iter().any(|(client, ..)| *client == adapter.client()),
            "no fixture for {}",
            adapter.client()
        );
    }
    for (client, path, bytes) in files {
        // By its path, as discovery sees it, and by a name that says nothing,
        // as an upload is.
        for name in [path.as_str(), "upload.bin"] {
            let input = Input::whole(name, &bytes);
            for adapter in adapters() {
                let confidence = adapter.detect(&input);
                if adapter.client() == client {
                    assert!(
                        confidence >= MIN_CONFIDENCE,
                        "{client} didn't claim its own {path}"
                    );
                } else {
                    assert_eq!(
                        confidence,
                        0,
                        "{} claimed {client}'s {path}",
                        adapter.client()
                    );
                }
            }
            assert_eq!(detect(&input).map(|a| a.client()), Some(client));
        }
    }
}
