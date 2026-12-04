//! Why a tool call failed, read from its output after the gate.
//!
//! Plain substring and shape checks in a fixed order, most specific first, so
//! the same output always gets the same class. It runs on scrubbed text: a
//! class never depends on anything the gate took out.

use omnimem_scrub::CleanText;

use crate::model::{ErrorClass, ToolKind, ToolStatus};

/// The start of OmniMem's own PreToolUse refusal (`hook.rs`, `deny_reason`).
/// A test in the binary crate keeps the two in step.
pub const GUARD_MARKERS: [&str; 2] = [
    "already tried on this project and abandoned",
    "already tried and abandoned",
];

/// How much of an output is looked at. An error says what it is early, and
/// a build log can run to megabytes.
const LOOK: usize = 6000;

fn has(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

/// `http 404`, `status: 503`, `HTTP/1.1 500`, `error 429`: a three-digit code
/// of the given hundred next to a word that says it is a status.
fn http_status(lower: &str, hundred: u8) -> bool {
    let bytes = lower.as_bytes();
    let lead = b'0' + hundred;
    (0..bytes.len().saturating_sub(2)).any(|i| {
        bytes[i] == lead
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && !bytes.get(i + 3).is_some_and(u8::is_ascii_digit)
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.')
            && {
                // Back about 24 bytes, to wherever a character starts: the
                // text is anything a tool printed, in any script.
                let mut start = i.saturating_sub(24);
                while !lower.is_char_boundary(start) {
                    start += 1;
                }
                let before = &lower[start..i];
                has(
                    before,
                    &[
                        "http", "status", "error", "code", "response", "returned", "api",
                    ],
                )
            }
    })
}

/// The class of a failed call, or `None` for one that didn't fail.
pub fn error_class(
    kind: ToolKind,
    status: ToolStatus,
    exit_code: Option<i64>,
    output: &CleanText,
) -> Option<ErrorClass> {
    let text: String = output.as_str().chars().take(LOOK).collect();
    // The guard's refusal reads as an error to the client, and it is the one
    // "failure" that means something worked.
    if has(&text, &GUARD_MARKERS) {
        return Some(ErrorClass::OmnimemGuard);
    }
    let failed = status == ToolStatus::Error || exit_code.is_some_and(|c| c != 0);
    if !failed {
        return None;
    }
    let lower = text.to_lowercase();
    let class = if has(
        &lower,
        &[
            "the user doesn't want to proceed",
            "user rejected",
            "user denied",
            "permission for this action",
            "permission for this command",
            "was rejected by the user",
            "requires approval",
            "declined by the user",
        ],
    ) {
        ErrorClass::Declined
    } else if has(
        &lower,
        &[
            "interrupted by user",
            "request interrupted",
            "[interrupted]",
            "was interrupted",
        ],
    ) || exit_code == Some(130)
    {
        ErrorClass::Interrupted
    } else if has(
        &lower,
        &[
            "timed out",
            "timeout exceeded",
            "deadline exceeded",
            "command timed out",
        ],
    ) || exit_code == Some(124)
    {
        ErrorClass::Timeout
    } else if has(
        &lower,
        &[
            "error[e",
            "could not compile",
            "compilation failed",
            "syntaxerror",
            "syntax error",
            "cannot find module",
            "modulenotfounderror",
            "importerror",
            "type error:",
            "error ts",
            "undefined reference",
            "undeclared identifier",
            "unresolved import",
            "build failed",
        ],
    ) {
        ErrorClass::CompileError
    } else if has(
        &lower,
        &[
            "test result: failed",
            "tests failed",
            "test failed",
            " failed, ",
            "assertion failed",
            "assertionerror",
            "failures:",
            "--- fail",
            "✗",
            "expected:",
        ],
    ) {
        ErrorClass::TestFailure
    } else if has(
        &lower,
        &[
            "permission denied",
            "eacces",
            "operation not permitted",
            "access is denied",
            "eperm",
        ],
    ) {
        ErrorClass::PermissionDenied
    } else if http_status(&lower, 5) {
        ErrorClass::ServerError
    } else if http_status(&lower, 4) {
        ErrorClass::ClientError
    } else if has(
        &lower,
        &[
            "no such file or directory",
            "command not found",
            "not found",
            "enoent",
            "does not exist",
            "cannot find",
            "is not recognized as",
        ],
    ) || exit_code == Some(127)
    {
        ErrorClass::NotFound
    } else if has(
        &lower,
        &[
            "connection refused",
            "could not resolve host",
            "network is unreachable",
            "connection reset",
            "econnrefused",
            "enotfound",
            "name or service not known",
            "tls handshake",
            "ssl certificate",
        ],
    ) {
        ErrorClass::Network
    } else if has(
        &lower,
        &[
            "<tool_use_error>",
            "invalid argument",
            "invalid input",
            "invalid parameter",
            "inputvalidationerror",
            "missing required",
            "unknown option",
            "unrecognized option",
            "usage:",
        ],
    ) {
        ErrorClass::InvalidInput
    } else {
        ErrorClass::Other
    };
    // A shell that only reports the class of thing every command can hit
    // still counts; a class is about the output, not the tool.
    let _ = kind;
    Some(class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnimem_scrub::{RawText, Scrubber};

    fn class(exit: Option<i64>, status: ToolStatus, output: &str) -> Option<ErrorClass> {
        let clean = Scrubber::builder()
            .build()
            .unwrap()
            .scan(&RawText::from(output))
            .0;
        error_class(ToolKind::Shell, status, exit, &clean)
    }

    #[test]
    fn the_marks_adapters_write_are_the_marks_read_here() {
        use crate::text::{DECLINED_MARK, INTERRUPTED_MARK};
        assert_eq!(
            class(
                None,
                ToolStatus::Error,
                &format!("{DECLINED_MARK}rm -rf build")
            ),
            Some(ErrorClass::Declined),
        );
        assert_eq!(
            class(
                None,
                ToolStatus::Error,
                &format!("{INTERRUPTED_MARK}cargo test")
            ),
            Some(ErrorClass::Interrupted),
        );
    }

    #[test]
    fn output_in_any_script_is_classified_and_never_cut_mid_character() {
        // A status code with accented, Cyrillic, CJK or box-drawing text in
        // the bytes before it: the look back must land on a character.
        for before in [
            "ééééééééééééé",
            "ошибка сервера при запросе",
            "サーバーからの応答がありません",
            "│ ✓ → … │ ✓ → … │",
            "€€€€€€€€€",
        ] {
            for code in ["500", "404", "429", "401"] {
                let _ = class(Some(1), ToolStatus::Error, &format!("{before} {code}"));
                let _ = class(
                    None,
                    ToolStatus::Error,
                    &format!("{before} status {code} {before}"),
                );
            }
        }
        assert_eq!(
            class(Some(1), ToolStatus::Error, "réponse du serveur: http 503"),
            Some(ErrorClass::ServerError)
        );
    }

    #[test]
    fn a_call_that_worked_has_no_class() {
        assert_eq!(
            class(Some(0), ToolStatus::Ok, "error[E0308] in a log it printed"),
            None
        );
        assert_eq!(class(None, ToolStatus::Ok, "404 pages checked"), None);
    }

    #[test]
    fn classes_come_from_the_output() {
        let err = ToolStatus::Error;
        for (output, exit, want) in [
            (
                "Exit code 101\nerror[E0308]: mismatched types",
                Some(101),
                ErrorClass::CompileError,
            ),
            (
                "test result: FAILED. 3 passed; 1 failed",
                Some(101),
                ErrorClass::TestFailure,
            ),
            (
                "bash: frobnicate: command not found",
                Some(127),
                ErrorClass::NotFound,
            ),
            (
                "cat: /etc/shadow: Permission denied",
                Some(1),
                ErrorClass::PermissionDenied,
            ),
            (
                "curl: (22) The requested URL returned error: 404",
                Some(22),
                ErrorClass::ClientError,
            ),
            (
                "HTTP/1.1 503 Service Unavailable",
                Some(1),
                ErrorClass::ServerError,
            ),
            (
                "curl: (7) Failed to connect: Connection refused",
                Some(7),
                ErrorClass::Network,
            ),
            ("Command timed out after 2m 0s", None, ErrorClass::Timeout),
            (
                "The user doesn't want to proceed with this tool use.",
                None,
                ErrorClass::Declined,
            ),
            (
                "<tool_use_error>File has not been read yet.</tool_use_error>",
                None,
                ErrorClass::InvalidInput,
            ),
            ("something else went wrong", Some(1), ErrorClass::Other),
        ] {
            assert_eq!(class(exit, err, output), Some(want), "{output}");
        }
    }

    #[test]
    fn a_number_is_only_a_status_beside_a_word_for_one() {
        assert_eq!(
            class(
                Some(1),
                ToolStatus::Error,
                "wrote 404 lines and then gave up"
            ),
            Some(ErrorClass::Other)
        );
        assert_eq!(
            class(Some(1), ToolStatus::Error, "version 1.404.2 is too old"),
            Some(ErrorClass::Other)
        );
        assert_eq!(
            class(Some(1), ToolStatus::Error, "status: 4040"),
            Some(ErrorClass::Other)
        );
    }

    #[test]
    fn the_guards_refusal_is_its_own_class_whatever_the_status() {
        let text = "This approach was already tried on this project and abandoned:\n- pellham";
        assert_eq!(
            class(None, ToolStatus::Error, text),
            Some(ErrorClass::OmnimemGuard)
        );
        assert_eq!(
            class(None, ToolStatus::Ok, text),
            Some(ErrorClass::OmnimemGuard)
        );
    }
}
