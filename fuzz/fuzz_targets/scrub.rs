//! The scrub gate on arbitrary bytes: it must never panic, and what comes out
//! must be something a second scan leaves alone.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use omnimem_scrub::{KnownSecrets, PiiClass, RawText, Scrubber};

fn gate() -> &'static Scrubber {
    static GATE: OnceLock<Scrubber> = OnceLock::new();
    GATE.get_or_init(|| {
        let mut known = KnownSecrets::new(b"fuzz".to_vec());
        known.add("house", "house-format-secret-0042");
        Scrubber::builder()
            .placeholder_key([1; 32])
            .pii_classes(PiiClass::ALL)
            .known_secrets(known)
            .build()
            .expect("the built-in rules compile")
    })
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let gate = gate();
    let (once, _) = gate.scan(&RawText::from(text.as_ref()));
    let (twice, report) = gate.scan(&RawText::from(once.as_str()));
    assert_eq!(report.total(), 0, "a second scan found something");
    assert_eq!(once, twice, "a second scan changed something");
});
