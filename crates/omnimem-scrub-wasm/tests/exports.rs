//! The gate the page calls, driven natively: `configure`, `scan` and
//! `finish`, and the five exports around them.
//!
//! The module keeps one gate for the whole process, so every test here holds
//! `GATE` while it uses it. Nothing here prints: a failed assertion names
//! what went wrong, never the text that was scanned.

use std::sync::{Mutex, MutexGuard};

use omnimem_scrub_wasm::{
    configure, finish, omm_alloc, omm_configure, omm_finish, omm_free, omm_scan, scan,
};
use serde_json::Value;

static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const KEY: &str = "0707070707070707070707070707070707070707070707070707070707070707";
const OTHER_KEY: &str = "0808080808080808080808080808080808080808080808080808080808080808";
const HOUSE_RULE: &str = "[[rules]]\nid = \"house-token\"\nregex = '''\\bomm_[a-z0-9]{12}\\b'''\n";

/// The configuration the page sends, as `scripts/scrub-wasm.sh --check` does.
const FIXTURE_CONFIG: &str = include_str!("config.json");
const FIXTURE: &[u8] = include_bytes!("unicode.txt");

/// Every credential and address planted in `unicode.txt`.
const PLANTED: [&str; 7] = [
    "ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L",
    "hunter2correcthorse",
    "omm_abc123def456",
    "ric@example.org",
    "192.168.1.20",
    "sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v",
    "BEGIN PRIVATE KEY",
];

fn config(key: &str, extra: &Value) -> String {
    let mut config = serde_json::json!({ "key": key });
    for (name, value) in extra.as_object().into_iter().flatten() {
        config[name] = value.clone();
    }
    config.to_string()
}

fn report() -> Value {
    serde_json::from_str(&finish()).expect("the report is JSON")
}

/// The length half of a packed result. On the 64-bit hosts these tests run
/// on, the pointer half has lost its high bits (`packed` is built for
/// wasm32's 32-bit pointers), so a result can be measured here but not read.
fn packed_len(packed: u64) -> usize {
    (packed & 0xffff_ffff) as usize
}

/// Hand `bytes` to an export as the page does, in memory from `omm_alloc`.
fn call(export: unsafe extern "C" fn(*const u8, usize) -> u64, bytes: &[u8]) -> u64 {
    let ptr = omm_alloc(bytes.len());
    // SAFETY: `ptr` is `bytes.len()` writable bytes from `omm_alloc`, handed
    // to the export and freed with the same length.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let packed = export(ptr, bytes.len());
        omm_free(ptr, bytes.len());
        packed
    }
}

#[test]
fn the_fixture_comes_out_clean_and_the_report_says_what_was_found() {
    let _gate = gate();
    configure(FIXTURE_CONFIG).expect("the fixture configuration builds a gate");
    finish();

    let lines: Vec<&[u8]> = FIXTURE.split(|&b| b == b'\n').collect();
    let clean: Vec<String> = lines
        .iter()
        .map(|line| scan(line).expect("the gate is configured"))
        .collect();
    for planted in PLANTED {
        assert!(
            clean.iter().all(|line| !line.contains(planted)),
            "a planted value survived the scan"
        );
    }
    // What isn't a secret is left as it was, accents and symbols included.
    assert!(clean[0].starts_with("café token: [redacted:github-token#"));
    assert!(clean[0].ends_with(" ✓"));
    // Bytes that aren't UTF-8 are read lossily, as the server reads them.
    assert!(clean[1].starts_with("bad utf8 \u{fffd}\u{fffd} password: [redacted:"));
    assert!(clean[2].starts_with("[redacted:house-token#"));
    assert_eq!(clean[4], "[redacted:private-key:segment]");

    let report = report();
    assert_eq!(report["segments"], lines.len());
    for rule in [
        "github-token",
        "house-token",
        "password-assignment",
        "pii-email",
        "pii-private-ip",
        "private-key",
        "stripe-key",
    ] {
        assert_eq!(report["counts"][rule], 1, "{rule}");
    }
    assert_eq!(report["findings"].as_array().unwrap().len(), 7);
    assert_eq!(report["findings"][0]["rule"], "github-token");
    assert_eq!(report["findings"][0]["segment"], 0);
    // Characters, not bytes: the é before it counts once.
    assert_eq!(report["findings"][0]["offset"], 12);
    assert_eq!(report["dropped_segments"], 1);
    // A report is findings only: nothing that was scanned is in it.
    let text = report.to_string();
    assert!(PLANTED.iter().all(|planted| !text.contains(planted)));
}

#[test]
fn finishing_starts_a_new_session() {
    let _gate = gate();
    configure(&config(KEY, &Value::Null)).unwrap();
    finish();
    scan(b"one").unwrap();
    scan(b"token: ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L").unwrap();
    let first = report();
    assert_eq!(first["segments"], 2);
    assert_eq!(first["counts"]["github-token"], 1);
    assert_eq!(first["findings"][0]["segment"], 1);

    let second = report();
    assert_eq!(second["segments"], 0);
    assert_eq!(second["counts"], serde_json::json!({}));
    assert_eq!(second["findings"], serde_json::json!([]));
}

#[test]
fn a_placeholder_depends_on_the_key_and_on_nothing_else() {
    let _gate = gate();
    let line = b"token: ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L";
    configure(&config(KEY, &Value::Null)).unwrap();
    let first = scan(line).unwrap();
    assert_eq!(scan(line).unwrap(), first);
    // Padding around the key is not part of it.
    configure(&config(&format!("  {KEY}\n"), &Value::Null)).unwrap();
    assert_eq!(scan(line).unwrap(), first);

    configure(&config(OTHER_KEY, &Value::Null)).unwrap();
    let other = scan(line).unwrap();
    assert!(other.starts_with("token: [redacted:github-token#"));
    assert_ne!(other, first);
    finish();
}

#[test]
fn rules_and_personal_data_classes_follow_the_configuration() {
    let _gate = gate();
    let line = b"omm_abc123def456 from ric@example.org";

    let builtin = configure(&config(KEY, &Value::Null)).unwrap();
    assert!(builtin > 0, "the built-in rules are always in force");
    assert_eq!(scan(line).unwrap(), "omm_abc123def456 from ric@example.org");

    // A blank rule file is no rule file.
    let blank = serde_json::json!({ "rules": "  \n", "pii": "off" });
    assert_eq!(configure(&config(KEY, &blank)).unwrap(), builtin);
    assert_eq!(scan(line).unwrap(), "omm_abc123def456 from ric@example.org");

    let house = serde_json::json!({ "rules": HOUSE_RULE });
    assert_eq!(configure(&config(KEY, &house)).unwrap(), builtin + 1);
    let clean = scan(line).unwrap();
    assert!(clean.starts_with("[redacted:house-token#"));
    assert!(clean.ends_with(" from ric@example.org"));

    let email = serde_json::json!({ "pii": "email" });
    assert!(configure(&config(KEY, &email)).unwrap() > builtin);
    let clean = scan(line).unwrap();
    assert!(clean.starts_with("omm_abc123def456 from [redacted:pii-email#"));
    finish();
}

#[test]
fn enough_dropped_segments_hold_the_session_for_a_person() {
    let _gate = gate();
    let key_block = b"-----BEGIN PRIVATE KEY-----";

    let two = serde_json::json!({ "quarantine_blocks": 2 });
    configure(&config(KEY, &two)).unwrap();
    scan(key_block).unwrap();
    let report_after_one = report();
    assert_eq!(report_after_one["dropped_segments"], 1);
    assert_eq!(report_after_one["quarantined"], false);

    scan(key_block).unwrap();
    scan(key_block).unwrap();
    let report_after_two = report();
    assert_eq!(report_after_two["dropped_segments"], 2);
    assert_eq!(report_after_two["quarantined"], true);
}

#[test]
fn a_configuration_that_cannot_be_used_says_why_and_changes_nothing() {
    let _gate = gate();
    let house = serde_json::json!({ "rules": HOUSE_RULE });
    configure(&config(KEY, &house)).unwrap();

    let not_json = configure("{ not json").unwrap_err();
    assert!(
        not_json.starts_with("not a valid configuration: "),
        "{not_json}"
    );
    for key in [
        "",
        "0707",
        // The right length, but not hex.
        &"zz".repeat(32),
        // 64 bytes that aren't 64 characters.
        &"é".repeat(32),
        &format!("{KEY}07"),
    ] {
        assert_eq!(
            configure(&config(key, &Value::Null)).unwrap_err(),
            "key must be 64 hex characters"
        );
    }
    let no_key = configure("{}").unwrap_err();
    assert_eq!(no_key, "key must be 64 hex characters");

    let unknown_class = serde_json::json!({ "pii": "email,shoe-size" });
    let error = configure(&config(KEY, &unknown_class)).unwrap_err();
    assert!(error.contains("shoe-size"), "{error}");

    // The gate fails closed: a rule file that doesn't load is an error,
    // never a smaller rule set.
    let broken =
        serde_json::json!({ "rules": "[[rules]]\nid = \"broken\"\nregex = '''(unclosed'''\n" });
    assert!(configure(&config(KEY, &broken)).is_err());
    let not_toml = serde_json::json!({ "rules": "this is not a rule file" });
    assert!(configure(&config(KEY, &not_toml)).is_err());

    // The gate built before all of that is still the one in force.
    assert!(
        scan(b"omm_abc123def456")
            .unwrap()
            .starts_with("[redacted:house-token#")
    );
    finish();
}

#[test]
fn memory_from_the_module_is_zeroed_and_freed_by_its_length() {
    let ptr = omm_alloc(64);
    assert!(!ptr.is_null());
    // SAFETY: 64 bytes from `omm_alloc`, freed once with the same length.
    unsafe {
        assert!(std::slice::from_raw_parts(ptr, 64).iter().all(|&b| b == 0));
        std::ptr::write_bytes(ptr, 0xa5, 64);
        assert!(
            std::slice::from_raw_parts(ptr, 64)
                .iter()
                .all(|&b| b == 0xa5)
        );
        omm_free(ptr, 64);
        // Nothing to free is not an error.
        omm_free(std::ptr::null_mut(), 0);
        omm_free(std::ptr::null_mut(), 64);
    }
    let empty = omm_alloc(0);
    // SAFETY: the empty allocation `omm_alloc` just made.
    unsafe { omm_free(empty, 0) };
}

#[test]
fn the_exports_answer_what_the_functions_do() {
    let _gate = gate();
    let house = serde_json::json!({ "rules": HOUSE_RULE });
    let rules = configure(&config(KEY, &house)).unwrap();

    let configured = call(omm_configure, config(KEY, &house).as_bytes());
    assert_eq!(
        packed_len(configured),
        serde_json::json!({ "ok": true, "rules": rules })
            .to_string()
            .len()
    );
    let refused = call(omm_configure, config("0707", &Value::Null).as_bytes());
    assert_eq!(
        packed_len(refused),
        serde_json::json!({ "error": "key must be 64 hex characters" })
            .to_string()
            .len()
    );

    // The same segments through the export and through the function give
    // the same clean text and the same report.
    let line = "café omm_abc123def456 ✓".as_bytes();
    finish();
    let scanned = call(omm_scan, line);
    // SAFETY: a null pointer and no length is the empty segment.
    let nothing = unsafe { omm_scan(std::ptr::null(), 0) };
    let finished = omm_finish();

    let clean = scan(line).unwrap();
    assert!(clean.starts_with("café [redacted:house-token#"));
    assert_eq!(packed_len(scanned), clean.len());
    assert_eq!(scan(b"").unwrap(), "");
    assert_eq!(packed_len(nothing), 0);
    let report = finish();
    assert_eq!(packed_len(finished), report.len());
    assert_eq!(
        serde_json::from_str::<Value>(&report).unwrap()["segments"],
        2
    );

    // The export started a new session, as `finish` does.
    assert_eq!(packed_len(omm_finish()), finish().len());
}
