//! Small helpers for the raw strings an adapter handles before it wraps them.

use omnimem_scrub::RawText;
use serde_json::Value;

/// What a tool's input summary may run to before the gate sees it.
const INPUT_CHARS: usize = 4_000;
/// A tool's output is kept as its start and its end.
const OUTPUT_HEAD_CHARS: usize = 6_000;
const OUTPUT_TAIL_CHARS: usize = 2_000;
/// A pasted file can be megabytes; a turn's words are in its first part.
const TEXT_CHARS: usize = 400_000;

/// A tool call's input, cut to the length every adapter keeps.
pub(crate) fn input_text(text: &str) -> RawText {
    RawText::new(clip_middle(text, INPUT_CHARS, 0))
}

/// A tool call's output: its start and its end.
pub(crate) fn output_text(text: &str) -> RawText {
    RawText::new(clip_middle(text, OUTPUT_HEAD_CHARS, OUTPUT_TAIL_CHARS))
}

/// A turn's words.
pub(crate) fn turn_text(text: &str) -> RawText {
    RawText::new(clip_middle(text, TEXT_CHARS, 0))
}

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

/// An ISO 8601 time as Unix seconds. One with no zone is taken as UTC, for
/// want of anything in the file to say where it was written.
pub(crate) fn parse_iso_or_utc(text: &str) -> Option<f64> {
    parse_rfc3339(text).or_else(|| {
        let naive =
            chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%dT%H:%M:%S%.f").ok()?;
        Some(naive.and_utc().timestamp_millis() as f64 / 1000.0)
    })
}

/// A Unix time in milliseconds, as seconds.
pub(crate) fn millis_to_secs(millis: &Value) -> Option<f64> {
    let millis = millis.as_f64()?;
    (millis.is_finite() && millis > 0.0).then_some(millis / 1000.0)
}

/// Whether `needle` is somewhere in `haystack`.
pub(crate) fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// A file's own name, from either kind of path.
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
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
        assert_eq!(
            parse_iso_or_utc("2026-10-05T10:15:02.120417+00:00"),
            Some(1_791_195_302.12)
        );
        assert_eq!(
            parse_iso_or_utc("2026-10-05T10:15:02.120417"),
            Some(1_791_195_302.12)
        );
        assert_eq!(parse_iso_or_utc("2026-10-05"), None);
    }
}
