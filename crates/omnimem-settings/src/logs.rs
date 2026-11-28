//! `/logs`: session logs and daydream. Where each client keeps its sessions,
//! uploading one, the scrub gate's rules, and what has been read.
//!
//! This is the page where a person decides what OmniMem may read and what
//! counts as a secret, so like the rest of the panel no MCP token reaches
//! it. Nothing it shows comes from a session: counts, paths, rule names, and
//! the labels a person gave their own rules and secrets.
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
use axum::extract::{Multipart, Query, State};
use axum::response::{IntoResponse, Response};
use omnimem_engine::logs::ImportOptions;
use omnimem_scrub::{Allow, RawText, Scrubber};
use omnimem_store::{Origin, ScrubRuleKind, SourceKind, SourceState};
use omnimem_transcripts::Client;
use serde_json::{Value, json};

use crate::PanelState;
use crate::pages::{blocking, quote, see_other, starting};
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

const TABS: [&str; 4] = ["sources", "upload", "rules", "history"];

fn back(tab: &str, problem: bool, text: &str) -> Response {
    let field = if problem { "error" } else { "message" };
    see_other(&format!("/logs?tab={tab}&{field}={}", quote(text)))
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

/// GET `/logs`.
pub(crate) async fn list(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    render(&state, &query, None).await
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
        .unwrap_or("sources");
    let history_page = param("page").parse::<usize>().unwrap_or(1).max(1);
    let data = blocking(move || {
        let store = engine.store();
        let found = engine.log_sources()?;
        // A server install runs as a user of its own, in a home of its own:
        // the folders it would read are under that, and nobody's sessions
        // are. Said outright, so a list of paths under /var/lib/omnimem
        // doesn't read as a mistake.
        let nothing_here = !found
            .iter()
            .any(|source| source.roots.iter().any(|root| root.exists));
        let sources: Vec<Value> = found
            .into_iter()
            .map(|source| {
                let client = Client::parse(source.client);
                json!({
                    "client": source.client,
                    "label": source.label,
                    "reads_files": source.reads_files,
                    "allowed": source.allowed,
                    "reports_session_end": source.reports_session_end,
                    "after_sessions": source.after_sessions,
                    "keeps_days": source.keeps_days,
                    "roots": source.roots,
                    "sessions": source.sessions,
                    "quarantined": source.quarantined,
                    "snippet": client.filter(|_| !source.reads_files).map(snippet),
                    "export_link": client.and_then(export_link),
                })
            })
            .collect();
        // The gate as an import would build it. If it can't be built, say so
        // here, where the rule that broke it can be put right.
        let (gate, gate_error) = match engine.scrub_gate() {
            Ok(gate) => (Some(gate), String::new()),
            Err(e) => (None, e.to_string()),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let month = now - 30.0 * 86_400.0;
        let hits = store.scrub_rule_hits(month)?;
        let rules: Vec<Value> = gate
            .as_ref()
            .map(Scrubber::rules)
            .unwrap_or_default()
            .into_iter()
            .map(|rule| {
                json!({
                    "hits": hits.get(&rule.id).copied().unwrap_or(0),
                    "id": rule.id,
                    "description": rule.description,
                    "blocks": rule.blocks,
                })
            })
            .collect();
        let custom: Vec<Value> = store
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
        let secrets = store.scrub_fingerprints()?;
        let total = store.transcript_session_count()?;
        let signal_counts = store.daydream_signal_counts()?;
        let sessions: Vec<Value> = store
            .transcript_sessions(HISTORY_PAGE, (history_page - 1) * HISTORY_PAGE)?
            .into_iter()
            .map(|session| {
                json!({
                    "id": session.id,
                    "client": session.client,
                    "project": session.project,
                    "origin": session.origin.as_str().replace('_', " "),
                    "turns": session.turn_count,
                    "findings": session.findings.get("counts").and_then(Value::as_object).map_or(0, |c| c.values().filter_map(Value::as_u64).sum::<u64>()),
                    "dropped": session.findings.get("dropped_segments").and_then(Value::as_u64).unwrap_or(0),
                    "quarantined": session.quarantined,
                    "retained": session.retained,
                    "signals": signal_counts.get(&session.id).copied().unwrap_or(0),
                    "imported_at": session.imported_at,
                })
            })
            .collect();
        Ok(json!({
            "sources": sources,
            "nothing_here": nothing_here,
            "gate_error": gate_error,
            "rules": rules,
            "custom": custom,
            "secrets": secrets,
            "sessions": sessions,
            "total_sessions": total,
            "pages": total.div_ceil(HISTORY_PAGE).max(1),
            "waiting": engine.daydream_waiting()?,
            "mode": engine.config().daydream.as_str(),
            "retention_days": engine.config().transcript_retention_days,
            "min_sessions": engine.config().daydream_min_sessions,
        }))
    })
    .await;
    let data = match data {
        Ok(data) => data,
        Err(failure) => return failure,
    };
    let mut response = page(
        state.templates(),
        "logs.html",
        context! {
            current_page => "logs",
            tab,
            data,
            test,
            page_number => history_page,
            max_upload_mb => max_upload_bytes() / (1024 * 1024),
            page_csp => LOGS_CSP,
            message => param("message"),
            error => param("error"),
        },
    );
    // The in-browser scan is WebAssembly, which only this page may run.
    response.extensions_mut().insert(PageCsp(LOGS_CSP));
    response
}

/// GET `/logs/gate.json`: what the browser's copy of the gate needs to match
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

/// POST `/logs/upload`: read an uploaded log. The gate runs on it here,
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
        Ok(Ok(summary)) => back("history", false, &summary),
        Ok(Err(problem)) => back("upload", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/logs/import`: read a client's own logs now, or every client's.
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

/// POST `/logs/daydream`: daydream now. A person pressed the button; this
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
            back("sources", false, &text)
        }
        Ok(Err(problem)) => back("sources", true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/logs/source`: switch one of a client's folders on or off.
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

/// POST `/logs/session`: release a held session, or delete one.
pub(crate) async fn session(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let Some(id) = form.get("id").and_then(|id| id.parse::<i64>().ok()) else {
        return back("history", true, "That isn't a session");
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
        Ok(true) if release => back(
            "history",
            false,
            "Released. It counts from the next daydream",
        ),
        Ok(true) => back(
            "history",
            false,
            "Deleted, with its signals and what the audit log said of it",
        ),
        Ok(false) => back("history", true, "That session isn't there any more"),
        Err(failure) => failure,
    }
}

/// POST `/logs/rules`: add a rule file or an allowlist entry, switch one on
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

/// POST `/logs/rules/test`: which rules match a pasted sample. The sample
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

/// POST `/logs/secrets`: register a secret by its fingerprint (typed, or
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

    #[test]
    fn a_redirect_names_the_tab_and_whether_it_is_a_problem() {
        let ok = back("history", false, "Read 1 session");
        assert_eq!(
            ok.headers()[crate::pages::REDIRECT_HEADER],
            "/logs?tab=history&message=Read%201%20session"
        );
        let bad = back("upload", true, "No file selected");
        assert_eq!(
            bad.headers()[crate::pages::REDIRECT_HEADER],
            "/logs?tab=upload&error=No%20file%20selected"
        );
        assert_eq!(plural(1, "file", "files"), "1 file");
        assert_eq!(plural(2, "file", "files"), "2 files");
    }
}
