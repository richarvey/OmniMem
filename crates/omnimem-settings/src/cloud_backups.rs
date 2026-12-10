//! `/cloud/backups`: the backup key and its recovery code, a backup now,
//! and the backups OmniMem Cloud holds for the account, each to restore,
//! download or delete. And what makes the menu's Cloud section appear:
//! whether this instance is enrolled, looked up for every page and kept for
//! a few seconds.
//!
//! Nothing of OmniMem Cloud is in the menu of an instance that isn't
//! enrolled (Ric's decision of 6 December 2026): the section, with this
//! page, the tunnel's and a link to the instance's page on OmniMem Cloud's
//! dashboard, appears once `omnimem cloud enrol` has been run, without a
//! restart. The pages still answer by address, and say how to
//! enrol.
//!
//! The work itself is the app's (`omnimem-app/src/cloud_backup.rs`), behind
//! [`CloudBackups`]: the panel knows nothing of the key or the protocol.
//! What it must get right is the recovery code. It is shown on the page
//! that answers the click, never put in a redirect, a URL, a flash message
//! or a log, and that page is not to be cached.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Local};
use serde_json::{Value, json};

use crate::PanelState;
use crate::chart;
use crate::configuration::{secret_settings, set_file_setting};
use crate::files::attachment;
use crate::pages::{now_seconds, off_runtime, quote, see_other, starting};
use crate::render::page;

/// How long the menu goes on what it last read of the enrolment.
const ENROLMENT_TTL: Duration = Duration::from_secs(15);
/// The most days the page's chart draws, today last.
const CHART_DAYS: usize = 60;

/// Whether this instance is enrolled, and whether it has its backup key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudBackupsStatus {
    pub enrolled: bool,
    pub key_ready: bool,
}

/// The tunnel OmniMem Cloud offers an enrolled instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTunnel {
    /// Whether this instance asks for one (`CLOUD_TUNNEL`).
    pub asks: bool,
    /// The name OmniMem Cloud's proxy forwards to it, once one is offered.
    pub public_url: Option<String>,
    /// Whether OmniMem Cloud has since taken the offer back.
    pub withdrawn: bool,
}

/// One backup OmniMem Cloud holds for the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudBackupRow {
    pub id: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub bytes: u64,
    pub records: Option<u64>,
    /// The instance it is from, when that isn't this one.
    pub from: Option<String>,
    /// Whether this instance's key opens it.
    pub opens: bool,
}

/// What a restore brought back, and the settings the backup carries, for
/// the panel to put back if it was asked to.
pub struct CloudRestored {
    pub records: u64,
    pub settings: BTreeMap<String, String>,
}

/// What the Backups page can do with OmniMem Cloud. Every call may reach
/// the network or the store, so the panel makes each off its async workers.
/// An error is words for the person, with no secret in them.
pub trait CloudBackups: Send + Sync {
    fn status(&self) -> Result<CloudBackupsStatus, String>;
    /// Make the backup key, or take one from a recovery code. Gives the code.
    fn make_key(&self, code: Option<&str>) -> Result<String, String>;
    fn recovery_code(&self) -> Result<String, String>;
    fn list(&self) -> Result<Vec<CloudBackupRow>, String>;
    /// Back up now. Says what was sent.
    fn back_up(&self) -> Result<String, String>;
    fn restore(&self, id: &str) -> Result<CloudRestored, String>;
    /// A backup's bytes, still sealed.
    fn download(&self, id: &str) -> Result<Vec<u8>, String>;
    fn delete(&self, id: &str) -> Result<(), String>;
    /// The tunnel OmniMem Cloud offers this instance, for the tunnel page.
    /// `None` where the app keeps no word of one.
    fn tunnel(&self) -> Option<CloudTunnel> {
        None
    }
    /// This instance's page on OmniMem Cloud's dashboard, for the menu's
    /// link to it. `None` when it isn't enrolled, or the app can't say.
    fn account_url(&self) -> Option<String> {
        None
    }
}

/// Whether this instance is enrolled with OmniMem Cloud, as last read.
pub(crate) fn enrolled(state: &PanelState) -> bool {
    state.0.cloud_enrolled.load(Ordering::Relaxed)
}

/// Middleware: read the enrolment again when what the menu goes on is
/// older than a few seconds, so the Cloud section appears soon after
/// `omnimem cloud enrol` and goes soon after the enrolment does. The read
/// is two small files, off the async workers; a static file needs none.
pub(crate) async fn refresh_enrolment(
    State(state): State<PanelState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let is_page = !request.uri().path().starts_with("/static/");
    if is_page && let Some(cloud) = state.cloud_backups() {
        let stale = state
            .0
            .cloud_checked
            .lock()
            .ok()
            .is_none_or(|at| at.is_none_or(|at| at.elapsed() >= ENROLMENT_TTL));
        if stale {
            // A status that can't be read leaves the menu as it was.
            let read = off_runtime(move || {
                cloud.status().map(|status| {
                    let account = status.enrolled.then(|| cloud.account_url()).flatten();
                    (status, account)
                })
            })
            .await;
            if let Ok(Ok((status, account))) = read {
                state
                    .0
                    .cloud_enrolled
                    .store(status.enrolled, Ordering::Relaxed);
                if let Ok(mut link) = state.0.cloud_account.write() {
                    *link = account;
                }
            }
            if let Ok(mut at) = state.0.cloud_checked.lock() {
                *at = Some(Instant::now());
            }
        }
    }
    next.run(request).await
}

fn with_message(problem: bool, text: &str) -> Response {
    let field = if problem { "error" } else { "message" };
    see_other(&format!("/cloud/backups?{field}={}", quote(text)))
}

fn local(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|s| DateTime::from_timestamp(s, 0))
        .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// What the Backups page shows of OmniMem Cloud: nothing when the app gave
/// the panel no way to it, otherwise where things stand and, once there is
/// a key, the backups held. A control plane that can't be reached is said
/// on the page; the rest of it still works.
pub(crate) async fn section(state: &PanelState) -> Value {
    let Some(cloud) = state.cloud_backups() else {
        return Value::Null;
    };
    let read = off_runtime(move || {
        let status = cloud.status()?;
        let rows = if status.enrolled && status.key_ready {
            Some(cloud.list())
        } else {
            None
        };
        Ok::<_, String>((status, rows))
    })
    .await;
    let (status, rows) = match read {
        Ok(Ok(read)) => read,
        Ok(Err(problem)) => return json!({ "problem": problem }),
        Err(_) => return json!({ "problem": "The request's worker stopped." }),
    };
    let (rows, problem) = match rows {
        Some(Ok(rows)) => (rows, None),
        Some(Err(problem)) => (Vec::new(), Some(problem)),
        None => (Vec::new(), None),
    };
    let mut view = held(&rows, now_seconds() as u64);
    view["enrolled"] = json!(status.enrolled);
    view["key_ready"] = json!(status.key_ready);
    view["problem"] = json!(problem);
    view
}

/// A size for a person: `812 KB`, `9.5 MB`.
fn size_words(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 10.0 {
        format!("{kb:.1} KB")
    } else if kb < 1000.0 {
        format!("{kb:.0} KB")
    } else if kb < 1000.0 * 1024.0 {
        format!("{:.1} MB", kb / 1024.0)
    } else {
        format!("{:.2} GB", kb / 1024.0 / 1024.0)
    }
}

/// How long ago, in the largest unit that fits: `3 hours ago`, `2 days ago`.
fn ago(seconds: u64) -> String {
    let (n, unit) = match seconds {
        0..120 => return "just now".to_owned(),
        120..7200 => (seconds / 60, "minute"),
        7200..172_800 => (seconds / 3600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{n} {unit}s ago")
}

/// The backups OmniMem Cloud holds, as the page shows them: the list,
/// newest first; the figures at the top (how many, the newest and how long
/// ago, what they come to, when the oldest goes); and a column a day with
/// that day's backup's size, so a day with no backup and a store that is
/// growing both show.
fn held(rows: &[CloudBackupRow], now: u64) -> Value {
    let mut rows: Vec<&CloudBackupRow> = rows.iter().collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.created_at));
    let backups: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "made": local(row.created_at),
                "made_at": row.created_at,
                "kept_until": local(row.expires_at).split(' ').next().unwrap_or_default(),
                "kept_until_at": row.expires_at,
                "size": size_words(row.bytes),
                "records": row.records,
                "from": row.from,
                "opens": row.opens,
            })
        })
        .collect();
    let newest = rows.first();
    let age = newest.map(|row| now.saturating_sub(row.created_at));
    let summary = json!({
        "count": rows.len(),
        "newest_at": newest.map(|row| row.created_at),
        "newest_ago": age.map(ago),
        // A backup a day is the plan: more than two days without one is
        // worth saying.
        "overdue": age.is_some_and(|age| age > 2 * 86_400),
        "newest_records": newest.and_then(|row| row.records),
        "total": size_words(rows.iter().map(|row| row.bytes).sum()),
        "oldest_goes_at": rows.iter().map(|row| row.expires_at).min(),
        "unopenable": rows.iter().filter(|row| !row.opens).count(),
    });
    // A column a day, oldest first, from the oldest backup held (or
    // CHART_DAYS ago, whichever is later) to today: a day with no backup is
    // a gap, which a column a backup would hide.
    let day = |at: u64| at / 86_400;
    let today = day(now).max(rows.first().map_or(0, |row| day(row.created_at)));
    let first = rows
        .last()
        .map_or(today, |row| day(row.created_at))
        .max(today.saturating_sub(CHART_DAYS as u64 - 1));
    let mut days: Vec<Option<&CloudBackupRow>> = vec![None; (today - first + 1) as usize];
    for row in &rows {
        let Some(slot) = day(row.created_at)
            .checked_sub(first)
            .and_then(|i| days.get_mut(i as usize))
        else {
            continue;
        };
        // Two in a day: the larger is the one drawn.
        if slot.is_none_or(|held| row.bytes > held.bytes) {
            *slot = Some(row);
        }
    }
    let sizes: Vec<u64> = days.iter().map(|d| d.map_or(0, |row| row.bytes)).collect();
    let (width, height) = (720.0, 120.0);
    let (peak, shapes) = chart::columns(&sizes, width, height, 3.0);
    let every = (days.len() / 6).max(1);
    let columns: Vec<Value> = shapes
        .iter()
        .zip(&days)
        .enumerate()
        .map(|(i, (shape, held))| {
            json!({
                "x": shape.x, "w": shape.w, "y": shape.y, "h": shape.h, "left": shape.left,
                "label": chart::day_label(((first + i as u64) * 86_400 + 43_200) as f64),
                "tick": i % every == 0,
                "held": held.is_some(),
                "size": held.map(|row| size_words(row.bytes)),
                "records": held.and_then(|row| row.records),
                "opens": held.is_none_or(|row| row.opens),
            })
        })
        .collect();
    let missed = days.iter().filter(|d| d.is_none()).count();
    json!({
        "backups": backups,
        "summary": summary,
        "chart": {
            "columns": columns, "width": width, "height": height,
            "peak": size_words(peak), "days": days.len(), "missed": missed,
        },
    })
}

/// GET `/cloud/backups`.
pub(crate) async fn list(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    render(&state, &query, None).await
}

/// The page, with a recovery code on it when one was just made or asked
/// for (and whether it was made just now).
async fn render(
    state: &PanelState,
    query: &HashMap<String, String>,
    recovery_code: Option<(String, bool)>,
) -> Response {
    if state.engine().is_none() {
        return starting(state);
    }
    let cloud = section(state).await;
    if cloud.is_null() {
        // The app gave the panel no way to OmniMem Cloud: there is no such page.
        let mut response = page(
            state.templates(),
            "not_found.html",
            context! {
                current_page => "",
                message => "OmniMem Cloud isn't part of this OmniMem.",
                back_url => "/backups",
                back_label => "Backups",
            },
        );
        *response.status_mut() = axum::http::StatusCode::NOT_FOUND;
        return response;
    }
    let param = |name: &str| query.get(name).cloned().unwrap_or_default();
    let (code, code_is_new) = match recovery_code {
        Some((code, made)) => (code, made),
        None => (String::new(), false),
    };
    page(
        state.templates(),
        "cloud/backups.html",
        context! {
            current_page => "cloud_backups",
            cloud,
            recovery_code => code,
            recovery_code_is_new => code_is_new,
            message => param("message"),
            error => param("error"),
        },
    )
}

/// The page with a recovery code on it. Rendered as the answer to the
/// POST, so the code is in no address and no history, and not cached.
async fn show_code(state: &PanelState, code: String, made: bool) -> Response {
    let mut response = render(state, &HashMap::new(), Some((code, made))).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

// The error is the response every caller returns at once.
#[allow(clippy::result_large_err)]
fn cloud(state: &PanelState) -> Result<Arc<dyn CloudBackups>, Response> {
    state
        .cloud_backups()
        .ok_or_else(|| with_message(true, "OmniMem Cloud backups are switched off here."))
}

/// POST `/cloud/backups/key`: make the key, or take one from a code.
pub(crate) async fn make_key(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    let given = form
        .get("code")
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    let took = given.is_some();
    match off_runtime(move || cloud.make_key(given.as_deref())).await {
        Ok(Ok(code)) => show_code(&state, code, !took).await,
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/backups/code`: show the recovery code again.
pub(crate) async fn recovery_code(State(state): State<PanelState>) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    match off_runtime(move || cloud.recovery_code()).await {
        Ok(Ok(code)) => show_code(&state, code, false).await,
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/backups/now`.
pub(crate) async fn now(State(state): State<PanelState>) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    match off_runtime(move || cloud.back_up()).await {
        Ok(Ok(said)) => with_message(false, &said),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// What putting a backup's settings back did. Counts and names, never a
/// value.
pub(crate) struct PutBack {
    pub changed: usize,
    /// Secrets left out: this panel has nowhere to keep them, and they are
    /// never written into the settings file in their place.
    pub skipped: Vec<String>,
}

/// Put a backup's settings back: a secret where this panel keeps secrets,
/// the rest in the settings file.
fn put_back(state: &PanelState, settings: &BTreeMap<String, String>) -> Result<PutBack, String> {
    let path = state
        .settings_path()
        .ok_or("This OmniMem has no settings file to put the backup's settings in.")?;
    let secrets = state.secret_store();
    let secret_names = secret_settings();
    let mut done = PutBack {
        changed: 0,
        skipped: Vec::new(),
    };
    for (name, value) in settings {
        let secret = secret_names.contains(&name.as_str());
        match &secrets {
            Some(store) if secret => {
                if store.get(name)?.as_deref() != Some(value.as_str()) {
                    store.set(name, value)?;
                    done.changed += 1;
                }
            }
            None if secret => done.skipped.push(name.clone()),
            _ => done.changed += usize::from(set_file_setting(&path, name, value)?),
        }
    }
    Ok(done)
}

/// POST `/cloud/backups/{id}/restore`: memories and the reading list, and
/// the backup's settings too when the form's `settings` box is ticked.
pub(crate) async fn restore(
    State(state): State<PanelState>,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    let with_settings = form.contains_key("settings");
    let restoring = state.clone();
    let done = off_runtime(move || {
        let restored = cloud.restore(&id)?;
        let mut said = format!(
            "Restored {} records. What was here before is on the Backups page, as before_cloud_restore_….json.",
            restored.records
        );
        if with_settings {
            // The records are in by now: a failure here is said beside them,
            // never instead of them.
            match put_back(&restoring, &restored.settings) {
                Ok(done) => {
                    said.push_str(&format!(
                        " {} of the backup's {} settings were changed, and take effect when OmniMem is next started.",
                        done.changed,
                        restored.settings.len()
                    ));
                    if !done.skipped.is_empty() {
                        said.push_str(&format!(
                            " Not put back, since this OmniMem has nowhere safe to keep secrets: {}. Set them again on the Configuration page.",
                            done.skipped.join(", ")
                        ));
                    }
                }
                Err(problem) => {
                    return Err(format!(
                        "{said} Putting the backup's settings back failed part of the way, so check them on the Configuration page: {problem}"
                    ));
                }
            }
        }
        Ok::<_, String>(said)
    })
    .await;
    match done {
        Ok(Ok(said)) => with_message(false, &said),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// GET `/cloud/backups/{id}/download`: the backup as a file, still sealed.
pub(crate) async fn download(State(state): State<PanelState>, Path(id): Path<String>) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    let name = format!("omnimem-backup-{id}.ombak");
    match off_runtime(move || cloud.download(&id)).await {
        Ok(Ok(bytes)) => attachment(&name, "application/octet-stream", bytes).into_response(),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/backups/{id}/delete`.
pub(crate) async fn delete(State(state): State<PanelState>, Path(id): Path<String>) -> Response {
    let cloud = match cloud(&state) {
        Ok(cloud) => cloud,
        Err(response) => return response,
    };
    match off_runtime(move || cloud.delete(&id)).await {
        Ok(Ok(())) => with_message(
            false,
            "Deleted from OmniMem Cloud. It can't be brought back.",
        ),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;
    /// Midday on some day, so a few hours either way stay in it.
    const NOON: u64 = 20_000 * DAY + DAY / 2;

    fn backup(days_ago: u64, bytes: u64, opens: bool) -> CloudBackupRow {
        CloudBackupRow {
            id: format!("bkp_{days_ago}"),
            created_at: NOON - days_ago * DAY,
            // Kept for sixty days from when it was made.
            expires_at: NOON - days_ago * DAY + 60 * DAY,
            bytes,
            records: Some(100u64.saturating_sub(days_ago)),
            from: None,
            opens,
        }
    }

    #[test]
    fn sizes_and_ages_are_put_in_the_unit_that_fits() {
        assert_eq!(size_words(0), "0.0 KB");
        assert_eq!(size_words(2048), "2.0 KB");
        assert_eq!(size_words(512 * 1024), "512 KB");
        assert_eq!(size_words(9_975_808), "9.5 MB");
        assert_eq!(size_words(19_951_616), "19.0 MB");
        assert_eq!(size_words(3 * 1024 * 1024 * 1024), "3.00 GB");
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(119), "just now");
        assert_eq!(ago(600), "10 minutes ago");
        assert_eq!(ago(3 * 3600), "3 hours ago");
        assert_eq!(ago(2 * DAY), "2 days ago");
    }

    #[test]
    fn what_is_held_is_summed_up_and_drawn_a_day_at_a_time() {
        // Given out of order: today's, yesterday's, none the day before,
        // and one from three days ago that this key doesn't open.
        let rows = [
            backup(1, 2 * 1024 * 1024, true),
            backup(3, 1024 * 1024, false),
            backup(0, 4 * 1024 * 1024, true),
        ];
        let view = held(&rows, NOON + 3600);

        // The list is newest first.
        let made: Vec<u64> = view["backups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["made_at"].as_u64().unwrap())
            .collect();
        assert_eq!(made, [NOON, NOON - DAY, NOON - 3 * DAY]);
        assert_eq!(view["backups"][0]["size"], "4.0 MB");

        let summary = &view["summary"];
        assert_eq!(summary["count"], 3);
        assert_eq!(summary["newest_ago"], "60 minutes ago");
        assert_eq!(summary["overdue"], false);
        assert_eq!(summary["newest_records"], 100);
        assert_eq!(summary["total"], "7.0 MB");
        // The first to go is the oldest: 57 days after the day it was made.
        assert_eq!(summary["oldest_goes_at"], NOON + 57 * DAY);
        assert_eq!(summary["unopenable"], 1);

        // Four days, oldest first: one held, one missed, two held.
        let chart = &view["chart"];
        assert_eq!(
            (chart["days"].as_u64(), chart["missed"].as_u64()),
            (Some(4), Some(1))
        );
        let columns = chart["columns"].as_array().unwrap();
        let held_on: Vec<bool> = columns
            .iter()
            .map(|c| c["held"].as_bool().unwrap())
            .collect();
        assert_eq!(held_on, [true, false, true, true]);
        assert_eq!(columns[0]["opens"], false);
        assert_eq!(columns[1]["h"], 0.0);
        // Today's is the largest, so it is the full height.
        assert_eq!(columns[3]["h"], chart["height"]);
        assert_eq!(chart["peak"], "4.0 MB");
    }

    #[test]
    fn a_backup_older_than_two_days_is_overdue_and_nothing_held_is_nothing_drawn() {
        let stale = held(&[backup(5, 1024, true)], NOON);
        assert_eq!(stale["summary"]["overdue"], true);
        assert_eq!(stale["summary"]["newest_ago"], "5 days ago");
        // The days since are days with no backup.
        assert_eq!(stale["chart"]["days"], 6);
        assert_eq!(stale["chart"]["missed"], 5);

        let none = held(&[], NOON);
        assert_eq!(none["summary"]["count"], 0);
        assert_eq!(none["summary"]["overdue"], false);
        assert!(none["summary"]["newest_ago"].is_null());
        assert_eq!(none["backups"], json!([]));
        assert_eq!(none["chart"]["days"], 1);

        // Two in one day are one column, the larger; and the chart never
        // goes back further than its sixty days.
        let mut many: Vec<CloudBackupRow> =
            (0..90).map(|d| backup(d, 1024 * (d + 1), true)).collect();
        many.push(CloudBackupRow {
            id: "second".into(),
            bytes: 9 * 1024 * 1024,
            ..backup(0, 0, true)
        });
        let view = held(&many, NOON);
        assert_eq!(view["summary"]["count"], 91);
        assert_eq!(view["chart"]["days"], CHART_DAYS);
        assert_eq!(view["chart"]["missed"], 0);
        assert_eq!(view["chart"]["peak"], "9.0 MB");
    }
}
