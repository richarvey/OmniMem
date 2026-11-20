//! The Codex parser on arbitrary bytes: it must never panic, never claim to
//! have read more than it was given, and whatever it reads must go through
//! the gate. The bytes are also read as the tail of a log being carried on,
//! with themselves as the file's head.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Codex, Input, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let _ = Codex.detect(&Input::whole("rollout-fuzz.jsonl", data));
    for (settled, offset) in [(true, 0), (false, 0), (true, 1)] {
        let input = Input {
            name: "rollout-fuzz.jsonl",
            bytes: data,
            offset,
            head: data,
            settled,
        };
        let Ok(parsed) = Codex.parse(&input) else {
            continue;
        };
        assert!(parsed.consumed as usize <= data.len());
        for raw in parsed.sessions {
            let (session, _) = scrub(raw, gate(), 0, None);
            assert!(!session.turns.is_empty());
        }
    }
});
