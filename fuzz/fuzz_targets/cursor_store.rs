//! The reader of Cursor's own store on arbitrary bytes. A store's rows hold
//! one message each as JSON, and those are what Cursor wrote; the bytes are
//! offered as messages, a line each. It must never panic, and whatever it
//! reads must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{fuzzing::cursor_store_bubbles, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    if let Some(raw) = cursor_store_bubbles(data) {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
