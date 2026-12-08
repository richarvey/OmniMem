//! Opening the engine and running the services until told to stop.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use omnimem_embed::{EmbedConfig, Embedder};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_llm::{AnthropicClient, AnthropicConfig};
use omnimem_mcp::ServerConfig;
use omnimem_rss::{Ingester, RssConfig};
use omnimem_settings::{AccessConfig, Panel, admin_panel_enabled};
use omnimem_store::Store;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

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
    if let Some(llm) = AnthropicConfig::from_env() {
        let client = AnthropicClient::new(llm).context("starting the Anthropic client")?;
        engine = engine.with_llm(Arc::new(client));
        info!("ANTHROPIC_API_KEY set: Claude Haiku features and RSS summaries are on");
    } else {
        info!(
            "ANTHROPIC_API_KEY not set: Claude Haiku features are off and RSS summaries fall back to truncation"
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
    config.validate()?;
    // An outbound WireGuard tunnel is a second way in, so it can't be one
    // nothing authenticates. Said before anything opens, like a public bind.
    let tunnel_conf = omnimem_wireguard::config_file_from_env();
    if tunnel_conf.is_some() && !config.authenticated() {
        return Err(anyhow!(
            "refusing to start: WIREGUARD_CONFIG_FILE is set but no authentication is configured. \
             Set MCP_AUTH_TOKEN or turn on OAuth (OAUTH_ENABLED), or unset WIREGUARD_CONFIG_FILE"
        ));
    }
    // And one it can't give a port is said now too, not retried for ever.
    // (Checked again once bound, for a host that is a name.)
    if tunnel_conf.is_some()
        && let Ok(planned) =
            omnimem_mcp::bind_address(&config.host, config.port).parse::<SocketAddr>()
        && let Err(problem) =
            tunnel_port(planned, omnimem_core::env::var(WIREGUARD_PORT).as_deref())
    {
        return Err(anyhow!("refusing to start: {problem}"));
    }
    if let Some(panel) = &panel {
        panel.set_data_dir(data_dir(db));
    }
    // Without a config of its owner's, an enrolled instance on a Linux
    // server takes the tunnel OmniMem Cloud offers it, when it offers one.
    // Never without a token or OAuth, which can't change while this runs.
    let offered_tunnel = tunnel_conf.is_none() && cfg!(target_os = "linux") && {
        if !crate::cloud_tunnel::enabled() {
            // Down from this side: switched back on, the same offer returns.
            if let Err(problem) = crate::cloud_tunnel::local_disable(&data_dir(db)) {
                tracing::warn!("OmniMem Cloud's tunnel: {problem:#}");
            }
            false
        } else {
            config.authenticated()
        }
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
        let wanted = tunnel_conf.is_some() || offered_tunnel;
        let port = match wanted
            .then(|| tunnel_port(bound, omnimem_core::env::var(WIREGUARD_PORT).as_deref()))
        {
            None => None,
            Some(Ok(port)) => Some(port),
            // A tunnel of the owner's that can't be served stops the start,
            // like one nothing authenticates; one OmniMem Cloud would offer
            // is left unasked for, and the reason logged.
            Some(Err(problem)) if tunnel_conf.is_some() => {
                return Err(anyhow!("refusing to start: {problem}"));
            }
            Some(Err(problem)) => {
                tracing::warn!("not asking OmniMem Cloud for a tunnel: {problem}");
                None
            }
        };
        let offered = (offered_tunnel && port.is_some()).then(|| data_dir(db));
        if let (Some(port), Some(_)) = (port, &offered) {
            std::thread::Builder::new()
                .name("cloud-tunnel".into())
                .spawn({
                    let (stop, db) = (stop.clone(), db.to_path_buf());
                    move || crate::cloud_tunnel::run(&db, &stop, port)
                })
                .context("starting the OmniMem Cloud tunnel")?;
        }
        let conf = tunnel_conf.or_else(|| offered.as_deref().map(crate::cloud_tunnel::conf_path));
        if let (Some(conf), Some(port)) = (conf, port) {
            tokio::spawn(keep_tunnel(
                TunnelServer {
                    engine: engine.clone(),
                    config: config.clone(),
                    admin: admin.clone(),
                    port,
                    offered,
                },
                conf,
                Arc::new(omnimem_wireguard::RealRunner),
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

/// `WIREGUARD_PORT`: the port OmniMem listens on at the tunnel's address.
pub const WIREGUARD_PORT: &str = "WIREGUARD_PORT";
/// The tunnel's port when OmniMem listens on every address on another one.
const TUNNEL_PORT: u16 = 8765;

/// The port the tunnel's listener takes, given where the main listener is
/// bound and `WIREGUARD_PORT`. On a specific address, such as 127.0.0.1,
/// the main port again. On every address (0.0.0.0 or ::) the main listener
/// already holds its port on the tunnel's address too, and Linux won't let
/// a second socket have it, so then 8765, or `WIREGUARD_PORT`. The main
/// listener can't serve the tunnel itself: its allowed hosts are settled
/// before the tunnel's name is known, and it may be speaking HTTPS.
fn tunnel_port(bound: SocketAddr, configured: Option<&str>) -> Result<u16, String> {
    let every = bound.ip().is_unspecified();
    match configured.map(str::trim).filter(|v| !v.is_empty()) {
        Some(text) => {
            let port: u16 =
                text.parse().ok().filter(|&p| p != 0).ok_or_else(|| {
                    format!("WIREGUARD_PORT is {text:?}, which isn't a port number")
                })?;
            if every && port == bound.port() {
                return Err(format!(
                    "WIREGUARD_PORT is {port}, the port OmniMem already listens on at {bound}: \
                     set another for the tunnel"
                ));
            }
            Ok(port)
        }
        None if !every => Ok(bound.port()),
        None if bound.port() != TUNNEL_PORT => Ok(TUNNEL_PORT),
        None => Err(format!(
            "OmniMem listens on every address on port {TUNNEL_PORT} ({bound}), so the tunnel's \
             address can't have that port as well: set WIREGUARD_PORT to another"
        )),
    }
}

/// What the tunnel's listener serves: the same server, on the tunnel's port.
struct TunnelServer {
    engine: Arc<Engine>,
    config: ServerConfig,
    admin: Option<axum::Router>,
    port: u16,
    /// The data folder, when the config is one OmniMem Cloud offers: it may
    /// not be there yet, may change and may go, and none of that is a fault.
    offered: Option<PathBuf>,
}

/// Why a tunnel that was up stopped being served.
enum Stopped {
    /// Something went wrong, and it is tried again after a wait.
    Problem(String),
    /// Its config changed or went: start over with what is there now.
    Changed,
}

/// What a config file is now, to tell when it has become something else.
fn fingerprint(conf: &Path) -> Option<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(conf).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// How long after a failure the tunnel is tried again, at first and at most.
const TUNNEL_RETRY: (Duration, Duration) = (Duration::from_secs(5), Duration::from_mins(5));
/// How often a tunnel that is up is looked at.
const TUNNEL_CHECK: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(15)
};

/// Keep the WireGuard tunnel in `conf` up and OmniMem listening on its
/// address until shutdown, saying how it is doing in `report` for the panel.
/// Nothing here stops the services: a config that won't load, a server that
/// isn't there yet or an interface someone took away is logged, shown and
/// tried again, less often each time, while OmniMem goes on answering where
/// it always did.
async fn keep_tunnel(
    server: TunnelServer,
    conf: PathBuf,
    runner: Arc<dyn omnimem_wireguard::Runner>,
    report: omnimem_settings::TunnelStatusCell,
    shutdown: CancellationToken,
) {
    let say = |r: omnimem_wireguard::Report| {
        *report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(r);
    };
    let mut wait = TUNNEL_RETRY.0;
    while !shutdown.is_cancelled() {
        let seen = fingerprint(&conf);
        if server.offered.is_some() && seen.is_none() {
            // Nothing offered: nothing to say, and nothing wrong.
            *report
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            wait = TUNNEL_RETRY.0;
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(TUNNEL_CHECK) => {}
            }
            continue;
        }
        let up = {
            let (conf, runner) = (conf.clone(), runner.clone());
            tokio::task::spawn_blocking(move || omnimem_wireguard::Tunnel::start(&conf, runner))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        };
        let problem = match up {
            Ok(tunnel) => {
                let ran = std::time::Instant::now();
                let stopped =
                    serve_on_tunnel(&server, tunnel, (&conf, seen), &say, &shutdown).await;
                // One that stayed up a while starts the waits over.
                if ran.elapsed() > TUNNEL_RETRY.1 {
                    wait = TUNNEL_RETRY.0;
                }
                match stopped {
                    Stopped::Problem(problem) => problem,
                    Stopped::Changed => {
                        info!("the WireGuard tunnel's config changed");
                        wait = TUNNEL_RETRY.0;
                        continue;
                    }
                }
            }
            Err(problem) => problem,
        };
        if shutdown.is_cancelled() {
            return;
        }
        tracing::warn!(
            error = %problem,
            retry_in_seconds = wait.as_secs(),
            "the WireGuard tunnel is down"
        );
        let iface = conf
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        say(omnimem_wireguard::Report {
            interface: iface,
            listening: None,
            status: None,
            error: Some(problem),
        });
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(TUNNEL_RETRY.1);
    }
}

/// Listen on a tunnel's address until shutdown or until the tunnel goes,
/// and say why it stopped. The interface is taken away on the way out.
async fn serve_on_tunnel(
    server: &TunnelServer,
    tunnel: omnimem_wireguard::Tunnel,
    (conf, seen): (&Path, Option<(u64, std::time::SystemTime)>),
    say: &(dyn Fn(omnimem_wireguard::Report) + Sync),
    shutdown: &CancellationToken,
) -> Stopped {
    let addr = SocketAddr::new(tunnel.address(), server.port);
    let iface = tunnel.iface().to_owned();
    let tunnel = Arc::new(tunnel);
    let stop = shutdown.child_token();
    let stopped = match TcpListener::bind(addr).await {
        Err(e) => Stopped::Problem(format!("could not listen on {addr}: {e}")),
        Ok(listener) => {
            let addr = listener.local_addr().unwrap_or(addr);
            info!(interface = %iface, address = %addr, "the WireGuard tunnel is up");
            // The proxy at the far end may ask for this address by number.
            let mut config = server.config.clone();
            config.extra_hosts.push(addr.ip().to_string());
            // And by the public name OmniMem Cloud gave it.
            if let Some(now) = server
                .offered
                .as_deref()
                .and_then(crate::cloud_tunnel::applied)
            {
                config.public_urls.push(now.public_url);
            }
            let serving = omnimem_mcp::serve_also(
                server.engine.clone(),
                &config,
                listener,
                stop.clone(),
                server.admin.clone(),
            );
            tokio::pin!(serving);
            let mut checks = tokio::time::interval(TUNNEL_CHECK);
            loop {
                tokio::select! {
                    served = &mut serving => break Stopped::Problem(match served {
                        Ok(()) => "stopped".to_owned(),
                        Err(e) => e.to_string(),
                    }),
                    _ = checks.tick() => {
                        if fingerprint(conf) != seen {
                            break Stopped::Changed;
                        }
                        let asked = tunnel.clone();
                        let status = tokio::task::spawn_blocking(move || asked.status())
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                        match status {
                            Ok(status) => say(omnimem_wireguard::Report {
                                interface: iface.clone(),
                                listening: Some(addr.to_string()),
                                status: Some(status),
                                error: None,
                            }),
                            // The interface has gone: start again.
                            Err(problem) => break Stopped::Problem(problem),
                        }
                    }
                }
            }
        }
    };
    stop.cancel();
    // `ip link del`, which blocks; and the status check may hold the other
    // reference for a moment yet.
    let _ = tokio::task::spawn_blocking(move || drop(tunnel)).await;
    stopped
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
