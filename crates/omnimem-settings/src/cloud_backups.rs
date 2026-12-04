//! The OmniMem Cloud half of `/backups`: the backup key and its recovery
//! code, a backup now, and the backups OmniMem Cloud holds for the account,
//! each to restore, download or delete.
//!
//! The work itself is the app's (`omnimem-app/src/cloud_backup.rs`), behind
//! [`CloudBackups`]: the panel knows nothing of the key or the protocol.
//! What it must get right is the recovery code. It is shown on the page
//! that answers the click, never put in a redirect, a URL, a flash message
//! or a log, and that page is not to be cached.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Form;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Local};
use omnimem_engine::pyfmt::round_to;
use serde_json::{Value, json};

use crate::PanelState;
use crate::configuration::{secret_settings, set_file_setting};
use crate::files::attachment;
use crate::pages::{off_runtime, quote, see_other};

/// Whether this instance is enrolled, and whether it has its backup key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudBackupsStatus {
    pub enrolled: bool,
    pub key_ready: bool,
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
}

fn with_message(problem: bool, text: &str) -> Response {
    let field = if problem { "error" } else { "message" };
    see_other(&format!("/backups?{field}={}#cloud", quote(text)))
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
    let (backups, problem) = match rows {
        Some(Ok(rows)) => (
            rows.into_iter()
                .map(|row| {
                    json!({
                        "id": row.id,
                        "made": local(row.created_at),
                        "kept_until": local(row.expires_at).split(' ').next().unwrap_or_default(),
                        "size_kb": round_to(row.bytes as f64 / 1024.0, 1),
                        "records": row.records,
                        "from": row.from,
                        "opens": row.opens,
                    })
                })
                .collect::<Vec<_>>(),
            None,
        ),
        Some(Err(problem)) => (Vec::new(), Some(problem)),
        None => (Vec::new(), None),
    };
    json!({
        "enrolled": status.enrolled,
        "key_ready": status.key_ready,
        "backups": backups,
        "problem": problem,
    })
}

/// The Backups page with a recovery code on it. Rendered as the answer to
/// the POST, so the code is in no address and no history, and not cached.
async fn show_code(state: &PanelState, code: String, made: bool) -> Response {
    let mut response = crate::backups::render(state, HashMap::new(), Some((code, made))).await;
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

/// POST `/backups/cloud/key`: make the key, or take one from a code.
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

/// POST `/backups/cloud/code`: show the recovery code again.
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

/// POST `/backups/cloud/now`.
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

/// POST `/backups/cloud/{id}/restore`: memories and the reading list, and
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
            "Restored {} records. What was here before is in the list below, as before_cloud_restore_….json.",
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

/// GET `/backups/cloud/{id}/download`: the backup as a file, still sealed.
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

/// POST `/backups/cloud/{id}/delete`.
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
