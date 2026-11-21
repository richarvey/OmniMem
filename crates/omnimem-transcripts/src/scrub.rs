//! The step from what an adapter read to what anything else may see.

use omnimem_scrub::{CleanText, RawText, Report, Scrubber};

use crate::classify::{GUARD_MARKERS, error_class};
use crate::model::{
    CiOutcome, ErrorClass, FileChange, RawSession, Session, ToolCall, ToolStatus, Turn,
};
use crate::outcome::{ci_report, hidden_failure};

/// How much of a tool's (scrubbed) output is kept with the call.
pub const OUTPUT_EXCERPT_CHARS: usize = 600;

/// How much of a tool's (scrubbed) input summary is kept.
pub const INPUT_SUMMARY_CHARS: usize = 400;

/// Run a session through the gate.
///
/// Every piece of text an adapter read is scanned in one scan session, so
/// the findings report is the whole session's and a secret reads as the same
/// placeholder wherever it turns up. `first_index` numbers the first turn: 0
/// for a session read from its start, the turns already recorded for one
/// being carried on. `project` replaces the adapter's (the folder's name)
/// when the caller was told one (`--project`, `OMNIMEM_PROJECT`).
///
/// A tool call's failure is classified here, from its scrubbed output, and
/// only then is the output cut down to an excerpt. So is a failure the
/// client didn't record as one (`outcome.rs`): a check whose exit status the
/// rest of its command line hid, and a call that reported a failed CI run.
/// Either becomes `Error` with `quiet` set, and a failed run's excerpt starts
/// where the output says so and not at its first character.
pub fn scrub(
    raw: RawSession,
    gate: &Scrubber,
    first_index: u32,
    project: Option<&str>,
) -> (Session, Report) {
    let mut scan = gate.session();
    let id = scan.scan(&raw.id);
    let client_version = scan.scan(&raw.client_version);
    let models: Vec<CleanText> = raw
        .models
        .iter()
        .map(|m| scan.scan(m))
        .filter(|m| !m.is_empty())
        .collect();
    let project = match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(named) => scan.scan(&RawText::from(named)),
        None => scan.scan(&raw.project),
    };
    let mut turns = Vec::with_capacity(raw.turns.len());
    for (offset, turn) in raw.turns.into_iter().enumerate() {
        let text = scan.scan(&turn.text);
        let tool_calls = turn
            .tool_calls
            .into_iter()
            .map(|call| {
                let output = scan.scan(&call.output);
                let name = scan.scan(&call.name);
                let input = scan.scan(&call.input);
                let said_it_worked =
                    call.status == ToolStatus::Ok && call.exit_code.is_none_or(|code| code == 0);
                let report = ci_report(call.kind, name.as_str(), input.as_str(), output.as_str());
                let run_failed = report.is_some_and(|r| r.outcome == CiOutcome::Failed);
                let quiet = said_it_worked
                    && (run_failed
                        || (report.is_none()
                            && hidden_failure(call.kind, input.as_str(), output.as_str())));
                let status = if quiet {
                    ToolStatus::Error
                } else {
                    call.status
                };
                // The guard's refusal is the guard's, whatever else is there.
                let guarded = GUARD_MARKERS.iter().any(|m| output.as_str().contains(m));
                let error_class = if run_failed && !guarded {
                    Some(ErrorClass::CiFailure)
                } else {
                    error_class(call.kind, status, call.exit_code, &output)
                };
                let from = report.filter(|_| run_failed).map_or(0, |r| r.at);
                ToolCall {
                    name,
                    kind: call.kind,
                    input_summary: input.truncated(INPUT_SUMMARY_CHARS),
                    error_class,
                    output_excerpt: output.skip_chars(from).truncated(OUTPUT_EXCERPT_CHARS),
                    status,
                    exit_code: call.exit_code,
                    quiet,
                    ci: report.map(|r| r.outcome),
                    file: call.file.map(|file| FileChange {
                        path: scan.scan(&file.path),
                        before: file.before.as_ref().map(|text| gate.keyed_hash(text)),
                        after: file.after.as_ref().map(|text| gate.keyed_hash(text)),
                    }),
                }
            })
            .collect();
        turns.push(Turn {
            index: first_index.saturating_add(u32::try_from(offset).unwrap_or(u32::MAX)),
            role: turn.role,
            text,
            ts: turn.ts,
            tool_calls,
        });
    }
    let session = Session {
        client: raw.client,
        id,
        client_version,
        models,
        project,
        started_at: raw.started_at,
        ended_at: raw.ended_at,
        source: raw.source,
        turns,
    };
    (session, scan.finish())
}
