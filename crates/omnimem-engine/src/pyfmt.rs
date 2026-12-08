//! Formatting that has to match what 6.x Python wrote.
//!
//! Stored fields were written with `str(float)` and `json.dumps` defaults,
//! and records move between versions through backups, so the Rust side
//! writes the same text.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

pub use omnimem_core::pyjson::{py_float, py_json};

pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `str(time.time())`
pub fn now_str() -> String {
    py_float(now_secs())
}

/// `s[:n]` on a Python string: by character, not byte.
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Python's `round(x, digits)` for the non-tie cases that matter here.
pub fn round_to(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (x * m).round() / m
}

/// `tools._compact`: drop keys whose value is null, `""`, `[]` or `{}`.
pub fn compact(map: Map<String, Value>) -> Value {
    Value::Object(
        map.into_iter()
            .filter(|(_, v)| match v {
                Value::Null => false,
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(o) => !o.is_empty(),
                _ => true,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_print_like_python() {
        assert_eq!(py_float(1.0), "1.0");
        assert_eq!(py_float(0.2), "0.2");
        assert_eq!(py_float(0.7700000000000001), "0.7700000000000001");
        assert_eq!(py_float(1788802536.1234567), "1788802536.1234567");
    }

    #[test]
    fn json_dumps_defaults() {
        assert_eq!(
            py_json(&json!(["python", "docker"])),
            r#"["python", "docker"]"#
        );
        assert_eq!(py_json(&json!([])), "[]");
        assert_eq!(
            py_json(&json!({"key": "a", "n": 1})),
            r#"{"key": "a", "n": 1}"#
        );
        // Built from pieces so no tool or editor can decode the escapes.
        let expected = format!("[\"caf{b}u00e9\", \"{b}ud83d{b}ude80\"]", b = '\\');
        assert_eq!(py_json(&json!(["caf\u{e9}", "\u{1F680}"])), expected);
        assert_eq!(py_json(&json!("line\n\"q\"")), r#""line\n\"q\"""#);
    }

    #[test]
    fn compact_drops_empties_only() {
        let mut m = Map::new();
        m.insert("a".into(), json!(null));
        m.insert("b".into(), json!(""));
        m.insert("c".into(), json!([]));
        m.insert("d".into(), json!(0));
        m.insert("e".into(), json!(false));
        assert_eq!(compact(m), json!({"d": 0, "e": false}));
    }
}
