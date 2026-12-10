//! The settings panel: everything the 6.x web UI showed, served at
//! `$baseURL/admin` on the MCP server.
//!
//! The panel is an axum router whose routes are panel paths (`/memories`).
//! [`Panel::admin_router`] puts it behind sign-in at [`ADMIN_ROOT`] for the
//! server to mount (see `access.rs`); [`Panel::handle`] runs it bare, for
//! tests. Pages that need the engine show a starting page until the services
//! hand it over with [`Panel::set_engine`].
//!
//! The pages move across from `web_ui/` in slices; a route not ported yet
//! renders a page saying so.

/// `minijinja::context!` as minijinja 2 had it: every value goes through
/// serde, so a `serde_json::Value` (most of what the pages hand a template)
/// renders as it always did. minijinja 3's own macro takes only types that
/// are `Into<Value>`; a value that already is one passes through serde
/// unchanged, because minijinja serialises its own values by handle.
macro_rules! context {
    (@value $key:ident) => {
        $key
    };
    (@value $key:ident => $value:expr) => {
        $value
    };
    (
        $($key:ident $(=> $value:expr)?),*
        $(, .. $ctx:expr)* $(,)?
    ) => {
        ::minijinja::context! {
            $($key => ::minijinja::Value::from(::minijinja::value::Serde(
                &context!(@value $key $(=> $value)?)
            ))),*
            $(, .. $ctx)*
        }
    };
}

mod access;
mod assets;
mod audit_log;
mod backups;
mod chart;
mod choices;
mod cloud_backups;
mod configuration;
mod conflicts;
mod create;
mod dashboard;
mod daydream;
mod detail;
mod experience;
mod feeds;
mod feeds_file;
mod files;
mod format;
mod lifecycle;
mod management;
mod memories;
mod pages;
mod projects;
mod render;
mod search;
mod skills;
mod telemetry;
mod telepathy;
mod trust;
mod tunnel;
mod version;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded.rs"));
}

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::http::{Request, Response};
use axum::routing::{get, post};
use minijinja::Environment;
use omnimem_engine::Engine;
use serde_json::Value;
use tower::ServiceExt;

pub use access::{
    AccessConfig, PRINTED_CODE_LIFETIME, TRAY_CODE_LIFETIME, admin_panel_enabled,
    mint_sign_in_code, sign_in_url,
};
pub use cloud_backups::{
    CloudBackupRow, CloudBackups, CloudBackupsStatus, CloudRestored, CloudTunnel,
};
pub use configuration::{
    SecretStore, SettingsFileSecrets, secret_settings, set_file_setting, setting_names,
};
pub use telepathy::{
    Telepathy, TelepathyHeard, TelepathyJoined, TelepathyJoinedNow, TelepathyMachine,
    TelepathyPairing, TelepathyStatus, TelepathySynced,
};

/// Where the panel is served on the HTTP server, `$baseURL/admin`. Routes
/// and the redirects handlers build are panel paths ("/memories"); links in
/// templates and the `Location` of a redirect add this in front.
pub const ADMIN_ROOT: &str = "/admin";

/// The largest response body the panel hands back (a backup download).
const MAX_RESPONSE_BYTES: usize = 512 * 1024 * 1024;

/// What OmniMem's MCP surface puts in an agent's context before any tool is
/// called, in characters.
///
/// The app measures it from the server (`omnimem_mcp::context_overhead`)
/// and hands it over, so this crate needs no MCP dependency.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StaticOverhead {
    pub instructions_chars: usize,
    pub tool_count: usize,
    pub tool_schemas_chars: usize,
    pub deferred_names_chars: usize,
}

#[derive(Default)]
pub(crate) struct Caches {
    dashboard: Option<(Instant, Value)>,
    /// Duplicate scans by `(namespace, project)`, so an Archive that returns
    /// to the same scan doesn't compare every vector again.
    duplicates: std::collections::HashMap<(String, String), (Instant, Value)>,
    /// The menu's review counts.
    nav_counts: Option<(Instant, Value)>,
}

/// How OmniMem Cloud's tunnel is doing, as the app last said. No report
/// at all is no tunnel.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TunnelReport {
    pub state: TunnelState,
    /// The name the tunnel is reached by.
    pub public_url: String,
    /// Which `cloudflared` runs it, and where that came from, once found.
    pub cloudflared: Option<String>,
    /// Why it is down, for [`TunnelState::Error`].
    pub reason: Option<String>,
}

/// Where OmniMem Cloud's tunnel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TunnelState {
    /// Offered, and `cloudflared` is starting or reconnecting.
    Starting,
    /// `cloudflared` has a connection to Cloudflare.
    Connected,
    /// `cloudflared` can't be had or keeps stopping; it is tried again.
    Error,
}

/// OmniMem Cloud's tunnel's last report, shared with the app.
pub type TunnelStatusCell = Arc<Mutex<Option<TunnelReport>>>;

pub use omnimem_core::tunnel::ThroughTunnel;

pub(crate) struct Shared {
    engine: RwLock<Option<Arc<Engine>>>,
    failure: RwLock<Option<String>>,
    feeds_path: RwLock<Option<PathBuf>>,
    static_overhead: RwLock<StaticOverhead>,
    settings_path: RwLock<Option<PathBuf>>,
    secret_store: RwLock<Option<Arc<dyn SecretStore>>>,
    /// OmniMem Cloud's tunnel's last report, shared with the app.
    tunnel_status: RwLock<TunnelStatusCell>,
    /// The app's way to OmniMem Cloud's backups, when it has one.
    cloud_backups: RwLock<Option<Arc<dyn CloudBackups>>>,
    /// The app's way to telepathy, for the Telepathy page.
    telepathy: RwLock<Option<Arc<dyn Telepathy>>>,
    /// Whether this instance is enrolled with OmniMem Cloud, as last read,
    /// which is what puts the Cloud section in the menu; and when it was.
    cloud_enrolled: Arc<std::sync::atomic::AtomicBool>,
    cloud_checked: Mutex<Option<Instant>>,
    /// This instance's page on OmniMem Cloud's dashboard, read with the
    /// enrolment: the menu's link to it.
    cloud_account: Arc<RwLock<Option<String>>>,
    /// A note from the app for every page (no tray icon, say).
    notice: Arc<RwLock<Option<String>>>,
    templates: Environment<'static>,
    caches: Mutex<Caches>,
}

/// Shared state for the routes.
#[derive(Clone)]
pub(crate) struct PanelState(Arc<Shared>);

impl PanelState {
    pub(crate) fn engine(&self) -> Option<Arc<Engine>> {
        self.0.engine.read().ok().and_then(|e| e.clone())
    }

    pub(crate) fn failure(&self) -> Option<String> {
        self.0.failure.read().ok().and_then(|f| f.clone())
    }

    /// The reading list, once the app has said where it is.
    pub(crate) fn feeds_path(&self) -> Option<PathBuf> {
        self.0.feeds_path.read().ok().and_then(|p| p.clone())
    }

    pub(crate) fn static_overhead(&self) -> StaticOverhead {
        self.0
            .static_overhead
            .read()
            .map(|o| *o)
            .unwrap_or_default()
    }

    /// `omnimem.env`, when the app has a settings file (the desktop app).
    pub(crate) fn settings_path(&self) -> Option<PathBuf> {
        self.0.settings_path.read().ok().and_then(|p| p.clone())
    }

    pub(crate) fn secret_store(&self) -> Option<Arc<dyn SecretStore>> {
        self.0.secret_store.read().ok().and_then(|s| s.clone())
    }

    pub(crate) fn cloud_backups(&self) -> Option<Arc<dyn CloudBackups>> {
        self.0.cloud_backups.read().ok().and_then(|c| c.clone())
    }

    pub(crate) fn telepathy(&self) -> Option<Arc<dyn Telepathy>> {
        self.0.telepathy.read().ok().and_then(|t| t.clone())
    }

    /// The running tunnel's status cell, shared with the app that updates it.
    pub(crate) fn tunnel_status(&self) -> TunnelStatusCell {
        self.0
            .tunnel_status
            .read()
            .ok()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    pub(crate) fn templates(&self) -> &Environment<'static> {
        &self.0.templates
    }

    /// Forget the menu's and the dashboard's counts after a review action,
    /// so the page it lands on doesn't show the old numbers.
    pub(crate) fn invalidate_counts(&self) {
        let mut caches = self.caches();
        caches.nav_counts = None;
        caches.dashboard = None;
    }

    pub(crate) fn caches(&self) -> std::sync::MutexGuard<'_, Caches> {
        self.0
            .caches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The settings panel. Cheap to clone; every clone shares one engine handle.
#[derive(Clone)]
pub struct Panel {
    state: PanelState,
    router: Router,
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel {
    pub fn new() -> Self {
        let notice = Arc::new(RwLock::new(None));
        let cloud_enrolled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cloud_account = Arc::new(RwLock::new(None));
        let state = PanelState(Arc::new(Shared {
            engine: RwLock::new(None),
            failure: RwLock::new(None),
            feeds_path: RwLock::new(None),
            static_overhead: RwLock::new(StaticOverhead::default()),
            settings_path: RwLock::new(None),
            secret_store: RwLock::new(None),
            tunnel_status: RwLock::new(Arc::new(Mutex::new(None))),
            cloud_backups: RwLock::new(None),
            telepathy: RwLock::new(None),
            cloud_enrolled: cloud_enrolled.clone(),
            cloud_checked: Mutex::new(None),
            cloud_account: cloud_account.clone(),
            notice: notice.clone(),
            templates: render::environment(notice, cloud_enrolled, cloud_account),
            caches: Mutex::new(Caches::default()),
        }));
        let router = Router::new()
            .route("/", get(dashboard::handler))
            .route("/tunnel", get(tunnel::page))
            .route("/version-check", get(version::check))
            .route("/memories", get(memories::handler))
            .route("/memory/{key}", get(detail::handler))
            .route("/memory/{key}/tags", post(detail::retag))
            .route("/memory/{key}/licence", post(detail::licence))
            .route("/memory/{key}/provenance", post(detail::provenance))
            .route("/memory/{key}/trust", post(trust::memory_trust))
            .route("/memory/{key}/validity", post(detail::validity))
            .route("/unconfirmed", get(trust::list))
            .route("/unconfirmed/act", post(trust::act))
            .route("/unconfirmed/source", post(trust::confirm_source))
            .route("/lifecycle/deprioritise", post(lifecycle::deprioritise))
            .route("/lifecycle/archive", post(lifecycle::archive))
            .route("/lifecycle/reinstate", post(lifecycle::reinstate))
            .route("/lifecycle/delete", post(lifecycle::delete))
            .route("/create", get(create::form).post(create::submit))
            .route("/search", get(search::form))
            .route("/search/results", get(search::results))
            .route("/projects", get(projects::list))
            .route(
                "/projects/new",
                get(projects::new_form).post(projects::create),
            )
            .route("/projects/{name}", get(projects::detail))
            .route(
                "/projects/{name}/edit",
                get(projects::edit_form).post(projects::save),
            )
            .route("/projects/{name}/delete", post(projects::delete))
            .route(
                "/projects/{name}/deprioritise",
                post(projects::deprioritise),
            )
            .route("/projects/{name}/reinstate", post(projects::reinstate))
            .route(
                "/projects/{name}/domains/suggest",
                post(projects::suggest_domains),
            )
            .route("/experience", get(experience::summary))
            .route("/experience/graveyard", get(experience::graveyard))
            .route("/skills", get(skills::list))
            .route("/skills/compile", post(skills::compile))
            .route("/skills/commit", post(skills::commit))
            .route("/skills/discard", post(skills::discard))
            .route("/skills/delete", post(skills::delete))
            .route("/skills/candidates", get(skills::candidates))
            .route("/skills/candidates/draft", post(skills::draft_candidate))
            .route("/skills/scan", post(skills::scan))
            .route("/skills/bless", post(skills::bless))
            .route(
                "/skills/suggestions/accept",
                post(skills::accept_suggestion),
            )
            .route(
                "/skills/suggestions/dismiss",
                post(skills::dismiss_suggestion),
            )
            .route(
                "/skills/import",
                // Bundles are capped at 20 MB; multipart framing adds a little.
                post(skills::import).layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
            )
            .route("/skills/import/confirm", post(skills::import_confirm))
            .route("/skills/export/{key}", get(skills::export))
            .route("/skills/{key}", get(skills::detail))
            .route("/duplicates", get(management::duplicates))
            .route("/duplicates/scan", get(management::duplicates_scan))
            .route("/duplicates/keep", post(management::keep_duplicate))
            .route("/contradictions", get(management::contradictions))
            .route("/telepathy/settle", post(conflicts::settle))
            .route("/telepathy/settle-trust", post(conflicts::settle_trust_all))
            .route("/nav-counts", get(management::nav_counts))
            .route(
                "/contradictions/dismiss-wording",
                post(management::dismiss_wording),
            )
            .route(
                "/contradictions/resolve",
                post(management::resolve_contradiction),
            )
            .route(
                "/contradictions/accept",
                post(management::accept_resolution),
            )
            .route(
                "/contradictions/accept-all",
                post(management::accept_all_resolutions),
            )
            .route(
                "/contradictions/discard",
                post(management::discard_resolution),
            )
            .route("/suppressions", get(management::suppressions))
            .route("/suppressions/add", post(management::suppress))
            .route("/suppressions/remove", post(management::unsuppress))
            .route("/audit", get(audit_log::list))
            .route("/telemetry", get(telemetry::telemetry))
            .route("/telemetry/refresh", get(telemetry::telemetry_refresh))
            .route("/token-overhead", get(telemetry::token_overhead))
            .route(
                "/token-overhead/refresh",
                get(telemetry::token_overhead_refresh),
            )
            .route(
                "/token-overhead/reset",
                post(telemetry::token_overhead_reset),
            )
            .route("/feeds", get(feeds::list))
            .route("/feeds/new", get(feeds::new_form).post(feeds::create))
            .route("/feeds/download", get(feeds::download))
            .route(
                "/feeds/upload",
                // A reading list is a few kilobytes; a large file is a mistake.
                post(feeds::upload).layer(DefaultBodyLimit::max(256 * 1024)),
            )
            .route(
                "/feeds/{index}/edit",
                get(feeds::edit_form).post(feeds::save),
            )
            .route("/feeds/{index}/delete", post(feeds::delete))
            .route("/daydream", get(daydream::list))
            .route("/daydream/session/{id}", get(daydream::session_page))
            // Where the page was before it moved under Memory.
            .route("/logs", get(daydream::moved))
            .route("/daydream/gate.json", get(daydream::gate_settings))
            .route(
                "/daydream/upload",
                // MAX_UPLOAD_MB, and a little for the form around the file.
                post(daydream::upload).layer(DefaultBodyLimit::max(
                    daydream::max_upload_bytes() + 64 * 1024,
                )),
            )
            .route("/daydream/import", post(daydream::import))
            .route("/daydream/now", post(daydream::daydream))
            .route("/daydream/source", post(daydream::source))
            .route("/daydream/after", post(daydream::after_sessions))
            .route("/daydream/session", post(daydream::session))
            .route("/daydream/rules", post(daydream::rules))
            .route("/daydream/rules/test", post(daydream::test_rules))
            .route("/daydream/secrets", post(daydream::secrets))
            .route("/backups", get(backups::list))
            .route("/backups/create", post(backups::create))
            .route(
                "/backups/upload",
                // Backups are capped at 100 MB, as the MCP restore tool caps them.
                post(backups::upload).layer(DefaultBodyLimit::max(101 * 1024 * 1024)),
            )
            .route("/backups/{filename}/preview", get(backups::preview))
            .route("/backups/{filename}/download", get(backups::download))
            .route("/backups/{filename}/restore", post(backups::restore))
            .route("/backups/{filename}/delete", post(backups::delete))
            .route("/cloud/backups", get(cloud_backups::list))
            .route("/cloud/backups/key", post(cloud_backups::make_key))
            .route("/cloud/backups/code", post(cloud_backups::recovery_code))
            .route("/cloud/backups/now", post(cloud_backups::now))
            .route("/cloud/backups/{id}/restore", post(cloud_backups::restore))
            .route("/cloud/backups/{id}/download", get(cloud_backups::download))
            .route("/cloud/backups/{id}/delete", post(cloud_backups::delete))
            .route("/cloud/telepathy", get(telepathy::page_handler))
            .route("/cloud/telepathy/join", post(telepathy::join))
            .route(
                "/cloud/telepathy/join-pair",
                post(telepathy::join_by_pairing),
            )
            .route("/cloud/telepathy/pair", post(telepathy::pair))
            .route("/cloud/telepathy/sync", post(telepathy::sync_now))
            .route("/cloud/telepathy/leave", post(telepathy::leave))
            .route(
                "/configuration",
                get(configuration::form).post(configuration::save),
            )
            .route("/static/{*path}", get(assets::serve));
        let router = router
            .fallback(pages::pending)
            .layer(axum::middleware::from_fn(pages::remember_here))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                cloud_backups::refresh_enrolment,
            ))
            .with_state(state.clone());
        Self { state, router }
    }

    /// Hand over the engine once the services have opened it.
    pub fn set_engine(&self, engine: Arc<Engine>) {
        if let Ok(mut slot) = self.state.0.engine.write() {
            *slot = Some(engine);
        }
    }

    /// Where the reading list lives, for pages that read or change it.
    pub fn set_feeds_path(&self, path: PathBuf) {
        if let Ok(mut slot) = self.state.0.feeds_path.write() {
            *slot = Some(path);
        }
    }

    /// The measured size of the MCP instructions and tool schemas, for the
    /// token overhead page.
    pub fn set_static_overhead(&self, overhead: StaticOverhead) {
        if let Ok(mut slot) = self.state.0.static_overhead.write() {
            *slot = overhead;
        }
    }

    /// The settings file the configuration page edits. Without one the page
    /// says configuration belongs to the environment.
    pub fn set_settings_path(&self, path: PathBuf) {
        if let Ok(mut slot) = self.state.0.settings_path.write() {
            *slot = Some(path);
        }
    }

    /// The cell the app fills with the running tunnel's status; the tunnel
    /// page reads it.
    pub fn set_tunnel_status(&self, cell: TunnelStatusCell) {
        if let Ok(mut slot) = self.state.0.tunnel_status.write() {
            *slot = cell;
        }
    }

    /// The running tunnel's status cell, shared with the app.
    pub fn tunnel_status(&self) -> TunnelStatusCell {
        self.state
            .0
            .tunnel_status
            .read()
            .ok()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// The app's way to OmniMem Cloud's backups, for the Backups page.
    pub fn set_cloud_backups(&self, cloud: Arc<dyn CloudBackups>) {
        if let Ok(mut slot) = self.state.0.cloud_backups.write() {
            *slot = Some(cloud);
        }
    }

    /// The app's way to telepathy, for the Telepathy page.
    pub fn set_telepathy(&self, telepathy: Arc<dyn Telepathy>) {
        if let Ok(mut slot) = self.state.0.telepathy.write() {
            *slot = Some(telepathy);
        }
    }

    /// Where the configuration page keeps secrets.
    pub fn set_secret_store(&self, store: Arc<dyn SecretStore>) {
        if let Ok(mut slot) = self.state.0.secret_store.write() {
            *slot = Some(store);
        }
    }

    /// The settings as they are now: the settings file read again, and the
    /// secret store's values, so what was saved since the start counts.
    /// `None` without a settings file, or when it can't be read.
    pub fn settings_now(&self) -> Option<std::collections::BTreeMap<String, String>> {
        let path = self.state.settings_path()?;
        let mut values = configuration::read_settings_file(&path).ok()?;
        if let Some(secrets) = self.state.secret_store() {
            for name in secret_settings() {
                if let Ok(Some(value)) = secrets.get(name) {
                    values.insert(name.to_owned(), value);
                }
            }
        }
        Some(values)
    }

    /// A note shown at the top of every page until the app goes, such as
    /// what to install when the desktop has nowhere to put the tray icon.
    pub fn set_notice(&self, message: String) {
        if let Ok(mut slot) = self.state.0.notice.write() {
            *slot = Some(message);
        }
    }

    /// Record why the services stopped, for the starting page to show.
    pub fn set_failure(&self, message: String) {
        if let Ok(mut slot) = self.state.0.failure.write() {
            *slot = Some(message);
        }
    }

    /// The panel as the HTTP server mounts it: `/admin` and everything under
    /// it, behind sign-in. `store` keeps the sessions and sign-in codes.
    pub fn admin_router(&self, store: Arc<omnimem_store::Store>, access: AccessConfig) -> Router {
        access::router(self.router.clone(), self.state.clone(), store, access)
    }

    /// Answer one request with the panel's routes and no sign-in, as the
    /// tests call it.
    pub async fn handle(&self, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
        let request = request.map(Body::from);
        let response = match self.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, MAX_RESPONSE_BYTES)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        Response::from_parts(parts, bytes)
    }
}
