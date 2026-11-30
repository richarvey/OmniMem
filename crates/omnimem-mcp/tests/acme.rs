//! A certificate OmniMem fetches for itself (`MCP_ACME_DOMAIN`), start to
//! finish, against a certificate authority that lives in the test.
//!
//! The authority here speaks enough of RFC 8555 for one order: a directory,
//! nonces, an account, an order with a TLS-ALPN-01 challenge for each name,
//! finalisation and the certificate. It checks a name the way RFC 8737 says
//! to: it connects to the server under test offering `acme-tls/1` and reads
//! the certificate it is shown. Nothing leaves the machine, and every
//! certificate and key is made when the test runs. `scripts/acme-check.sh` is
//! the same journey against Pebble.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{AcmeSetup, ServerConfig, ServerError, TlsSetup, serve};
use omnimem_store::Store;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use x509_parser::prelude::FromDer;

/// The name the certificate is asked for, which leads to the test's own port.
const NAME: &str = "omnimem.test";
const ACME_TLS: &[u8] = b"acme-tls/1";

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
        let dir = std::env::temp_dir().join(format!("omnimem-acme-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The calendar date some days from today, as year, month and day, for a
/// certificate's dates.
fn day(from_today: i64) -> (i32, u8, u8) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let z = i64::try_from(now / 86_400).unwrap() + from_today + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m as u8, d as u8)
}

fn dated(params: &mut rcgen::CertificateParams, from: i64, to: i64) {
    let (y, m, d) = day(from);
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let (y, m, d) = day(to);
    params.not_after = rcgen::date_time_ymd(y, m, d);
}

/// The key in a signing request, to put in the certificate that answers it.
struct Requested(Vec<u8>);

impl rcgen::PublicKeyData for Requested {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

/// A challenge certificate is self-signed, so the authority takes whatever
/// it is shown and reads it afterwards.
#[derive(Debug)]
struct AnyCertificate;

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

struct Order {
    names: Vec<String>,
    token: String,
    /// For each name: not checked yet, proved, or why not.
    checked: Vec<Option<Result<(), String>>>,
    /// The chain, once the order is finalised.
    certificate: Option<String>,
}

impl Order {
    fn status(&self) -> &'static str {
        if self.checked.iter().any(|c| matches!(c, Some(Err(_)))) {
            "invalid"
        } else if self.checked.iter().any(Option::is_none) {
            "pending"
        } else if self.certificate.is_some() {
            "valid"
        } else {
            "ready"
        }
    }
}

/// What the authority was asked, for the test to read afterwards.
#[derive(Default)]
struct Seen {
    /// The payload of each new-account request.
    accounts: Vec<Value>,
    /// RFC 7638's thumbprint of the account's key.
    thumbprint: String,
    orders: Vec<Order>,
    /// How many checks to refuse before proving one.
    refusals_left: usize,
    /// Authorisations read again after their order went invalid.
    reasons_read: usize,
    /// Whether anything answered HTTP behind a challenge certificate.
    http_behind_a_challenge: bool,
}

struct Authority {
    base: String,
    root_pem: String,
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    /// Where port 443 of every name leads: the server under test.
    names_lead_to: Mutex<Option<SocketAddr>>,
    seen: Mutex<Seen>,
}

impl Authority {
    /// Listening on loopback over HTTPS, with its root written to
    /// `folder` for `MCP_ACME_ROOT`.
    async fn start(folder: &Folder) -> (Arc<Self>, PathBuf) {
        let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        root.distinguished_name
            .push(rcgen::DnType::CommonName, "OmniMem test authority");
        root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        root.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        dated(&mut root, -1, 30);
        let root_key = rcgen::KeyPair::generate().unwrap();
        let root_certificate = root.self_signed(&root_key).unwrap();
        let root_pem = root_certificate.pem();
        let issuer = rcgen::Issuer::new(root, root_key);

        let mut own = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
        own.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        own.use_authority_key_identifier_extension = true;
        dated(&mut own, -1, 30);
        let own_key = rcgen::KeyPair::generate().unwrap();
        let own_certificate = own.signed_by(&own_key, &issuer).unwrap();
        let mut tls = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    own_certificate.der().clone(),
                    root_certificate.der().clone(),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(own_key.serialize_der())),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let authority = Arc::new(Self {
            base: format!(
                "https://127.0.0.1:{}",
                listener.local_addr().unwrap().port()
            ),
            root_pem,
            issuer,
            names_lead_to: Mutex::new(None),
            seen: Mutex::new(Seen::default()),
        });
        let app = Router::new()
            .route("/directory", get(directory))
            .route("/nonce", any(|| async { StatusCode::OK }))
            .route("/account", post(new_account))
            .route("/order", post(new_order))
            .route("/order/{order}", post(order_state))
            .route("/authz/{order}/{name}", post(authorisation))
            .route("/challenge/{order}/{name}", post(challenge_ready))
            .route("/finalize/{order}", post(finalise))
            .route("/certificate/{order}", post(certificate))
            .layer(middleware::from_fn(with_nonce))
            .with_state(authority.clone());
        tokio::spawn(
            axum_server::from_tcp(listener)
                .unwrap()
                .acceptor(RustlsAcceptor::new(RustlsConfig::from_config(Arc::new(
                    tls,
                ))))
                .serve(app.into_make_service()),
        );
        let root_file = folder.0.join("authority-root.pem");
        std::fs::write(&root_file, &authority.root_pem).unwrap();
        (authority, root_file)
    }

    fn seen<T>(&self, read: impl FnOnce(&mut Seen) -> T) -> T {
        read(&mut self.seen.lock().unwrap())
    }

    fn order_json(&self, index: usize, order: &Order) -> Value {
        let base = &self.base;
        let mut state = json!({
            "status": order.status(),
            "identifiers": order.names.iter().map(|n| json!({"type": "dns", "value": n})).collect::<Vec<_>>(),
            "authorizations": (0..order.names.len()).map(|n| format!("{base}/authz/{index}/{n}")).collect::<Vec<_>>(),
            "finalize": format!("{base}/finalize/{index}"),
        });
        if order.certificate.is_some() {
            state["certificate"] = json!(format!("{base}/certificate/{index}"));
        }
        state
    }

    fn challenge_json(&self, index: usize, name: usize, order: &Order) -> Value {
        let mut challenge = json!({
            "type": "tls-alpn-01",
            "url": format!("{}/challenge/{index}/{name}", self.base),
            "token": order.token,
            "status": match &order.checked[name] {
                None => "pending",
                Some(Ok(())) => "valid",
                Some(Err(_)) => "invalid",
            },
        });
        if let Some(Err(problem)) = &order.checked[name] {
            challenge["error"] = json!({
                "type": "urn:ietf:params:acme:error:unauthorized", "detail": problem,
            });
        }
        challenge
    }

    /// RFC 8737: connect to the name offering only `acme-tls/1`, and expect
    /// a certificate for that name alone, carrying the digest of the key
    /// authorisation in a critical acmeIdentifier extension.
    async fn check(&self, name: &str, token: &str) -> Result<(), String> {
        let target = self.names_lead_to.lock().unwrap().expect("a server");
        let thumbprint = self.seen(|seen| seen.thumbprint.clone());
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate))
            .with_no_client_auth();
        config.alpn_protocols = vec![ACME_TLS.to_vec()];
        let stream = TcpStream::connect(target)
            .await
            .map_err(|e| format!("nothing answers for {name}: {e}"))?;
        let mut stream = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(name.to_owned()).unwrap(), stream)
            .await
            .map_err(|e| format!("{name} would not shake hands: {e}"))?;
        let (_, session) = stream.get_ref();
        if session.alpn_protocol() != Some(ACME_TLS) {
            return Err(format!("{name} did not agree to acme-tls/1"));
        }
        let leaf = session
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or("no certificate shown")?
            .clone();
        let (_, shown) =
            x509_parser::parse_x509_certificate(&leaf).map_err(|e| format!("unreadable: {e}"))?;
        let names: Vec<String> = shown
            .subject_alternative_name()
            .ok()
            .flatten()
            .map(|san| {
                san.value
                    .general_names
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if names != [format!("DNSName({name})")] {
            return Err(format!("the certificate is for {names:?}, not {name}"));
        }
        let digest = Sha256::digest(format!("{token}.{thumbprint}"));
        let expected = [&[0x04, 0x20][..], digest.as_slice()].concat();
        let extension = shown
            .extensions()
            .iter()
            .find(|e| e.oid.to_id_string() == "1.3.6.1.5.5.7.1.31")
            .ok_or("no acmeIdentifier extension")?;
        if !extension.critical || extension.value != expected {
            return Err("the acmeIdentifier is not this account's answer".into());
        }
        // The challenge certificate is not one to speak HTTP behind.
        let _ = stream
            .write_all(format!("GET /healthz HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes())
            .await;
        let mut reply = [0u8; 64];
        if matches!(stream.read(&mut reply).await, Ok(read) if read > 0) {
            self.seen(|seen| seen.http_behind_a_challenge = true);
        }
        Ok(())
    }
}

/// One part of a signed request, decoded. A POST-as-GET has no payload.
fn part(body: &str, name: &str) -> Value {
    let request: Value = serde_json::from_str(body).expect("a JWS in JSON");
    let raw = URL_SAFE_NO_PAD
        .decode(request[name].as_str().expect("the part"))
        .unwrap();
    if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap()
    }
}

async fn with_nonce(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("replay-nonce", HeaderValue::from_static("bm9uY2U"));
    response
}

fn created(location: String, body: &Value) -> Response {
    (
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        axum::Json(body.clone()),
    )
        .into_response()
}

async fn directory(State(authority): State<Arc<Authority>>) -> axum::Json<Value> {
    let base = &authority.base;
    axum::Json(json!({
        "newNonce": format!("{base}/nonce"),
        "newAccount": format!("{base}/account"),
        "newOrder": format!("{base}/order"),
    }))
}

async fn new_account(State(authority): State<Arc<Authority>>, body: String) -> Response {
    let key = part(&body, "protected")["jwk"].clone();
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        key["crv"].as_str().unwrap(),
        key["kty"].as_str().unwrap(),
        key["x"].as_str().unwrap(),
        key["y"].as_str().unwrap(),
    );
    authority.seen(|seen| {
        seen.thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(canonical));
        seen.accounts.push(part(&body, "payload"));
    });
    created(
        format!("{}/account/1", authority.base),
        &json!({"status": "valid"}),
    )
}

async fn new_order(State(authority): State<Arc<Authority>>, body: String) -> Response {
    // Every request after the first is signed as the account it made.
    assert_eq!(
        part(&body, "protected")["kid"],
        format!("{}/account/1", authority.base)
    );
    let names: Vec<String> = part(&body, "payload")["identifiers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"].as_str().unwrap().to_owned())
        .collect();
    let (index, state) = authority.seen(|seen| {
        let index = seen.orders.len();
        seen.orders.push(Order {
            checked: vec![None; names.len()],
            names,
            token: format!("token-{index}"),
            certificate: None,
        });
        (index, authority.order_json(index, &seen.orders[index]))
    });
    created(format!("{}/order/{index}", authority.base), &state)
}

async fn order_state(
    State(authority): State<Arc<Authority>>,
    UrlPath(index): UrlPath<usize>,
) -> axum::Json<Value> {
    axum::Json(authority.seen(|seen| authority.order_json(index, &seen.orders[index])))
}

async fn authorisation(
    State(authority): State<Arc<Authority>>,
    UrlPath((index, name)): UrlPath<(usize, usize)>,
) -> axum::Json<Value> {
    axum::Json(authority.seen(|seen| {
        let order = &seen.orders[index];
        let state = json!({
            "identifier": {"type": "dns", "value": order.names[name]},
            "status": match &order.checked[name] {
                None => "pending",
                Some(Ok(())) => "valid",
                Some(Err(_)) => "invalid",
            },
            "challenges": [authority.challenge_json(index, name, order)],
        });
        if order.status() == "invalid" {
            seen.reasons_read += 1;
        }
        state
    }))
}

async fn challenge_ready(
    State(authority): State<Arc<Authority>>,
    UrlPath((index, name)): UrlPath<(usize, usize)>,
) -> axum::Json<Value> {
    let (domain, token, refuse) = authority.seen(|seen| {
        let refuse = seen.refusals_left > 0;
        seen.refusals_left = seen.refusals_left.saturating_sub(1);
        let order = &seen.orders[index];
        (order.names[name].clone(), order.token.clone(), refuse)
    });
    // The answer is "processing", as a real authority's is: the check's
    // result is read from the order.
    let processing = authority.seen(|seen| {
        let mut challenge = authority.challenge_json(index, name, &seen.orders[index]);
        challenge["status"] = json!("processing");
        challenge
    });
    let checked = if refuse {
        Err("this authority is having a bad day".to_owned())
    } else {
        authority.check(&domain, &token).await
    };
    authority.seen(|seen| seen.orders[index].checked[name] = Some(checked));
    axum::Json(processing)
}

async fn finalise(
    State(authority): State<Arc<Authority>>,
    UrlPath(index): UrlPath<usize>,
    body: String,
) -> axum::Json<Value> {
    let request = URL_SAFE_NO_PAD
        .decode(part(&body, "payload")["csr"].as_str().unwrap())
        .unwrap();
    let (_, request) =
        x509_parser::certification_request::X509CertificationRequest::from_der(&request).unwrap();
    let key = request
        .certification_request_info
        .subject_pki
        .subject_public_key
        .data
        .to_vec();
    axum::Json(authority.seen(|seen| {
        let order = &mut seen.orders[index];
        assert_eq!(order.status(), "ready", "finalised before it was proved");
        let mut params = rcgen::CertificateParams::new(order.names.clone()).unwrap();
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        // Ninety days from yesterday, so it isn't due for renewal yet.
        dated(&mut params, -1, 89);
        let leaf = params
            .signed_by(&Requested(key), &authority.issuer)
            .unwrap();
        order.certificate = Some(format!("{}{}", leaf.pem(), authority.root_pem));
        authority.order_json(index, order)
    }))
}

async fn certificate(
    State(authority): State<Arc<Authority>>,
    UrlPath(index): UrlPath<usize>,
) -> Response {
    let chain = authority.seen(|seen| seen.orders[index].certificate.clone().unwrap());
    (
        [(header::CONTENT_TYPE, "application/pem-certificate-chain")],
        chain,
    )
        .into_response()
}

struct Server {
    addr: SocketAddr,
    shutdown: CancellationToken,
    served: JoinHandle<Result<(), ServerError>>,
}

fn setup(authority: &Authority, root: &Path, folder: &Folder) -> AcmeSetup {
    AcmeSetup {
        email: Some("ops@omnimem.test".into()),
        root: Some(root.to_owned()),
        folder: Some(folder.0.join("kept")),
        retry_after: Duration::from_millis(100),
        ..AcmeSetup::new(
            vec![NAME.to_owned()],
            format!("{}/directory", authority.base),
        )
    }
}

/// Serve with `setup`, on a port the authority is told every name leads to.
async fn start(authority: &Authority, setup: AcmeSetup) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *authority.names_lead_to.lock().unwrap() = Some(addr);
    let config = ServerConfig {
        port: addr.port(),
        tls: TlsSetup::Acme(setup),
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

/// A client that trusts the authority's root and nothing else.
fn client(server: &Server, root_pem: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(root_pem.as_bytes()).unwrap()])
        .resolve(NAME, server.addr)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn healthy(server: &Server, root_pem: &str) -> bool {
    let url = format!("https://{NAME}:{}/healthz", server.addr.port());
    match client(server, root_pem).get(url).send().await {
        Ok(response) => response.status() == 200,
        Err(_) => false,
    }
}

async fn stop(server: Server) {
    server.shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server.served)
        .await
        .expect("the server stops when asked");
    assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
}

#[tokio::test]
async fn a_certificate_is_fetched_after_a_refusal_then_kept_and_served() {
    let folder = Folder::new("fetches");
    let (authority, root) = Authority::start(&folder).await;
    authority.seen(|seen| seen.refusals_left = 1);
    let server = start(&authority, setup(&authority, &root, &folder)).await;

    // A second on Linux. On the Mac runner it is 47 on a quiet day and has
    // gone past 77 on a busy one, for a reason nobody has found yet, so the
    // limit is only there to stop a hang.
    tokio::time::timeout(Duration::from_mins(5), async {
        while !healthy(&server, &authority.root_pem).await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a certificate the authority signed is served");

    let issued = authority.seen(|seen| {
        // One account, made with the contact address and the terms agreed,
        // and used again for the second attempt.
        assert_eq!(seen.accounts.len(), 1, "{:?}", seen.accounts);
        assert_eq!(
            seen.accounts[0]["contact"],
            json!(["mailto:ops@omnimem.test"])
        );
        assert_eq!(seen.accounts[0]["termsOfServiceAgreed"], true);
        // The refused order was given up, its reason read, and a new order
        // made after the wait.
        assert_eq!(seen.orders.len(), 2);
        assert_eq!(seen.orders[0].status(), "invalid");
        assert!(seen.orders[0].certificate.is_none());
        assert!(seen.reasons_read >= 1, "nobody asked why it was refused");
        assert_eq!(seen.orders[1].names, [NAME]);
        assert_eq!(seen.orders[1].checked, [Some(Ok(()))]);
        assert_eq!(seen.orders[1].status(), "valid");
        assert!(
            !seen.http_behind_a_challenge,
            "a challenge connection must end at the handshake"
        );
        seen.orders[1].certificate.clone().unwrap()
    });

    // The pair is kept in the authority's own folder, for this user only.
    let kept: Vec<PathBuf> = std::fs::read_dir(folder.0.join("kept"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        kept[0]
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("127.0.0.1-"),
        "{kept:?}"
    );
    let bundle = std::fs::read_to_string(kept[0].join("identity.pem")).unwrap();
    assert!(bundle.starts_with(&issued), "the chain as it was issued");
    assert!(
        bundle.contains("PRIVATE KEY"),
        "and the key that goes with it"
    );
    let account = std::fs::read_to_string(kept[0].join("account.json")).unwrap();
    assert!(account.contains("/account/1"), "the account is kept too");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["identity.pem", "account.json"] {
            let mode = std::fs::metadata(kept[0].join(file))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{file}");
        }
    }

    // The name is one the server goes by: its origin reaches /mcp.
    let initialise = client(&server, &authority.root_pem)
        .post(format!("https://{NAME}:{}/mcp", server.addr.port()))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("origin", format!("https://{NAME}"))
        .body(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(initialise.status(), 200);
    // Someone offering the challenge protocol with no check under way gets
    // no certificate at all, not the real one.
    assert!(
        authority.check(NAME, "token-1").await.is_err(),
        "the answer outlived its attempt"
    );
    stop(server).await;

    // A restart serves what was kept at once, and asks for nothing.
    let again = start(&authority, setup(&authority, &root, &folder)).await;
    assert!(healthy(&again, &authority.root_pem).await);
    assert_eq!(authority.seen(|seen| seen.orders.len()), 2);
    stop(again).await;
}

#[tokio::test]
async fn a_setup_no_certificate_could_be_fetched_with_refuses_to_start() {
    async fn refusal(setup: AcmeSetup) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = ServerConfig {
            tls: TlsSetup::Acme(setup),
            ..ServerConfig::default()
        };
        match serve(engine(), config, Some(listener), CancellationToken::new()).await {
            Err(ServerError::Tls(problem)) => problem,
            other => panic!("expected a TLS refusal, got {other:?}"),
        }
    }
    let folder = Folder::new("refuses");
    let directory = "https://127.0.0.1:9/directory";

    let nowhere = refusal(AcmeSetup::new(vec![NAME.to_owned()], directory)).await;
    assert_eq!(
        nowhere,
        "MCP_ACME_DOMAIN is set but nothing says where to keep the certificate"
    );

    let missing = folder.0.join("no-such-root.pem");
    let unread = refusal(AcmeSetup {
        root: Some(missing.clone()),
        folder: Some(folder.0.join("kept")),
        ..AcmeSetup::new(vec![NAME.to_owned()], directory)
    })
    .await;
    assert!(
        unread.starts_with(&format!(
            "MCP_ACME_ROOT ({}) could not be read:",
            missing.display()
        )),
        "{unread}"
    );

    // A file in the way of the folder: said at start, not at renewal.
    let blocked = folder.0.join("a-file");
    std::fs::write(&blocked, "not a folder").unwrap();
    let no_folder = refusal(AcmeSetup {
        folder: Some(blocked.clone()),
        ..AcmeSetup::new(vec![NAME.to_owned()], directory)
    })
    .await;
    assert!(
        no_folder.starts_with(&format!("making {}", blocked.display())),
        "{no_folder}"
    );
}
