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
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, omnimem_core::EmbeddingError> {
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
    let dir = std::env::temp_dir().join(format!("omnimem-tunnel-{name}-{}", std::process::id()));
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
    let _env = crate::TestEnv::set(&[
        ("MCP_HOST", Some("0.0.0.0".as_ref())),
        ("MCP_AUTH_TOKEN", None),
    ]);
    let states = std::sync::Mutex::new(Vec::new());
    let result = run_services(
        Path::new("/nonexistent/omnimem.db"),
        CancellationToken::new(),
        false,
        None,
        Some(&|s| states.lock().unwrap().push(s)),
        &|_| {},
    );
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

    let dir = std::env::temp_dir().join(format!("omnimem-services-{}-{tag}", std::process::id()));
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
    if !{
        let _env = crate::test_env_lock();
        services_can_start_offline()
    } {
        eprintln!("skipping: the embedding model is not in the Hugging Face cache");
        return;
    }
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
        // Each round holds the lock, and puts ADMIN_PANEL back after.
        let _env = crate::TestEnv::set(&[("ADMIN_PANEL", admin_env.map(AsRef::as_ref))]);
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
