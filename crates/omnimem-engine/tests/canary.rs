//! The canary: made-up credentials are planted in every adapter's fixture,
//! and after each has been through the whole of daydream (read, scrubbed,
//! recorded, detected over, suggested from, reworded by a model) none of
//! them is anywhere OmniMem writes or sends.
//!
//! Everywhere is: the database file and the write-ahead log beside it, as
//! bytes and as every value of every table; the audit log at its fullest;
//! what was logged; what the embedder was given; and what a model was sent.
//! The settings are the ones that keep the most: `AUDIT_LOG=full`,
//! `TRANSCRIPT_RETENTION=scrubbed:30`, a suggestion from a single session,
//! and `DAYDREAM_LLM` on.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use omnimem_core::llm::{LanguageModel, LlmError};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::logs::ImportOptions;
use omnimem_engine::{Engine, EngineConfig};
use omnimem_store::{AuditLevel, Origin, Store};
use omnimem_transcripts::Client;
use serde_json::json;

/// The two credentials planted in every fixture, in pieces so the
/// repository's own secret scan passes this file. Made up; never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

/// What to look for: each credential whole, and a piece from its middle, so
/// one cut in two or with its prefix taken off is still found.
fn needles() -> Vec<String> {
    PLANTED
        .iter()
        .flat_map(|secret| [(*secret).to_owned(), secret[8..24].to_owned()])
        .collect()
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../omnimem-transcripts/tests/fixtures")
}

/// An embedder that writes down every text it is given. Texts that share
/// words are close, so two different suggestions aren't taken for one.
#[derive(Default)]
struct Embedder(Mutex<Vec<String>>);

impl TextEmbedder for Embedder {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        let mut seen = self.0.lock().unwrap();
        Ok(texts
            .iter()
            .map(|text| {
                seen.push((*text).to_owned());
                let mut v = vec![0.0f32; VECTOR_DIM];
                for word in text
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                {
                    let hash = word
                        .to_lowercase()
                        .bytes()
                        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
                        });
                    v[(hash % VECTOR_DIM as u64) as usize] += 1.0;
                }
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if norm > 0.0 {
                    v.iter_mut().for_each(|x| *x /= norm);
                } else {
                    v[0] = 1.0;
                }
                v
            })
            .collect())
    }
}

/// A model that writes down what it is sent.
#[derive(Default)]
struct Model(Mutex<Vec<String>>);

impl LanguageModel for Model {
    fn complete(&self, _model: &str, prompt: &str, _max_tokens: u32) -> Result<String, LlmError> {
        self.0.lock().unwrap().push(prompt.to_owned());
        Ok("The same command failed until the fix went in.".to_owned())
    }
}

/// Everything logged while the test runs, at every level.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logged {
    type Writer = Logged;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// A SQLite file made from a fixture's SQL: the fixtures that are databases
/// are kept as SQL so they can be read.
fn database(dir: &Path, name: &str, file: &str, sql: &Path) -> PathBuf {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(file);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(&std::fs::read_to_string(sql).unwrap())
        .unwrap();
    path
}

/// Every value of every table in a database, as text: a value kept across
/// several pages is whole here, where in the file's bytes it isn't.
fn every_value(db: &Path) -> String {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        tables.len() > 5,
        "the store's tables weren't found: {tables:?}"
    );
    let mut out = String::new();
    for table in tables {
        // A virtual table whose module isn't loaded here has nothing of its
        // own: its content is in the ordinary tables behind it.
        let Ok(mut statement) = conn.prepare(&format!("SELECT * FROM \"{table}\"")) else {
            continue;
        };
        let columns = statement.column_count();
        let mut rows = statement.query([]).unwrap();
        while let Ok(Some(row)) = rows.next() {
            for column in 0..columns {
                use rusqlite::types::ValueRef;
                match row.get_ref(column) {
                    Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => {
                        out.push_str(&String::from_utf8_lossy(bytes));
                    }
                    Ok(ValueRef::Integer(n)) => out.push_str(&n.to_string()),
                    Ok(ValueRef::Real(n)) => out.push_str(&n.to_string()),
                    _ => {}
                }
                out.push('\n');
            }
        }
    }
    out
}

/// The files SQLite keeps for a database: itself, its write-ahead log, the
/// log's index and a rollback journal, whichever are there.
fn files_of(db: &Path) -> Vec<(String, Vec<u8>)> {
    ["", "-wal", "-shm", "-journal"]
        .iter()
        .filter_map(|suffix| {
            let path = PathBuf::from(format!("{}{suffix}", db.display()));
            std::fs::read(&path)
                .ok()
                .map(|bytes| (format!("omnimem.db{suffix}"), bytes))
        })
        .collect()
}

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn nothing_planted_in_any_fixture_is_anywhere_omnimem_writes_or_sends() {
    let dir = std::env::temp_dir().join(format!("omnimem-canary-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("omnimem.db");
    let f = fixtures();

    // Every adapter, by every store it reads.
    let sources: Vec<(Client, PathBuf)> = vec![
        (Client::ClaudeCode, f.join("claude-code/projects")),
        (Client::Codex, f.join("codex/sessions")),
        (Client::OpenCode, f.join("opencode/legacy-json")),
        (
            Client::OpenCode,
            database(
                &dir,
                "opencode-v1",
                "opencode.db",
                &f.join("opencode/sqlite-v1/opencode.sql"),
            ),
        ),
        (
            Client::OpenCode,
            database(
                &dir,
                "opencode-v2",
                "opencode.db",
                &f.join("opencode/sqlite-v2/opencode.sql"),
            ),
        ),
        (Client::Vibe, f.join("vibe/logs/session")),
        (
            Client::Copilot,
            f.join("copilot/user-data/User/workspaceStorage"),
        ),
        (Client::Copilot, f.join("copilot/chat-export.json")),
        (Client::Cursor, f.join("cursor/projects")),
        (
            Client::Kiro,
            database(
                &dir,
                "kiro",
                "data.sqlite3",
                &f.join("kiro/amazon-q/data.sql"),
            ),
        ),
        (Client::Kiro, f.join("kiro/saved-conversation.json")),
        (
            Client::OpenDesign,
            database(
                &dir,
                "open-design",
                "app.sqlite",
                &f.join("open-design/store/app.sql"),
            ),
        ),
        (Client::OpenDesign, f.join("open-design/transcript.jsonl")),
        (
            Client::Hermes,
            database(&dir, "hermes", "state.db", &f.join("hermes/state.sql")),
        ),
        // Cursor's own store, which also holds things that are never read.
        (
            Client::Cursor,
            database(
                &dir,
                "globalStorage",
                "state.vscdb",
                &f.join("cursor/store/state.sql"),
            ),
        ),
    ];
    // The fixtures do hold them: a canary that isn't there proves nothing.
    for client in [
        "claude-code",
        "codex",
        "opencode",
        "vibe",
        "copilot",
        "cursor",
        "kiro",
        "open-design",
        "hermes",
    ] {
        let mut text = Vec::new();
        let mut folders = vec![f.join(client)];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().map(Result::unwrap) {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else if !path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("expected"))
                {
                    text.extend(std::fs::read(&path).unwrap());
                }
            }
        }
        for secret in PLANTED {
            assert!(
                holds(&text, secret),
                "{client}'s fixture doesn't plant both credentials"
            );
        }
    }

    let logged = Logged::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(logged.clone())
        .finish();
    let _capturing = tracing::subscriber::set_default(subscriber);
    let _who = omnimem_store::enter(omnimem_store::Actor::Cli, "");

    let embedder = Arc::new(Embedder::default());
    let model = Arc::new(Model::default());
    let engine = Engine::new(
        Arc::new(Store::open(&db).unwrap()),
        embedder.clone(),
        EngineConfig {
            audit_log: AuditLevel::Full,
            transcript_retention_days: Some(30),
            daydream_min_sessions: 1,
            daydream_llm: true,
            ..EngineConfig::default()
        },
    )
    .with_llm(model.clone());

    let mut found = 0;
    for (client, path) in &sources {
        assert!(path.exists(), "{client}: no fixture at {}", path.display());
        let read = engine
            .import_log_path(
                path,
                &ImportOptions {
                    client: Some(*client),
                    settled: true,
                    ..ImportOptions::new(Origin::Disk)
                },
            )
            .unwrap();
        assert!(
            read.errors.is_empty(),
            "{client} {}: {:?}",
            path.display(),
            read.errors
        );
        assert!(
            read.sessions_new + read.sessions_updated + read.sessions_unchanged >= 1,
            "{client} {}: nothing was read",
            path.display()
        );
        let taken_out: u64 = read.findings.values().sum();
        assert!(
            taken_out >= 1 || read.sessions_unchanged >= 1,
            "{client} {}: the gate found nothing in a fixture that plants two",
            path.display()
        );
        found += taken_out;
    }
    // The other two ways in: an upload, and a session an agent reports.
    let export = std::fs::read(f.join("copilot/chat-export.json")).unwrap();
    engine
        .import_log_bytes("chat.json", &export, &ImportOptions::new(Origin::Upload))
        .unwrap();
    engine
        .submit_session_log(
            "lumo",
            None,
            Some("some-model"),
            Some("tide-tables"),
            &[
                json!({"role": "user", "text": format!("Deploy it. The key is {}.", PLANTED[0])}),
                json!({"role": "assistant", "text": "Deploying.", "tool": "run_command",
                    "input": format!("deploy --token {}", PLANTED[1]),
                    "output": format!("Error: 503 (token {})", PLANTED[1]), "outcome": "error", "exit_code": 1}),
                json!({"role": "assistant", "text": "The registry refused it."}),
            ],
        )
        .unwrap();

    // Daydream over all of it: suggestions are written (through the
    // embedder) and reworded (by the model).
    let done = engine.daydream_now(false).unwrap();
    assert!(
        !done.suggestions.is_empty(),
        "nothing was suggested, so nothing was embedded or sent"
    );
    assert!(
        !embedder.0.lock().unwrap().is_empty(),
        "the embedder was never used"
    );
    assert!(
        !model.0.lock().unwrap().is_empty(),
        "the model was never asked"
    );
    assert!(
        found >= 16,
        "the gate took out only {found} across every fixture"
    );

    let needles = needles();
    let check = |place: &str, text: &[u8]| {
        for needle in &needles {
            assert!(!holds(text, needle), "a planted credential is in {place}");
        }
    };

    // While the store is open, when the write-ahead log holds the latest.
    let open_files = files_of(&db);
    assert!(
        open_files.iter().any(|(name, _)| name == "omnimem.db-wal"),
        "there is no write-ahead log to look in"
    );
    for (name, bytes) in &open_files {
        check(name, bytes);
    }
    let values = every_value(&db);
    check("a value in the database", values.as_bytes());
    // It is the text that is there, with the credentials gone from it.
    assert!(
        values.contains("[redacted:"),
        "no scrubbed text was kept, so this proves little"
    );
    // Cursor's store holds its sign-in token, file contents and what was
    // sent to the model beside the conversations: none of it is read.
    assert!(
        !values.contains("never-read"),
        "something beside the conversations was read"
    );
    assert!(
        values.contains("station files first"),
        "the sessions' words aren't in the store"
    );
    let audit = engine.store().audit_count().unwrap();
    assert!(audit > 0, "nothing was written to the audit log");

    let dump = engine.store().dump().unwrap();
    check(
        "a backup",
        serde_json::to_string(&dump.data).unwrap().as_bytes(),
    );
    check(
        "a backup's daydream section",
        serde_json::to_string(&dump.daydream).unwrap().as_bytes(),
    );
    check(
        "what the embedder was given",
        embedder.0.lock().unwrap().join("\n").as_bytes(),
    );
    check(
        "what the model was sent",
        model.0.lock().unwrap().join("\n").as_bytes(),
    );
    check("what was logged", &logged.0.lock().unwrap());
    check(
        "what Daydream now answered",
        serde_json::to_string(&done).unwrap().as_bytes(),
    );

    // And once it is closed, with the log folded back into the file.
    drop(engine);
    for (name, bytes) in &files_of(&db) {
        check(&format!("{name} after closing"), bytes);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
