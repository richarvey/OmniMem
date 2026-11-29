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
    // An outbound WireGuard tunnel (WIREGUARD_CONFIG_FILE) comes up before
    // anything binds or is checked: a tunnel that cannot come up is an
    // error, not a warning. With the tunnel up and no MCP_HOST of the
    // operator's own, OmniMem listens on the tunnel's address, so the proxy
    // in front can reach it down the tunnel and the LAN does not get a
    // listener; validate() sees that address and asks for a token as usual.
    let tunnel = match omnimem_wireguard::config_file_from_env() {
        Some(path) => {
            let tunnel = omnimem_wireguard::Tunnel::start(
                &path,
                omnimem_wireguard::handshake_timeout_from_env(),
                &omnimem_wireguard::RealRunner,
            )
            .map_err(|e| {
                anyhow!(
                    "the WireGuard tunnel from {} could not come up: {e}",
                    path.display()
                )
            })?;
            if omnimem_core::env::var("MCP_HOST").is_none()
                && (config.host == "127.0.0.1" || config.host == "::1")
            {
                info!(
                    "WIREGUARD_CONFIG_FILE set and no MCP_HOST: listening on the tunnel address {}",
                    tunnel.address()
                );
                config.host = tunnel.address().to_string();
            }
            info!(
                "the WireGuard tunnel is up on {} ({}), reachable at {}",
                tunnel.iface(),
                path.display(),
                tunnel.address()
            );
            Some(tunnel)
        }
        None => None,
    };
    config.validate()?;
    // The panel shows the tunnel's status while the services run.
    if let (Some(t), Some(panel)) = (&tunnel, &panel) {
        panel.set_data_dir(data_dir(db));
        let status = panel.tunnel_status();
        let iface = t.iface().to_owned();
        let shutdown = shutdown.clone();
        std::thread::Builder::new()
            .name("wireguard-status".into())
            .spawn(move || {
                while !shutdown.is_cancelled() {
                    if let Ok(s) = omnimem_wireguard::status(&iface, &omnimem_wireguard::RealRunner)
                    {
                        *status.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
                    }
                    std::thread::sleep(Duration::from_secs(10));
                }
            })?;
    }
    let engine = Arc::new(open_engine(db)?);
    let admin = match panel {
        Some(panel) if admin_panel_enabled() => {
            panel.set_engine(engine.clone());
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
    let worker = {
        let (engine, stop) = (engine.clone(), stop.clone());
        std::thread::Builder::new()
            .name("enrichment-worker".into())
            .spawn(move || engine.run_enrichment_worker(&stop))
            .context("starting the enrichment worker")?
    };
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
        let mcp_url = local_mcp_url(listener.local_addr()?, config.tls.is_on());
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
    fn a_tunnel_that_cannot_come_up_fails_before_anything_opens() {
        let _env = crate::test_env_lock();
        // SAFETY: this test holds the lock for the whole run, and puts the
        // variable back as it found it.
        let saved = std::env::var_os("WIREGUARD_CONFIG_FILE");
        unsafe {
            std::env::set_var("WIREGUARD_CONFIG_FILE", "/no/such/omnimem.conf");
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
            match &saved {
                Some(value) => std::env::set_var("WIREGUARD_CONFIG_FILE", value),
                None => std::env::remove_var("WIREGUARD_CONFIG_FILE"),
            }
        }
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("WireGuard tunnel"), "{err}");
        assert!(err.contains("/no/such/omnimem.conf"), "{err}");
        let states = states.into_inner().unwrap();
        assert_eq!(states.len(), 2, "{states:?}");
        assert_eq!(states[0], ServiceState::Starting);
        assert!(
            matches!(&states[1], ServiceState::Failed(f) if f.contains("WireGuard")),
            "{states:?}"
        );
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
