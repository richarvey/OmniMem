//! The VS Code chat session parser on arbitrary bytes, as a mutation log and
//! as a flat session: it must never panic, never claim to have read more
//! than it was given, and whatever it reads must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Copilot, Input, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let _ = Copilot.detect(&Input::whole("fuzz.jsonl", data));
    for settled in [true, false] {
        let input = Input {
            name: "fuzz.jsonl",
            bytes: data,
            offset: 0,
            head: data,
            settled,
        };
        let Ok(parsed) = Copilot.parse(&input) else {
            continue;
        };
        assert!(parsed.consumed as usize <= data.len());
        for raw in parsed.sessions {
            let (session, _) = scrub(raw, gate(), 0, None);
            assert!(!session.turns.is_empty());
        }
    }
});
