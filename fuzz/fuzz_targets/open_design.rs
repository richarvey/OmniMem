//! The Open Design export parser on arbitrary bytes. The database's rows
//! hold the same events an export's blocks do, and both go through one
//! builder, so the bytes are offered as an export: it must never panic,
//! never claim to have read more than it was given, and whatever it reads
//! must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Input, OpenDesign, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let input = Input::whole(".transcript.jsonl", data);
    let _ = OpenDesign.detect(&input);
    let Ok(parsed) = OpenDesign.parse(&input) else {
        return;
    };
    assert!(parsed.consumed as usize <= data.len());
    for raw in parsed.sessions {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
