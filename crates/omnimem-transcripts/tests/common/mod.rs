//! What the adapters' tests share: the gate, the planted credentials and the
//! golden comparison.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use omnimem_scrub::{Report, Scrubber};
use omnimem_transcripts::{Adapter, Input, Parsed, RawSession, Session, scrub, sha256_hex};
use serde::Serialize;

/// The two credentials planted in every fixture, in pieces so the
/// repository's own secret scan passes this file. Made up; never live.
pub const PLANTED: [&str; 2] = [
    concat!("sk_live_", "Zq8LkP0vXa9TbNq8Zr2LkP0v"),
    concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L"),
];

pub fn fixtures(client: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(client)
}

pub fn gate() -> Scrubber {
    Scrubber::builder()
        .placeholder_key([4; 32])
        .build()
        .unwrap()
}

/// A SQLite file made from a fixture's SQL, in a folder of its own under the
/// build's temporary folder. Fixtures are kept as SQL so they can be read.
pub fn database(folder: &str, file: &str, sql: &Path) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(folder);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(&std::fs::read_to_string(sql).unwrap())
        .unwrap();
    drop(conn);
    path
}

/// One raw session through the gate, numbered from `first_index`.
pub fn clean(raw: RawSession, first_index: u32) -> (Session, Report) {
    scrub(raw, &gate(), first_index, None)
}

/// What an adapter made of something, expecting one session, scrubbed.
pub fn one(parsed: Parsed, bytes: &[u8]) -> (Session, Report) {
    assert_eq!(parsed.sessions.len(), 1);
    let mut raw = parsed.sessions.into_iter().next().unwrap();
    raw.source.sha256 = sha256_hex(bytes);
    raw.source.byte_end = bytes.len() as u64;
    clean(raw, 0)
}

/// Parse and scrub a whole, settled file, expecting one session.
pub fn read(adapter: &dyn Adapter, name: &str, bytes: &[u8]) -> (Session, Report) {
    one(adapter.parse(&Input::whole(name, bytes)).unwrap(), bytes)
}

/// Compare with a golden file, or write it under `UPDATE_GOLDEN=1`.
pub fn golden<T: Serialize>(value: &T, expected: &Path) {
    let got = serde_json::to_string_pretty(value).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(expected, &got).unwrap();
    }
    let want = std::fs::read_to_string(expected).unwrap_or_default();
    // Not printed whole on a mismatch; the first line that differs says enough.
    let differs = got.lines().zip(want.lines()).position(|(g, w)| g != w);
    assert!(
        got == want,
        "the session no longer reads as {} says (first difference at line {:?}; {} lines against {})",
        expected.file_name().unwrap().to_string_lossy(),
        differs.map(|l| l + 1),
        got.lines().count(),
        want.lines().count()
    );
}

/// Neither planted credential, nor a recognisable part of one, is in `whole`.
pub fn none_planted(whole: &str) {
    for secret in PLANTED {
        assert!(!whole.contains(secret), "a planted credential survived");
        assert!(
            !whole.contains(&secret[8..24]),
            "part of a planted credential survived"
        );
    }
}

/// The byte offset just after the first line containing `needle`.
pub fn after_line_with(bytes: &[u8], needle: &str) -> usize {
    let text = std::str::from_utf8(bytes).unwrap();
    let at = text.find(needle).unwrap();
    at + text[at..].find('\n').unwrap() + 1
}

/// Read an append-only log in two goes, stopping the first at every line
/// end in turn, and check the turns are the ones a single read gives.
pub fn every_cut_gives_the_same_turns(adapter: &dyn Adapter, whole: &[u8]) {
    let (complete, _) = read(adapter, "s.jsonl", whole);
    let line_ends: Vec<usize> = whole
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    for &cut in &line_ends {
        let first = adapter
            .parse(&Input {
                name: "s.jsonl",
                bytes: &whole[..cut],
                offset: 0,
                head: &whole[..cut],
                settled: false,
            })
            .unwrap();
        let consumed = first.consumed as usize;
        assert!(consumed <= cut);
        let mut turns = Vec::new();
        for raw in first.sessions {
            turns.extend(clean(raw, 0).0.turns);
        }
        let rest = adapter
            .parse(&Input {
                name: "s.jsonl",
                bytes: &whole[consumed..],
                offset: consumed as u64,
                head: whole,
                settled: true,
            })
            .unwrap();
        for raw in rest.sessions {
            let next = turns.len() as u32;
            let (session, _) = clean(raw, next);
            assert_eq!(session.id, complete.id, "the session lost its id at {cut}");
            assert_eq!(session.project, complete.project);
            turns.extend(session.turns);
        }
        assert!(
            turns == complete.turns,
            "cutting at byte {cut} changed what was read"
        );
    }
}
