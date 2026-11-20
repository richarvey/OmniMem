//! JSON Lines, read the way a log still being written has to be.

use serde_json::Value;

/// One line of a JSONL file that parsed as a JSON object.
pub(crate) struct Line {
    pub value: Value,
    /// Where the line after this one starts, in the bytes given.
    pub end: usize,
}

/// What reading the lines found.
pub(crate) struct Lines {
    pub lines: Vec<Line>,
    /// Lines that weren't a JSON object and were skipped.
    pub skipped: usize,
    /// The end of the last whole line. A last line with no newline after it
    /// is half-written unless the file is settled, and isn't counted.
    pub complete: usize,
}

/// Read every line that is a JSON object.
///
/// A line that isn't valid JSON costs that line only: a session log is
/// appended to by a program that can be killed mid-write, and one bad line
/// mustn't lose the session. With `settled` false a final line that has no
/// newline yet is left for the next read, even if it happens to parse.
pub(crate) fn read(bytes: &[u8], settled: bool) -> Lines {
    let mut out = Lines {
        lines: Vec::new(),
        skipped: 0,
        complete: 0,
    };
    let mut start = 0;
    while start < bytes.len() {
        let (line_end, next, terminated) = match bytes[start..].iter().position(|&b| b == b'\n') {
            Some(i) => (start + i, start + i + 1, true),
            None => (bytes.len(), bytes.len(), false),
        };
        if !terminated && !settled {
            break;
        }
        let line = &bytes[start..line_end];
        if !line.iter().all(u8::is_ascii_whitespace) {
            match serde_json::from_slice::<Value>(line) {
                Ok(value @ Value::Object(_)) => out.lines.push(Line { value, end: next }),
                _ => out.skipped += 1,
            }
        }
        out.complete = next;
        start = next;
    }
    out
}

/// Whether the first few lines look like JSONL objects, and those objects.
pub(crate) fn sample(bytes: &[u8], max_lines: usize) -> Vec<Value> {
    bytes
        .split(|&b| b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .take(max_lines)
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .filter(Value::is_object)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_written_last_line_costs_that_line_only() {
        let bytes = b"{\"a\":1}\nnot json\n{\"b\":2}\n{\"c\":";
        let live = read(bytes, false);
        assert_eq!(live.lines.len(), 2);
        assert_eq!(live.skipped, 1);
        assert_eq!(
            live.complete,
            bytes.len() - 5,
            "the tail is left for next time"
        );
        let settled = read(bytes, true);
        assert_eq!(settled.lines.len(), 2);
        assert_eq!(settled.skipped, 2);
        assert_eq!(settled.complete, bytes.len());
    }

    #[test]
    fn an_unterminated_last_line_that_parses_waits_unless_settled() {
        let bytes = b"{\"a\":1}\n{\"b\":2}";
        assert_eq!(read(bytes, false).lines.len(), 1);
        assert_eq!(read(bytes, true).lines.len(), 2);
    }

    #[test]
    fn blank_lines_and_crlf_are_fine() {
        let lines = read(b"\r\n{\"a\":1}\r\n\n{\"b\":2}\r\n", true);
        assert_eq!((lines.lines.len(), lines.skipped), (2, 0));
    }
}
