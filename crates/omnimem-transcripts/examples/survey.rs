//! Read every session a client's adapter finds on this machine and say what
//! was in them, in numbers only: files, sessions, turns, tool calls by
//! outcome, error classes and the gate's findings per rule. Nothing from a
//! session is printed, so it is safe to run over real logs and paste.
//!
//!     cargo run --release -p omnimem-transcripts --example survey [client]

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Instant;

use omnimem_scrub::Scrubber;
use omnimem_transcripts::{Client, Env, Input, ToolStatus, adapter_for, scrub, sha256_hex};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "claude-code".to_owned());
    let client = Client::parse(&client).ok_or("unknown client")?;
    let adapter = adapter_for(client).ok_or("no adapter reads this client's files")?;
    let gate = Scrubber::builder().placeholder_key([6; 32]).build()?;
    let env = Env::from_process();
    let started = Instant::now();
    let (
        mut files,
        mut bytes,
        mut sessions,
        mut turns,
        mut calls,
        mut failed,
        mut unknown,
        mut skipped,
        mut unread,
    ) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut classes: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut rules: BTreeMap<String, u64> = BTreeMap::new();
    let mut quarantined = 0u64;
    for root in adapter.roots(&env) {
        for path in adapter.files(&root) {
            let Ok(data) = std::fs::read(&path) else {
                unread += 1;
                continue;
            };
            files += 1;
            bytes += data.len() as u64;
            let name = path.to_string_lossy();
            let Ok(parsed) = adapter.parse(&Input::whole(&name, &data)) else {
                unread += 1;
                continue;
            };
            skipped += parsed.skipped as u64;
            let hash = sha256_hex(&data);
            for mut raw in parsed.sessions {
                raw.source.sha256.clone_from(&hash);
                let (session, report) = scrub(raw, &gate, 0, None);
                sessions += 1;
                turns += session.turns.len() as u64;
                quarantined += u64::from(report.quarantined);
                for (rule, count) in report.counts {
                    *rules.entry(rule).or_default() += count;
                }
                for call in session.turns.iter().flat_map(|t| &t.tool_calls) {
                    calls += 1;
                    failed += u64::from(call.status == ToolStatus::Error);
                    unknown += u64::from(call.status == ToolStatus::Unknown);
                    if let Some(class) = call.error_class {
                        *classes.entry(class.as_str()).or_default() += 1;
                    }
                }
            }
        }
    }
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "{}: {files} files ({:.1} MB), {unread} unreadable, {skipped} lines skipped, in {:.1?}",
        adapter.format(),
        bytes as f64 / 1e6,
        started.elapsed()
    )?;
    writeln!(
        out,
        "{sessions} sessions, {turns} turns, {calls} tool calls ({failed} failed, {unknown} with no result), {quarantined} quarantined"
    )?;
    writeln!(out, "error classes: {classes:?}")?;
    writeln!(out, "findings per rule: {rules:?}")?;
    Ok(())
}
