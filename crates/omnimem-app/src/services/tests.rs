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

const PUBLIC: &str = "brave-otter.tunnel.omnimem.cloud";

fn tunnel_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omnimem-tunnel-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cloud")).unwrap();
    dir
}

/// Put an offer in force as the asking thread would, without asking.
fn offer(data: &Path, serial: u64, token: &str) {
    use sha2::Digest;
    let digest: String = sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(
        data.join("cloud/cloudflared.json"),
        serde_json::json!({
            "serial": serial,
            "tunnel_id": "6ff42ae2-765d-4adf-8112-31c55c1551ef",
            "public_url": format!("https://{PUBLIC}"),
            "token_sha256": digest,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(data.join("cloud/cloudflared.token"), token).unwrap();
}

/// A stand-in `cloudflared` that says it connected and stays up, writing
/// its pid and arguments where the test can see them.
#[cfg(unix)]
fn fake_cloudflared(data: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = data.join("fake-cloudflared");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             echo \"$$\" >\"{pid}\"\nprintf '%s' \"$*\" >\"{args}\"\n\
             echo '{{\"level\":\"info\",\"message\":\"Registered tunnel connection\"}}' >&2\n\
             exec sleep 60\n",
            pid = data.join("fake.pid").display(),
            args = data.join("fake.args").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn tunnel_server(data: &Path) -> TunnelServer {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(Engine::new(
        store.clone(),
        Arc::new(NoModel),
        EngineConfig::default(),
    ));
    let panel = Panel::new();
    panel.set_engine(engine.clone());
    TunnelServer {
        engine,
        config: ServerConfig {
            auth_token: Some("made-up-for-the-test".into()),
            ..ServerConfig::default()
        },
        admin: Some(panel.admin_router(store, AccessConfig::default())),
        listener: std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        data_dir: data.to_path_buf(),
    }
}

async fn reported(
    report: &omnimem_settings::TunnelStatusCell,
    wanted: impl Fn(&Option<TunnelReport>) -> bool,
) -> Option<TunnelReport> {
    for _ in 0..500 {
        let now = report.lock().unwrap().clone();
        if wanted(&now) {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never reported: {:?}", report.lock().unwrap());
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_offered_tunnel_runs_cloudflared_answers_by_its_name_and_goes_with_it() {
    let data = tunnel_dir("offered");
    let program = fake_cloudflared(&data);
    let server = tunnel_server(&data);
    let port = server.listener.local_addr().unwrap().port();
    let report = omnimem_settings::TunnelStatusCell::default();
    let shutdown = CancellationToken::new();
    let finds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let find: Finder = {
        let finds = finds.clone();
        Arc::new(move |_: &Path| {
            finds.fetch_add(1, Ordering::Relaxed);
            Ok(crate::cloudflared::Found {
                program: program.clone(),
                source: crate::cloudflared::Source::Path,
            })
        })
    };
    let kept = tokio::spawn(keep_cloud_tunnel(
        server,
        find,
        report.clone(),
        shutdown.clone(),
    ));

    // Nothing offered: nothing run, nothing found, nothing said.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(finds.load(Ordering::Relaxed), 0);
    assert!(report.lock().unwrap().is_none());

    offer(&data, 1, "a-made-up-token");
    let up = reported(&report, |r| {
        r.as_ref()
            .is_some_and(|r| r.state == TunnelState::Connected)
    })
    .await
    .unwrap();
    assert_eq!(up.public_url, format!("https://{PUBLIC}"));
    assert!(up.cloudflared.unwrap().contains("fake-cloudflared"));
    let args = std::fs::read_to_string(data.join("fake.args")).unwrap();
    assert!(
        args.ends_with(&format!("run --url http://127.0.0.1:{port}")),
        "{args}"
    );
    assert!(!args.contains("a-made-up-token"), "{args}");

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let ask = |host: &'static str| {
        client
            .post(format!("{base}/mcp"))
            .header("Host", host)
            .send()
    };
    // Past the Host guard to the token check; any other name isn't.
    assert_eq!(ask(PUBLIC).await.unwrap().status(), 401);
    assert_eq!(ask("somebody-else.example").await.unwrap().status(), 421);
    // The panel through the tunnel: never this machine, though the peer is
    // loopback. HTTPS at Cloudflare's edge opens it; nothing said doesn't.
    let panel = |proto: Option<&'static str>| {
        let mut request = client
            .get(format!("{base}/admin/login"))
            .header("Host", PUBLIC)
            .header("cf-connecting-ip", "203.0.113.9");
        if let Some(proto) = proto {
            request = request.header("x-forwarded-proto", proto);
        }
        request.send()
    };
    assert_eq!(panel(None).await.unwrap().status(), 403);
    assert_eq!(panel(Some("http")).await.unwrap().status(), 403);
    assert_eq!(panel(Some("https")).await.unwrap().status(), 200);

    // A newer offer restarts cloudflared; withdrawn, it goes, and so does
    // the listener's answering, which is not a fault either.
    let first: u32 = std::fs::read_to_string(data.join("fake.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    offer(&data, 2, "another-made-up-token");
    for _ in 0..500 {
        if !alive(first) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive(first), "the old cloudflared was left running");
    reported(&report, |r| {
        r.as_ref()
            .is_some_and(|r| r.state == TunnelState::Connected)
    })
    .await;
    // The report can say Connected a moment before the new process has
    // written its pid, so wait for the file to name another one.
    let pid = || {
        std::fs::read_to_string(data.join("fake.pid"))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
    };
    let mut second = pid();
    for _ in 0..500 {
        if second.is_some_and(|now| now != first) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        second = pid();
    }
    let second = second.expect("the new cloudflared wrote its pid");
    assert_ne!(first, second, "cloudflared wasn't started again");

    std::fs::remove_file(data.join("cloud/cloudflared.token")).unwrap();
    reported(&report, Option::is_none).await;
    for _ in 0..500 {
        if !alive(second) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive(second), "cloudflared was left running");
    assert!(
        client
            .get(format!("{base}/healthz"))
            .timeout(Duration::from_millis(300))
            .send()
            .await
            .is_err()
    );

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), kept)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&data);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn shutting_down_stops_cloudflared() {
    let data = tunnel_dir("shutdown");
    let program = fake_cloudflared(&data);
    let report = omnimem_settings::TunnelStatusCell::default();
    let shutdown = CancellationToken::new();
    offer(&data, 1, "a-made-up-token");
    let find: Finder = Arc::new(move |_: &Path| {
        Ok(crate::cloudflared::Found {
            program: program.clone(),
            source: crate::cloudflared::Source::Setting,
        })
    });
    let kept = tokio::spawn(keep_cloud_tunnel(
        tunnel_server(&data),
        find,
        report.clone(),
        shutdown.clone(),
    ));
    reported(&report, |r| {
        r.as_ref()
            .is_some_and(|r| r.state == TunnelState::Connected)
    })
    .await;
    let pid: u32 = std::fs::read_to_string(data.join("fake.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), kept)
        .await
        .unwrap()
        .unwrap();
    assert!(!alive(pid), "cloudflared outlived OmniMem's services");
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cloudflared_that_cant_be_had_is_reported_and_stops_nothing() {
    let data = tunnel_dir("missing");
    offer(&data, 1, "a-made-up-token");
    let report = omnimem_settings::TunnelStatusCell::default();
    let shutdown = CancellationToken::new();
    let find: Finder =
        Arc::new(|_: &Path| Err(anyhow!("cloudflared has no release for plan9 on mips")));
    let kept = tokio::spawn(keep_cloud_tunnel(
        tunnel_server(&data),
        find,
        report.clone(),
        shutdown.clone(),
    ));
    let down = reported(&report, |r| {
        r.as_ref().is_some_and(|r| r.state == TunnelState::Error)
    })
    .await
    .unwrap();
    assert!(down.reason.unwrap().contains("plan9"));
    // Withdrawn while it waits to look again: it notices, and says nothing.
    std::fs::remove_file(data.join("cloud/cloudflared.token")).unwrap();
    reported(&report, Option::is_none).await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), kept)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&data);
}

/// OAuth's documents fetched through the tunnel name the tunnel's address,
/// beside the one `OAUTH_BASE_URL` gives, which the main listener keeps.
#[tokio::test(flavor = "multi_thread")]
async fn oauth_through_the_tunnel_names_the_tunnels_address() {
    let data = tunnel_dir("oauth");
    let mut server = tunnel_server(&data);
    server.config = ServerConfig {
        oauth: omnimem_mcp::OAuthSetup::On(omnimem_mcp::OAuthConfig::new(
            "https://mcp.example.com",
            "admin",
            "secret",
        )),
        ..ServerConfig::default()
    };
    let main = server.config.clone();
    let port = server.listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let serving = tokio::spawn({
        let stop = stop.clone();
        async move { serve_on_tunnel(&server, &format!("https://{PUBLIC}"), stop).await }
    });
    let client = reqwest::Client::new();
    let document = |path: &'static str, host: &'static str| {
        let client = client.clone();
        async move {
            for _ in 0..200 {
                if let Ok(answer) = client
                    .get(format!("http://127.0.0.1:{port}{path}"))
                    .header("Host", host)
                    .send()
                    .await
                {
                    return serde_json::from_str::<serde_json::Value>(
                        &answer.text().await.unwrap(),
                    )
                    .unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the tunnel's listener never answered");
        }
    };
    let server_metadata = document("/.well-known/oauth-authorization-server", PUBLIC).await;
    assert_eq!(server_metadata["issuer"], format!("https://{PUBLIC}/"));
    assert_eq!(
        server_metadata["token_endpoint"],
        format!("https://{PUBLIC}/token")
    );
    let resource = document("/.well-known/oauth-protected-resource/mcp", PUBLIC).await;
    assert_eq!(resource["resource"], format!("https://{PUBLIC}/mcp"));
    assert_eq!(
        document("/.well-known/oauth-authorization-server", "mcp.example.com").await["issuer"],
        "https://mcp.example.com/"
    );
    let omnimem_mcp::OAuthSetup::On(oauth) = &main.oauth else {
        panic!("OAuth went off");
    };
    assert_eq!(
        oauth.base_url, "https://mcp.example.com",
        "the main listener's is its own"
    );
    stop.cancel();
    serving.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&data);
}

/// OAuth switched on with no `OAUTH_BASE_URL` takes the address of the
/// tunnel in force as OmniMem starts, and is refused as before without one
/// or with the tunnel switched off here.
#[test]
fn oauth_without_a_base_url_takes_the_tunnels_address_when_one_is_in_force() {
    let missing = || ServerConfig {
        oauth: omnimem_mcp::OAuthSetup::NoBaseUrl(omnimem_mcp::OAuthConfig::new(
            "", "admin", "secret",
        )),
        ..ServerConfig::default()
    };
    let data = tunnel_dir("oauth-base");
    {
        let _env = crate::TestEnv::set(&[("CLOUD_TUNNEL", None)]);
        let refused = oauth_at_the_tunnel(missing(), &data);
        assert!(!refused.authenticated());
        assert!(
            refused
                .validate()
                .unwrap_err()
                .to_string()
                .contains("OAUTH_BASE_URL is missing")
        );

        offer(&data, 1, "a-made-up-token");
        let started = oauth_at_the_tunnel(missing(), &data);
        started.validate().unwrap();
        assert!(started.authenticated());
        assert_eq!(
            started.oauth,
            omnimem_mcp::OAuthSetup::On(omnimem_mcp::OAuthConfig::new(
                format!("https://{PUBLIC}"),
                "admin",
                "secret"
            ))
        );

        // An address that was set is never replaced.
        let set = ServerConfig {
            oauth: omnimem_mcp::OAuthSetup::On(omnimem_mcp::OAuthConfig::new(
                "https://mcp.example.com",
                "admin",
                "secret",
            )),
            ..ServerConfig::default()
        };
        assert_eq!(oauth_at_the_tunnel(set.clone(), &data), set);

        // Withdrawn, there is nothing in force to take.
        std::fs::remove_file(data.join("cloud/cloudflared.token")).unwrap();
        assert!(oauth_at_the_tunnel(missing(), &data).validate().is_err());
        offer(&data, 2, "another-made-up-token");
    }
    {
        let _env = crate::TestEnv::set(&[("CLOUD_TUNNEL", Some("false".as_ref()))]);
        assert!(oauth_at_the_tunnel(missing(), &data).validate().is_err());
    }
    let _ = std::fs::remove_dir_all(&data);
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
fn a_mistral_key_alone_starts_the_llm_client_for_mistral_models_only() {
    let _env = crate::TestEnv::set(&[
        ("ANTHROPIC_API_KEY", None),
        ("MISTRAL_API_KEY", Some("a-mistral-key".as_ref())),
    ]);
    if !services_can_start_offline() {
        eprintln!("skipping: the embedding model is not in the Hugging Face cache");
        return;
    }
    let dir = std::env::temp_dir().join(format!("omnimem-mistral-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = open_engine(&dir.join("omnimem.db")).expect("the engine opens");
    assert!(engine.llm().is_some(), "MISTRAL_API_KEY starts the client");
    assert!(engine.llm_for("mistral:mistral-small-latest").is_some());
    assert!(
        engine.llm_for("claude-haiku-5-5").is_none(),
        "with no Anthropic key the default models are off"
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
