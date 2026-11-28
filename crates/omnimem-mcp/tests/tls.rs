//! HTTPS from the binary itself: `MCP_TLS_CERT` and `MCP_TLS_KEY`. Each test
//! makes its own certificate, since a key committed here would be a key in
//! the repository.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{AcmeSetup, ServerConfig, ServerError, TlsFiles, TlsSetup, serve};
use omnimem_store::Store;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The name the certificates are for, pointed at the test's own port.
const NAME: &str = "omnimem.test";

struct Zeros;

impl TextEmbedder for Zeros {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|_| vec![0.0; VECTOR_DIM]).collect())
    }
}

fn engine() -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Zeros),
        EngineConfig::default(),
    ))
}

/// A folder for one test's files, removed when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("omnimem-tls-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn files(&self) -> TlsFiles {
        TlsFiles {
            reload_every: Duration::from_millis(50),
            ..TlsFiles::new(self.0.join("cert.pem"), self.0.join("key.pem"))
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A self-signed certificate for [`NAME`] and its key, both as PEM.
fn certificate() -> (String, String) {
    let made = rcgen::generate_simple_self_signed(vec![NAME.to_owned()]).unwrap();
    (made.cert.pem(), made.signing_key.serialize_pem())
}

/// Put a file in place whole, as certbot does: written beside, then renamed.
fn replace(path: &Path, text: &str) {
    let beside = path.with_extension("new");
    std::fs::write(&beside, text).unwrap();
    std::fs::rename(&beside, path).unwrap();
}

struct Server {
    addr: SocketAddr,
    shutdown: CancellationToken,
    served: JoinHandle<Result<(), ServerError>>,
}

async fn start(files: TlsFiles) -> Server {
    start_with(TlsSetup::On(files)).await
}

async fn start_with(tls: TlsSetup) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = ServerConfig {
        port: addr.port(),
        auth_token: Some("s3cret".into()),
        extra_hosts: vec![NAME.to_owned()],
        tls,
        ..ServerConfig::default()
    };
    let shutdown = CancellationToken::new();
    let served = tokio::spawn(serve(engine(), config, Some(listener), shutdown.clone()));
    Server {
        addr,
        shutdown,
        served,
    }
}

/// A client that trusts `cert` and nothing else, with a connection of its
/// own, so each one sees the certificate being served when it is made.
fn client(server: &Server, cert: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(cert.as_bytes()).unwrap()])
        .resolve(NAME, server.addr)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn healthy(server: &Server, cert: &str) -> bool {
    let url = format!("https://{NAME}:{}/healthz", server.addr.port());
    match client(server, cert).get(url).send().await {
        Ok(response) => response.status() == 200,
        Err(_) => false,
    }
}

#[tokio::test]
async fn the_port_answers_https_and_only_https() {
    let folder = Folder::new("serves");
    let (cert, key) = certificate();
    let files = folder.files();
    std::fs::write(&files.cert, &cert).unwrap();
    std::fs::write(&files.key, &key).unwrap();
    let server = start(files).await;
    let port = server.addr.port();

    assert!(healthy(&server, &cert).await, "/healthz over HTTPS");

    let https = client(&server, &cert);
    let mcp = format!("https://{NAME}:{port}/mcp");
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}).to_string();
    let without = https
        .post(&mcp)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(initialize.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(without.status(), 401, "the token is still asked for");
    let with = https
        .post(&mcp)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", "Bearer s3cret")
        // A browser on this machine now has an https origin.
        .header("origin", format!("https://localhost:{port}"))
        .body(initialize)
        .send()
        .await
        .unwrap();
    assert_eq!(with.status(), 200);
    assert!(with.text().await.unwrap().contains("serverInfo"));

    let plain = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    assert!(
        plain.is_err(),
        "plain HTTP must get nothing from an HTTPS port: {plain:?}"
    );

    let (other, _) = certificate();
    assert!(
        !healthy(&server, &other).await,
        "a client that trusts another certificate is not talking to us"
    );

    // Stops promptly, with that client's connection still open.
    server.shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server.served)
        .await
        .expect("the server stops when asked");
    assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
    drop(https);
}

#[tokio::test]
async fn a_renewed_certificate_is_served_without_a_restart() {
    let folder = Folder::new("renews");
    let (old_cert, old_key) = certificate();
    let files = folder.files();
    std::fs::write(&files.cert, &old_cert).unwrap();
    std::fs::write(&files.key, &old_key).unwrap();
    let server = start(files.clone()).await;
    assert!(healthy(&server, &old_cert).await);

    // Half way through a renewal the certificate is new and the key is not:
    // the pair doesn't go together, so the old one carries on being served.
    let (new_cert, new_key) = certificate();
    replace(&files.cert, &new_cert);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        healthy(&server, &old_cert).await,
        "a half-written pair must not replace a working one"
    );
    assert!(!healthy(&server, &new_cert).await);

    replace(&files.key, &new_key);
    let mut renewed = false;
    for _ in 0..100 {
        if healthy(&server, &new_cert).await {
            renewed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(renewed, "the new pair is served once both files are there");
    assert!(
        !healthy(&server, &old_cert).await,
        "and the old certificate no longer is"
    );
    server.shutdown.cancel();
}

#[tokio::test]
async fn a_bundle_replaced_at_startup_is_served_whole_on_reload_and_restart() {
    let folder = Folder::new("bundle");
    let path = folder.0.join("identity.pem");
    let files = TlsFiles {
        reload_every: Duration::from_millis(50),
        ..TlsFiles::new(&path, &path)
    };
    let (old, key) = certificate();
    replace(&path, &format!("{old}\n{key}"));
    let server = start(files.clone()).await;
    assert!(healthy(&server, &old).await);
    let (new, key) = certificate();
    replace(&path, &format!("{new}\n{key}"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !healthy(&server, &new).await {
            tokio::time::sleep(files.reload_every).await;
        }
    })
    .await
    .expect("the complete replacement is served");
    server.shutdown.cancel();
    server.served.await.unwrap().unwrap();
    let restarted = start(files).await;
    assert!(healthy(&restarted, &new).await);
    restarted.shutdown.cancel();
}

#[tokio::test]
async fn a_pair_that_will_not_load_refuses_to_start_and_says_which_file() {
    async fn refusal(files: TlsFiles) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = ServerConfig {
            tls: TlsSetup::On(files),
            ..ServerConfig::default()
        };
        match serve(engine(), config, Some(listener), CancellationToken::new()).await {
            Err(ServerError::Tls(problem)) => problem,
            other => panic!("expected a TLS refusal, got {other:?}"),
        }
    }

    let folder = Folder::new("refuses");
    let files = folder.files();
    let (cert, key) = certificate();

    let missing = refusal(files.clone()).await;
    assert!(missing.contains("MCP_TLS_CERT"), "{missing}");
    assert!(missing.contains("cert.pem"), "{missing}");

    std::fs::write(&files.cert, &cert).unwrap();
    std::fs::write(&files.key, "not a key").unwrap();
    let no_key = refusal(files.clone()).await;
    assert!(no_key.contains("MCP_TLS_KEY"), "{no_key}");

    let (_, another) = certificate();
    std::fs::write(&files.key, &another).unwrap();
    let mismatch = refusal(files.clone()).await;
    assert!(mismatch.contains("does not go with"), "{mismatch}");
    let body: String = another
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    assert!(
        !mismatch.contains(&body[..24]),
        "an error must never quote the key"
    );

    std::fs::write(&files.cert, "").unwrap();
    std::fs::write(&files.key, &key).unwrap();
    let empty = refusal(files).await;
    assert!(empty.contains("holds no certificate"), "{empty}");
}

#[tokio::test]
async fn one_setting_without_the_other_refuses_to_start() {
    let config = ServerConfig {
        tls: TlsSetup::Invalid("MCP_TLS_CERT is set without MCP_TLS_KEY".into()),
        ..ServerConfig::default()
    };
    let refused = serve(engine(), config, None, CancellationToken::new()).await;
    assert!(
        matches!(&refused, Err(ServerError::Tls(p)) if p.contains("without MCP_TLS_KEY")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_fetched_certificate_kept_from_last_time_is_served_at_once() {
    let folder = Folder::new("kept");
    // An authority nothing answers for, so every attempt fails fast.
    let setup = TlsSetup::Acme(AcmeSetup {
        folder: Some(folder.0.clone()),
        ..AcmeSetup::new(vec![NAME.to_owned()], "https://127.0.0.1:9/directory")
    });
    let (cert, key) = certificate();

    // With nothing kept and no authority, there is no certificate to show:
    // the port is open and no handshake completes. It is not plain HTTP.
    let server = start_with(setup.clone()).await;
    assert!(!healthy(&server, &cert).await);
    let plain = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/healthz", server.addr.port()))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    assert!(plain.is_err(), "{plain:?}");
    server.shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server.served)
        .await
        .expect("the server stops while an attempt is waiting to be retried");
    assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");

    // The authority's own folder was made on that first start. A pair in it
    // is last time's certificate, and it isn't due for renewal.
    let kept: Vec<PathBuf> = std::fs::read_dir(&folder.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    std::fs::write(kept[0].join("cert.pem"), &cert).unwrap();
    std::fs::write(kept[0].join("key.pem"), &key).unwrap();

    let server = start_with(setup).await;
    assert!(
        healthy(&server, &cert).await,
        "served from the first connection, with the authority out of reach"
    );
    server.shutdown.cancel();
}

/// One file holding both, as OmniMem's own fetched certificate is kept: it
/// is read once and has to be whole.
#[tokio::test]
async fn a_bundle_that_is_not_a_whole_identity_refuses_to_start() {
    async fn refusal(path: &Path) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = ServerConfig {
            tls: TlsSetup::On(TlsFiles::new(path, path)),
            ..ServerConfig::default()
        };
        match serve(engine(), config, Some(listener), CancellationToken::new()).await {
            Err(ServerError::Tls(problem)) => problem,
            other => panic!("expected a TLS refusal, got {other:?}"),
        }
    }

    let folder = Folder::new("bundle-refuses");
    let path = folder.0.join("identity.pem");
    let named = format!("MCP_TLS_CERT and MCP_TLS_KEY ({})", path.display());
    let (cert, key) = certificate();

    let missing = refusal(&path).await;
    assert!(
        missing.starts_with(&format!(
            "MCP_TLS_CERT ({}) could not be read:",
            path.display()
        )),
        "{missing}"
    );

    std::fs::write(&path, &key).unwrap();
    assert_eq!(
        refusal(&path).await,
        format!("{named}: no certificate in the chain")
    );

    std::fs::write(&path, &cert).unwrap();
    let no_key = refusal(&path).await;
    assert!(
        no_key.starts_with(&format!("{named}: the key is not PEM:")),
        "{no_key}"
    );

    let (_, another) = certificate();
    std::fs::write(&path, format!("{cert}\n{another}")).unwrap();
    let mismatch = refusal(&path).await;
    assert!(
        mismatch.starts_with(&format!(
            "{named}: the key does not go with the certificate:"
        )),
        "{mismatch}"
    );

    std::fs::write(&path, format!("{cert}\n{key}")).unwrap();
    let server = start(TlsFiles::new(&path, &path)).await;
    assert!(healthy(&server, &cert).await);
    server.shutdown.cancel();
}
