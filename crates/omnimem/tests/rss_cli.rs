//! `rss` prints the report even on failure, including in dry-run mode.

use std::process::Command;

use omnimem_store::Store;
use serde_json::Value;

#[test]
fn rss_reports_failures_with_a_nonzero_exit() {
    let dir = std::env::temp_dir().join(format!("omnimem-cli-rss-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("omnimem.db");
    drop(Store::open(&db).unwrap());
    let feeds = dir.join("feeds.yml");
    let settings = dir.join("empty.env");
    std::fs::write(&settings, "").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_omnimem"))
            .env("OMNIMEM_ENV_FILE", &settings)
            .env("FEEDS_CONFIG_PATH", &feeds)
            .env("RSS_REQUIRE_LICENCE", "false")
            .env("HF_HUB_OFFLINE", "1")
            .arg("--db")
            .arg(&db)
            .arg("rss")
            .args(args)
            .output()
            .unwrap()
    };
    std::fs::write(&feeds, "feeds: []\n").unwrap();
    let empty = run(&[]);
    let stderr = String::from_utf8_lossy(&empty.stderr);
    if !empty.status.success() && stderr.contains("not in the Hugging Face cache") {
        eprintln!("skipping: embedding model is not cached");
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    assert!(empty.status.success(), "{stderr}");
    // A non-HTTP scheme is a deterministic fetch failure without a server.
    std::fs::write(
        &feeds,
        "feeds:\n  - name: Broken\n    url: 'file:///unused'\n",
    )
    .unwrap();
    for args in [&[][..], &["--dry-run"]] {
        let out = run(args);
        assert!(!out.status.success());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["errors"], 1);
        assert_eq!(report["problems"][0]["feed"], "Broken");
        assert!(
            report["problems"][0]["problem"]
                .as_str()
                .unwrap()
                .contains("non-HTTP")
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
