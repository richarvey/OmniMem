//! Opening the engine and running the services until told to stop.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use omnimem_embed::{EmbedConfig, Embedder};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_llm::{Models, Provider};
use omnimem_mcp::ServerConfig;
use omnimem_rss::{Ingester, RssConfig};
use omnimem_settings::{AccessConfig, Panel, TunnelReport, TunnelState, admin_panel_enabled};
use omnimem_store::Store;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Where the services are, for a status line or a tray icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    /// Opening the store and loading the embedding model, which the first
    /// run downloads.
    Starting,
    Running {
        mcp_url: String,
        memories: usize,
    },
    Failed(String),
    Stopped,
}

pub fn load_embedder() -> Result<Embedder> {
    Embedder::load(&EmbedConfig::from_env()).context("loading the embedding model")
}

/// The folder holding the database: backups and `feeds.yml` live beside it.
pub fn data_dir(db: &Path) -> PathBuf {
    db.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The reading list: `FEEDS_CONFIG_PATH`, or `feeds.yml` beside the database.
/// The RSS scheduler reads it and the settings panel edits it.
pub fn feeds_path(db: &Path) -> PathBuf {
    RssConfig::from_env(data_dir(db).join("feeds.yml")).feeds_path
}

/// The desktop app's data folder.
///
/// `%APPDATA%\squarecows\OmniMem\data` on Windows,
/// `~/Library/Application Support/com.squarecows.OmniMem` on macOS,
/// `$XDG_DATA_HOME/omnimem` on Linux (inside a Flatpak, the app's own).
pub fn default_data_dir() -> Result<PathBuf> {
    directories::ProjectDirs::from("com", "squarecows", "OmniMem")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .ok_or_else(|| anyhow!("no home folder to keep OmniMem's data in"))
}

/// The store, migrated, with the embedder and (when a key is set) Claude.
pub fn open_engine(db: &Path) -> Result<Engine> {
    if let Some(parent) = db.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let store = Arc::new(Store::open(db).with_context(|| format!("opening {}", db.display()))?);
    store.run_migrations().context("running migrations")?;
    {
        // Seeding writes project memories, which the log attributes to the
        // housekeeping rather than to whoever happens to start the app.
        let _audit = omnimem_store::enter(omnimem_store::Actor::Maintenance, "");
        omnimem_engine::migrate_project_domains(&store).context("seeding project domains")?;
    }
    let embedder = Arc::new(load_embedder()?);
    let mut config = EngineConfig::from_env(data_dir(db).join("backups"));
    config.feeds_path = Some(feeds_path(db));
    let mut engine = Engine::new(store, embedder, config);
    if let Err(e) = engine.prune_audit() {
        tracing::warn!(error = %e, "could not prune the audit log");
    }
    if let Err(e) = engine.purge_expired_transcripts() {
        tracing::warn!(error = %e, "could not drop retained session log text");
    }
    let models = [
        (
            "FACT_EXTRACTION_MODEL",
            engine.config().fact_extraction_model.clone(),
        ),
        (
            "QUERY_EXPANSION_MODEL",
            engine.config().query_expansion_model.clone(),
        ),
        (
            "CONTRADICTION_MODEL",
            engine.config().contradiction_model.clone(),
        ),
        (
            "RSS_SUMMARY_MODEL",
            omnimem_rss::RssConfig::from_env(PathBuf::new()).summary_model,
        ),
    ];
    if let Some(llm) = Models::from_env().context("starting the language model clients")? {
        let on = llm.providers();
        info!(
            providers = ?on,
            "language model features are on for every model setting whose provider has a key"
        );
        for (setting, model) in &models {
            let (provider, _) = Provider::of(model);
            if !on.contains(&provider) {
                warn!(
                    "{setting}={model} needs {}, which isn't set, so that feature is off",
                    provider.key_setting()
                );
            }
        }
        engine = engine.with_llm(Arc::new(llm));
    } else {
        info!(
            "no ANTHROPIC_API_KEY or MISTRAL_API_KEY: fact extraction, query expansion and contradiction checks are off, and RSS summaries fall back to truncation"
        );
    }
    Ok(engine)
}

/// The MCP address a client on this machine should use: a wildcard bind is
/// reached through loopback, and over HTTPS where the server answers that
/// (`MCP_TLS_CERT`, where the certificate has to cover the name used, so
/// set `MCP_PUBLIC_URL` and give clients that).
pub fn local_mcp_url(bound: SocketAddr, tls: bool) -> String {
    let ip = bound.ip();
    let host = if ip.is_unspecified() {
        "127.0.0.1".to_owned()
    } else if ip.is_ipv6() {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    let scheme = if tls { "https" } else { "http" };
    format!("{scheme}://{host}:{}/mcp", bound.port())
}

/// Run every service until `shutdown` is cancelled (or, with
/// `watch_signals`, until Ctrl-C or SIGTERM), reporting each state change and
/// handing the engine to `ready` as soon as it is open. With a `panel`, the
/// HTTP server also serves it at `/admin`, unless `ADMIN_PANEL` is false.
pub fn run_services(
    db: &Path,
    shutdown: CancellationToken,
    watch_signals: bool,
    panel: Option<Panel>,
    report: Option<&dyn Fn(ServiceState)>,
    ready: &dyn Fn(&Arc<Engine>),
) -> Result<()> {
    run_services_with(
        ServerConfig::from_env,
        db,
        shutdown,
        watch_signals,
        panel,
        report,
        ready,
    )
}

/// [`run_services`] with the HTTP server's settings from `config`, asked for
/// once the start has been reported. A test passes its own, so it can listen
/// on a port of its own without setting anything in the environment.
fn run_services_with(
    config: impl FnOnce() -> ServerConfig,
    db: &Path,
    shutdown: CancellationToken,
    watch_signals: bool,
    panel: Option<Panel>,
    report: Option<&dyn Fn(ServiceState)>,
    ready: &dyn Fn(&Arc<Engine>),
) -> Result<()> {
    if let Some(report) = report {
        report(ServiceState::Starting);
    }
    let result = serve_until_shutdown(config(), db, shutdown, watch_signals, panel, report, ready);
    if let Err(e) = &result {
        error!(error = %format!("{e:#}"), "services failed");
    }
    if let Some(report) = report {
        report(match &result {
            Ok(()) => ServiceState::Stopped,
            Err(e) => ServiceState::Failed(format!("{e:#}")),
        });
    }
    result
}

fn serve_until_shutdown(
    mut config: ServerConfig,
    db: &Path,
    shutdown: CancellationToken,
    watch_signals: bool,
    panel: Option<Panel>,
    report: Option<&dyn Fn(ServiceState)>,
    ready: &dyn Fn(&Arc<Engine>),
) -> Result<()> {
    // A certificate OmniMem fetches itself (MCP_ACME_DOMAIN) and its
    // account live beside the database.
    config.tls.keep_in(data_dir(db).join("acme"));
    let config = oauth_at_the_tunnel(config, &data_dir(db));
    config.validate()?;
    // An enrolled instance runs the tunnel OmniMem Cloud offers it, when it
    // offers one. Never without a token or OAuth, which can't change while
    // this runs: the tunnel is a way in from anywhere.
    let offered_tunnel = if crate::cloud_tunnel::enabled() {
        if !config.authenticated() {
            info!(
                "not asking OmniMem Cloud for a tunnel: set MCP_AUTH_TOKEN or turn on OAuth first"
            );
        }
        config.authenticated()
    } else {
        // Down from this side: switched back on, the same offer returns.
        if let Err(problem) = crate::cloud_tunnel::local_disable(&data_dir(db)) {
            tracing::warn!("OmniMem Cloud's tunnel: {problem:#}");
        }
        false
    };
    // Where cloudflared hands over what arrives through the tunnel: a
    // listener of the tunnel's own, on loopback, so every request on it is
    // known to have come from outside, and its port is fixed before the
    // control plane is told it.
    let tunnel_listener = if offered_tunnel {
        Some(
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .context("making the tunnel's listener")?,
        )
    } else {
        None
    };
    let engine = Arc::new(open_engine(db)?);
    let tunnel_report = panel.as_ref().map(Panel::tunnel_status);
    // What a backup to OmniMem Cloud carries is the settings as they are
    // when it is made, which the panel (holding the settings file and the
    // keychain) can read again.
    let settings_now: Option<crate::cloud_backup::SettingsNow> = panel
        .clone()
        .map(|panel| Arc::new(move || panel.settings_now()) as crate::cloud_backup::SettingsNow);
    let admin = match panel {
        Some(panel) if admin_panel_enabled() => {
            panel.set_engine(engine.clone());
            if crate::cloud_backup::enabled() {
                panel.set_cloud_backups(Arc::new(crate::cloud_backup::ForPanel::new(
                    engine.clone(),
                    data_dir(db),
                    settings_now.clone(),
                )));
            }
            panel.set_telepathy(Arc::new(crate::cloud_telepathy::ForPanel::new(
                engine.clone(),
                data_dir(db),
            )));
            Some(panel.admin_router(engine.store().clone(), AccessConfig::from_env()))
        }
        Some(_) => {
            info!("the settings panel is off (ADMIN_PANEL=false)");
            None
        }
        None => None,
    };
    ready(&engine);

    let stop = Arc::new(AtomicBool::new(false));
    let worker = start_enrichment_worker(&engine, db, &stop)?;
    // The RSS scheduler isn't joined on shutdown: a cycle can be waiting on a
    // feed or the API, and every write it makes is its own transaction.
    // In a telepathy group only the machine set to fetch for it does
    // (TELEPATHY_FEEDS); one that hasn't joined fetches as it always has.
    let rss = Ingester::new(
        engine.clone(),
        RssConfig::from_env(data_dir(db).join("feeds.yml")),
    )
    .map_err(|e| anyhow!("starting the RSS ingester: {e}"))?
    .with_gate({
        let (dir, store) = (data_dir(db), engine.store().clone());
        Arc::new(move || crate::cloud_telepathy::feeds::may_fetch(&dir, &store))
    });
    std::thread::Builder::new()
        .name("rss-scheduler".into())
        .spawn({
            let stop = stop.clone();
            move || rss.run(&stop)
        })
        .context("starting the RSS scheduler")?;

    // Like the RSS scheduler, left to end with the process: it sleeps in
    // one-second steps and a request is bounded by its timeout.
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn({
            let (engine, stop) = (engine.clone(), stop.clone());
            move || crate::update::run_update_checks(engine.store(), &stop)
        })
        .context("starting the update check")?;

    // OmniMem Cloud: nothing is sent until a person enrols this instance.
    std::thread::Builder::new()
        .name("cloud-report".into())
        .spawn({
            let (engine, stop, db) = (engine.clone(), stop.clone(), db.to_path_buf());
            move || crate::cloud::run_reports(&engine, &db, &stop)
        })
        .context("starting the OmniMem Cloud reporter")?;
    if crate::cloud_backup::enabled() {
        std::thread::Builder::new()
            .name("cloud-backup".into())
            .spawn({
                let (engine, stop, db) = (engine.clone(), stop.clone(), db.to_path_buf());
                let settings_now = settings_now.clone();
                move || crate::cloud_backup::run(&engine, &db, &stop, settings_now)
            })
            .context("starting OmniMem Cloud backups")?;
    }
    // Telepathy: until this machine is enrolled and has joined, a look for
    // a file once a minute and nothing more.
    std::thread::Builder::new()
        .name("cloud-telepathy".into())
        .spawn({
            let (engine, stop, db) = (engine.clone(), stop.clone(), db.to_path_buf());
            move || crate::cloud_telepathy::run(&engine, &db, &stop)
        })
        .context("starting telepathy")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let served = runtime.block_on(async {
        if watch_signals {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                shutdown.cancel();
            });
        }
        let addr = omnimem_mcp::bind_address(&config.host, config.port);
        let listener = TcpListener::bind(&addr)
            .await
            .with_context(|| format!("could not bind {addr}"))?;
        tokio::spawn(purge_expired_kv(
            engine.store().clone(),
            shutdown.clone(),
            Duration::from_mins(1),
        ));
        let bound = listener.local_addr()?;
        if let Some(tunnel) = tunnel_listener {
            let port = tunnel.local_addr()?.port();
            std::thread::Builder::new()
                .name("cloud-tunnel".into())
                .spawn({
                    let (stop, db) = (stop.clone(), db.to_path_buf());
                    move || crate::cloud_tunnel::run(&db, &stop, port)
                })
                .context("starting the OmniMem Cloud tunnel")?;
            tokio::spawn(keep_cloud_tunnel(
                TunnelServer {
                    engine: engine.clone(),
                    config: config.clone(),
                    admin: admin.clone(),
                    listener: tunnel,
                    data_dir: data_dir(db),
                },
                Arc::new(crate::cloudflared::find),
                tunnel_report.unwrap_or_default(),
                shutdown.clone(),
            ));
        }
        let mcp_url = local_mcp_url(bound, config.tls.is_on());
        let count: Counter = {
            let engine = engine.clone();
            Arc::new(move || count_memories(&engine))
        };
        let serving = async {
            omnimem_mcp::serve_with(engine, config, Some(listener), shutdown, admin)
                .await
                .map_err(anyhow::Error::from)
        };
        serve_and_recount(serving, count, RECOUNT_EVERY, &mcp_url, report).await
    });
    stop.store(true, Ordering::Relaxed);
    if worker.join().is_err() {
        error!("the enrichment worker panicked");
    }
    served
}

/// OAuth switched on without `OAUTH_BASE_URL` takes OmniMem Cloud's
/// tunnel's address as its own, when an offer is in force as OmniMem starts
/// (and the tunnel isn't switched off here). Nothing is written to the
/// settings: without a tunnel next time, it is refused as it always was.
/// Read once: a tunnel offered later doesn't turn OAuth on until a restart,
/// though a new address for one in force is answered through the tunnel
/// (`serve_on_tunnel`).
fn oauth_at_the_tunnel(mut config: ServerConfig, data_dir: &Path) -> ServerConfig {
    if !matches!(config.oauth, omnimem_mcp::OAuthSetup::NoBaseUrl(_))
        || !crate::cloud_tunnel::enabled()
    {
        return config;
    }
    let Some((applied, _)) = crate::cloud_tunnel::in_force(data_dir) else {
        return config;
    };
    config.oauth = config.oauth.reached_at(&applied.public_url);
    if matches!(config.oauth, omnimem_mcp::OAuthSetup::On(_)) {
        info!(
            public_url = %applied.public_url,
            "OAUTH_BASE_URL isn't set: OAuth uses OmniMem Cloud's tunnel's address"
        );
    }
    config
}

/// How often a process that isn't the folder's enrichment worker looks to
/// see whether the one that was has gone.
const WORKER_TURN: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};

/// The enrichment worker on a thread of its own, running only while this
/// process is the one worker for the data folder (`instance::worker_lock`).
/// While another OmniMem's worker has the place this one waits, and takes
/// over when that process ends, so the queue is always somebody's.
fn start_enrichment_worker(
    engine: &Arc<Engine>,
    db: &Path,
    stop: &Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>> {
    let (engine, stop, dir) = (engine.clone(), stop.clone(), data_dir(db));
    std::thread::Builder::new()
        .name("enrichment-worker".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match crate::instance::worker_lock(&dir) {
                    Ok(Some(_held)) => return engine.run_enrichment_worker(&stop),
                    Ok(None) => {}
                    // A folder that can't be locked (some network
                    // filesystems) is no reason to leave the queue to
                    // nobody: run as every version before this did.
                    Err(e) => {
                        tracing::warn!(error = %e, "could not take the enrichment worker's lock");
                        return engine.run_enrichment_worker(&stop);
                    }
                }
                let mut waited = Duration::ZERO;
                while waited < WORKER_TURN && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    waited += Duration::from_millis(50);
                }
            }
        })
        .context("starting the enrichment worker")
}

/// Serve one client on this process's stdin and stdout until it closes them,
/// `shutdown` is cancelled, or Ctrl-C or SIGTERM (`omnimem stdio`).
///
/// The tools and the enrichment worker, and nothing that listens or runs to
/// a timetable: no HTTP server, no settings panel, no tunnel, no feeds, no
/// update check and nothing for OmniMem Cloud. A client starts one of these
/// each, beside each other and beside a server or the desktop app on the
/// same folder, so whatever must happen once a folder is left to the one
/// long-running OmniMem; the worker is the exception because a memory
/// written here would otherwise wait for a server that may never run, and
/// [`start_enrichment_worker`] keeps it to one.
pub fn run_stdio(db: &Path, shutdown: CancellationToken) -> Result<()> {
    let engine = Arc::new(open_engine(db)?);
    let stop = Arc::new(AtomicBool::new(false));
    let worker = start_enrichment_worker(&engine, db, &stop)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let served = runtime.block_on(async {
        let signalled = shutdown.clone();
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            signalled.cancel();
        });
        omnimem_mcp::serve_stdio(engine, shutdown)
            .await
            .map_err(anyhow::Error::from)
    });
    stop.store(true, Ordering::Relaxed);
    if worker.join().is_err() {
        error!("the enrichment worker panicked");
    }
    // Stopped by a signal, a read of stdin is still waiting on its own
    // thread for a line that isn't coming: don't wait for it.
    runtime.shutdown_background();
    served
}

/// What the tunnel's listener serves: the same server, with the tunnel's
/// public name among its hosts, on a loopback port only `cloudflared` is
/// told of.
struct TunnelServer {
    engine: Arc<Engine>,
    config: ServerConfig,
    admin: Option<axum::Router>,
    /// Bound once at the start; each offer serves a copy of it.
    listener: std::net::TcpListener,
    data_dir: PathBuf,
}

/// How a `cloudflared` is found: [`crate::cloudflared::find`], or a stand-in.
type Finder = Arc<dyn Fn(&Path) -> Result<crate::cloudflared::Found> + Send + Sync>;

/// How often the offer in force is looked at, to start, change or stop the
/// tunnel when the asking thread has changed it.
const TUNNEL_CHECK: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(5)
};
/// How long after `cloudflared` can't be found (or downloaded) it is looked
/// for again, at first and at most.
const FIND_RETRY: (Duration, Duration) = if cfg!(test) {
    (Duration::from_millis(100), Duration::from_secs(1))
} else {
    (Duration::from_secs(30), Duration::from_mins(30))
};

/// Which offer is in force, to tell when it has become another.
fn offer_seen(data_dir: &Path) -> Option<(u64, String)> {
    crate::cloud_tunnel::in_force(data_dir)
        .map(|(applied, _)| (applied.serial, applied.token_sha256))
}

/// Run OmniMem Cloud's tunnel for whatever offer is in force, until
/// shutdown, saying how it is doing in `report` for the panel. An offer
/// appearing starts `cloudflared` and OmniMem answering on the tunnel's
/// listener; one changing restarts both; one going stops both. Nothing here
/// stops the services: a `cloudflared` that can't be had or keeps stopping
/// is logged, shown and tried again while OmniMem answers where it always
/// did.
async fn keep_cloud_tunnel(
    server: TunnelServer,
    find: Finder,
    report: omnimem_settings::TunnelStatusCell,
    shutdown: CancellationToken,
) {
    let say = |r: Option<TunnelReport>| {
        *report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = r;
    };
    let mut find_wait = FIND_RETRY.0;
    while !shutdown.is_cancelled() {
        let Some((applied, token)) = crate::cloud_tunnel::in_force(&server.data_dir) else {
            say(None);
            find_wait = FIND_RETRY.0;
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(TUNNEL_CHECK) => {}
            }
            continue;
        };
        let seen = Some((applied.serial, applied.token_sha256.clone()));
        let reporting = |state, cloudflared: Option<String>, reason: Option<String>| TunnelReport {
            state,
            public_url: applied.public_url.clone(),
            cloudflared,
            reason,
        };
        say(Some(reporting(TunnelState::Starting, None, None)));
        let found = {
            let (find, dir) = (find.clone(), server.data_dir.clone());
            tokio::task::spawn_blocking(move || {
                find(&dir).and_then(|found| {
                    crate::cloudflared::write_config(&dir).map(|config| (found, config))
                })
            })
            .await
            .unwrap_or_else(|e| Err(anyhow!("{e}")))
        };
        let (found, config) = match found {
            Ok(found) => found,
            Err(problem) => {
                tracing::warn!(
                    retry_in_seconds = find_wait.as_secs(),
                    "OmniMem Cloud's tunnel has no cloudflared to run: {problem:#}"
                );
                say(Some(reporting(
                    TunnelState::Error,
                    None,
                    Some(format!("{problem:#}")),
                )));
                // Wait, but notice the offer going meanwhile.
                let waited = tokio::time::sleep(find_wait);
                tokio::pin!(waited);
                loop {
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = &mut waited => break,
                        () = tokio::time::sleep(TUNNEL_CHECK) => {
                            if offer_seen(&server.data_dir) != seen {
                                break;
                            }
                        }
                    }
                }
                find_wait = (find_wait * 2).min(FIND_RETRY.1);
                continue;
            }
        };
        find_wait = FIND_RETRY.0;
        let described = found.describe();
        let launch = crate::cloudflared::Launch {
            program: found.program,
            config,
            port: server.listener.local_addr().map_or(0, |a| a.port()),
            token,
            pid_file: Some(server.data_dir.join("cloud").join("cloudflared.pid")),
        };
        info!(
            public_url = %applied.public_url,
            cloudflared = %described,
            "starting OmniMem Cloud's tunnel"
        );
        let stop = shutdown.child_token();
        let serving = serve_on_tunnel(&server, &applied.public_url, stop.clone());
        let phase_say = |phase: crate::cloudflared::Phase| {
            use crate::cloudflared::Phase;
            let (state, reason) = match phase {
                Phase::Starting => (TunnelState::Starting, None),
                Phase::Connected => (TunnelState::Connected, None),
                Phase::Problem(problem) => (TunnelState::Error, Some(problem)),
            };
            say(Some(reporting(state, Some(described.clone()), reason)));
        };
        let running = crate::cloudflared::supervise(&launch, &stop, &phase_say);
        let watching = async {
            loop {
                tokio::time::sleep(TUNNEL_CHECK).await;
                if offer_seen(&server.data_dir) != seen {
                    info!("OmniMem Cloud's tunnel offer changed");
                    break;
                }
            }
        };
        tokio::pin!(serving, running, watching);
        let mut served = None;
        let mut supervised = false;
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = &mut watching => {}
            done = &mut serving => served = Some(done),
            () = &mut running => supervised = true,
        }
        stop.cancel();
        if !supervised {
            running.await;
        }
        let served = match served {
            Some(done) => done,
            None => serving.await,
        };
        if let Err(problem) = served
            && !shutdown.is_cancelled()
        {
            // The listener failed under the tunnel: say so, wait, go again.
            tracing::warn!("OmniMem Cloud's tunnel stopped answering: {problem:#}");
            say(Some(reporting(
                TunnelState::Error,
                Some(described.clone()),
                Some(format!("{problem:#}")),
            )));
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(FIND_RETRY.0) => {}
            }
        }
    }
    say(None);
}

/// Answer on the tunnel's listener until `stop`, as the main server does,
/// with the public name allowed and every request marked as having come
/// through the tunnel.
async fn serve_on_tunnel(
    server: &TunnelServer,
    public_url: &str,
    stop: CancellationToken,
) -> Result<()> {
    let listener = server
        .listener
        .try_clone()
        .and_then(|copy| {
            copy.set_nonblocking(true)?;
            TcpListener::from_std(copy)
        })
        .context("taking up the tunnel's listener")?;
    // The tunnel's address counts as MCP_PUBLIC_URL and, with OAuth on, as
    // one more OAUTH_BASE_URL entry, so a client signing in through the
    // tunnel is shown documents naming the address it used.
    let mut config = server.config.clone();
    config.also_reached_at(public_url);
    config.through_tunnel = true;
    omnimem_mcp::serve_also(
        server.engine.clone(),
        &config,
        listener,
        stop.clone(),
        server.admin.clone(),
    )
    .await
    .map_err(anyhow::Error::from)?;
    if stop.is_cancelled() {
        Ok(())
    } else {
        Err(anyhow!("the tunnel's listener stopped"))
    }
}

/// Run on both service entry points, including a headless server that never
/// receives a briefing. One batch at start and one per tick; a backlog must
/// not monopolise the store or cause a burst of catch-up work.
async fn purge_expired_kv(store: Arc<Store>, shutdown: CancellationToken, every: Duration) {
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            _ = ticks.tick() => {
                let store = store.clone();
                match tokio::task::spawn_blocking(move || store.purge_expired_batch(1024)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::warn!(error = %e, "could not purge expired KV rows"),
                    Err(e) => tracing::warn!(error = %e, "KV expiry task failed"),
                }
            }
        }
    }
}

/// How often the running services count the memories again.
const RECOUNT_EVERY: Duration = Duration::from_secs(5);

/// Counts the memories; blocking, so it runs off the async workers.
type Counter = Arc<dyn Fn() -> usize + Send + Sync>;

/// Reports `Running` with the memory count, then drives `serving` to the end,
/// counting again every `every` and reporting whenever the number moves:
/// agents, RSS, imports and restores all change it, and the tray shows it.
async fn serve_and_recount(
    serving: impl Future<Output = Result<()>>,
    count: Counter,
    every: Duration,
    mcp_url: &str,
    report: Option<&dyn Fn(ServiceState)>,
) -> Result<()> {
    let Some(report) = report else {
        return serving.await;
    };
    let running = |memories| ServiceState::Running {
        mcp_url: mcp_url.to_owned(),
        memories,
    };
    let recount =
        |count: Counter| async move { tokio::task::spawn_blocking(move || count()).await.ok() };
    let mut memories = recount(count.clone()).await.unwrap_or(0);
    report(running(memories));
    tokio::pin!(serving);
    let mut ticks = tokio::time::interval(every);
    ticks.tick().await;
    loop {
        tokio::select! {
            served = &mut serving => return served,
            _ = ticks.tick() => {
                if let Some(now) = recount(count.clone()).await
                    && now != memories
                {
                    memories = now;
                    report(running(memories));
                }
            }
        }
    }
}

/// Every memory in the store, across namespaces; 0 if the store can't say.
fn count_memories(engine: &Engine) -> usize {
    engine.store().total_records().unwrap_or(0)
}

/// Ctrl-C, or SIGTERM from a container runtime or systemd.
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing the SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests;
