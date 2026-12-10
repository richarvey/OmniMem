//! `/cloud/telepathy`: everything `omnimem telepathy` does, for an instance
//! whose owner has no shell on it, such as a hosted one. Where this machine
//! stands (its group, the machines in it and when each last sent and read,
//! how far it has read, what is waiting to go, why it stopped if it did,
//! the conflicts waiting and who fetches the feeds), and joining, pairing,
//! syncing now and leaving. And what OmniMem Cloud can and can't see, in plain words.
//!
//! The work is the app's (`omnimem-app/src/cloud_telepathy/panel.rs`),
//! behind [`Telepathy`]; the panel knows nothing of keys or the relay. Each
//! action is a POST, so it takes a panel session and passes the panel's
//! same-origin check (`access.rs`), and the app audits it as the panel's.
//!
//! Codes are handled as the Cloud backups page handles the recovery code. A
//! recovery code or pairing code that is typed in is never put in a
//! redirect, a message or a log, and a wrong one is answered in words that
//! don't repeat it. A code shown here (a new recovery code, a pairing code)
//! is on the page that answers the click only, which is not cached.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Form;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::Response;
use serde::Serialize;
use serde_json::{Value, json};

use crate::PanelState;
use crate::pages::{off_runtime, quote, see_other, starting};
use crate::render::page;

/// A machine in the group, as the relay last listed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelepathyMachine {
    pub label: String,
    pub instance_id: String,
    pub this_machine: bool,
    pub pushed_at: Option<u64>,
    pub pulled_at: Option<u64>,
}

/// What the relay said at the last ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelepathyHeard {
    pub on: bool,
    pub group_id: Option<String>,
    /// The newest `seq` in the group's log.
    pub head: u64,
    /// Where the log starts: the `seq` the latest snapshot covers.
    pub floor: u64,
    pub snapshot: Option<u64>,
    pub machines: Vec<TelepathyMachine>,
    /// Why this machine stopped, in words.
    pub stopped: Option<String>,
    /// When it was heard, in seconds.
    pub at: u64,
}

/// This machine's part, once it has joined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelepathyJoined {
    pub instance_id: String,
    pub joined_at: u64,
    pub key_id: String,
    /// It holds only the key telepathy uses, and opens no backup.
    pub sync_key_only: bool,
    /// Changes waiting to go.
    pub outbox: usize,
    /// Batches from other machines applied.
    pub applied: usize,
    /// How far it has read the group's log.
    pub position: u64,
}

/// Where telepathy stands on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelepathyStatus {
    pub enrolled: bool,
    /// Launched from OmniMem's listing or hosted (it has a name under
    /// omnimem.cloud): joining it with only the sync key is the default.
    pub hosted: bool,
    /// It holds a key to join with, without a code.
    pub has_key: bool,
    pub joined: Option<TelepathyJoined>,
    pub heard: Option<TelepathyHeard>,
    /// Who fetches the group's feeds, in words.
    pub fetching: String,
    /// The group has feeds and no machine fetches them.
    pub nobody_fetches: bool,
    /// This machine fetches them (`TELEPATHY_FEEDS`).
    pub fetches_here: bool,
    /// The last pairing this machine opened, and how it went, in words.
    pub pairing: Option<String>,
    /// How the last sync somebody asked for went (Sync now, or `omnimem
    /// telepathy sync`).
    pub last_sync: Option<TelepathySynced>,
}

/// A sync somebody asked for, and how it went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelepathySynced {
    /// How it went, in a sentence.
    pub said: String,
    /// When it finished, in seconds.
    pub at: u64,
    /// Changes of this machine's sent.
    pub sent: usize,
    /// Changes read from the other machines.
    pub read: usize,
    /// Why it couldn't, in words.
    pub problem: Option<String>,
}

/// What joining did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelepathyJoinedNow {
    pub instance_id: String,
    /// Memories and topics queued for the other machines.
    pub queued: usize,
    /// The recovery code, when joining made the key: shown once.
    pub recovery_code: Option<String>,
    /// What to tell the person.
    pub said: String,
}

/// A pairing opened for another machine to join with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelepathyPairing {
    pub code: String,
    pub expires_at: u64,
    pub sync_key_only: bool,
}

/// What the Telepathy page can do. Every call may reach the network or the
/// store, so the panel makes each off its async workers. An error is words
/// for the person, with no code or key in them.
pub trait Telepathy: Send + Sync {
    fn status(&self) -> Result<TelepathyStatus, String>;
    /// Join with the recovery code, or with the key this machine has (or a
    /// new one) when there is none. With `sync_key_only`, a code given is
    /// turned into the sync key and only that is kept.
    fn join(
        &self,
        recovery_code: Option<&str>,
        sync_key_only: bool,
    ) -> Result<TelepathyJoinedNow, String>;
    /// Join with a pairing code another machine shows, waiting (a minute or
    /// so) for it to send its key. With `sync_key_only`, only the sync key
    /// is kept, whatever was sent.
    fn join_by_pairing(
        &self,
        pairing_code: &str,
        sync_key_only: bool,
    ) -> Result<TelepathyJoinedNow, String>;
    /// Open a pairing for another machine, and hand over the key when it
    /// answers, for ten minutes, without the page having to stay open.
    fn pair(&self, sync_key_only: bool) -> Result<TelepathyPairing, String>;
    /// Send what is waiting and read what the group has, now, without
    /// waiting for the next turn. An `Err` is a sync that was never tried;
    /// one that was tried and failed says so in `problem`.
    fn sync_now(&self) -> Result<TelepathySynced, String>;
    /// Stop: nothing more is recorded or sent, and every memory stays.
    /// Says whether this machine had joined.
    fn leave(&self) -> Result<bool, String>;
}

fn with_message(problem: bool, text: &str) -> Response {
    let field = if problem { "error" } else { "message" };
    see_other(&format!("/cloud/telepathy?{field}={}", quote(text)))
}

/// The conflicts telepathy left for a person, by kind, for the page to
/// link to where each is settled.
fn conflicts(state: &PanelState) -> Value {
    let Some(engine) = state.engine() else {
        return json!({});
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for conflict in engine.telepathy_conflicts().unwrap_or_default() {
        if let Some(kind) = conflict["kind"].as_str() {
            *counts.entry(kind.to_owned()).or_default() += 1;
        }
    }
    let count = |kind: &str| counts.get(kind).copied().unwrap_or(0);
    json!({
        "trust": count("trust"),
        "resolution": count("resolution"),
        "skill": count("skill"),
        "total": counts.values().sum::<usize>(),
    })
}

/// GET `/cloud/telepathy`.
pub(crate) async fn page_handler(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    render(&state, &query, Shown::Nothing).await
}

/// A code the page shows once, on the answer to the click that made it.
enum Shown {
    Nothing,
    RecoveryCode(String),
    Pairing(TelepathyPairing),
}

async fn render(state: &PanelState, query: &HashMap<String, String>, shown: Shown) -> Response {
    if state.engine().is_none() {
        return starting(state);
    }
    let Some(telepathy) = state.telepathy() else {
        let mut response = page(
            state.templates(),
            "not_found.html",
            context! {
                current_page => "",
                message => "Telepathy isn't part of this OmniMem.",
                back_url => "/",
                back_label => "Dashboard",
            },
        );
        *response.status_mut() = axum::http::StatusCode::NOT_FOUND;
        return response;
    };
    let reading = state.clone();
    let (status, conflicts) =
        match off_runtime(move || (telepathy.status(), conflicts(&reading))).await {
            Ok((Ok(status), conflicts)) => (Some(status), conflicts),
            Ok((Err(problem), _)) => {
                return page(
                    state.templates(),
                    "cloud/telepathy.html",
                    context! {
                        current_page => "telepathy",
                        problem,
                        status => Value::Null,
                        conflicts => json!({}),
                    },
                );
            }
            Err(failure) => return failure,
        };
    let param = |name: &str| query.get(name).cloned().unwrap_or_default();
    let (recovery_code, pairing) = match shown {
        Shown::Nothing => (String::new(), None),
        Shown::RecoveryCode(code) => (code, None),
        Shown::Pairing(pairing) => (String::new(), Some(pairing)),
    };
    let showing = !recovery_code.is_empty() || pairing.is_some();
    let mut response = page(
        state.templates(),
        "cloud/telepathy.html",
        context! {
            current_page => "telepathy",
            status,
            conflicts,
            recovery_code,
            pairing_code => pairing.as_ref().map(|p| p.code.clone()),
            pairing_expires_at => pairing.as_ref().map(|p| p.expires_at),
            pairing_sync_key_only => pairing.as_ref().is_some_and(|p| p.sync_key_only),
            message => param("message"),
            error => param("error"),
        },
    );
    if showing {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response
}

// The error is the response every caller returns at once.
#[allow(clippy::result_large_err)]
fn telepathy(state: &PanelState) -> Result<Arc<dyn Telepathy>, Response> {
    state
        .telepathy()
        .ok_or_else(|| with_message(true, "Telepathy isn't part of this OmniMem."))
}

fn ticked(form: &HashMap<String, String>, name: &str) -> bool {
    form.get(name).is_some_and(|v| !v.is_empty() && v != "0")
}

fn given(form: &HashMap<String, String>, name: &str) -> Option<String> {
    form.get(name)
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
}

/// POST `/cloud/telepathy/join`: with the recovery code (`code`), or with
/// the key here when it is left empty; `sync_key_only` keeps only the key
/// telepathy uses.
pub(crate) async fn join(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let telepathy = match telepathy(&state) {
        Ok(telepathy) => telepathy,
        Err(response) => return response,
    };
    let code = given(&form, "code");
    let sync_key_only = ticked(&form, "sync_key_only");
    match off_runtime(move || telepathy.join(code.as_deref(), sync_key_only)).await {
        Ok(Ok(joined)) => joined_page(&state, joined).await,
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/telepathy/join-pair`: with the code another machine shows.
pub(crate) async fn join_by_pairing(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let telepathy = match telepathy(&state) {
        Ok(telepathy) => telepathy,
        Err(response) => return response,
    };
    let Some(code) = given(&form, "pairing_code") else {
        return with_message(true, "Type the code the other machine shows.");
    };
    let sync_key_only = ticked(&form, "sync_key_only");
    match off_runtime(move || telepathy.join_by_pairing(&code, sync_key_only)).await {
        Ok(Ok(joined)) => joined_page(&state, joined).await,
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// What a join answers: the page, with the new recovery code on it when
/// joining made one, or a redirect saying it joined.
async fn joined_page(state: &PanelState, joined: TelepathyJoinedNow) -> Response {
    match joined.recovery_code {
        Some(code) => {
            let query = HashMap::from([("message".to_owned(), joined.said)]);
            render(state, &query, Shown::RecoveryCode(code)).await
        }
        None => with_message(false, &joined.said),
    }
}

/// POST `/cloud/telepathy/pair`: show a code another machine joins with.
pub(crate) async fn pair(
    State(state): State<PanelState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let telepathy = match telepathy(&state) {
        Ok(telepathy) => telepathy,
        Err(response) => return response,
    };
    let sync_key_only = ticked(&form, "sync_key_only");
    match off_runtime(move || telepathy.pair(sync_key_only)).await {
        Ok(Ok(pairing)) => render(&state, &HashMap::new(), Shown::Pairing(pairing)).await,
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/telepathy/sync`: sync now, and say how it went.
pub(crate) async fn sync_now(State(state): State<PanelState>) -> Response {
    let telepathy = match telepathy(&state) {
        Ok(telepathy) => telepathy,
        Err(response) => return response,
    };
    match off_runtime(move || telepathy.sync_now()).await {
        Ok(Ok(done)) => with_message(done.problem.is_some(), &done.said),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}

/// POST `/cloud/telepathy/leave`.
pub(crate) async fn leave(State(state): State<PanelState>) -> Response {
    let telepathy = match telepathy(&state) {
        Ok(telepathy) => telepathy,
        Err(response) => return response,
    };
    match off_runtime(move || telepathy.leave()).await {
        Ok(Ok(true)) => with_message(
            false,
            "Left telepathy. Nothing more is recorded or sent, and every memory here stays, the ones that came from your other machines included.",
        ),
        Ok(Ok(false)) => with_message(false, "This machine hadn't joined telepathy."),
        Ok(Err(problem)) => with_message(true, &problem),
        Err(failure) => failure,
    }
}
