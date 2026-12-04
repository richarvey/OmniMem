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
    let rss = Ingester::new(
        engine.clone(),
        RssConfig::from_env(data_dir(db).join("feeds.yml")),
    )
    .map_err(|e| anyhow!("starting the RSS ingester: {e}"))?;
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
mod tests {
    use super::*;

    #[tokio::test]
    async fn kv_expiry_repeats_on_an_idle_service_without_briefings() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let stop = CancellationToken::new();
        let task = tokio::spawn(purge_expired_kv(
            store.clone(),
            stop.clone(),
            Duration::from_millis(10),
        ));
        for round in 0..2 {
            // DEL counts a physically present key, even if it has expired.
            // Use a different probe on each attempt, so deleting the probe
            // ourselves cannot satisfy the assertion on the next attempt.
            let probes: Vec<_> = (0..100)
                .map(|i| format!("log:recall:{round}:{i}"))
                .collect();
            for key in &probes {
                store.string_set(key, "", Some(Duration::ZERO)).unwrap();
            }
            let mut purged = false;
            for key in &probes {
                if !store.kv_delete(key).unwrap() {
                    purged = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(purged, "sweep {round} did not reclaim the expired rows");
        }
        stop.cancel();
        task.await.unwrap();
    }

    #[test]
    fn the_enrichment_worker_waits_its_turn_and_takes_over() {
        let dir = std::env::temp_dir().join(format!("omnimem-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = Arc::new(Engine::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(NoModel),
            EngineConfig::default(),
        ));
        // A job the worker drops as soon as it is the worker: not an object.
        engine
            .store()
            .enqueue_enrichment(&serde_json::Value::Null)
            .unwrap();
        let pending = || engine.store().enrichment_pending().unwrap();

        // Another OmniMem's worker has this folder.
        let other = crate::instance::worker_lock(&dir).unwrap().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = start_enrichment_worker(&engine, &dir.join("omnimem.db"), &stop).unwrap();
        std::thread::sleep(WORKER_TURN * 4);
        assert_eq!(
            pending(),
            1,
            "the queue is the other worker's while it runs"
        );

        // It ends, and this one takes its place without being told.
        drop(other);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while pending() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(pending(), 0, "the queue was left to nobody");
        assert!(
            crate::instance::worker_lock(&dir).unwrap().is_none(),
            "and it holds the place while it works"
        );

        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        assert!(crate::instance::worker_lock(&dir).unwrap().is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn local_urls_reach_wildcard_binds_through_loopback() {
        assert_eq!(
            local_mcp_url("0.0.0.0:8765".parse().unwrap(), false),
            "http://127.0.0.1:8765/mcp"
        );
        assert_eq!(
            local_mcp_url("127.0.0.1:9000".parse().unwrap(), false),
            "http://127.0.0.1:9000/mcp"
        );
        assert_eq!(
            local_mcp_url("[::1]:8765".parse().unwrap(), false),
            "http://[::1]:8765/mcp"
        );
        assert_eq!(
            local_mcp_url("[::]:8765".parse().unwrap(), false),
            "http://127.0.0.1:8765/mcp"
        );
    }

    #[test]
    fn a_local_url_is_https_where_the_server_answers_https() {
        assert_eq!(
            local_mcp_url("0.0.0.0:8765".parse().unwrap(), true),
            "https://127.0.0.1:8765/mcp"
        );
        assert_eq!(
            local_mcp_url("127.0.0.1:8765".parse().unwrap(), false),
            "http://127.0.0.1:8765/mcp"
        );
    }

    #[tokio::test]
    async fn headless_serving_never_counts_memories() {
        let serving = async {
            tokio::task::yield_now().await;
            Ok(())
        };
        let count: Counter = Arc::new(|| panic!("headless server requested a tray count"));
        serve_and_recount(serving, count, Duration::from_millis(1), "", None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_memory_count_is_reported_again_when_it_moves_and_only_then() {
        use std::sync::atomic::AtomicUsize;

        let url = "http://127.0.0.1:8765/mcp";
        let running = |memories| ServiceState::Running {
            mcp_url: url.to_owned(),
            memories,
        };
        let memories = Arc::new(AtomicUsize::new(3));
        let count: Counter = {
            let memories = memories.clone();
            Arc::new(move || memories.load(Ordering::SeqCst))
        };
        let reports = std::sync::Mutex::new(Vec::new());
        let report = |state: ServiceState| reports.lock().unwrap().push(state);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serving = async {
            let _ = stopped.await;
            Ok(())
        };
        // A few recounts with nothing new, then an import lands.
        let import = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            memories.store(6360, Ordering::SeqCst);
            for _ in 0..500 {
                if reports.lock().unwrap().len() > 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let _ = stop.send(());
        };
        let (served, ()) = tokio::join!(
            serve_and_recount(serving, count, Duration::from_millis(5), url, Some(&report)),
            import
        );
        served.unwrap();
        assert_eq!(*reports.lock().unwrap(), [running(3), running(6360)]);
    }

    #[test]
    fn data_dir_is_the_database_folder() {
        assert_eq!(
            data_dir(Path::new("/var/lib/omnimem/omnimem.db")),
            PathBuf::from("/var/lib/omnimem")
        );
        assert_eq!(data_dir(Path::new("omnimem.db")), PathBuf::from("."));
    }

    #[test]
    fn a_tunnel_nothing_authenticates_is_refused_before_anything_opens() {
        let _env = crate::TestEnv::set(&[
            (
                "WIREGUARD_CONFIG_FILE",
                Some("/no/such/omnimem.conf".as_ref()),
            ),
            ("MCP_HOST", None),
            ("MCP_AUTH_TOKEN", None),
            ("OAUTH_ENABLED", None),
            ("MCP_TLS_CERT", None),
            ("MCP_TLS_KEY", None),
            ("MCP_ACME_DOMAIN", None),
        ]);
        let result = run_services(
            Path::new("/nonexistent/omnimem.db"),
            CancellationToken::new(),
            false,
            None,
            None,
            &|_| {},
        );
        let problem = format!("{:#}", result.unwrap_err());
        assert!(
            problem.contains("WIREGUARD_CONFIG_FILE is set but no authentication"),
            "{problem}"
        );
    }

    #[test]
    fn the_tunnel_gets_a_port_it_can_have_beside_the_main_listener() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        // On one address, the tunnel's address can share the port.
        assert_eq!(tunnel_port(at("127.0.0.1:8765"), None), Ok(8765));
        assert_eq!(tunnel_port(at("127.0.0.1:9000"), Some("  ")), Ok(9000));
        // On every address the main listener holds its port there too: an
        // instance serving HTTPS on 443 answers the tunnel on 8765.
        assert_eq!(tunnel_port(at("0.0.0.0:443"), None), Ok(8765));
        assert_eq!(tunnel_port(at("[::]:443"), None), Ok(8765));
        // Every address on 8765 leaves nothing to choose: say what to set.
        let both = tunnel_port(at("0.0.0.0:8765"), None).unwrap_err();
        assert!(both.contains("set WIREGUARD_PORT"), "{both}");
        // Chosen, it is used, unless it is the very port already held.
        assert_eq!(tunnel_port(at("0.0.0.0:8765"), Some("8766")), Ok(8766));
        assert_eq!(tunnel_port(at("127.0.0.1:8765"), Some("9100")), Ok(9100));
        let same = tunnel_port(at("0.0.0.0:443"), Some("443")).unwrap_err();
        assert!(same.contains("already listens"), "{same}");
        for bad in ["0", "http", "70000"] {
            let not = tunnel_port(at("0.0.0.0:443"), Some(bad)).unwrap_err();
            assert!(not.contains("isn't a port number"), "{bad}: {not}");
        }
    }

    #[test]
    fn a_tunnel_of_ones_own_that_cant_have_a_port_stops_the_start() {
        let _env = crate::TestEnv::set(&[
            (
                "WIREGUARD_CONFIG_FILE",
                Some("/no/such/omnimem.conf".as_ref()),
            ),
            ("MCP_HOST", Some("0.0.0.0".as_ref())),
            ("MCP_PORT", Some("8765".as_ref())),
            ("WIREGUARD_PORT", None),
            ("MCP_AUTH_TOKEN", Some("a-token-for-the-test-only".as_ref())),
            ("OAUTH_ENABLED", None),
            ("MCP_TLS_CERT", None),
            ("MCP_TLS_KEY", None),
            ("MCP_ACME_DOMAIN", None),
        ]);
        // Refused once, before anything opens, rather than retried for ever.
        let result = run_services(
            Path::new("/nonexistent/omnimem.db"),
            CancellationToken::new(),
            false,
            None,
            None,
            &|_| {},
        );
        let problem = format!("{:#}", result.unwrap_err());
        assert!(
            problem.contains("refusing to start: OmniMem listens on every address"),
            "{problem}"
        );
    }

    /// `ip` and `wg` as a machine with WireGuard answers them, or one where
    /// the interface can't be made.
    struct Commands {
        seen: std::sync::Mutex<Vec<String>>,
        works: bool,
    }

    impl omnimem_wireguard::Runner for Commands {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _input: Option<&str>,
        ) -> Result<omnimem_wireguard::CmdOutput, String> {
            self.seen
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            Ok(omnimem_wireguard::CmdOutput {
                ok: self.works,
                stdout: "private\tpublic\t51820\toff\npeer\t(none)\t192.0.2.1:51820\t10.66.66.0/24\t0\t0\t0\t25\n".into(),
                stderr: "Operation not permitted".into(),
            })
        }
    }

    struct NoModel;

    impl omnimem_core::TextEmbedder for NoModel {
        fn dimension(&self) -> usize {
            omnimem_core::VECTOR_DIM
        }
        fn embed_texts(
            &self,
            texts: &[&str],
        ) -> Result<Vec<Vec<f32>>, omnimem_core::EmbeddingError> {
            Ok(texts
                .iter()
                .map(|_| vec![0.0; omnimem_core::VECTOR_DIM])
                .collect())
        }
    }

    /// A config whose tunnel address is this machine's own, so the listener
    /// the tunnel gets can be bound and asked without a tunnel.
    fn tunnel_conf(name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("omnimem-tunnel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("omnimem.conf");
        // Base64 of made-up bytes, never real keys.
        std::fs::write(
            &conf,
            "[Interface]\nPrivateKey = MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=\nAddress = 127.0.0.1/32\n\
             [Peer]\nPublicKey = ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=\n\
             Endpoint = 192.0.2.1:51820\nAllowedIPs = 10.66.66.0/24\n",
        )
        .unwrap();
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();
        conf
    }

    fn tunnel_server() -> TunnelServer {
        let store = Arc::new(Store::open_in_memory().unwrap());
        TunnelServer {
            engine: Arc::new(Engine::new(
                store,
                Arc::new(NoModel),
                EngineConfig::default(),
            )),
            config: ServerConfig {
                auth_token: Some("made-up-for-the-test".into()),
                ..ServerConfig::default()
            },
            admin: None,
            port: 0,
            offered: None,
        }
    }

    async fn reported(
        report: &omnimem_settings::TunnelStatusCell,
        wanted: impl Fn(&omnimem_wireguard::Report) -> bool,
    ) -> omnimem_wireguard::Report {
        for _ in 0..500 {
            if let Some(r) = report.lock().unwrap().clone().filter(|r| wanted(r)) {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never reported: {:?}", report.lock().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn omnimem_answers_on_the_tunnels_address_and_takes_the_interface_away_after() {
        let conf = tunnel_conf("up");
        let runner = Arc::new(Commands {
            seen: Default::default(),
            works: true,
        });
        let report = omnimem_settings::TunnelStatusCell::default();
        let shutdown = CancellationToken::new();
        let kept = tokio::spawn(keep_tunnel(
            tunnel_server(),
            conf.clone(),
            runner.clone(),
            report.clone(),
            shutdown.clone(),
        ));
        let up = reported(&report, |r| r.listening.is_some()).await;
        assert_eq!((up.interface.as_str(), &up.error), ("omnimem", &None));
        assert_eq!(up.status.unwrap().peers[0].endpoint, "192.0.2.1:51820");

        let base = format!("http://{}", up.listening.unwrap());
        let client = reqwest::Client::new();
        let health = client.get(format!("{base}/healthz")).send().await.unwrap();
        assert_eq!(health.status(), 200);
        // The same guards as the main listener: no token, no MCP.
        let mcp = client.post(format!("{base}/mcp")).send().await.unwrap();
        assert_eq!(mcp.status(), 401);

        shutdown.cancel();
        kept.await.unwrap();
        let seen = runner.seen.lock().unwrap().clone();
        assert_eq!(seen[0], "ip link add dev omnimem type wireguard");
        assert_eq!(seen.last().unwrap(), "ip link del dev omnimem", "{seen:?}");
        let _ = std::fs::remove_dir_all(conf.parent().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_offered_tunnel_comes_up_when_its_config_appears_and_goes_with_it() {
        let made = tunnel_conf("offered");
        let data = made.parent().unwrap().to_path_buf();
        let conf = crate::cloud_tunnel::conf_path(&data);
        std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
        let runner = Arc::new(Commands {
            seen: Default::default(),
            works: true,
        });
        let report = omnimem_settings::TunnelStatusCell::default();
        let shutdown = CancellationToken::new();
        let kept = tokio::spawn(keep_tunnel(
            TunnelServer {
                offered: Some(data.clone()),
                ..tunnel_server()
            },
            conf.clone(),
            runner.clone(),
            report.clone(),
            shutdown.clone(),
        ));
        // Nothing offered: nothing run, and nothing said to be wrong.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(runner.seen.lock().unwrap().is_empty());
        assert!(report.lock().unwrap().is_none());

        // Offered, with a public name: the tunnel answers by that name.
        std::fs::write(
            data.join("cloud/tunnel.json"),
            r#"{"serial":1,"public_url":"https://brave-otter.tunnel.omnimem.cloud"}"#,
        )
        .unwrap();
        std::fs::rename(&made, &conf).unwrap();
        let up = reported(&report, |r| r.listening.is_some()).await;
        let ask = |host: &'static str| {
            reqwest::Client::new()
                .post(format!("http://{}/mcp", up.listening.as_ref().unwrap()))
                .header("Host", host)
                .send()
        };
        // Past the Host guard to the token check; any other name isn't.
        assert_eq!(
            ask("brave-otter.tunnel.omnimem.cloud")
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(ask("somebody-else.example").await.unwrap().status(), 421);

        // Withdrawn: the interface goes, and that is not a fault either.
        std::fs::remove_file(&conf).unwrap();
        for _ in 0..3000 {
            if report.lock().unwrap().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(report.lock().unwrap().is_none(), "the tunnel was left up");
        assert_eq!(
            runner.seen.lock().unwrap().last().unwrap(),
            "ip link del dev omnimem"
        );
        shutdown.cancel();
        kept.await.unwrap();
        let _ = std::fs::remove_dir_all(&data);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tunnel_that_wont_come_up_is_reported_and_stops_nothing() {
        let conf = tunnel_conf("down");
        let runner = Arc::new(Commands {
            seen: Default::default(),
            works: false,
        });
        let report = omnimem_settings::TunnelStatusCell::default();
        let shutdown = CancellationToken::new();
        let kept = tokio::spawn(keep_tunnel(
            tunnel_server(),
            conf.clone(),
            runner,
            report.clone(),
            shutdown.clone(),
        ));
        let down = reported(&report, |r| r.error.is_some()).await;
        assert_eq!(down.listening, None);
        let problem = down.error.unwrap();
        assert!(problem.contains("ip link add dev omnimem"), "{problem}");
        assert!(problem.contains("Operation not permitted"), "{problem}");
        // Waiting to try again, and ending at once when told to.
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), kept)
            .await
            .unwrap()
            .unwrap();
        let _ = std::fs::remove_dir_all(conf.parent().unwrap());
    }

    #[test]
    fn a_public_bind_without_a_token_fails_before_anything_opens() {
        let _env = crate::test_env_lock();
        // SAFETY: this test holds the lock for the whole run, and puts each
        // variable back as it found it.
        let saved_host = std::env::var_os("MCP_HOST");
        let saved_token = std::env::var_os("MCP_AUTH_TOKEN");
        unsafe {
            std::env::set_var("MCP_HOST", "0.0.0.0");
            std::env::remove_var("MCP_AUTH_TOKEN");
        }
        let states = std::sync::Mutex::new(Vec::new());
        let result = run_services(
            Path::new("/nonexistent/omnimem.db"),
            CancellationToken::new(),
            false,
            None,
            Some(&|s| states.lock().unwrap().push(s)),
            &|_| {},
        );
        // SAFETY: this test held the lock throughout.
        unsafe {
            match &saved_host {
                Some(value) => std::env::set_var("MCP_HOST", value),
                None => std::env::remove_var("MCP_HOST"),
            }
            match &saved_token {
                Some(value) => std::env::set_var("MCP_AUTH_TOKEN", value),
                None => std::env::remove_var("MCP_AUTH_TOKEN"),
            }
        }
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("no authentication is configured")
        );
        let states = states.into_inner().unwrap();
        assert_eq!(states[0], ServiceState::Starting);
        assert!(matches!(&states[1], ServiceState::Failed(m) if m.contains("MCP_HOST=0.0.0.0")));
    }

    #[test]
    fn the_default_data_folder_is_the_platforms_own_for_omnimem() {
        let dir = default_data_dir().expect("a home folder to keep data in");
        assert!(dir.is_absolute(), "{}", dir.display());
        let name = if cfg!(target_os = "macos") {
            "com.squarecows.OmniMem"
        } else if cfg!(windows) {
            "data"
        } else {
            "omnimem"
        };
        assert_eq!(dir.file_name().unwrap(), name, "{}", dir.display());
    }

    /// Whether starting the services here would need nothing from the
    /// network: the pinned default model is in the Hugging Face cache, where
    /// the embedder looks for it, and nothing in the environment names
    /// another model or a reading list of somebody's own. The test below
    /// must never fetch the model, so it looks before it loads.
    fn services_can_start_offline() -> bool {
        use omnimem_embed::{DEFAULT_MODEL, DEFAULT_MODEL_REVISION, DEFAULT_ONNX_FILE};

        // A test has no settings overlay, so the environment is all there is.
        let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        if EmbedConfig::from_env() != EmbedConfig::default() || set("FEEDS_CONFIG_PATH").is_some() {
            return false;
        }
        let hub = set("HF_HUB_CACHE")
            .map(PathBuf::from)
            .or_else(|| set("HF_HOME").map(|home| PathBuf::from(home).join("hub")))
            .or_else(|| {
                set("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".cache")))
                    .map(|cache| cache.join("huggingface").join("hub"))
            });
        hub.is_some_and(|hub| {
            let snapshot = hub
                .join(format!("models--sentence-transformers--{DEFAULT_MODEL}"))
                .join("snapshots")
                .join(DEFAULT_MODEL_REVISION);
            snapshot.join(DEFAULT_ONNX_FILE).is_file() && snapshot.join("tokenizer.json").is_file()
        })
    }

    /// One full run of the services in a fresh folder under the temp dir:
    /// they report `Starting`, then `Running` with the address they bound and
    /// the memory count, and stop cleanly when the token is cancelled.
    /// Returns what was reported, the base URL (without `/mcp`) and the
    /// engine they opened.
    fn services_round(
        tag: &str,
        panel: Option<Panel>,
        watch_signals: bool,
        expected_admin: reqwest::StatusCode,
    ) -> (Vec<ServiceState>, String, Arc<Engine>) {
        use std::sync::mpsc;

        let dir =
            std::env::temp_dir().join(format!("omnimem-services-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("feeds.yml"), "feeds: []\n").unwrap();
        // In a folder that isn't there yet: opening the engine makes it.
        let db = dir.join("data").join("omnimem.db");

        let shutdown = CancellationToken::new();
        let (states, reported) = mpsc::channel();
        let (engines, opened) = mpsc::channel();
        let services = std::thread::spawn({
            let (db, shutdown) = (db.clone(), shutdown.clone());
            move || {
                // Loopback and any free port: never the one a real OmniMem has.
                let config = || ServerConfig {
                    port: 0,
                    ..ServerConfig::default()
                };
                run_services_with(
                    config,
                    &db,
                    shutdown,
                    watch_signals,
                    panel,
                    Some(&|state| {
                        let _ = states.send(state);
                    }),
                    &|engine| {
                        let _ = engines.send(engine.clone());
                    },
                )
            }
        });
        let next = |within: u64| reported.recv_timeout(Duration::from_secs(within));

        assert_eq!(next(10), Ok(ServiceState::Starting));
        // Loading the model is what takes the time.
        let (mcp_url, memories) = match next(300) {
            Ok(ServiceState::Running { mcp_url, memories }) => (mcp_url, memories),
            other => panic!("the services did not start: {other:?}"),
        };
        let engine = opened
            .try_recv()
            .expect("the engine is handed over before the services run");
        assert_eq!(memories, engine.store().total_records().unwrap());
        assert!(db.is_file(), "the store is where it was asked for");

        let base = mcp_url
            .strip_suffix("/mcp")
            .expect("the address is the MCP endpoint")
            .to_owned();
        // The services answer while they run; probe them before the shutdown.
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let get = |path: &str| client.get(format!("{base}{path}")).send().unwrap();
        let health = get("/healthz");
        assert_eq!(health.status(), 200, "{base}");
        assert_eq!(health.text().unwrap(), r#"{"status": "ok"}"#);
        assert_eq!(get("/metrics").status(), 404);
        let admin = get("/admin");
        assert_eq!(
            admin.status(),
            expected_admin,
            "/admin while the services run"
        );
        shutdown.cancel();
        assert_eq!(next(60), Ok(ServiceState::Stopped));
        services.join().unwrap().unwrap();
        assert!(reported.try_recv().is_err(), "nothing after Stopped");
        let _ = std::fs::remove_dir_all(&dir);
        (
            vec![
                ServiceState::Starting,
                ServiceState::Running { mcp_url, memories },
                ServiceState::Stopped,
            ],
            base,
            engine,
        )
    }

    #[test]
    fn the_services_answer_on_their_port_until_they_are_told_to_stop() {
        // The services read their settings from the environment, which
        // other tests set.
        let _env = crate::test_env_lock();
        if !services_can_start_offline() {
            eprintln!("skipping: the embedding model is not in the Hugging Face cache");
            return;
        }
        // SAFETY: this test holds the lock for the whole run, and puts the
        // variable back as it found it.
        let saved_admin = std::env::var_os("ADMIN_PANEL");
        // Three rounds: with the panel served (it redirects to its sign-in),
        // with ADMIN_PANEL=false (404, and the process signals watched), and
        // headless with no panel at all (also 404).
        let rounds = [
            (None, true, false, reqwest::StatusCode::SEE_OTHER),
            (Some("false"), true, true, reqwest::StatusCode::NOT_FOUND),
            (None, false, true, reqwest::StatusCode::NOT_FOUND),
        ];
        for (i, (admin_env, with_panel, watch_signals, expected_admin)) in
            rounds.into_iter().enumerate()
        {
            // SAFETY: this test holds the lock for the whole run.
            unsafe {
                match admin_env {
                    Some(value) => std::env::set_var("ADMIN_PANEL", value),
                    None => std::env::remove_var("ADMIN_PANEL"),
                }
            }
            let (states, base, engine) = services_round(
                &format!("round{i}"),
                with_panel.then(Panel::new),
                watch_signals,
                expected_admin,
            );
            assert_eq!(states[0], ServiceState::Starting);
            let ServiceState::Running { mcp_url, memories } = &states[1] else {
                panic!("the services did not start: {:?}", states[1])
            };
            assert_eq!(*mcp_url, format!("{base}/mcp"));
            assert_eq!(*memories, engine.store().total_records().unwrap());
            assert!(base.starts_with("http://127.0.0.1:"), "{base}");
            assert!(!base.ends_with(":0"), "{base}");
            assert_eq!(states[2], ServiceState::Stopped);
            assert_eq!(states.len(), 3, "{states:?}");
        }
        // SAFETY: this test held the lock throughout.
        unsafe {
            match &saved_admin {
                Some(value) => std::env::set_var("ADMIN_PANEL", value),
                None => std::env::remove_var("ADMIN_PANEL"),
            }
        }
    }

    #[test]
    fn half_made_settings_refuse_to_start_before_anything_opens() {
        // Each case fails config.validate(), so nothing is opened and no
        // model is needed: the refusal comes before the engine.
        type Case = (
            &'static [(&'static str, Option<&'static str>)],
            &'static str,
        );
        let cases: &[Case] = &[
            (
                &[
                    ("MCP_HOST", Some("0.0.0.0")),
                    ("MCP_AUTH_TOKEN", None),
                    ("OAUTH_ENABLED", None),
                    ("MCP_TLS_CERT", None),
                    ("MCP_TLS_KEY", None),
                    ("MCP_ACME_DOMAIN", None),
                ],
                "no authentication is configured",
            ),
            (
                &[
                    ("MCP_HOST", None),
                    ("OAUTH_ENABLED", Some("true")),
                    ("OAUTH_ADMIN_USER", None),
                    ("OAUTH_ADMIN_PASSWORD", None),
                    ("OAUTH_BASE_URL", None),
                ],
                "OAUTH_ADMIN_USER or OAUTH_ADMIN_PASSWORD is missing",
            ),
            (
                &[
                    ("MCP_HOST", None),
                    ("OAUTH_ENABLED", Some("true")),
                    ("OAUTH_ADMIN_USER", Some("admin")),
                    ("OAUTH_ADMIN_PASSWORD", Some("secret")),
                    ("OAUTH_BASE_URL", None),
                ],
                "OAUTH_BASE_URL is missing",
            ),
            (
                &[
                    ("MCP_TLS_CERT", Some("/nonexistent/cert.pem")),
                    ("MCP_TLS_KEY", None),
                    ("MCP_ACME_DOMAIN", None),
                ],
                "is set without MCP_TLS_KEY",
            ),
            (
                &[
                    ("MCP_TLS_CERT", None),
                    ("MCP_TLS_KEY", Some("/nonexistent/key.pem")),
                    ("MCP_ACME_DOMAIN", None),
                ],
                "is set without MCP_TLS_CERT",
            ),
            (
                &[
                    ("MCP_TLS_CERT", Some("/nonexistent/cert.pem")),
                    ("MCP_TLS_KEY", None),
                    ("MCP_ACME_DOMAIN", Some("mcp.example.com")),
                ],
                "is set as well as",
            ),
            (
                &[
                    ("MCP_ACME_DOMAIN", Some("*.example.com")),
                    ("MCP_TLS_CERT", None),
                    ("MCP_TLS_KEY", None),
                ],
                "wildcard",
            ),
            (
                &[
                    ("MCP_ACME_DOMAIN", Some("192.168.0.1")),
                    ("MCP_TLS_CERT", None),
                    ("MCP_TLS_KEY", None),
                ],
                "should be a DNS name",
            ),
            (
                &[
                    ("MCP_ACME_DOMAIN", Some("mcp.example.com")),
                    ("MCP_ACME_DIRECTORY", Some("http://not-https.example.com")),
                    ("MCP_TLS_CERT", None),
                    ("MCP_TLS_KEY", None),
                ],
                "should be an https:// directory URL",
            ),
        ];
        for &(vars, needle) in cases {
            let vars: Vec<(&str, Option<&std::ffi::OsStr>)> = vars
                .iter()
                .map(|(name, value)| (*name, value.map(std::ffi::OsStr::new)))
                .collect();
            let _env = crate::TestEnv::set(&vars);
            let states = std::sync::Mutex::new(Vec::new());
            let result = run_services(
                Path::new("/nonexistent/omnimem.db"),
                CancellationToken::new(),
                false,
                None,
                Some(&|state| states.lock().unwrap().push(state)),
                &|_| {},
            );
            let message = format!("{:#}", result.unwrap_err());
            assert!(message.contains(needle), "{needle} not in: {message}");
            let states = states.into_inner().unwrap();
            assert_eq!(states.len(), 2, "{states:?}");
            assert_eq!(states[0], ServiceState::Starting);
            assert!(
                matches!(&states[1], ServiceState::Failed(failed) if failed.contains(needle)),
                "{states:?}"
            );
        }
    }

    #[test]
    fn tls_settings_decide_the_scheme_and_where_a_fetched_certificate_is_kept() {
        use omnimem_mcp::TlsSetup;

        // A certificate OmniMem fetches itself is kept beside the database,
        // which is what serve_until_shutdown's keep_in asks for.
        let _env = crate::TestEnv::set(&[
            ("MCP_ACME_DOMAIN", Some("mcp.example.com".as_ref())),
            ("MCP_TLS_CERT", None),
            ("MCP_TLS_KEY", None),
        ]);
        let mut config = ServerConfig::from_env();
        let db = Path::new("/var/lib/omnimem/omnimem.db");
        config.tls.keep_in(data_dir(db).join("acme"));
        let TlsSetup::Acme(acme) = &config.tls else {
            panic!("MCP_ACME_DOMAIN should set ACME up: {:?}", config.tls)
        };
        assert_eq!(
            acme.folder.as_deref(),
            Some(Path::new("/var/lib/omnimem/acme"))
        );
        assert!(config.tls.is_on());
        assert_eq!(config.scheme(), "https");
        config.validate().unwrap();
        drop(_env);

        // A pair of files to serve answers HTTPS the same way, fetching nothing.
        let _env = crate::TestEnv::set(&[
            ("MCP_ACME_DOMAIN", None),
            ("MCP_TLS_CERT", Some("/nonexistent/cert.pem".as_ref())),
            ("MCP_TLS_KEY", Some("/nonexistent/key.pem".as_ref())),
        ]);
        let config = ServerConfig::from_env();
        assert!(matches!(config.tls, TlsSetup::On(_)));
        assert!(config.tls.is_on());
        assert_eq!(config.scheme(), "https");
        config.validate().unwrap();
        drop(_env);

        // Neither set: plain HTTP.
        let _env = crate::TestEnv::set(&[
            ("MCP_ACME_DOMAIN", None),
            ("MCP_TLS_CERT", None),
            ("MCP_TLS_KEY", None),
        ]);
        let config = ServerConfig::from_env();
        assert!(matches!(config.tls, TlsSetup::Off));
        assert!(!config.tls.is_on());
        assert_eq!(config.scheme(), "http");
        config.validate().unwrap();
    }

    #[test]
    fn a_claude_key_starts_the_llm_client_alongside_the_engine() {
        let _env = crate::TestEnv::set(&[("ANTHROPIC_API_KEY", Some("a-test-key".as_ref()))]);
        if !services_can_start_offline() {
            eprintln!("skipping: the embedding model is not in the Hugging Face cache");
            return;
        }
        let dir = std::env::temp_dir().join(format!("omnimem-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("omnimem.db");
        let engine = open_engine(&db).expect("the engine opens");
        assert!(db.is_file(), "the store is where it was asked for");
        assert!(
            engine.llm().is_some(),
            "ANTHROPIC_API_KEY starts the client"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_engine_opens_a_database_with_no_folder_of_its_own() {
        let _env = crate::TestEnv::set(&[("ANTHROPIC_API_KEY", None)]);
        if !services_can_start_offline() {
            eprintln!("skipping: the embedding model is not in the Hugging Face cache");
            return;
        }
        // An empty path is SQLite's own private temporary database: there is
        // no parent folder to make, and no file is left behind.
        let engine = open_engine(Path::new("")).expect("the engine opens");
        assert!(engine.store().total_records().is_ok());
    }

    #[test]
    fn a_reading_list_of_the_tests_own_means_the_services_would_not_start_offline() {
        let _env =
            crate::TestEnv::set(&[("FEEDS_CONFIG_PATH", Some("/nonexistent/feeds.yml".as_ref()))]);
        assert!(!services_can_start_offline());
    }
}
