//! `omnimem stats`, `export --feeds`, `import` and `admin-link` on a real
//! database file, and `search` and `embed` where the embedding model is
//! cached.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use omnimem_core::VECTOR_DIM;
use omnimem_engine::feeds_file;
use omnimem_store::{Fields, Store};
use serde_json::{Value, json};

const SESSION_ID: &str = "dba0082e-c68e-42d4-afa9-26dcc91fb9b0";
/// Planted in the session log fixture; in pieces so the repository's own
/// secret scan passes this file. Made up; never live.
const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

/// A scratch folder with an empty settings file, so no setting on the
/// machine running the tests reaches the binary.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("omnimem-cli-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A folder of its own for a database, since the reading list lives
    /// beside it.
    fn db_in(&self, folder: &str) -> PathBuf {
        let dir = self.path(folder);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("omnimem.db")
    }

    fn run(&self, db: &Path, args: &[&str]) -> Output {
        self.run_with(db, args, &[])
    }

    fn run_with(&self, db: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.path("empty.env"))
            .env("HF_HUB_OFFLINE", "1")
            .env("NO_COLOR", "1");
        for name in [
            "OMNIMEM_DB",
            "OMNIMEM_LOG",
            "OMNIMEM_PROJECT",
            "AUDIT_LOG",
            "FEEDS_CONFIG_PATH",
            "ADMIN_PANEL",
            "MCP_PUBLIC_URL",
            "OAUTH_BASE_URL",
            "MCP_ACME_DOMAIN",
            "MCP_PORT",
            "MCP_TLS_CERT",
            "MCP_TLS_KEY",
            "ANTHROPIC_API_KEY",
            "MISTRAL_API_KEY",
            "DAYDREAM",
            "DAYDREAM_SOURCES",
            "TRANSCRIPT_RETENTION",
            "SCRUB_RULES_FILE",
            "SCRUB_QUARANTINE_BLOCKS",
        ] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command.arg("--db").arg(db).args(args).output().unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fields(pairs: &[(&str, &str)]) -> Fields {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{}", stderr(output));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn json_file(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// True when a command failed only because the embedding model isn't in
/// this machine's cache, which a test that needs it then skips on.
fn model_is_missing(output: &Output) -> bool {
    let missing = !output.status.success() && stderr(output).contains("Hugging Face cache");
    if missing {
        eprintln!("skipping: embedding model is not cached");
    }
    missing
}

#[test]
fn stats_counts_records_and_vectors_in_every_namespace() {
    let scratch = Scratch::new("stats");
    let db = scratch.path("omnimem.db");
    {
        let store = Store::open(&db).unwrap();
        let mut vector = vec![0.0_f32; VECTOR_DIM];
        vector[0] = 1.0;
        let content = fields(&[("content", "the tide tables come from station files")]);
        store
            .upsert("mem:episodic:one", &content, Some(&vector))
            .unwrap();
        store.upsert("mem:episodic:two", &content, None).unwrap();
        store
            .upsert("mem:knowledge:three", &content, Some(&vector))
            .unwrap();
        store.upsert("mem:preference:four", &content, None).unwrap();
    }
    let shown = stdout(&scratch.run(&db, &["stats"]));
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[0], "namespace     records  vectors", "{shown}");
    let rows: Vec<Vec<&str>> = lines[1..]
        .iter()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            ["episodic", "2", "1"],
            ["project", "0", "0"],
            ["knowledge", "1", "1"],
            ["preference", "1", "0"],
            ["skill", "0", "0"],
        ],
        "{shown}"
    );

    // Counting what isn't there doesn't make it.
    let missing = scratch.path("missing.db");
    let out = scratch.run(&missing, &["stats"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("there's no OmniMem database at"),
        "{}",
        stderr(&out)
    );
    assert!(!missing.exists());
}

#[test]
fn export_carries_the_reading_list_only_with_feeds_and_import_merges_it() {
    let scratch = Scratch::new("feeds");
    let from = scratch.db_in("from");
    Store::open(&from)
        .unwrap()
        .set_fields(
            "mem:episodic:one",
            &fields(&[("content", "station files are semicolon separated")]),
        )
        .unwrap();
    let list = scratch.path("from/feeds.yml");
    std::fs::write(
        &list,
        "feeds:\n  - name: Tide notes\n    url: https://example.com/tides.xml\n",
    )
    .unwrap();

    let plain = scratch.path("plain.json");
    let out = scratch.run(&from, &["export", plain.to_str().unwrap()]);
    stdout(&out);
    let said = stderr(&out);
    assert!(
        said.contains(&format!(
            "exporting from {} (from --db or OMNIMEM_DB)",
            from.display()
        )) && said.contains(&format!("wrote 1 keys to {}", plain.display())),
        "{said}"
    );
    assert!(json_file(&plain).get("feeds").is_none());

    let one = scratch.path("one.json");
    let out = scratch.run(&from, &["export", one.to_str().unwrap(), "--feeds"]);
    stdout(&out);
    assert!(
        stderr(&out).contains(&format!("including 1 RSS feed from {}", list.display())),
        "{}",
        stderr(&out)
    );
    std::fs::write(
        &list,
        "feeds:\n  - name: Tide notes\n    url: https://example.com/tides.xml\n  - url: https://example.com/harbours.xml\n    topics: [harbours]\n",
    )
    .unwrap();
    let backup = scratch.path("two.json");
    let out = scratch.run(&from, &["export", backup.to_str().unwrap(), "--feeds"]);
    stdout(&out);
    assert!(
        stderr(&out).contains("including 2 RSS feeds from"),
        "{}",
        stderr(&out)
    );
    let mut exported = json_file(&backup);
    assert_eq!(
        exported["feeds"],
        json!([
            {"name": "Tide notes", "url": "https://example.com/tides.xml"},
            {"url": "https://example.com/harbours.xml", "topics": ["harbours"]},
        ])
    );

    // Into a store that already follows one of them under its own name, from
    // a backup that also holds something that isn't a feed.
    exported["feeds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "Not the web", "url": "file:///etc/hostname"}));
    std::fs::write(&backup, exported.to_string()).unwrap();
    let into = scratch.db_in("into");
    let kept = scratch.path("into/feeds.yml");
    std::fs::write(
        &kept,
        "feeds:\n  - name: My own name for it\n    url: https://example.com/tides.xml\n",
    )
    .unwrap();
    let args = ["import", backup.to_str().unwrap(), "--no-embed", "--create"];
    let first = scratch.run(&into, &args);
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(
        (&report["memories"], &report["embedded"]),
        (&json!(1), &json!(0))
    );
    let said = stderr(&first);
    assert!(
        said.contains(&format!(
            "RSS feeds: 3 in the backup, 1 added to {}, 1 already listed, 1 invalid",
            kept.display()
        )),
        "{said}"
    );
    assert!(
        said.contains("nothing was embedded, so recall can't find these"),
        "{said}"
    );
    let merged = feeds_file::load(&kept).unwrap();
    assert_eq!(
        Value::from(merged),
        json!([
            {"name": "My own name for it", "url": "https://example.com/tides.xml"},
            {"url": "https://example.com/harbours.xml", "topics": ["harbours"]},
        ])
    );
    assert_eq!(
        Store::open(&into)
            .unwrap()
            .get("mem:episodic:one")
            .unwrap()
            .unwrap()["content"],
        "station files are semicolon separated"
    );

    // A second import finds them all there and leaves the file as it is.
    let before = std::fs::read(&kept).unwrap();
    let second = scratch.run(&into, &args);
    assert!(
        stderr(&second).contains("0 added") && stderr(&second).contains("2 already listed"),
        "{}",
        stderr(&second)
    );
    assert_eq!(std::fs::read(&kept).unwrap(), before);

    // A reading list that doesn't parse is never written over, or exported
    // as an empty one.
    let broken = "feeds: [unclosed\n";
    std::fs::write(&kept, broken).unwrap();
    let refused = scratch.run(&into, &args);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains(&format!("{} is not valid YAML", kept.display())),
        "{}",
        stderr(&refused)
    );
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), broken);
    let unwritten = scratch.path("unwritten.json");
    let refused = scratch.run(&into, &["export", unwritten.to_str().unwrap(), "--feeds"]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("is not valid YAML"),
        "{}",
        stderr(&refused)
    );
    assert!(!unwritten.exists());
}

#[test]
fn a_file_that_is_not_a_database_is_refused_and_left_as_it_was() {
    let scratch = Scratch::new("junk");
    let junk = scratch.path("notes.db");
    let words = "not a database, only some words kept in a file with a hopeful name\n";
    std::fs::write(&junk, words).unwrap();
    let backup = scratch.path("backup.json");
    std::fs::write(&backup, r#"{"metadata": {}, "data": {}}"#).unwrap();
    let out = scratch.path("out.json");
    let commands: [&[&str]; 4] = [
        &["stats"],
        &["admin-link"],
        &["import", backup.to_str().unwrap(), "--no-embed"],
        &["export", out.to_str().unwrap()],
    ];
    for args in commands {
        let refused = scratch.run(&junk, args);
        assert!(!refused.status.success(), "{args:?}");
        assert!(refused.stdout.is_empty(), "{args:?}");
        assert!(
            stderr(&refused).contains("file is not a database"),
            "{args:?}: {}",
            stderr(&refused)
        );
    }
    // The two that say which file they were opening.
    for args in [commands[1], commands[2]] {
        assert!(
            stderr(&scratch.run(&junk, args)).contains(&format!("opening {}", junk.display())),
            "{args:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&junk).unwrap(), words);
    assert!(!out.exists());
}

#[test]
fn import_starts_a_database_only_when_asked_and_only_from_a_backup_it_can_read() {
    let scratch = Scratch::new("create");
    let from = scratch.path("from.db");
    Store::open(&from)
        .unwrap()
        .set_fields("mem:episodic:one", &fields(&[("content", "kept")]))
        .unwrap();
    let backup = scratch.path("backup.json");
    stdout(&scratch.run(&from, &["export", backup.to_str().unwrap()]));

    let fresh = scratch.path("fresh.db");
    let refused = scratch.run(&fresh, &["import", backup.to_str().unwrap(), "--no-embed"]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("pass --create to start a new one there"),
        "{}",
        stderr(&refused)
    );
    assert!(!fresh.exists());

    let unreadable = scratch.path("not-a-backup.json");
    std::fs::write(&unreadable, "{ this is not JSON").unwrap();
    for file in [&unreadable, &scratch.path("nowhere.json")] {
        let out = scratch.run(
            &fresh,
            &["import", file.to_str().unwrap(), "--no-embed", "--create"],
        );
        assert!(!out.status.success());
        assert!(
            stderr(&out).contains(&format!("reading {}", file.display())),
            "{}",
            stderr(&out)
        );
        assert!(!fresh.exists(), "a failed import left a database behind");
    }

    let done = scratch.run(
        &fresh,
        &["import", backup.to_str().unwrap(), "--no-embed", "--create"],
    );
    stdout(&done);
    assert!(
        stderr(&done).contains(&format!(
            "importing into {} (from --db or OMNIMEM_DB)",
            fresh.display()
        )),
        "{}",
        stderr(&done)
    );
    assert!(
        Store::open(&fresh)
            .unwrap()
            .get("mem:episodic:one")
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_backup_carries_what_session_logs_left_and_import_merges_it_once() {
    let scratch = Scratch::new("daydream");
    let home = scratch.path("home");
    std::fs::create_dir_all(&home).unwrap();
    let home = [("HOME", home.to_str().unwrap())];
    let from = scratch.db_in("from");
    Store::open(&from)
        .unwrap()
        .scrub_fingerprint_add("deploy key", "a-made-up-deploy-key-0123456789")
        .unwrap()
        .expect("long enough to register");
    let log = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../omnimem-transcripts/tests/fixtures/claude-code/projects/-home-dev-projects-tide-tables")
        .join(format!("{SESSION_ID}.jsonl"));
    let read = scratch.run_with(&from, &["logs", "import", log.to_str().unwrap()], &home);
    assert!(read.status.success(), "{}", stderr(&read));

    let backup = scratch.path("backup.json");
    stdout(&scratch.run_with(&from, &["export", backup.to_str().unwrap()], &home));
    let text = std::fs::read_to_string(&backup).unwrap();
    assert!(json_file(&backup)["daydream"].is_object());
    for secret in PLANTED {
        assert!(
            !text.contains(secret),
            "a backup holds what the gate took out"
        );
    }

    let into = scratch.db_in("into");
    let args = ["import", backup.to_str().unwrap(), "--no-embed", "--create"];
    let first = scratch.run_with(&into, &args, &home);
    stdout(&first);
    let said = stderr(&first);
    assert!(
        said.contains("session logs: 1 sessions and 3 signals added, 0 sessions already there"),
        "{said}"
    );
    // Its fingerprints were salted by the store they came from.
    assert!(
        said.contains("1 registered secrets came from another store and can't be matched here"),
        "{said}"
    );
    let second = scratch.run_with(&into, &args, &home);
    assert!(
        stderr(&second)
            .contains("session logs: 0 sessions and 0 signals added, 1 sessions already there"),
        "{}",
        stderr(&second)
    );
    let store = Store::open(&into).unwrap();
    let session = store
        .transcript_session_lookup("claude-code", SESSION_ID)
        .unwrap()
        .unwrap();
    assert_eq!(session.project, "tide-tables");
    assert_eq!(store.daydream_signal_count().unwrap(), 3);
    assert!(store.scrub_fingerprints().unwrap().is_empty());
    drop(store);

    // Back into the store it came from, the fingerprints are its own.
    let home_again = scratch.run_with(&from, &args[..3], &home);
    stdout(&home_again);
    assert!(
        stderr(&home_again).contains("1 sessions already there")
            && !stderr(&home_again).contains("another store"),
        "{}",
        stderr(&home_again)
    );
    assert_eq!(
        Store::open(&from)
            .unwrap()
            .scrub_fingerprints()
            .unwrap()
            .len(),
        1
    );
}

/// The key a sign-in code is kept under: its SHA-256, never the code.
fn code_key(code: &str) -> String {
    let hash = omnimem_core::content_hash(code);
    format!("meta:admin:code:{}", hash.trim_start_matches("sha256:"))
}

#[test]
fn admin_link_prints_a_link_whose_code_the_store_keeps_hashed() {
    let scratch = Scratch::new("admin");
    let db = scratch.path("omnimem.db");
    let before_any = scratch.run(&db, &["admin-link"]);
    assert!(!before_any.status.success());
    assert!(
        stderr(&before_any).contains("start the server once first"),
        "{}",
        stderr(&before_any)
    );
    assert!(!db.exists());
    drop(Store::open(&db).unwrap());

    let out = scratch.run_with(&db, &["admin-link"], &[("MCP_PORT", "9431")]);
    let link = stdout(&out);
    let link = link.trim_end();
    let code = link
        .strip_prefix("http://127.0.0.1:9431/admin/sign-in?code=")
        .unwrap_or_else(|| panic!("{link}"));
    assert!(
        stderr(&out).contains("Open it within 5 minutes; it works once."),
        "{}",
        stderr(&out)
    );
    let store = Store::open(&db).unwrap();
    assert_eq!(
        store.string_get(&code_key(code)).unwrap().as_deref(),
        Some("1")
    );
    assert_eq!(
        store.scan_prefix("meta:admin:code:").unwrap(),
        [code_key(code)],
        "one code, and only under its hash"
    );
    drop(store);

    // Where a browser reaches the server, from the settings that say.
    let address = |env: &[(&str, &str)]| {
        let link = stdout(&scratch.run_with(&db, &["admin-link"], env));
        let (address, code) = link.trim_end().split_once("/admin/sign-in?code=").unwrap();
        assert!(!code.is_empty());
        address.to_owned()
    };
    assert_eq!(address(&[]), "http://127.0.0.1:8765");
    assert_eq!(
        address(&[("MCP_TLS_CERT", "/c.pem"), ("MCP_TLS_KEY", "/k.pem")]),
        "https://127.0.0.1:8765"
    );
    assert_eq!(
        address(&[("MCP_ACME_DOMAIN", "Mem.Example.com"), ("MCP_PORT", "8443")]),
        "https://mem.example.com"
    );
    assert_eq!(
        address(&[
            ("OAUTH_BASE_URL", "https://auth.example.com/"),
            ("MCP_ACME_DOMAIN", "mem.example.com"),
        ]),
        "https://auth.example.com"
    );
    assert_eq!(
        address(&[
            (
                "MCP_PUBLIC_URL",
                "https://mem.example.com:8443, https://other.example.com"
            ),
            ("OAUTH_BASE_URL", "https://auth.example.com"),
        ]),
        "https://mem.example.com:8443"
    );
    // And from the settings file the server reads, comments and all.
    let settings = scratch.path("server.env");
    std::fs::write(&settings, "MCP_PORT=9100  # behind the proxy\n").unwrap();
    assert_eq!(
        address(&[("OMNIMEM_ENV_FILE", settings.to_str().unwrap())]),
        "http://127.0.0.1:9100"
    );
    let minted = Store::open(&db)
        .unwrap()
        .scan_prefix("meta:admin:code:")
        .unwrap()
        .len();
    assert_eq!(minted, 7, "every link has a code of its own");

    // With the panel off there is nothing to sign in to, and no code is made.
    let off = scratch.run_with(&db, &["admin-link"], &[("ADMIN_PANEL", "false")]);
    assert!(!off.status.success());
    assert!(off.stdout.is_empty());
    assert!(
        stderr(&off).contains("the settings panel is off here (ADMIN_PANEL=false)"),
        "{}",
        stderr(&off)
    );
    assert_eq!(
        Store::open(&db)
            .unwrap()
            .scan_prefix("meta:admin:code:")
            .unwrap()
            .len(),
        minted
    );
}

#[test]
fn import_embeds_what_it_restores_and_search_then_finds_it() {
    let scratch = Scratch::new("embed");
    let from = scratch.path("from.db");
    {
        let store = Store::open(&from).unwrap();
        // Recorded on 10 January 2026; the move is true from 2027.
        let rows = [
            (
                "mem:episodic:tides",
                "The tide tables are parsed from semicolon-separated station files",
                vec![("state", "active")],
            ),
            (
                "mem:episodic:sheet",
                "The tide tables used to come from a spreadsheet\nkept by hand",
                vec![("state", "archived")],
            ),
            (
                "mem:episodic:move",
                "The tide tables will move to a database",
                vec![("state", "active"), ("valid_from", "1798761600.0")],
            ),
        ];
        for (key, content, extra) in rows {
            let mut row = fields(&[("content", content), ("created_at", "1768003200.0")]);
            row.extend(fields(&extra));
            store.set_fields(key, &row).unwrap();
        }
    }
    let backup = scratch.path("backup.json");
    stdout(&scratch.run(&from, &["export", backup.to_str().unwrap()]));

    let db = scratch.path("fresh.db");
    let imported = scratch.run(&db, &["import", backup.to_str().unwrap(), "--create"]);
    if model_is_missing(&imported) {
        return;
    }
    let report: Value = serde_json::from_str(&stdout(&imported)).unwrap();
    assert_eq!(
        (&report["memories"], &report["embedded"]),
        (&json!(3), &json!(3))
    );
    let said = stderr(&imported);
    assert!(said.contains("embedding 3/3"), "{said}");
    assert!(
        said.contains("finds them on its next recall, no restart needed"),
        "{said}"
    );
    let shown = stdout(&scratch.run(&db, &["stats"]));
    assert!(
        shown
            .lines()
            .any(|line| line.split_whitespace().collect::<Vec<_>>() == ["episodic", "3", "3"]),
        "{shown}"
    );

    // Each line is a similarity, a key and the start of the memory.
    let search = |args: &[&str]| -> Vec<(f64, String, String)> {
        let mut all = vec!["search", "where do the tide tables come from"];
        all.extend(args);
        stdout(&scratch.run(&db, &all))
            .lines()
            .map(|line| {
                let mut parts = line.splitn(3, "  ");
                let similarity = parts.next().unwrap();
                assert_eq!(similarity.len(), 6, "four decimal places: {line}");
                (
                    similarity.parse().unwrap(),
                    parts.next().unwrap().to_owned(),
                    parts.next().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let keys = |hits: &[(f64, String, String)]| {
        let mut keys: Vec<String> = hits.iter().map(|hit| hit.1.clone()).collect();
        keys.sort();
        keys
    };
    let hits = search(&[]);
    assert_eq!(keys(&hits), ["mem:episodic:move", "mem:episodic:tides"]);
    assert!(
        hits.windows(2).all(|pair| pair[0].0 >= pair[1].0),
        "nearest first"
    );
    assert!(hits.iter().all(|hit| hit.2.starts_with("The tide tables")));
    assert_eq!(search(&["--top-k", "1"]).len(), 1);
    // An archived memory is left out unless asked for, and shown on one line.
    let all = search(&["--all-states"]);
    assert_eq!(
        keys(&all),
        [
            "mem:episodic:move",
            "mem:episodic:sheet",
            "mem:episodic:tides"
        ]
    );
    let sheet = all.iter().find(|hit| hit.1.ends_with("sheet")).unwrap();
    assert_eq!(
        sheet.2,
        "The tide tables used to come from a spreadsheet kept by hand"
    );
    // What wasn't true yet is left out, as OmniMem knew things then.
    assert_eq!(
        keys(&search(&[
            "--valid-at",
            "2026-06-01",
            "--known-at",
            "2026-06-01"
        ])),
        ["mem:episodic:tides"]
    );
    assert!(search(&["--project", "somewhere-else"]).is_empty());

    let unknown = scratch.run(&db, &["search", "tides", "--namespace", "nonsense"]);
    assert!(!unknown.status.success());
    assert!(
        stderr(&unknown).contains("nonsense"),
        "{}",
        stderr(&unknown)
    );
}

#[test]
fn embed_prints_the_dimension_and_the_first_components() {
    let scratch = Scratch::new("vector");
    // It works on no database at all.
    let missing = scratch.path("missing.db");
    let out = scratch.run(&missing, &["embed", "station files"]);
    if model_is_missing(&out) {
        return;
    }
    let shown = stdout(&out);
    let components = shown
        .trim_end()
        .strip_prefix(&format!("dimension {VECTOR_DIM}: ["))
        .and_then(|rest| rest.strip_suffix(", ...]"))
        .unwrap_or_else(|| panic!("{shown}"));
    let components: Vec<f32> = components.split(", ").map(|x| x.parse().unwrap()).collect();
    assert_eq!(components.len(), 8);
    assert!(components.iter().all(|x| x.abs() <= 1.0), "{shown}");
    assert!(components.iter().any(|x| *x != 0.0), "{shown}");
    assert!(!missing.exists());
    // The same text, the same vector.
    assert_eq!(
        stdout(&scratch.run(&missing, &["embed", "station files"])),
        shown
    );
}
