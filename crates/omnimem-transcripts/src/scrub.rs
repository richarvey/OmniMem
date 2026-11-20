//! The step from what an adapter read to what anything else may see.

use omnimem_scrub::{CleanText, RawText, Report, Scrubber};

use crate::classify::error_class;
use crate::model::{FileChange, RawSession, Session, ToolCall, Turn};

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
/// only then is the output cut down to an excerpt.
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
                ToolCall {
                    name: scan.scan(&call.name),
                    kind: call.kind,
                    input_summary: scan.scan(&call.input).truncated(INPUT_SUMMARY_CHARS),
                    error_class: error_class(call.kind, call.status, call.exit_code, &output),
                    output_excerpt: output.truncated(OUTPUT_EXCERPT_CHARS),
                    status: call.status,
                    exit_code: call.exit_code,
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
