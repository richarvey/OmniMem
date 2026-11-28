//! Before `omm_configure` there is no gate, and nothing is scanned.
//!
//! One test in a file of its own: the gate is one per process, and no other
//! test may have built it first.

use omnimem_scrub_wasm::{configure, finish, omm_alloc, omm_finish, omm_free, omm_scan, scan};
use serde_json::Value;

#[test]
fn nothing_is_scanned_until_the_gate_is_configured() {
    let line = b"token: ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L";
    assert_eq!(scan(line), None);
    // The export answers with no text at all, never the text it was given.
    let ptr = omm_alloc(line.len());
    // SAFETY: `ptr` is `line.len()` bytes from `omm_alloc`, freed once.
    let packed = unsafe {
        std::ptr::copy_nonoverlapping(line.as_ptr(), ptr, line.len());
        let packed = omm_scan(ptr, line.len());
        omm_free(ptr, line.len());
        packed
    };
    assert_eq!(packed & 0xffff_ffff, 0);

    // The report is an empty one, and the same from the export.
    let empty = finish();
    let report: Value = serde_json::from_str(&empty).unwrap();
    assert_eq!(report["segments"], 0);
    assert_eq!(report["findings"], serde_json::json!([]));
    assert_eq!(report["quarantined"], false);
    assert_eq!((omm_finish() & 0xffff_ffff) as usize, empty.len());

    // A configuration that is refused builds no gate either.
    assert!(configure(r#"{"key": "short"}"#).is_err());
    assert_eq!(scan(line), None);

    let key = "07".repeat(32);
    assert!(configure(&format!(r#"{{"key": "{key}"}}"#)).unwrap() > 0);
    assert_eq!(
        scan(line).as_deref().map(|clean| clean.contains("ghp_")),
        Some(false)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&finish()).unwrap()["segments"],
        1
    );
}
