//! The Mistral Vibe parser on arbitrary bytes: as a 1.x session file, as a
//! 2.x `messages.jsonl`, and as a 3.x Unified store, which is a folder the
//! fuzzer can't make, so its replay is driven directly (a
//! `projection-state.json`, a zero byte, then a journal). It must never
//! panic, never claim to have read more than it was given, and whatever it
//! reads must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Input, Vibe, fuzzing, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let input = Input::whole("session_fuzz/messages.jsonl", data);
    let _ = Vibe.detect(&input);
    if let Ok(parsed) = Vibe.parse(&input) {
        assert!(parsed.consumed as usize <= data.len());
        for raw in parsed.sessions {
            let (session, _) = scrub(raw, gate(), 0, None);
            assert!(!session.turns.is_empty());
        }
    }
    if let Some(raw) = fuzzing::vibe_unified(data) {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
