//! Small helpers for the raw strings an adapter handles before it wraps them.

use omnimem_scrub::RawText;
use serde_json::Value;

/// What a tool's input summary may run to before the gate sees it.
pub(crate) const INPUT_CHARS: usize = 4_000;
/// A tool's output is kept from its start. Not its end as well: a cut in
/// the middle can fall inside a secret, and the half after the cut would
/// then be scanned without the name or the prefix that says what it is.
pub(crate) const OUTPUT_CHARS: usize = 8_000;
/// A pasted file can be megabytes; a turn's words are in its first part.
pub(crate) const TEXT_CHARS: usize = 400_000;
/// How far back from a cut a break between words is looked for.
const BACK_OFF_CHARS: usize = 512;

/// What a declined call's output starts with, whichever adapter wrote it.
/// `classify` reads these back to class the call, which a test there checks.
pub(crate) const DECLINED_MARK: &str = "[declined by the user]\n";
/// What an interrupted call's output starts with.
pub(crate) const INTERRUPTED_MARK: &str = "[interrupted]\n";

/// A JSON object's string field, or `""` when it is missing or not a string.
pub(crate) fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Whether a JSON object's field is `true`: missing, or anything else, isn't.
pub(crate) fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

/// A tool call's input, cut to the length every adapter keeps.
pub(crate) fn input_text(text: &str) -> RawText {
    RawText::new(clip_head(text, INPUT_CHARS))
}

/// A tool call's output: its start.
pub(crate) fn output_text(text: &str) -> RawText {
    RawText::new(clip_head(text, OUTPUT_CHARS))
}

/// A turn's words.
pub(crate) fn turn_text(text: &str) -> RawText {
    RawText::new(clip_head(text, TEXT_CHARS))
}

/// The first `max` characters of `text`, cut back to a break between words
/// when there is one near the end. This is done before the gate has seen
/// the text, so the cut mustn't leave the front of a token that a rule
/// would only know whole: one cut short of its length, or of the boundary
/// after it. A run of over 512 characters with no space in it is cut where
/// it falls, and what is left of it is still long enough for the rules that
/// match by prefix or by name.
pub(crate) fn clip_head(text: &str, max: usize) -> String {
    let Some((cut, _)) = text.char_indices().nth(max) else {
        return text.to_owned();
    };
    let head = &text[..cut];
    let floor = head
        .char_indices()
        .rev()
        .take(BACK_OFF_CHARS)
        .last()
        .map_or(0, |(index, _)| index);
    match head[floor..].rfind(char::is_whitespace) {
        Some(space) => head[..floor + space].to_owned(),
        None => head.to_owned(),
    }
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
    fn a_cut_falls_between_words_and_never_inside_a_character() {
        // Short enough: as it is.
        assert_eq!(clip_head("one two", 100), "one two");
        // Cut back to the break before the word the limit falls in.
        assert_eq!(clip_head("alpha beta gamma", 12), "alpha beta");
        // Nothing but one long run: cut where it falls.
        assert_eq!(clip_head(&"x".repeat(2_000), 600).len(), 600);
        // Counted in characters, cut on one.
        let accented = "é".repeat(50);
        assert_eq!(clip_head(&accented, 10).chars().count(), 10);
        let words = "naïve café ".repeat(100);
        assert!(
            clip_head(&words, 205).ends_with("café") || clip_head(&words, 205).ends_with("naïve")
        );
    }

    #[test]
    fn a_tools_output_is_its_start_and_a_secret_is_never_split_by_the_cut() {
        // A long output with a named secret that runs past the limit: what
        // is kept ends before the token or holds its name with it, and there
        // is no second piece from further on for the token's tail to be in.
        let mut output = "building...\n".repeat(600);
        output.push_str("DEPLOY_TOKEN=");
        output.push_str(&"A1b2C3d4".repeat(400));
        output.push_str("\ndone\n");
        let kept = clip_head(&output, OUTPUT_CHARS);
        assert!(kept.chars().count() <= OUTPUT_CHARS);
        assert!(
            !kept.contains("done"),
            "the end of the output was kept as well"
        );
        let tail = kept.rsplit("building...\n").next().unwrap();
        assert!(
            tail.is_empty() || tail.starts_with("DEPLOY_TOKEN="),
            "{tail:.40}"
        );
    }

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
