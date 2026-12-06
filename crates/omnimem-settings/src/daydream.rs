//! `/daydream`: what OmniMem has learned from session logs, and everything
//! that decides what it may read. An overview of what was read and found,
//! the sessions themselves (each with a page of its own), where each client
//! keeps its sessions, uploading one, and the scrub gate's rules.
//!
//! This is the page where a person decides what OmniMem may read and what
//! counts as a secret, so like the rest of the panel no MCP token reaches
//! it. Nothing it shows comes from a session's words: counts, dates, paths,
//! rule names, detector and error class names, and the labels a person gave
//! their own rules and secrets. The one place a session's (scrubbed) words
//! are shown is a suggestion daydream made from it, which is a memory and is
//! shown as one, as it is under Unconfirmed.
//!
//! It was `/logs` ("Session logs", under System) until 7.2.0-rc2; that path
//! still answers, with a redirect here.
//!
//! An upload is scanned twice. The page's own script runs the gate in the
//! browser before the file leaves (`static/logs.js`, the WebAssembly build
//! of `omnimem-scrub`), which is why this one page's Content Security Policy
//! allows WebAssembly. Then the server runs the gate on what arrives, as it
//! does for every log; the browser's scan is a courtesy and nothing relies
//! on it. The upload's bytes are only ever in memory, and are gone when the
//! request ends.

use std::collections::HashMap;

use axum::Form;
use axum::extract::{Multipart, Path, Query, State};
use axum::response::{IntoResponse, Response};
use omnimem_engine::logs::ImportOptions;
use omnimem_engine::propose::Suggested;
use omnimem_scrub::{Allow, RawText, Scrubber};
use omnimem_store::{
    DaydreamTallies, Origin, ScrubRuleKind, SessionFilter, SourceKind, SourceState, Tally,
    TranscriptSession,
};
use omnimem_transcripts::Client;
use serde_json::{Value, json};

use crate::PanelState;
use crate::chart;
use crate::pages::{blocking, now_seconds, quote, see_other, starting};
use crate::render::{LOGS_CSP, PageCsp, page};

/// The uploads this page takes, by default. `MAX_UPLOAD_MB` changes it.
pub(crate) const DEFAULT_MAX_UPLOAD_MB: usize = 100;

/// `MAX_UPLOAD_MB` as bytes, for the route's body limit.
pub(crate) fn max_upload_bytes() -> usize {
    omnimem_core::env::var("MAX_UPLOAD_MB")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|mb| (1..=4096).contains(mb))
        .unwrap_or(DEFAULT_MAX_UPLOAD_MB)
        * 1024
        * 1024
}

/// How long a rule file, an allowlist entry or a secret's label may be.
const MAX_RULES_CHARS: usize = 400_000;
const MAX_LABEL_CHARS: usize = 100;
const MAX_ENTRY_CHARS: usize = 500;
const MAX_SECRET_BYTES: usize = omnimem_scrub::MAX_KNOWN_LEN;
/// How many secrets may be registered: each adds a hash at every position
/// of every piece of text read.
const MAX_SECRETS: usize = 64;
const MAX_SAMPLE_CHARS: usize = 20_000;
/// How many rule files and allowlist entries may be kept between them.
const MAX_RULE_ENTRIES: usize = 200;
const HISTORY_PAGE: usize = 50;

/// The page's tabs, the first being the one a bare `/daydream` shows.
const TABS: [&str; 5] = ["overview", "sessions", "sources", "upload", "rules"];
/// Weeks the overview's chart draws.
const WEEKS: usize = 12;
const WEEK_SECONDS: f64 = 604_800.0;
/// How many rows a bar list shows before the rest are summed up.
const TOP_ROWS: usize = 8;
/// The most squares a session's strip of turns draws; a longer session is
/// drawn with several turns to a square.
const STRIP_CELLS: usize = 240;

fn back(tab: &str, problem: bool, text: &str) -> Response {
    let field = if problem { "error" } else { "message" };
    see_other(&format!("/daydream?tab={tab}&{field}={}", quote(text)))
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Where each chat client lets a person export their conversations.
fn export_link(client: Client) -> Option<&'static str> {
    match client {
        Client::ClaudeAi | Client::ClaudeDesktop => {
            Some("https://claude.ai/settings/data-privacy-controls")
        }
        Client::LeChat => Some("https://admin.mistral.ai/account/export"),
        _ => None,
    }
}

/// The lines to give a chat client's agent so it reports its sessions.
fn snippet(client: Client) -> String {
    format!(
        "At the end of a session, or when I ask, call OmniMem's submit_session_log with client \"{}\" and the turns of \
         this session in order: what I asked, what you did, each tool you used with its input and whether it worked.",
        client.id()
    )
}

/// What an import did, in a sentence. Counts only.
fn import_summary(done: &omnimem_engine::logs::LogImport) -> String {
    let sessions = done.sessions_new + done.sessions_updated + done.sessions_appended;
    let mut text = format!(
        "Read {} and {}",
        plural(sessions, "session", "sessions"),
        plural(done.turns, "turn", "turns")
    );
    let taken: u64 = done.findings.values().sum();
    if taken > 0 {
        text.push_str(&format!(". The scrub gate took out {taken}"));
    }
    if done.quarantined > 0 {
        text.push_str(&format!(
            ". {} held for you to look at",
            if done.quarantined == 1 {
                "1 session is".to_owned()
            } else {
                format!("{} sessions are", done.quarantined)
            }
        ));
    }
    if sessions == 0 && done.files_unchanged + done.sessions_unchanged > 0 {
        text = "Nothing new: what was there has been read already".to_owned();
    }
    if !done.errors.is_empty() {
        text.push_str(&format!(
            ". {} couldn't be read",
            plural(done.errors.len(), "file", "files")
        ));
    }
    text
}

/// What a person calls a client, from the id a session carries.
fn client_label(id: &str) -> String {
    Client::parse(id).map_or_else(|| id.to_owned(), |client| client.label().to_owned())
}

/// How a session reached OmniMem, in a few words.
fn origin_label(origin: Origin) -> &'static str {
    match origin {
        Origin::Disk => "Read from disk",
        Origin::Upload => "Uploaded",
        Origin::Hook => "Read as it ended",
        Origin::AgentReported => "Reported by its agent",
    }
}

/// A detector's name for a person, and what it means in a line. A detector
/// this build doesn't know is shown by its own name.
fn detector_words(detector: &str) -> (String, &'static str) {
    let (label, meaning) = match detector {
        "tool_error" => ("Failed calls", "A tool call that ended in an error"),
        "recovery" => (
            "Recoveries",
            "A failure that was put right later in the same session",
        ),
        "retry_loop" => (
            "Retry loops",
            "The same call made three times or more in a few turns",
        ),
        "user_correction" => ("Corrections", "You told the agent it had it wrong"),
        "revert" => ("Reverts", "Work that was undone"),
        "abandoned" => (
            "Left failing",
            "The session ended within two turns of a failure",
        ),
        "guard_hit" => (
            "Guard stops",
            "OmniMem's hook refused a call that repeated a dead end",
        ),
        other => return (words(other), ""),
    };
    (label.to_owned(), meaning)
}

/// Why a call failed, for a person.
fn class_label(class: &str) -> String {
    match class {
        "" => "Not about a call".to_owned(),
        "http_4xx" => "HTTP 4xx".to_owned(),
        "http_5xx" => "HTTP 5xx".to_owned(),
        "ci_failure" => "CI failure".to_owned(),
        "omnimem_guard" => "Stopped by the guard".to_owned(),
        other => words(other),
    }
}

/// `not_found` as `Not found`.
fn words(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

/// Rows as bars: each with its share of the largest, and anything past
/// `TOP_ROWS` summed into `rest`.
fn bars(rows: Vec<Value>, value: &str) -> Value {
    let peak = rows
        .iter()
        .filter_map(|row| row[value].as_u64())
        .max()
        .unwrap_or(0);
    let rest: u64 = rows
        .iter()
        .skip(TOP_ROWS)
        .filter_map(|row| row[value].as_u64())
        .sum();
    let hidden = rows.len().saturating_sub(TOP_ROWS);
    let shown: Vec<Value> = rows
        .into_iter()
        .take(TOP_ROWS)
        .map(|mut row| {
            let share = chart::pct(row[value].as_u64().unwrap_or(0), peak);
            row["pct"] = json!(share);
            row
        })
        .collect();
    json!({"rows": shown, "hidden": hidden, "rest": rest})
}

/// What the gate took out of a session, summed from its report.
fn findings_total(session: &TranscriptSession) -> u64 {
    session
        .findings
        .get("counts")
        .and_then(Value::as_object)
        .map_or(0, |counts| counts.values().filter_map(Value::as_u64).sum())
}

/// One session as a row of the Sessions list.
fn session_row(session: &TranscriptSession, signals: usize) -> Value {
    json!({
        "id": session.id,
        "client": session.client,
        "client_label": client_label(&session.client),
        "project": session.project,
        "origin": origin_label(session.origin),
        "turns": session.turn_count,
        "findings": findings_total(session),
        "dropped": session.findings.get("dropped_segments").and_then(Value::as_u64).unwrap_or(0),
        "quarantined": session.quarantined,
        "signals": signals,
        // When it happened, for a log that says; when it was read, for one that doesn't.
        "when": session.started_at.unwrap_or(session.imported_at),
        "imported_at": session.imported_at,
    })
}

/// Where the suggestions stand, as counts and shares of them all.
fn outcomes(suggested: &[Suggested]) -> Value {
    let count = |standing: &str| suggested.iter().filter(|s| s.standing == standing).count() as u64;
    let (waiting, confirmed, rejected) = (count("waiting"), count("confirmed"), count("rejected"));
    let total = suggested.len() as u64;
    json!({
        "total": total, "waiting": waiting, "confirmed": confirmed, "rejected": rejected,
        "waiting_pct": chart::pct(waiting, total),
        "confirmed_pct": chart::pct(confirmed, total),
        "rejected_pct": chart::pct(rejected, total),
    })
}

/// Everything the Overview tab draws, worked out here so the template only
/// places shapes: the steps from sessions read to suggestions confirmed
/// (each a link to what it counts), sessions by week, what was noticed and
/// why calls failed, and who and what the sessions were.
fn overview(
    tallies: &DaydreamTallies,
    suggested: &[Suggested],
    rule_hits: &std::collections::BTreeMap<String, u64>,
    week_origin: f64,
) -> Value {
    let standing = outcomes(suggested);
    let steps = json!([
        {
            "count": tallies.sessions, "label": plural_word(tallies.sessions, "session read", "sessions read"),
            "hint": "From your clients' logs, uploads and agents",
            "href": "/daydream?tab=sessions",
        },
        {
            "count": tallies.sessions_with_signals,
            "label": "had something worth noticing",
            "hint": format!("{} in all: failures, recoveries, corrections", plural(tallies.signals, "signal", "signals")),
            "href": "/daydream?tab=sessions&found=1",
        },
        {
            "count": standing["total"],
            "label": plural_word(suggested.len(), "suggestion made", "suggestions made"),
            "hint": "A pattern seen in enough sessions to be worth remembering",
            "href": "/memories?origin=daydream",
        },
        {
            "count": standing["confirmed"],
            "label": "confirmed by you",
            "hint": match (standing["waiting"].as_u64().unwrap_or(0), standing["rejected"].as_u64().unwrap_or(0)) {
                (0, 0) => "Nothing is believed until you say so".to_owned(),
                (waiting, 0) => format!("{waiting} waiting for you"),
                (0, rejected) => format!("{rejected} rejected"),
                (waiting, rejected) => format!("{waiting} waiting for you, {rejected} rejected"),
            },
            "href": if standing["waiting"].as_u64().unwrap_or(0) > 0 { "/unconfirmed" } else { "/memories?origin=daydream" },
        },
    ]);

    let (width, height) = (720.0, 140.0);
    let counts: Vec<u64> = tallies.weekly.iter().map(|week| week.0 as u64).collect();
    let (peak, shapes) = chart::columns(&counts, width, height, 6.0);
    let columns: Vec<Value> = shapes
        .iter()
        .zip(&tallies.weekly)
        .enumerate()
        .map(|(i, (shape, (sessions, signals)))| {
            json!({
                "x": shape.x, "w": shape.w, "y": shape.y, "h": shape.h, "left": shape.left,
                "label": chart::day_label(week_origin + i as f64 * WEEK_SECONDS),
                // Every other week is labelled, and on a phone every fourth.
                "tick": i % 2 == 0,
                "tick_minor": i % 4 == 2,
                "sessions": sessions, "signals": signals,
            })
        })
        .collect();
    let in_chart: usize = tallies.weekly.iter().map(|week| week.0).sum();

    let detectors = tallies
        .by_detector
        .iter()
        .map(|row| {
            let (label, meaning) = detector_words(&row.name);
            json!({"name": row.name, "label": label, "meaning": meaning, "signals": row.signals, "sessions": row.sessions})
        })
        .collect();
    let classes = tallies
        .by_error_class
        .iter()
        .map(|row| json!({"name": row.name, "label": class_label(&row.name), "signals": row.signals, "sessions": row.sessions}))
        .collect();
    let clients = tallies
        .by_client
        .iter()
        .map(|row| json!({"id": row.name, "label": client_label(&row.name), "sessions": row.sessions, "signals": row.signals}))
        .collect();
    let projects = tallies
        .by_project
        .iter()
        .map(|row| json!({"name": row.name, "sessions": row.sessions, "signals": row.signals}))
        .collect();
    let mut hits: Vec<(&String, &u64)> = rule_hits.iter().filter(|(_, n)| **n > 0).collect();
    hits.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let taken: u64 = hits.iter().map(|(_, n)| **n).sum();
    let rules = hits
        .into_iter()
        .map(|(id, n)| json!({"id": id, "hits": n}))
        .collect();

    json!({
        "sessions": tallies.sessions,
        "held": tallies.held,
        "last_read": tallies.last_read,
        "steps": steps,
        "standing": standing,
        "weeks": {
            "columns": columns, "peak": peak, "half": peak.div_ceil(2),
            "half_y": height - (peak.div_ceil(2) as f64 / peak as f64 * height),
            "width": width, "height": height, "count": WEEKS, "total": in_chart,
        },
        "detectors": bars(detectors, "signals"),
        "classes": bars(classes, "signals"),
        "clients": bars(clients, "sessions"),
        "projects": bars(projects, "sessions"),
        "rules": bars(rules, "hits"),
        "taken": taken,
    })
}

fn plural_word(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// Daydream in a few figures and a sparkline, for the dashboard: sessions
/// read and what was found in them over the same weeks the page's own
/// chart draws.
pub(crate) fn dashboard_summary(
    engine: &omnimem_engine::Engine,
    now: f64,
) -> omnimem_engine::Result<Value> {
    let tallies = engine
        .store()
        .daydream_tallies(now - WEEKS as f64 * WEEK_SECONDS, WEEKS)?;
    let peak = tallies
        .weekly
        .iter()
        .map(|week| week.0)
        .max()
        .unwrap_or(0)
        .max(1);
    let last = (WEEKS - 1).max(1) as f64;
    let spark: Vec<String> = tallies
        .weekly
        .iter()
        .enumerate()
        .map(|(i, (sessions, _))| {
            format!(
                "{:.1},{:.1}",
                i as f64 * 240.0 / last,
                38.0 - *sessions as f64 / peak as f64 * 36.0
            )
        })
        .collect();
    Ok(json!({
        "on": engine.config().daydream.as_str() != "off",
        "sessions": tallies.sessions,
        "held": tallies.held,
        "with_signals": tallies.sessions_with_signals,
        "signals": tallies.signals,
        "recent": tallies.weekly.iter().map(|week| week.0).sum::<usize>(),
        "weeks": WEEKS,
        "spark": spark.join(" "),
    }))
}

/// The sessions a memory daydream suggested was seen in, for the memory's
/// own page: each as a link when OmniMem still knows the session, and as a
/// plain line when it has been deleted since. `None` for any other memory.
pub(crate) fn seen_in(
    engine: &omnimem_engine::Engine,
    row: &omnimem_store::Fields,
) -> omnimem_engine::Result<Option<Value>> {
    if row.get("origin").map(String::as_str) != Some(omnimem_engine::propose::ORIGIN) {
        return Ok(None);
    }
    let refs: Vec<Value> = row
        .get("source_refs")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let mut seen: Vec<(String, String)> = refs
        .iter()
        .filter_map(|r| {
            Some((
                r["client"].as_str()?.to_owned(),
                r["session"].as_str()?.to_owned(),
            ))
        })
        .collect();
    seen.sort();
    seen.dedup();
    let mut sessions = Vec::new();
    for (client, session_id) in &seen {
        let found = engine
            .store()
            .transcript_session_lookup(client, session_id)?;
        sessions.push(json!({
            "client_label": client_label(client),
            "id": found.as_ref().map(|s| s.id),
            "when": found.as_ref().map(|s| s.started_at.unwrap_or(s.imported_at)),
            "project": found.as_ref().map(|s| s.project.clone()).unwrap_or_default(),
            "signals": refs.iter().filter(|r| r["client"] == client.as_str() && r["session"] == session_id.as_str()).count(),
        }));
    }
    // Newest first, with the ones that are gone last.
    sessions.sort_by(|a, b| {
        b["when"]
            .as_f64()
            .partial_cmp(&a["when"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(Some(json!({
        "sessions": sessions,
        "reported": row.get("origin_reported").cloned().unwrap_or_default(),
    })))
}

/// The filter the Sessions tab's query asks for.
fn session_filter(query: &HashMap<String, String>) -> SessionFilter {
    let text = |name: &str| {
        query
            .get(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let on = |name: &str| query.get(name).is_some_and(|v| v == "1");
    SessionFilter {
        client: text("client"),
        // `-` asks for the sessions with no project, which an empty value can't.
        project: text("project").map(|p| if p == "-" { String::new() } else { p }),
        held: on("held"),
        with_signals: on("found"),
    }
}

/// The filter as the query string that asks for it again, for the pager
/// and for coming back from a session.
fn filter_query(filter: &SessionFilter) -> String {
    let mut out = String::new();
    if let Some(client) = &filter.client {
        out.push_str(&format!("&client={}", quote(client)));
    }
    if let Some(project) = &filter.project {
        let value = if project.is_empty() { "-" } else { project };
        out.push_str(&format!("&project={}", quote(value)));
    }
    if filter.held {
        out.push_str("&held=1");
    }
    if filter.with_signals {
        out.push_str("&found=1");
    }
    out
}

/// GET `/daydream`.
pub(crate) async fn list(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    render(&state, &query, None).await
}

/// GET `/logs`: where this page was. Its tabs had other names.
pub(crate) async fn moved(Query(query): Query<HashMap<String, String>>) -> Response {
    let tab = match query.get("tab").map(String::as_str) {
        Some("history") => "sessions",
        Some(tab) if TABS.contains(&tab) => tab,
        _ => "sources",
    };
    see_other(&format!("/daydream?tab={tab}"))
}

/// What the Sources tab lists: clients whose sessions are on this machine
/// (or have been read from somewhere), then the ones that aren't.
fn sources_view(found: Vec<omnimem_engine::logs::LogSource>) -> Value {
    // A server install runs as a user of its own, in a home of its own:
    // the folders it would read are under that, and nobody's sessions
    // are. Said outright, so an empty list doesn't read as a mistake.
    let nothing_here = !found
        .iter()
        .any(|source| source.roots.iter().any(|root| root.exists));
    let (mut here, mut elsewhere, mut chat) = (Vec::new(), Vec::new(), Vec::new());
    for source in found {
        let client = Client::parse(source.client);
        let on_disk = source.roots.iter().any(|root| root.exists);
        let reads_files = source.reads_files;
        let sessions = source.sessions;
        let row = json!({
            "client": source.client,
            "label": source.label,
            "reads_files": reads_files,
            "allowed": source.allowed,
            "reports_session_end": source.reports_session_end,
            "after_sessions": source.after_sessions,
            "keeps_days": source.keeps_days,
            "roots": source.roots,
            "sessions": sessions,
            "quarantined": source.quarantined,
            "on_disk": on_disk,
            "snippet": client.filter(|_| !reads_files).map(snippet),
            "export_link": client.and_then(export_link),
        });
        if on_disk || sessions > 0 {
            here.push(row);
        } else if reads_files {
            elsewhere.push(row);
        } else {
            chat.push(row);
        }
    }
    json!({"here": here, "elsewhere": elsewhere, "chat": chat, "nothing_here": nothing_here})
}

async fn render(
    state: &PanelState,
    query: &HashMap<String, String>,
    test: Option<Value>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(state);
    };
    let param = |name: &str| query.get(name).cloned().unwrap_or_default();
    let tab = TABS
        .iter()
        .copied()
        .find(|t| *t == param("tab"))
        .unwrap_or(TABS[0]);
    let page_number = param("page").parse::<usize>().unwrap_or(1).max(1);
    let filter = session_filter(query);
    let filtered = filter != SessionFilter::default();
    let filter_params = filter_query(&filter);
    let data = blocking(move || {
        let store = engine.store();
        let now = now_seconds();
        // The chart's last column ends now, so it is this week so far.
        let week_origin = now - WEEKS as f64 * WEEK_SECONDS;
        let tallies = store.daydream_tallies(week_origin, WEEKS)?;
        // The gate as an import would build it. If it can't be built, say so
        // on every tab, and on the rules tab where it can be put right.
        let (gate, gate_error) = match engine.scrub_gate() {
            Ok(gate) => (Some(gate), String::new()),
            Err(e) => (None, e.to_string()),
        };
        let mut data = json!({
            "gate_error": gate_error,
            "total_sessions": tallies.sessions,
            "held": tallies.held,
            "waiting": engine.daydream_waiting()?,
            "mode": engine.config().daydream.as_str(),
            "retention_days": engine.config().transcript_retention_days,
            "min_sessions": engine.config().daydream_min_sessions,
            "client_options": tallies.by_client.iter().map(|c| json!({"id": c.name, "label": client_label(&c.name)})).collect::<Vec<_>>(),
        });
        let month = now - 30.0 * 86_400.0;
        match tab {
            "overview" => {
                let suggested = engine.daydream_suggested()?;
                let hits = store.scrub_rule_hits(month)?;
                data["overview"] = overview(&tallies, &suggested, &hits, week_origin);
            }
            "sessions" => {
                let signal_counts = store.daydream_signal_counts()?;
                let (sessions, matching) = store.transcript_sessions_matching(
                    &filter,
                    HISTORY_PAGE,
                    (page_number - 1) * HISTORY_PAGE,
                )?;
                data["sessions"] = sessions
                    .iter()
                    .map(|s| session_row(s, signal_counts.get(&s.id).copied().unwrap_or(0)))
                    .collect();
                data["matching"] = json!(matching);
                data["pages"] = json!(matching.div_ceil(HISTORY_PAGE).max(1));
                data["project_options"] = tallies
                    .by_project
                    .iter()
                    .map(|p: &Tally| json!(p.name))
                    .collect();
            }
            "sources" => data["sources"] = sources_view(engine.log_sources()?),
            "upload" => {
                data["upload_clients"] = engine
                    .log_sources()?
                    .into_iter()
                    .filter(|s| s.reads_files)
                    .map(|s| json!({"client": s.client, "label": s.label}))
                    .collect();
            }
            _ => {
                let hits = store.scrub_rule_hits(month)?;
                let mut rules: Vec<Value> = gate
                    .as_ref()
                    .map(Scrubber::rules)
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .map(|(order, rule)| {
                        json!({
                            "hits": hits.get(&rule.id).copied().unwrap_or(0),
                            "order": order + 1,
                            "id": rule.id,
                            "description": rule.description,
                            "blocks": rule.blocks,
                        })
                    })
                    .collect();
                let peak = rules.iter().filter_map(|r| r["hits"].as_u64()).max().unwrap_or(0);
                for rule in &mut rules {
                    rule["pct"] = json!(chart::pct(rule["hits"].as_u64().unwrap_or(0), peak));
                }
                data["rules_matched"] = json!(rules.iter().filter(|r| r["hits"].as_u64() > Some(0)).count());
                data["rules"] = json!(rules);
                data["custom"] = store
                    .scrub_rules()?
                    .into_iter()
                    .map(|rule| {
                        json!({
                            "id": rule.id,
                            "kind": rule.kind.as_str(),
                            "rule": rule.rule,
                            // A rule file is shown by its size, an allowlist entry whole.
                            "body": if rule.kind == ScrubRuleKind::Rules { String::new() } else { rule.body.clone() },
                            "rules_in_file": rule.body.matches("[[rules]]").count(),
                            "enabled": rule.enabled,
                            "created_at": rule.created_at,
                        })
                    })
                    .collect();
                data["secrets"] = json!(store.scrub_fingerprints()?);
            }
        }
        Ok(data)
    })
    .await;
    let data = match data {
        Ok(data) => data,
        Err(failure) => return failure,
    };
    let mut response = page(
        state.templates(),
        "daydream/index.html",
        context! {
            current_page => "daydream",
            tab,
            data,
            test,
            page_number,
            filtered,
            filter_params,
            filter_client => param("client"),
            filter_project => param("project"),
            filter_held => param("held") == "1",
            filter_found => param("found") == "1",
            max_upload_mb => max_upload_bytes() / (1024 * 1024),
            page_csp => (tab == "upload").then_some(LOGS_CSP),
            message => param("message"),
            error => param("error"),
        },
    );
    // The in-browser scan is WebAssembly, which only the upload tab may run.
    if tab == "upload" {
        response.extensions_mut().insert(PageCsp(LOGS_CSP));
    }
    response
}

/// A session's turns as a strip of squares, each marked with the most
/// telling thing found in the turns it stands for: a correction over a
/// recovery over a failure. Positions and enumerated names only.
fn turn_strip(turns: u32, signals: &[(u32, String)]) -> Value {
    let turns = turns.max(signals.iter().map(|s| s.0 + 1).max().unwrap_or(0)) as usize;
    if turns == 0 {
        return json!({"cells": [], "per_cell": 1});
    }
    let per_cell = turns.div_ceil(STRIP_CELLS).max(1);
    let rank = |detector: &str| match detector {
        "user_correction" | "revert" => 3,
        "recovery" => 2,
        "guard_hit" => 1,
        _ => 0,
    };
    let mut cells: Vec<Option<&str>> = vec![None; turns.div_ceil(per_cell)];
    for (turn, detector) in signals {
        let Some(cell) = cells.get_mut(*turn as usize / per_cell) else {
            continue;
        };
        if cell.is_none_or(|held| rank(detector) > rank(held)) {
            *cell = Some(detector);
        }
    }
    let cells: Vec<Value> = cells
        .into_iter()
        .map(|found| match found {
            Some("user_correction" | "revert") => json!("corrected"),
            Some("recovery") => json!("recovered"),
            Some(_) => json!("failed"),
            None => json!(""),
        })
        .collect();
    json!({"cells": cells, "per_cell": per_cell})
}

/// A length of time in a few words: `42 s`, `18 min`, `2 h 5 min`.
fn duration_words(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ if seconds % 3600 < 60 => format!("{} h", seconds / 3600),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The answer for a session that isn't there (deleted, or never was).
fn not_found(state: &PanelState) -> Response {
    let mut response = page(
        state.templates(),
        "not_found.html",
        context! {
            current_page => "daydream",
            message => "That session isn't here. It may have been deleted, with its signals.",
            back_url => "/daydream?tab=sessions",
            back_label => "All sessions",
        },
    );
    *response.status_mut() = axum::http::StatusCode::NOT_FOUND;
    response
}

/// GET `/daydream/session/{id}`: one session. What it was, what the gate
/// took out of it by rule, what the detectors found and at which turn, and
/// the suggestions it counted towards. None of its words.
pub(crate) async fn session_page(
    State(state): State<PanelState>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let Ok(id) = id.parse::<i64>() else {
        return not_found(&state);
    };
    let found = blocking(move || {
        let store = engine.store();
        let Some(session) = store.transcript_session(id)? else {
            return Ok(None);
        };
        let signals = store.daydream_signals_of(id)?;
        let marks: Vec<(u32, String)> = signals
            .iter()
            .map(|s| (s.turn_index, s.detector.clone()))
            .collect();
        let noticed: Vec<Value> = signals
            .iter()
            .map(|signal| {
                let (label, meaning) = detector_words(&signal.detector);
                json!({
                    "turn": signal.turn_index + 1,
                    "detector": signal.detector,
                    "label": label,
                    "meaning": meaning,
                    "class": if signal.error_class.is_empty() { String::new() } else { class_label(&signal.error_class) },
                    // The client had the call down as having worked, and its
                    // output said otherwise.
                    "quiet": signal.detail.get("quiet").is_some(),
                })
            })
            .collect();
        let mut by_detector: Vec<Value> = Vec::new();
        for signal in &signals {
            match by_detector.iter_mut().find(|row| row["name"] == signal.detector.as_str()) {
                Some(row) => row["signals"] = json!(row["signals"].as_u64().unwrap_or(0) + 1),
                None => {
                    let (label, meaning) = detector_words(&signal.detector);
                    by_detector.push(json!({"name": signal.detector, "label": label, "meaning": meaning, "signals": 1}));
                }
            }
        }
        by_detector.sort_by(|a, b| b["signals"].as_u64().cmp(&a["signals"].as_u64()));
        let mut taken: Vec<Value> = session
            .findings
            .get("counts")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(rule, n)| Some(json!({"id": rule, "hits": n.as_u64().filter(|n| *n > 0)?})))
            .collect();
        taken.sort_by(|a, b| b["hits"].as_u64().cmp(&a["hits"].as_u64()));
        // The suggestions this session counted towards, as the memories they
        // are: a suggestion's words are scrubbed, and it is shown wherever a
        // memory is.
        let mut suggestions = Vec::new();
        for suggested in engine.daydream_suggested()? {
            // A subagent's log counts with the session that started it.
            let own = suggested.sessions.iter().any(|(client, session_id)| {
                *client == session.client
                    && (*session_id == session.session_id
                        || session.session_id.split_once("/agent-").is_some_and(|(root, _)| root == session_id))
            });
            if !own {
                continue;
            }
            let content = store
                .get_fields_multi(std::slice::from_ref(&suggested.key), &["content"])?
                .pop()
                .flatten()
                .and_then(|mut fields| fields.remove("content"))
                .unwrap_or_default();
            suggestions.push(json!({
                "key": suggested.key,
                "namespace": suggested.namespace,
                "standing": suggested.standing,
                "sessions": suggested.sessions.len(),
                "content": content,
            }));
        }
        let duration = match (session.started_at, session.ended_at) {
            (Some(start), Some(end)) if end >= start => duration_words(end - start),
            _ => String::new(),
        };
        Ok(Some(json!({
            "id": session.id,
            "client": session.client,
            "client_label": client_label(&session.client),
            "client_version": session.client_version,
            "session_id": session.session_id,
            "models": session.models,
            "project": session.project,
            "origin": origin_label(session.origin),
            "agent_reported": session.origin == Origin::AgentReported,
            "started_at": session.started_at,
            "ended_at": session.ended_at,
            "duration": duration,
            "imported_at": session.imported_at,
            "daydreamed_at": session.daydreamed_at,
            "source_path": session.source_path,
            "turns": session.turn_count,
            "findings": findings_total(&session),
            "dropped": session.findings.get("dropped_segments").and_then(Value::as_u64).unwrap_or(0),
            "quarantined": session.quarantined,
            "retained": session.retained,
            "taken": bars(taken, "hits"),
            "by_detector": bars(by_detector, "signals"),
            "noticed": noticed,
            "strip": turn_strip(session.turn_count, &marks),
            "suggestions": suggestions,
        })))
    })
    .await;
    let session = match found {
        Ok(Some(session)) => session,
        Ok(None) => return not_found(&state),
        Err(failure) => return failure,
    };
    let param = |name: &str| query.get(name).cloned().unwrap_or_default();
    page(
        state.templates(),
        "daydream/session.html",
        context! {
            current_page => "daydream",
            session,
            back_label => match crate::pages::back_of(&query) {
                Some(from) if from.starts_with("/memory/") => "The memory",
                Some(from) if !from.starts_with("/daydream") => crate::detail::back_label(&from),
                _ => "Sessions",
            },
            back => crate::pages::back_of(&query).unwrap_or_else(|| "/daydream?tab=sessions".to_owned()),
            message => param("message"),
            error => param("error"),
        },
    )
}

/// GET `/daydream/gate.json`: what the browser's copy of the gate needs to match
/// the server's: the person's own enabled rule files, the personal data
/// classes and the quarantine threshold. Registered secrets aren't sent:
/// only their hashes exist, and the salt stays here.
pub(crate) async fn gate_settings(State(state): State<PanelState>) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let settings = blocking(move || {
        let rules: Vec<String> = engine
            .store()
            .scrub_rules()?
            .into_iter()
            .filter(|r| r.enabled && r.kind == ScrubRuleKind::Rules)
            .map(|r| r.body)
            .collect();
        // Not the file `SCRUB_RULES_FILE` names: that setting is a path,
        // and whatever is at it would be handed to the browser as it is, a
        // rule file or not. The server applies it when the log arrives, and
        // the page says the preview is without it.
        let file_rules = omnimem_core::env::var("SCRUB_RULES_FILE")
            .is_some_and(|path| !path.trim().is_empty());
        Ok(json!({
            "rules": rules,
            "rules_file_on_arrival": file_rules,
            "pii": omnimem_core::env::var("SCRUB_PII").unwrap_or_else(|| "off".to_owned()),
            "quarantine_blocks": omnimem_core::env::var("SCRUB_QUARANTINE_BLOCKS").and_then(|b| b.trim().parse::<u32>().ok()),
        }))
    })
    .await;
    match settings {
        Ok(settings) => axum::Json(settings).into_response(),
        Err(failure) => failure,
    }
}

/// Every text field of a multipart form, and the first file in it.
async fn read_form(
    multipart: &mut Multipart,
) -> Result<(HashMap<String, String>, Option<(String, Vec<u8>)>), String> {
    let mut fields = HashMap::new();
    let mut file = None;
    loop {
        match multipart.next_field().await {
            Ok(Some(field)) => {
                let name = field.name().unwrap_or_default().to_owned();
                if let Some(filename) = field.file_name().map(str::to_owned) {
                    let data = field
                        .bytes()
                        .await
                        .map_err(|e| format!("The upload didn't arrive whole: {e}"))?;
                    if file.is_none() && !filename.is_empty() {
                        file = Some((filename, data.to_vec()));
                    }
                } else {
                    let text = field
                        .text()
                        .await
                        .map_err(|e| format!("The form didn't arrive whole: {e}"))?;
                    fields.insert(name, text);
                }
            }
            Ok(None) => return Ok((fields, file)),
            Err(e) => return Err(format!("The upload didn't arrive whole: {e}")),
        }
    }
}

/// POST `/daydream/upload`: read an uploaded log. The gate runs on it here,
/// whatever the browser did.
pub(crate) async fn upload(State(state): State<PanelState>, mut multipart: Multipart) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let (fields, file) = match read_form(&mut multipart).await {
        Ok(form) => form,
        Err(problem) => return back("upload", true, &problem),
    };
    let Some((filename, data)) = file else {
        return back("upload", true, "No file selected");
    };
    let lower = filename.to_ascii_lowercase();
    if ![".jsonl", ".json", ".zip", ".txt", ".jsonl.zst"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return back(
            "upload",
            true,
            "That isn't a kind of file OmniMem reads here: .jsonl, .json, .jsonl.zst or .zip",
        );
    }
    let client = match fields
        .get("client")
        .map(|c| c.trim())
        .filter(|c| !c.is_empty() && *c != "auto")
    {
        Some(id) => match Client::parse(id) {
            Some(client) => Some(client),
            None => return back("upload", true, "That isn't a client OmniMem knows"),
        },
        None => None,
    };
    let project = fields
        .get("project")
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());
    let result = blocking(move || {
        let options = ImportOptions {
            project: project.as_deref(),
            client,
            settled: true,
            ..ImportOptions::new(Origin::Upload)
        };
        // `data` is dropped when this returns: it is never written anywhere.
        Ok(engine
            .import_log_upload(&filename, &data, &options)
            .map(|done| import_summary(&done))
            .map_err(|e| e.to_string()))
    })
    .await;
    match result {
        Ok(Ok(summary)) => back("sessions", false, &summary),
        Ok(Err(problem)) => back("upload", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/daydream/import`: read a client's own logs now, or every client's.
pub(crate) async fn import(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let which = form.get("client").cloned().unwrap_or_default();
    let result = blocking(move || {
        let options = ImportOptions::new(Origin::Disk);
        let done = match Client::parse(&which) {
            Some(client) => engine.import_client_logs(client, &options),
            None => engine.import_all_logs(&options),
        };
        Ok(done
            .map(|done| import_summary(&done))
            .map_err(|e| e.to_string()))
    })
    .await;
    match result {
        Ok(Ok(summary)) => back("sources", false, &summary),
        Ok(Err(problem)) => back("sources", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/daydream/now`: daydream now. A person pressed the button; this
/// is the only way it runs from the panel.
pub(crate) async fn daydream(State(state): State<PanelState>) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let result = blocking(move || Ok(engine.daydream_now(true).map_err(|e| e.to_string()))).await;
    match result {
        Ok(Ok(done)) => {
            let read = done
                .imported
                .as_ref()
                .map(import_summary)
                .unwrap_or_default();
            let text = match done.suggestions.len() {
                0 if done.waiting > 0 => format!(
                    "{read}. Nothing new to suggest: {} seen so far in too few sessions",
                    plural(done.waiting, "pattern", "patterns")
                ),
                0 => format!("{read}. Nothing new to suggest"),
                n => format!(
                    "{read}. {} for you to confirm or reject under Unconfirmed",
                    plural(n, "suggestion", "suggestions")
                ),
            };
            back("overview", false, &text)
        }
        Ok(Err(problem)) => back("overview", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/daydream/source`: switch one of a client's folders on or off.
/// Switch reading one client's sessions as each ends on or off: the
/// person's own switch, which `DAYDREAM=hooks` has to be set for as well.
pub(crate) async fn after_sessions(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let Some(client) = form
        .get("client")
        .and_then(|c| Client::parse(c))
        .filter(|&c| omnimem_engine::logs::reports_session_end(c))
    else {
        return back("sources", true, "That client can't say when a session ends");
    };
    let on = form.get("on").is_some_and(|on| on == "1");
    match blocking(move || engine.set_reads_after_sessions(client, on)).await {
        Ok(()) => back(
            "sources",
            false,
            &if on {
                format!("{} sessions are read as each one ends", client.label())
            } else {
                format!("{} sessions are read only when you ask", client.label())
            },
        ),
        Err(failure) => failure,
    }
}

pub(crate) async fn source(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let (Some(client), Some(path)) = (
        form.get("client").and_then(|c| Client::parse(c)),
        form.get("path").cloned(),
    ) else {
        return back("sources", true, "That isn't a source OmniMem knows");
    };
    let enabled = form.get("enabled").is_some_and(|e| e == "1");
    let result = blocking(move || {
        // Only a folder discovery finds for this client can be switched.
        let known = engine
            .log_sources()?
            .into_iter()
            .any(|s| s.client == client.id() && s.roots.iter().any(|r| r.path == path));
        if !known {
            return Ok(false);
        }
        // A folder, or for a client that keeps one, its database.
        let state = if std::path::Path::new(&path).exists() {
            SourceState::Found
        } else {
            SourceState::Missing
        };
        let row =
            engine
                .store()
                .transcript_source_upsert(client.id(), &path, SourceKind::Root, state)?;
        engine
            .store()
            .transcript_source_set_enabled(row.id, enabled)?;
        Ok(true)
    })
    .await;
    match result {
        Ok(true) => back(
            "sources",
            false,
            if enabled {
                "Switched on"
            } else {
                "Switched off"
            },
        ),
        Ok(false) => back("sources", true, "That isn't a source OmniMem knows"),
        Err(failure) => failure,
    }
}

/// POST `/daydream/session`: release a held session, or delete one.
pub(crate) async fn session(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let Some(id) = form.get("id").and_then(|id| id.parse::<i64>().ok()) else {
        return back("sessions", true, "That isn't a session");
    };
    let release = form.get("action").is_some_and(|a| a == "release");
    let result = blocking(move || {
        Ok(if release {
            engine.store().transcript_session_release(id)?
        } else {
            engine.store().transcript_session_delete(id)?
        })
    })
    .await;
    match result {
        // Released from its own page, a session is still there to go back to.
        Ok(true) if release && form.get("from").is_some_and(|from| from == "session") => {
            see_other(&format!(
                "/daydream/session/{id}?message={}",
                quote("Released. It counts from the next daydream")
            ))
        }
        Ok(true) if release => back(
            "sessions",
            false,
            "Released. It counts from the next daydream",
        ),
        Ok(true) => back(
            "sessions",
            false,
            "Deleted, with its signals and what the audit log said of it",
        ),
        Ok(false) => back("sessions", true, "That session isn't there any more"),
        Err(failure) => failure,
    }
}

/// POST `/daydream/rules`: add a rule file or an allowlist entry, switch one on
/// or off, or delete one. A rule file or a regex that doesn't compile is
/// refused here, rather than breaking the gate for the next import.
pub(crate) async fn rules(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let get = |name: &str| {
        form.get(name)
            .map(|v| v.trim().to_owned())
            .unwrap_or_default()
    };
    let (action, label, body, rule, kind) = (
        get("action"),
        get("label"),
        get("body"),
        get("rule"),
        get("kind"),
    );
    let id = get("id").parse::<i64>().ok();
    let result = blocking(move || {
        let store = engine.store();
        // Every entry is compiled each time the gate is built, which is
        // each time anything is read.
        if action.starts_with("add_") && store.scrub_rules()?.len() >= MAX_RULE_ENTRIES {
            return Ok(Err(
                "That is as many rule files and allowlist entries as can be kept. Remove one first"
                    .to_owned(),
            ));
        }
        Ok(match (action.as_str(), id) {
            ("add_rules", _) => {
                if body.is_empty()
                    || body.chars().count() > MAX_RULES_CHARS
                    || label.chars().count() > MAX_LABEL_CHARS
                {
                    return Ok(Err(
                        "A rule file needs its rules, and a label of 100 characters at most"
                            .to_owned(),
                    ));
                }
                // On its own, so the message is about this file.
                if let Err(e) = Scrubber::builder()
                    .placeholder_key([0; 32])
                    .rules_toml("your rules", body.clone())
                    .build()
                {
                    return Ok(Err(format!("Those rules can't be used: {e}")));
                }
                store.scrub_rule_add(ScrubRuleKind::Rules, &label, &body)?;
                Ok("Rules added. They apply from the next log read")
            }
            ("add_allow", _) => {
                if body.is_empty()
                    || body.chars().count() > MAX_ENTRY_CHARS
                    || rule.chars().count() > 64
                {
                    return Ok(Err(
                        "An allowlist entry needs a value of 500 characters at most".to_owned(),
                    ));
                }
                let kind = if kind == "regex" {
                    ScrubRuleKind::AllowRegex
                } else {
                    ScrubRuleKind::AllowStopword
                };
                let entry = if kind == ScrubRuleKind::AllowRegex {
                    Allow::Regex(body.clone())
                } else {
                    Allow::Stopword(body.clone())
                };
                if let Err(e) = Scrubber::builder()
                    .placeholder_key([0; 32])
                    .allow(None, entry)
                    .build()
                {
                    return Ok(Err(format!("That entry can't be used: {e}")));
                }
                store.scrub_rule_add(kind, &rule.to_lowercase(), &body)?;
                Ok("Added to the allowlist")
            }
            ("enable" | "disable", Some(id)) => {
                // One that came in switched off (from a backup) is checked
                // as one typed in here would be, before it can stop every
                // log being read.
                if action == "enable"
                    && let Some(found) = store.scrub_rules()?.into_iter().find(|r| r.id == id)
                {
                    let builder = Scrubber::builder().placeholder_key([0; 32]);
                    let checked = match found.kind {
                        ScrubRuleKind::Rules => builder.rules_toml("these rules", found.body),
                        ScrubRuleKind::AllowRegex => builder.allow(None, Allow::Regex(found.body)),
                        ScrubRuleKind::AllowStopword => {
                            builder.allow(None, Allow::Stopword(found.body))
                        }
                    }
                    .build();
                    if let Err(e) = checked {
                        return Ok(Err(format!("That can't be switched on: {e}")));
                    }
                }
                store.scrub_rule_set_enabled(id, action == "enable")?;
                Ok(if action == "enable" {
                    "Switched on"
                } else {
                    "Switched off"
                })
            }
            ("delete", Some(id)) => {
                store.scrub_rule_delete(id)?;
                Ok("Deleted")
            }
            _ => Err("That isn't something this page does".to_owned()),
        })
    })
    .await;
    match result {
        Ok(Ok(message)) => back("rules", false, message),
        Ok(Err(problem)) => back("rules", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/daydream/rules/test`: which rules match a pasted sample. The sample
/// is read from the request and from nowhere else afterwards: it isn't
/// stored, logged, or written back into the page.
pub(crate) async fn test_rules(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let sample: String = form
        .get("sample")
        .map(|s| s.chars().take(MAX_SAMPLE_CHARS).collect())
        .unwrap_or_default();
    let result = blocking(move || {
        Ok(match engine.scrub_gate() {
            Ok(gate) => {
                let matched: Vec<String> = gate
                    .matching_rules(&RawText::new(sample))
                    .into_iter()
                    .collect();
                json!({ "matched": matched, "ran": true })
            }
            Err(e) => json!({ "matched": [], "ran": false, "problem": e.to_string() }),
        })
    })
    .await;
    match result {
        Ok(test) => {
            let query = HashMap::from([("tab".to_owned(), "rules".to_owned())]);
            render(&state, &query, Some(test)).await
        }
        Err(failure) => failure,
    }
}

/// POST `/daydream/secrets`: register a secret by its fingerprint (typed, or
/// read from a file), or delete one. The value is hashed and dropped; the
/// page can only ever show its label, its length and when it was added.
pub(crate) async fn secrets(State(state): State<PanelState>, mut multipart: Multipart) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let (fields, file) = match read_form(&mut multipart).await {
        Ok(form) => form,
        Err(problem) => return back("rules", true, &problem),
    };
    if let Some(id) = fields.get("delete").and_then(|id| id.parse::<i64>().ok()) {
        return match blocking(move || Ok(engine.store().scrub_fingerprint_delete(id)?)).await {
            Ok(_) => back("rules", false, "Deleted"),
            Err(failure) => failure,
        };
    }
    let label: String = fields
        .get("label")
        .map(|l| l.trim().chars().take(MAX_LABEL_CHARS).collect())
        .unwrap_or_default();
    let value = match file {
        Some((_, data)) if data.len() <= MAX_SECRET_BYTES => {
            String::from_utf8_lossy(&data).into_owned()
        }
        Some(_) => return back("rules", true, "That file is too large to be a secret"),
        None => fields.get("value").cloned().unwrap_or_default(),
    };
    if label.is_empty() {
        return back(
            "rules",
            true,
            "Give the secret a label, so you know which it is later",
        );
    }
    if value.len() > MAX_SECRET_BYTES {
        return back(
            "rules",
            true,
            "That is too long to register: 512 characters at most. A private key is caught by its own rule",
        );
    }
    match blocking(move || {
        let store = engine.store();
        if store.scrub_fingerprints()?.len() >= MAX_SECRETS {
            return Ok(None);
        }
        Ok(Some(store.scrub_fingerprint_add(&label, &value)?.is_some()))
    })
    .await
    {
        Ok(Some(true)) => back("rules", false, "Registered. Only its fingerprint is kept"),
        Ok(None) => back(
            "rules",
            true,
            "That is as many secrets as can be registered. Remove one first",
        ),
        Ok(Some(false)) => back(
            "rules",
            true,
            "A secret has to be at least 8 characters, or it would match half of everything",
        ),
        Err(failure) => failure,
    }
}

#[cfg(test)]
mod tests {
    use omnimem_engine::logs::{LogError, LogImport};

    use super::*;

    #[test]
    fn an_import_is_summed_up_in_counts_and_nothing_else() {
        let quiet = LogImport {
            sessions_new: 1,
            turns: 1,
            ..LogImport::default()
        };
        assert_eq!(import_summary(&quiet), "Read 1 session and 1 turn");

        let busy = LogImport {
            sessions_new: 1,
            sessions_updated: 1,
            sessions_appended: 1,
            turns: 40,
            findings: [("aws-access-token".to_owned(), 2), ("jwt".to_owned(), 3)].into(),
            quarantined: 2,
            errors: vec![LogError {
                path: "/home/dev/.claude/projects/a/b.jsonl".to_owned(),
                message: "not a log".to_owned(),
            }],
            ..LogImport::default()
        };
        assert_eq!(
            import_summary(&busy),
            "Read 3 sessions and 40 turns. The scrub gate took out 5. 2 sessions are held for \
             you to look at. 1 file couldn't be read"
        );

        let held = LogImport {
            sessions_new: 1,
            turns: 3,
            quarantined: 1,
            ..LogImport::default()
        };
        assert!(import_summary(&held).ends_with(". 1 session is held for you to look at"));
    }

    #[test]
    fn a_log_read_before_is_nothing_new_and_unreadable_files_are_still_counted() {
        let unchanged = LogImport {
            files: 2,
            files_unchanged: 2,
            ..LogImport::default()
        };
        assert_eq!(
            import_summary(&unchanged),
            "Nothing new: what was there has been read already"
        );
        let same_sessions = LogImport {
            sessions_unchanged: 1,
            errors: vec![
                LogError {
                    path: "a".to_owned(),
                    message: "x".to_owned(),
                },
                LogError {
                    path: "b".to_owned(),
                    message: "y".to_owned(),
                },
            ],
            ..LogImport::default()
        };
        assert_eq!(
            import_summary(&same_sessions),
            "Nothing new: what was there has been read already. 2 files couldn't be read"
        );
        assert_eq!(
            import_summary(&LogImport::default()),
            "Read 0 sessions and 0 turns"
        );
    }

    #[test]
    fn chat_clients_get_an_export_link_and_every_client_a_snippet_naming_it() {
        assert_eq!(
            export_link(Client::ClaudeAi),
            export_link(Client::ClaudeDesktop)
        );
        assert!(
            export_link(Client::ClaudeAi)
                .unwrap()
                .starts_with("https://claude.ai/")
        );
        assert!(export_link(Client::LeChat).unwrap().contains("mistral.ai"));
        assert_eq!(export_link(Client::ClaudeCode), None);
        assert_eq!(export_link(Client::Lumo), None);
        for client in Client::ALL {
            let lines = snippet(client);
            assert!(lines.contains("submit_session_log"), "{lines}");
            assert!(
                lines.contains(&format!("client \"{}\"", client.id())),
                "{lines}"
            );
        }
    }

    fn tally(name: &str, sessions: usize, signals: usize) -> Tally {
        Tally {
            name: name.to_owned(),
            sessions,
            signals,
        }
    }

    fn suggested(standing: &'static str) -> Suggested {
        Suggested {
            key: format!("mem:episodic:{standing}"),
            namespace: "episodic",
            project: "atlas".to_owned(),
            standing,
            sessions: vec![("claude-code".to_owned(), "s-1".to_owned())],
        }
    }

    #[test]
    fn the_overview_is_counts_shares_and_links_and_never_a_gap() {
        let tallies = DaydreamTallies {
            sessions: 5,
            held: 1,
            sessions_with_signals: 3,
            signals: 9,
            last_read: Some(1_800_000_000.0),
            by_client: vec![tally("claude-code", 4, 8), tally("made-up", 1, 1)],
            by_project: vec![tally("atlas", 4, 9), tally("", 1, 0)],
            by_detector: vec![tally("tool_error", 3, 6), tally("recovery", 2, 3)],
            by_error_class: vec![tally("not_found", 2, 4), tally("http_4xx", 1, 2)],
            weekly: vec![(0, 0), (4, 9), (1, 0)],
        };
        let made = [
            suggested("waiting"),
            suggested("confirmed"),
            suggested("confirmed"),
            suggested("rejected"),
        ];
        let hits = std::collections::BTreeMap::from([
            ("jwt".to_owned(), 2),
            ("aws-access-key".to_owned(), 6),
            ("never-matched".to_owned(), 0),
        ]);
        let view = overview(&tallies, &made, &hits, 0.0);

        // The steps, each with the count it shows and where it leads.
        let steps: Vec<(u64, &str)> = view["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["count"].as_u64().unwrap(), s["href"].as_str().unwrap()))
            .collect();
        assert_eq!(
            steps,
            [
                (5, "/daydream?tab=sessions"),
                (3, "/daydream?tab=sessions&found=1"),
                (4, "/memories?origin=daydream"),
                (2, "/unconfirmed"),
            ]
        );
        assert_eq!(view["steps"][0]["label"], "sessions read");
        assert_eq!(view["steps"][3]["hint"], "1 waiting for you, 1 rejected");
        assert_eq!(view["standing"]["confirmed_pct"], 50.0);
        assert_eq!(view["standing"]["waiting_pct"], 25.0);

        // Three weeks: none, the busiest (the full height), and a quarter of it.
        let weeks = &view["weeks"];
        assert_eq!(
            (weeks["peak"].as_u64(), weeks["total"].as_u64()),
            (Some(4), Some(5))
        );
        assert_eq!(weeks["columns"][0]["h"], 0.0);
        assert_eq!(weeks["columns"][1]["h"], weeks["height"]);
        assert_eq!(weeks["columns"][2]["sessions"], 1);

        // Bars are shares of the largest, with a person's words for each.
        let detectors = &view["detectors"]["rows"];
        assert_eq!(detectors[0]["label"], "Failed calls");
        assert_eq!(
            (detectors[0]["pct"].as_f64(), detectors[1]["pct"].as_f64()),
            (Some(100.0), Some(50.0))
        );
        assert_eq!(view["classes"]["rows"][1]["label"], "HTTP 4xx");
        // A client this build doesn't know is shown by its id.
        assert_eq!(view["clients"]["rows"][0]["label"], "Claude Code");
        assert_eq!(view["clients"]["rows"][1]["label"], "made-up");
        assert_eq!(view["projects"]["rows"][1]["name"], "");
        // Rules: most first, and one that matched nothing isn't a row.
        let rules = view["rules"]["rows"].as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(
            (rules[0]["id"].as_str(), view["taken"].as_u64()),
            (Some("aws-access-key"), Some(8))
        );
        assert_eq!(view["held"], 1);

        // Nothing read at all is zeroes, not missing keys.
        let empty = overview(
            &DaydreamTallies {
                weekly: vec![(0, 0); WEEKS],
                ..DaydreamTallies::default()
            },
            &[],
            &Default::default(),
            0.0,
        );
        assert_eq!(empty["sessions"], 0);
        assert_eq!(empty["steps"][0]["label"], "sessions read");
        assert_eq!(
            empty["steps"][3]["hint"],
            "Nothing is believed until you say so"
        );
        assert_eq!(empty["steps"][3]["href"], "/memories?origin=daydream");
        assert_eq!(empty["standing"]["confirmed_pct"], 0.0);
        assert_eq!(empty["weeks"]["columns"].as_array().unwrap().len(), WEEKS);
        assert_eq!(empty["weeks"]["peak"], 1);
    }

    #[test]
    fn a_long_list_shows_its_top_rows_and_sums_the_rest() {
        let rows: Vec<Value> = (1..=10u64).rev().map(|n| json!({"hits": n})).collect();
        let shown = bars(rows, "hits");
        assert_eq!(shown["rows"].as_array().unwrap().len(), TOP_ROWS);
        assert_eq!(
            (shown["hidden"].as_u64(), shown["rest"].as_u64()),
            (Some(2), Some(3))
        );
        assert_eq!(shown["rows"][0]["pct"], 100.0);
        assert_eq!(shown["rows"][4]["pct"], 60.0);
        let none = bars(Vec::new(), "hits");
        assert_eq!(
            (none["hidden"].as_u64(), none["rest"].as_u64()),
            (Some(0), Some(0))
        );
    }

    #[test]
    fn a_sessions_turns_are_a_strip_marked_with_what_tells_most() {
        // A square a turn: the failure at turn 2, put right at turn 3, and
        // at turn 5 a correction, which outranks the failure beside it.
        let marks = [
            (1, "tool_error".to_owned()),
            (2, "recovery".to_owned()),
            (4, "tool_error".to_owned()),
            (4, "user_correction".to_owned()),
        ];
        let strip = turn_strip(6, &marks);
        assert_eq!(strip["per_cell"], 1);
        assert_eq!(
            strip["cells"],
            json!(["", "failed", "recovered", "", "corrected", ""])
        );
        // A long session is drawn with several turns to a square.
        let long = turn_strip(1000, &[(999, "retry_loop".to_owned())]);
        let cells = long["cells"].as_array().unwrap();
        assert!(cells.len() <= STRIP_CELLS, "{}", cells.len());
        assert_eq!(long["per_cell"], 5);
        assert_eq!(cells.last().unwrap(), "failed");
        // A signal past the turns counted still has a square, and no turns is no strip.
        assert_eq!(
            turn_strip(1, &[(3, "revert".to_owned())])["cells"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        assert_eq!(turn_strip(0, &[])["cells"], json!([]));
    }

    #[test]
    fn names_are_put_in_a_persons_words_and_an_unknown_one_is_still_shown() {
        assert_eq!(detector_words("retry_loop").0, "Retry loops");
        assert!(detector_words("abandoned").1.contains("two turns"));
        assert_eq!(
            detector_words("a_new_detector"),
            ("A new detector".to_owned(), "")
        );
        assert_eq!(class_label("ci_failure"), "CI failure");
        assert_eq!(class_label("permission_denied"), "Permission denied");
        assert_eq!(class_label(""), "Not about a call");
        assert_eq!(client_label("le-chat"), "Mistral Le Chat");
        assert_eq!(client_label("not-a-client"), "not-a-client");
        assert_eq!(origin_label(Origin::AgentReported), "Reported by its agent");
        assert_eq!(duration_words(42.0), "42 s");
        assert_eq!(duration_words(1080.0), "18 min");
        assert_eq!(duration_words(7200.0), "2 h");
        assert_eq!(duration_words(7500.0), "2 h 5 min");
        assert_eq!(duration_words(-3.0), "0 s");
    }

    #[test]
    fn a_filter_is_read_from_the_query_and_written_back_the_same() {
        let query = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        assert_eq!(
            session_filter(&query(&[("tab", "sessions")])),
            SessionFilter::default()
        );
        assert_eq!(filter_query(&SessionFilter::default()), "");
        let asked = session_filter(&query(&[
            ("client", " claude-code "),
            ("project", "tide tables"),
            ("held", "1"),
            ("found", "yes"),
        ]));
        assert_eq!(
            asked,
            SessionFilter {
                client: Some("claude-code".to_owned()),
                project: Some("tide tables".to_owned()),
                held: true,
                with_signals: false,
            }
        );
        assert_eq!(
            filter_query(&asked),
            "&client=claude-code&project=tide%20tables&held=1"
        );
        // `-` is the sessions with no project, and comes back as `-`.
        let none = session_filter(&query(&[("project", "-"), ("found", "1")]));
        assert_eq!(none.project.as_deref(), Some(""));
        assert_eq!(filter_query(&none), "&project=-&found=1");
        // An empty value asks for nothing.
        assert_eq!(
            session_filter(&query(&[("client", ""), ("project", "  ")])),
            SessionFilter::default()
        );
    }

    #[test]
    fn a_redirect_names_the_tab_and_whether_it_is_a_problem() {
        let ok = back("sessions", false, "Read 1 session");
        assert_eq!(
            ok.headers()[crate::pages::REDIRECT_HEADER],
            "/daydream?tab=sessions&message=Read%201%20session"
        );
        let bad = back("upload", true, "No file selected");
        assert_eq!(
            bad.headers()[crate::pages::REDIRECT_HEADER],
            "/daydream?tab=upload&error=No%20file%20selected"
        );
        assert_eq!(plural(1, "file", "files"), "1 file");
        assert_eq!(plural(2, "file", "files"), "2 files");
    }
}
