//! The Amazon Q CLI conversation parser on arbitrary bytes. The database's
//! rows hold the same JSON object a saved conversation is, and both go
//! through one function, so the bytes are offered as a saved conversation:
//! it must never panic, never claim to have read more than it was given,
//! and whatever it reads must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Input, Kiro, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let input = Input::whole("conversation.json", data);
    let _ = Kiro.detect(&input);
    let Ok(parsed) = Kiro.parse(&input) else {
        return;
    };
    assert!(parsed.consumed as usize <= data.len());
    for raw in parsed.sessions {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
