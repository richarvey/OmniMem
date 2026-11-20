//! OpenCode's rows on arbitrary bytes. Its sessions are rows of a SQLite
//! file, which the fuzzer can't make, so this drives the code that reads a
//! row's JSON: each line is one row (`m`, `p` for 1.x, `u`, `a`, `q` for
//! 2.x, then the JSON). It must never panic, and whatever it reads must go
//! through the gate. The bytes are also offered as an upload, which is
//! refused whatever they are.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Adapter, Input, OpenCode, fuzzing, scrub};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| Scrubber::builder().placeholder_key([1; 32]).build().expect("the built-in rules compile"))
}

fuzz_target!(|data: &[u8]| {
    let input = Input::whole("opencode.db", data);
    let _ = OpenCode.detect(&input);
    assert!(OpenCode.parse(&input).is_err());
    if let Some(raw) = fuzzing::opencode_rows(data) {
        let (session, _) = scrub(raw, gate(), 0, None);
        assert!(!session.turns.is_empty());
    }
});
