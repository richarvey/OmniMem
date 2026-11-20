//! The Cursor transcript parser on arbitrary bytes, as the JSONL form and as
//! the older text form: it must never panic, never claim to have read more
//! than it was given, and whatever it reads must go through the gate.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Cursor, Input, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    // A path, so the folder's name is checked against the paths inside.
    let name = "/h/.cursor/projects/a-b-c/agent-transcripts/fuzz/fuzz.jsonl";
    let input = Input::whole(name, data);
    let _ = Cursor.detect(&input);
    let Ok(parsed) = Cursor.parse(&input) else {
        return;
    };
    assert!(parsed.consumed as usize <= data.len());
    for raw in parsed.sessions {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
