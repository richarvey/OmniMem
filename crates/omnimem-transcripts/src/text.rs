//! Small helpers for the raw strings an adapter handles before it wraps them.

use serde_json::Value;

/// `text` cut to its first `head` characters and, when `tail` is above 0,
/// its last `tail` too, with a marker where the middle went.
pub(crate) fn clip_middle(text: &str, head: usize, tail: usize) -> String {
    let total = text.chars().count();
    if total <= head + tail {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(head).collect();
    if tail > 0 {
        out.push_str("\n[...]\n");
        out.extend(text.chars().skip(total - tail));
    }
    out
}

/// A JSON value on one line, for a tool input that has no field worth
/// picking out.
pub(crate) fn compact_json(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The last folder of a path, Unix or Windows: what a project is called when
/// nobody says otherwise.
pub(crate) fn folder_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// An RFC 3339 time as Unix seconds.
pub(crate) fn parse_rfc3339(text: &str) -> Option<f64> {
    let time = chrono::DateTime::parse_from_rfc3339(text.trim()).ok()?;
    Some(time.timestamp_millis() as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_keeps_both_ends_and_whole_characters() {
        assert_eq!(clip_middle("short", 10, 5), "short");
        assert_eq!(clip_middle("abcdefghij", 3, 2), "abc\n[...]\nij");
        assert_eq!(clip_middle("ééééé", 2, 0), "éé");
    }

    #[test]
    fn a_folder_name_from_either_kind_of_path() {
        assert_eq!(folder_name("/home/x/git/omnimem/"), "omnimem");
        assert_eq!(folder_name(r"C:\Users\x\omnimem"), "omnimem");
        assert_eq!(folder_name(""), "");
    }

    #[test]
    fn times_parse_to_unix_seconds() {
        assert_eq!(
            parse_rfc3339("2026-11-20T09:14:02.118Z"),
            Some(1_795_166_042.118)
        );
        assert_eq!(parse_rfc3339("yesterday"), None);
    }
}
