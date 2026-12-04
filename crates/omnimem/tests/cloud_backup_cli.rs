//! `omnimem cloud backup open` on a machine that has nothing yet, as on the
//! day one is recovered onto: no store, no enrolment, only a backup file and
//! the recovery code, which can come in on standard input.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use omnimem_app::cloud_backup::{BackupKey, seal, setup};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-cli-cloud-backup-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("empty.env"), "").unwrap();
    Scratch(dir)
}

/// A sealed backup of one memory and one setting, and the code that opens it.
fn backup_file(dir: &std::path::Path) -> (PathBuf, String) {
    let key: BackupKey = setup(&dir.join("elsewhere"), None).unwrap();
    let settings = br#"{"RSS_ENABLED":"true"}"#;
    let mut plain = b"OMNIMEM-BACKUP-1\n".to_vec();
    plain.extend_from_slice(&(settings.len() as u32).to_be_bytes());
    plain.extend_from_slice(settings);
    plain.extend_from_slice(br#"{"data":{"mem:episodic:1":{"content":"x"}},"feeds":[]}"#);
    let file = dir.join("backup.ombak");
    std::fs::write(&file, seal(&key, &plain).unwrap()).unwrap();
    (file, key.code())
}

fn open(scratch: &Scratch, file: &std::path::Path, code: &str, extra: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_omnimem"))
        .env("OMNIMEM_ENV_FILE", scratch.0.join("empty.env"))
        .env("HOME", &scratch.0)
        .env("NO_COLOR", "1")
        .arg("--db")
        .arg(scratch.0.join("no-store-here").join("omnimem.db"))
        .args(["cloud", "backup", "open"])
        .arg(file)
        .arg("--out")
        .arg(scratch.0.join("opened"))
        .arg("--code-stdin")
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{code}").unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn a_backup_opens_with_no_store_here_and_never_over_what_is_there() {
    let scratch = scratch("open");
    let (file, code) = backup_file(&scratch.0);

    let first = open(&scratch, &file, &code, &[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let opened = scratch.0.join("opened");
    let store = std::fs::read_to_string(opened.join("backup.json")).unwrap();
    assert!(store.contains("mem:episodic:1"), "{store}");
    let settings = std::fs::read_to_string(opened.join("settings.env")).unwrap();
    assert!(settings.contains("RSS_ENABLED=true"), "{settings}");
    assert!(
        !scratch.0.join("no-store-here").join("omnimem.db").exists(),
        "no store made"
    );

    // Again, and what it wrote is not written over without being told.
    std::fs::write(opened.join("backup.json"), "mine").unwrap();
    let again = open(&scratch, &file, &code, &[]);
    assert!(!again.status.success());
    let said = String::from_utf8_lossy(&again.stderr);
    assert!(said.contains("--force"), "{said}");
    assert_eq!(
        std::fs::read_to_string(opened.join("backup.json")).unwrap(),
        "mine"
    );
    let forced = open(&scratch, &file, &code, &["--force"]);
    assert!(forced.status.success());
    assert!(
        std::fs::read_to_string(opened.join("backup.json"))
            .unwrap()
            .contains("mem:episodic:1")
    );

    // Another code opens nothing.
    let other = setup(&scratch.0.join("another"), None).unwrap().code();
    let refused = open(&scratch, &file, &other, &["--force"]);
    assert!(!refused.status.success());
}
