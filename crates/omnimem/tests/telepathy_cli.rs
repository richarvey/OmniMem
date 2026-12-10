//! `omnimem telepathy sync`: it asks the running OmniMem and prints how it
//! went, and never syncs by itself. The running OmniMem here is the test,
//! which takes the request as the loop does and leaves the answer where the
//! loop leaves it; the syncing itself is tested in `omnimem-app`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A data folder with a store in it, and nothing else.
fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-cli-telepathy-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cloud")).unwrap();
    std::fs::write(dir.join("empty.env"), "").unwrap();
    drop(omnimem_store::Store::open(dir.join("omnimem.db")).unwrap());
    Scratch(dir)
}

fn enrol(dir: &Path) {
    std::fs::write(
        dir.join("cloud").join("instance.json"),
        r#"{"url": "http://127.0.0.1:9", "instance_id": "inst_cli", "enrolled_at": 0, "key": "none"}"#,
    )
    .unwrap();
}

fn join(dir: &Path) {
    std::fs::write(
        dir.join("cloud").join("telepathy.json"),
        r#"{"instance_id": "inst_cli", "joined_at": 0, "key_id": "0123456789abcdef"}"#,
    )
    .unwrap();
}

fn sync(scratch: &Scratch) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_omnimem"))
        .env("OMNIMEM_ENV_FILE", scratch.0.join("empty.env"))
        .env("HOME", &scratch.0)
        .env("NO_COLOR", "1")
        .arg("--db")
        .arg(scratch.0.join("omnimem.db"))
        .args(["telepathy", "sync"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn said(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Take the command's request as the running OmniMem does, and answer it.
fn answer(dir: &Path, sent: usize, read: usize, problem: Option<&str>) {
    let request = dir.join("cloud").join("telepathy.sync");
    let until = Instant::now() + Duration::from_secs(20);
    while !request.exists() {
        assert!(Instant::now() < until, "the command left no request");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_file(&request).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let done = serde_json::json!({
        "started_ms": now.as_millis() as u64,
        "at": now.as_secs(),
        "sent": sent,
        "read": read,
        "problem": problem,
    });
    omnimem_store::Store::open(dir.join("omnimem.db"))
        .unwrap()
        .string_set("meta:telepathy:synced", &done.to_string(), None)
        .unwrap();
}

#[test]
fn a_machine_that_isnt_enrolled_or_hasnt_joined_is_told_at_once() {
    let scratch = scratch("unjoined");
    let started = Instant::now();
    let output = sync(&scratch).wait_with_output().unwrap();
    let (_, err) = said(&output);
    assert!(!output.status.success());
    assert!(err.contains("isn't enrolled with OmniMem Cloud"), "{err}");

    enrol(&scratch.0);
    let output = sync(&scratch).wait_with_output().unwrap();
    let (_, err) = said(&output);
    assert!(!output.status.success());
    assert!(err.contains("hasn't joined telepathy"), "{err}");
    // Nothing was asked of anybody, so nothing was waited for.
    assert!(!scratch.0.join("cloud").join("telepathy.sync").exists());
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn sync_asks_the_running_omnimem_and_prints_what_moved() {
    let scratch = scratch("sync");
    enrol(&scratch.0);
    join(&scratch.0);
    let child = sync(&scratch);
    answer(&scratch.0, 2, 5, None);
    let output = child.wait_with_output().unwrap();
    let (out, err) = said(&output);
    assert!(output.status.success(), "{err}");
    assert!(
        out.contains("Synced. Sent 2 changes and read 5 from your other machines."),
        "{out}"
    );
    assert!(out.contains("Waiting to go: 0."), "{out}");

    // One that was tried and couldn't: the reason, and a failing exit.
    let child = sync(&scratch);
    answer(
        &scratch.0,
        0,
        0,
        Some(
            "telepathy is off for this machine's group: switch it on in the OmniMem Cloud dashboard",
        ),
    );
    let output = child.wait_with_output().unwrap();
    let (out, err) = said(&output);
    assert!(!output.status.success(), "{out}");
    assert!(
        err.contains("Telepathy couldn't sync: telepathy is off for this machine's group"),
        "{err}"
    );
}
