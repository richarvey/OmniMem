//! The OAuth HTTP surface against what 6.x sent. `fixtures/oauth_golden.json`
//! was captured from the 6.x provider under FastMCP 4.0.3 and mcp 2.1.1 by
//! `fixtures/oauth_golden.py`; random values are masked on both sides.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{OAuthConfig, OAuthSetup, ServerConfig, router};
use omnimem_store::Store;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const HOST: &str = "mcp.example.com";
const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|_| {
                let mut v = vec![0.0f32; VECTOR_DIM];
                v[0] = 1.0;
                v
            })
            .collect())
    }
}

fn golden() -> Value {
    serde_json::from_str(include_str!("fixtures/oauth_golden.json")).unwrap()
}

fn app() -> Router {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    ));
    let config = ServerConfig {
        oauth: OAuthSetup::On(OAuthConfig::new(
            "https://mcp.example.com",
            "admin",
            "secret123",
        )),
        ..ServerConfig::default()
    };
    router(engine, &config, CancellationToken::new()).unwrap()
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

async fn send(app: &Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply {
        status,
        headers,
        // Lossy, since the favicon is binary; every other body is text.
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn get(path: &str) -> Request<Body> {
    Request::get(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap()
}

fn encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn form(path: &str, pairs: &[(&str, &str)]) -> Request<Body> {
    Request::post(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(encode(pairs)))
        .unwrap()
}

fn json_post(path: &str, body: &str) -> Request<Body> {
    Request::post(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

fn mcp_post(authorization: Option<&str>) -> Request<Body> {
    let mut request = Request::post("/mcp")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(value) = authorization {
        request = request.header(header::AUTHORIZATION, value);
    }
    request
        .body(Body::from(
            r#"{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}"#,
        ))
        .unwrap()
}

/// Mask what is random, as the capture script did.
fn mask(text: &str) -> String {
    let rules = [
        (
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "<uuid>",
        ),
        (
            r#""client_secret":"[0-9a-f]{64}""#,
            r#""client_secret":"<hex64>""#,
        ),
        (
            r#""client_id_issued_at":\d+"#,
            r#""client_id_issued_at":<now>"#,
        ),
        (r"session=[\w-]+", "session=<id>"),
        (r"code=[\w-]+", "code=<code>"),
    ];
    rules
        .iter()
        .fold(text.to_owned(), |text, (pattern, replacement)| {
            Regex::new(pattern)
                .unwrap()
                .replace_all(&text, *replacement)
                .into_owned()
        })
}

/// Status, the captured headers and the body, masked, as 6.x sent them.
fn assert_as_6x(reply: &Reply, case: &str) {
    assert_as_6x_except(reply, case, &[]);
}

/// The metadata 7.0.7 sends: 6.x's, plus `none` among the token endpoint's
/// auth methods, which registration accepted all along.
const ADVERTISES_NONE: &[(&str, &str)] = &[(
    r#""token_endpoint_auth_methods_supported":["client_secret_post""#,
    r#""token_endpoint_auth_methods_supported":["none","client_secret_post""#,
)];

/// As `assert_as_6x`, with the captured body edited by each deliberate
/// difference first, so the fixture stays exactly what 6.x sent.
fn assert_as_6x_except(reply: &Reply, case: &str, differences: &[(&str, &str)]) {
    let mut golden = golden();
    let body = differences.iter().fold(
        golden[case]["body"].as_str().unwrap_or_default().to_owned(),
        |body, (from, to)| {
            assert!(body.contains(from), "{case}: the 6.x body has no {from}");
            body.replace(from, to)
        },
    );
    golden[case]["body"] = body.into();
    let expected = &golden[case];
    assert!(expected.is_object(), "no golden case {case}");
    assert_eq!(
        u64::from(reply.status.as_u16()),
        expected["status"].as_u64().unwrap(),
        "{case}: status, body {}",
        reply.body
    );
    for (name, value) in expected["headers"].as_object().unwrap() {
        let actual = reply.header(name).map(mask);
        assert_eq!(actual.as_deref(), value.as_str(), "{case}: header {name}");
    }
    assert_eq!(
        mask(&reply.body),
        expected["body"].as_str().unwrap(),
        "{case}: body"
    );
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[tokio::test]
async fn the_http_surface_matches_6x() {
    let app = app();
    let golden = golden();
    assert_eq!(golden["versions"]["fastmcp"], "4.0.3");

    // Discovery. 7.0.7 also answers where a client derives the address from
    // the slashed issuer, or falls back to the root resource document.
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-authorization-server/",
    ] {
        assert_as_6x_except(&send(&app, get(path)).await, "as_metadata", ADVERTISES_NONE);
    }
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource/mcp/",
        "/.well-known/oauth-protected-resource",
    ] {
        assert_as_6x(&send(&app, get(path)).await, "pr_metadata");
    }
    assert_eq!(
        send(&app, get("/.well-known/openid-configuration"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // The challenges /mcp sends.
    let no_credentials = send(&app, mcp_post(None)).await;
    assert_eq!(no_credentials.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        no_credentials.header("www-authenticate"),
        golden["mcp_no_auth"]["headers"]["www-authenticate"].as_str()
    );
    assert_eq!(no_credentials.body, "");
    assert_as_6x(
        &send(&app, mcp_post(Some("Bearer nope"))).await,
        "mcp_bad_token",
    );
    assert_as_6x(&send(&app, mcp_post(Some("Basic abc"))).await, "mcp_basic");

    // CORS, from the server's own origin (6.x's guard refused others too).
    let preflight = Request::options("/token")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "https://mcp.example.com")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
        .body(Body::empty())
        .unwrap();
    assert_as_6x(&send(&app, preflight).await, "preflight_token");
    let with_origin = Request::get("/.well-known/oauth-authorization-server")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "https://mcp.example.com")
        .body(Body::empty())
        .unwrap();
    assert_as_6x_except(
        &send(&app, with_origin).await,
        "metadata_with_origin",
        ADVERTISES_NONE,
    );

    // Registration.
    let registered = send(
        &app,
        json_post(
            "/register",
            r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "client_name": "claudeai", "extra_field": 1}"#,
        ),
    )
    .await;
    assert_as_6x(&registered, "register");
    let client = registered.json();
    let client_id = client["client_id"].as_str().unwrap();
    let secret = client["client_secret"].as_str().unwrap();
    let public = send(
        &app,
        json_post(
            "/register",
            r#"{"redirect_uris": ["http://localhost:3000/cb"], "token_endpoint_auth_method": "none"}"#,
        ),
    )
    .await;
    assert_as_6x(&public, "register_public");
    // 6.x refused a scope it didn't know ("register_bad_scope"); 7.0.7
    // registers the client for the one it has.
    let other_scopes = send(
        &app,
        json_post(
            "/register",
            r#"{"redirect_uris": ["https://a.example/cb"], "scope": "openid admin omnimem"}"#,
        ),
    )
    .await;
    assert_eq!(other_scopes.status, StatusCode::CREATED);
    assert_eq!(other_scopes.json()["scope"], "omnimem");
    assert_as_6x(
        &send(&app, json_post("/register", r#"{"client_name": "x"}"#)).await,
        "register_no_redirects",
    );
    assert_as_6x(
        &send(
            &app,
            json_post(
                "/register",
                r#"{"redirect_uris": ["https://a.example/cb"], "token_endpoint_auth_method": "private_key_jwt"}"#,
            ),
        )
        .await,
        "register_pkjwt",
    );

    // Authorisation.
    let verifier = "a".repeat(50);
    let code_challenge = challenge(&verifier);
    let query = |overrides: &[(&str, Option<&str>)]| {
        let mut pairs: Vec<(&str, &str)> = vec![
            ("client_id", client_id),
            ("redirect_uri", CALLBACK),
            ("response_type", "code"),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "st"),
            ("scope", "omnimem"),
            ("resource", "https://mcp.example.com/mcp"),
        ];
        for (name, value) in overrides {
            pairs.retain(|(k, _)| k != name);
            if let Some(value) = value {
                pairs.push((name, value));
            }
        }
        format!("/authorize?{}", encode(&pairs))
    };
    let authorised = send(&app, get(&query(&[]))).await;
    assert_as_6x(&authorised, "authorize");
    for (case, overrides) in [
        (
            "authorize_unknown_client",
            vec![("client_id", Some("nope"))],
        ),
        (
            "authorize_bad_response_type",
            vec![("response_type", Some("token"))],
        ),
        (
            "authorize_bad_redirect",
            vec![("redirect_uri", Some("https://evil.example/cb"))],
        ),
        ("authorize_no_challenge", vec![("code_challenge", None)]),
    ] {
        assert_as_6x(&send(&app, get(&query(&overrides))).await, case);
    }
    // 6.x sent a scope it didn't know back as invalid_scope
    // ("authorize_bad_scope"); 7.0.7 signs in for the scopes it does know.
    for scope in ["admin", "openid offline_access omnimem"] {
        let reply = send(&app, get(&query(&[("scope", Some(scope))]))).await;
        assert_eq!(reply.status, StatusCode::FOUND, "{scope}");
        assert!(
            reply
                .header("location")
                .unwrap()
                .contains("/oauth/login?session="),
            "{scope}"
        );
    }

    // Signing in.
    let location = authorised.header("location").unwrap();
    let session = location.split("session=").nth(1).unwrap().to_owned();
    assert_eq!(
        send(&app, get(&format!("/oauth/login?session={session}")))
            .await
            .status,
        StatusCode::OK
    );
    let wrong = send(
        &app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "nope"),
            ],
        ),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let signed_in = send(
        &app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "secret123"),
            ],
        ),
    )
    .await;
    assert_as_6x(&signed_in, "login");
    let back = signed_in.header("location").unwrap();
    let code = back
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();

    // The token endpoint.
    let exchange = |overrides: &[(&str, &str)]| {
        let mut pairs: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("client_secret", secret),
            ("redirect_uri", CALLBACK),
            ("code_verifier", verifier.as_str()),
        ];
        for (name, value) in overrides {
            pairs.retain(|(k, _)| k != name);
            pairs.push((name, value));
        }
        form("/token", &pairs)
    };
    let wrong_verifier = "b".repeat(50);
    assert_as_6x(
        &send(&app, exchange(&[("code_verifier", &wrong_verifier)])).await,
        "token_bad_verifier",
    );
    assert_as_6x(
        &send(&app, exchange(&[("client_secret", "x")])).await,
        "token_bad_secret",
    );
    assert_as_6x(
        &send(
            &app,
            form("/token", &[("grant_type", "authorization_code")]),
        )
        .await,
        "token_missing_client",
    );
    assert_as_6x(
        &send(&app, exchange(&[("grant_type", "password")])).await,
        "token_bad_grant",
    );
    let issued = send(&app, exchange(&[])).await;
    let tokens = issued.json();
    let masked = Reply {
        status: issued.status,
        headers: issued.headers.clone(),
        body: issued
            .body
            .replace(tokens["access_token"].as_str().unwrap(), "<access>")
            .replace(tokens["refresh_token"].as_str().unwrap(), "<refresh>"),
    };
    assert_as_6x(&masked, "token");
    assert_as_6x(&send(&app, exchange(&[])).await, "token_code_reuse");

    // Refreshing, and the grace window's replay.
    let refresh = |token: &str, scope: Option<&str>| {
        let mut pairs = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", client_id),
            ("client_secret", secret),
        ];
        if let Some(scope) = scope {
            pairs.push(("scope", scope));
        }
        form("/token", &pairs)
    };
    let first = send(
        &app,
        refresh(tokens["refresh_token"].as_str().unwrap(), None),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK);
    let replay = send(
        &app,
        refresh(tokens["refresh_token"].as_str().unwrap(), None),
    )
    .await;
    assert_eq!(first.json(), replay.json());
    assert_eq!(golden["refresh_replay_same_pair"], true);
    let rotated = first.json();
    assert_as_6x(
        &send(
            &app,
            refresh(rotated["refresh_token"].as_str().unwrap(), Some("admin")),
        )
        .await,
        "refresh_bad_scope",
    );

    // The access token opens /mcp, until it is revoked.
    let bearer = format!("Bearer {}", rotated["access_token"].as_str().unwrap());
    let response = app.clone().oneshot(mcp_post(Some(&bearer))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let revoked = send(
        &app,
        form(
            "/revoke",
            &[
                ("token", rotated["access_token"].as_str().unwrap()),
                ("client_id", client_id),
                ("client_secret", secret),
            ],
        ),
    )
    .await;
    assert_as_6x(&revoked, "revoke");
    assert_eq!(
        send(&app, mcp_post(Some(&bearer))).await.status,
        StatusCode::UNAUTHORIZED
    );

    // A deliberate difference: 6.x demanded a client_secret field even from a
    // public client, which has none to send.
    assert_eq!(golden["revoke_public_no_secret"]["status"], 400);
    let public_id = public.json()["client_id"].as_str().unwrap().to_owned();
    assert_eq!(
        send(
            &app,
            form("/revoke", &[("token", "x"), ("client_id", &public_id)])
        )
        .await
        .status,
        StatusCode::OK
    );

    // The icons, which 7.1 changed from 6.x's indigo drawing to the
    // OmniMem mark (the golden case keeps what 6.x sent: only the headers
    // still match it, and only on the SVG paths).
    for path in ["/icon.svg", "/favicon.svg", "/oauth/icon.svg"] {
        let svg = send(&app, get(path)).await;
        assert_eq!(svg.status, StatusCode::OK, "{path}");
        for name in ["content-type", "cache-control"] {
            assert_eq!(
                svg.header(name),
                golden["icon"]["headers"][name].as_str(),
                "{path}: {name}"
            );
        }
        assert!(svg.body.starts_with("<svg") && svg.body.contains("data:image/png;base64,"));
    }
    let ico = send(&app, get("/favicon.ico")).await;
    assert_eq!(ico.status, StatusCode::OK);
    assert_eq!(ico.header("content-type"), Some("image/x-icon"));
    assert_eq!(ico.header("cache-control"), Some("public, max-age=86400"));

    // The login page's refusal.
    let refused = send(&app, get("/oauth/login?session=bogus")).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refused.header("content-type"),
        golden["login_page_bad_session"]["headers"]["content-type"].as_str()
    );
    assert!(refused.body.contains("Invalid or expired session."));
}

#[tokio::test]
async fn the_oauth_routes_refuse_foreign_hosts_and_origins() {
    let app = app();
    let foreign_host = Request::get("/.well-known/oauth-authorization-server")
        .header(header::HOST, "evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, foreign_host).await.status,
        StatusCode::MISDIRECTED_REQUEST
    );
    let login = |origin: &str| {
        Request::post("/oauth/login")
            .header(header::HOST, HOST)
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("session=x&username=a&password=b"))
            .unwrap()
    };
    assert_eq!(
        send(&app, login("https://evil.example")).await.status,
        StatusCode::FORBIDDEN
    );
    // A proxy that terminates TLS: the browser's https origin, over http.
    assert_eq!(
        send(&app, login("http://mcp.example.com")).await.status,
        StatusCode::BAD_REQUEST,
        "reaches the form, which says the session expired"
    );
    assert_eq!(
        send(&app, get("/healthz")).await.status,
        StatusCode::OK,
        "the health check needs nothing"
    );
}

/// Discovery, registration and the token exchange answer a browser on any
/// origin (Mistral's Le Chat makes them from chat.mistral.ai, and stopped at
/// a 403 in 7.0.6), while the Host check still applies and `/authorize`, the
/// login form and `/mcp` still want an allowed origin.
#[tokio::test]
async fn any_origin_reaches_the_public_oauth_routes_but_not_sign_in() {
    let app = app();
    let with_origin = |method: &str, uri: &str, host: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::ORIGIN, "https://chat.mistral.ai")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap()
    };
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        assert_eq!(
            send(&app, with_origin("GET", path, HOST, "")).await.status,
            StatusCode::OK,
            "{path}"
        );
    }
    let registered = send(
        &app,
        with_origin(
            "POST",
            "/register",
            HOST,
            r#"{"redirect_uris": ["https://chat.mistral.ai/cb"], "token_endpoint_auth_method": "none"}"#,
        ),
    )
    .await;
    assert_eq!(registered.status, StatusCode::CREATED);
    assert_eq!(
        registered.header("access-control-allow-origin"),
        Some("*"),
        "a browser may read the reply"
    );
    let client_id = registered.json()["client_id"].as_str().unwrap().to_owned();
    assert_eq!(
        send(&app, with_origin("POST", "/token", HOST, ""))
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "reaches the token endpoint, which asks who the client is"
    );
    assert_eq!(
        send(
            &app,
            with_origin(
                "GET",
                "/.well-known/oauth-authorization-server",
                "evil.example",
                ""
            )
        )
        .await
        .status,
        StatusCode::MISDIRECTED_REQUEST,
        "the Host check still applies"
    );
    let authorize = format!(
        "/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchat.mistral.ai%2Fcb&code_challenge={}&code_challenge_method=S256",
        challenge("verifier-verifier-verifier-verifier-verifier")
    );
    for (method, uri) in [
        ("GET", authorize.as_str()),
        ("POST", "/oauth/login"),
        ("POST", "/mcp"),
    ] {
        assert_eq!(
            send(&app, with_origin(method, uri, HOST, "")).await.status,
            StatusCode::FORBIDDEN,
            "{uri}"
        );
    }
}

#[tokio::test]
async fn repeated_failed_logins_are_throttled() {
    let app = app();
    let client = send(
        &app,
        json_post(
            "/register",
            r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"]}"#,
        ),
    )
    .await
    .json();
    let code_challenge = challenge("verifier-verifier-verifier-verifier-verifier");
    let authorised = send(
        &app,
        get(&format!(
            "/authorize?{}",
            encode(&[
                ("client_id", client["client_id"].as_str().unwrap()),
                ("response_type", "code"),
                ("code_challenge", &code_challenge),
            ])
        )),
    )
    .await;
    assert_eq!(authorised.status, StatusCode::FOUND, "{}", authorised.body);
    let session = authorised
        .header("location")
        .unwrap()
        .split("session=")
        .nth(1)
        .unwrap()
        .to_owned();
    let attempt = || {
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "wrong"),
            ],
        )
    };
    for _ in 0..10 {
        assert_eq!(send(&app, attempt()).await.status, StatusCode::UNAUTHORIZED);
    }
    let blocked = send(&app, attempt()).await;
    assert_eq!(blocked.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.body.contains("Too many failed attempts"));
}

#[tokio::test]
async fn a_change_made_with_an_oauth_token_names_the_client_it_was_issued_to() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(Engine::new(
        store.clone(),
        Arc::new(Flat),
        EngineConfig {
            audit_log: omnimem_engine::AuditLevel::Writes,
            ..EngineConfig::default()
        },
    ));
    let config = ServerConfig {
        oauth: OAuthSetup::On(OAuthConfig::new(
            "https://other.example,https://mcp.example.com",
            "admin",
            "secret123",
        )),
        ..ServerConfig::default()
    };
    let app = router(engine, &config, CancellationToken::new()).unwrap();
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        + 3600.0;
    store
        .with_oauth(|o| {
            o.save_token(
                omnimem_store::TokenKind::Access,
                "live-access-token",
                &serde_json::json!({
                    "client_id": "client-abc",
                    "resource": "https://mcp.example.com/mcp"
                }),
                expires,
            )
        })
        .unwrap();

    let other_resource = Request::post("/mcp")
        .header(header::HOST, "other.example")
        .header(header::AUTHORIZATION, "Bearer live-access-token")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, other_resource).await.status,
        StatusCode::UNAUTHORIZED
    );

    let post = |body: &str, session: Option<&str>| {
        let mut request = Request::post("/mcp")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, "Bearer live-access-token")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        request.body(Body::from(body.to_owned())).unwrap()
    };
    let init = send(
        &app,
        post(
            r#"{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "claude-ai", "version": "1"}}}"#,
            None,
        ),
    )
    .await;
    let session = init.header("mcp-session-id").unwrap().to_owned();
    send(
        &app,
        post(
            r#"{"jsonrpc": "2.0", "method": "notifications/initialized"}"#,
            Some(&session),
        ),
    )
    .await;
    let reply = send(
        &app,
        post(
            r#"{"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "remember", "arguments": {"content": "said over oauth", "mode": "raw"}}}"#,
            Some(&session),
        ),
    )
    .await;
    assert!(reply.body.contains("mem:episodic:"), "{}", reply.body);

    let rows = store
        .audit_entries(&omnimem_store::AuditQuery::default())
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].actor, "mcp");
    assert_eq!(rows[0].client, "claude-ai (client-abc)");
}

/// `OAUTH_BASE_URL` listing two addresses: each Host gets documents, a
/// challenge and a login page on its own address, so a client that reached
/// the server by one of them never sees the other. `*` answers any Host the
/// guard lets in, and the guard still refuses the rest.
#[tokio::test]
async fn each_listed_base_url_answers_on_its_own_address() {
    let engine = || {
        Arc::new(Engine::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(Flat),
            EngineConfig::default(),
        ))
    };
    let with = |base: &str, extra_hosts: Vec<String>| ServerConfig {
        oauth: OAuthSetup::On(OAuthConfig::new(base, "admin", "secret123")),
        extra_hosts,
        ..ServerConfig::default()
    };
    let at = |host: &str, request: axum::http::request::Builder| {
        request
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap()
    };
    let app = router(
        engine(),
        &with(
            "https://box.tail.ts.net,https://mcp.example.com",
            Vec::new(),
        ),
        CancellationToken::new(),
    )
    .unwrap();
    for host in ["box.tail.ts.net", "mcp.example.com"] {
        let resource = send(
            &app,
            at(
                host,
                Request::get("/.well-known/oauth-protected-resource/mcp"),
            ),
        )
        .await;
        assert_eq!(resource.status, StatusCode::OK, "{host}");
        assert_eq!(resource.json()["resource"], format!("https://{host}/mcp"));
        assert_eq!(
            resource.json()["authorization_servers"][0],
            format!("https://{host}/")
        );
        assert_eq!(resource.header("vary"), Some("Host"));
        let server = send(
            &app,
            at(
                host,
                Request::get("/.well-known/oauth-authorization-server"),
            ),
        )
        .await
        .json();
        assert_eq!(server["issuer"], format!("https://{host}/"));
        assert_eq!(server["token_endpoint"], format!("https://{host}/token"));
        let challenge = send(&app, at(host, Request::post("/mcp"))).await;
        assert_eq!(challenge.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            challenge.header("www-authenticate"),
            Some(
                format!(
                    r#"Bearer resource_metadata="https://{host}/.well-known/oauth-protected-resource/mcp""#
                )
                .as_str()
            )
        );
    }
    // Sign-in sends the browser to the login page on the address it used.
    let registered = send(
        &app,
        Request::post("/register")
            .header(header::HOST, "mcp.example.com")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"redirect_uris": ["https://chat.mistral.ai/cb"], "token_endpoint_auth_method": "none"}"#,
            ))
            .unwrap(),
    )
    .await;
    let client_id = registered.json()["client_id"].as_str().unwrap().to_owned();
    let authorize = format!(
        "/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fchat.mistral.ai%2Fcb&code_challenge={}&code_challenge_method=S256",
        challenge("verifier-verifier-verifier-verifier-verifier")
    );
    let redirect = send(
        &app,
        at("mcp.example.com", Request::get(authorize.as_str())),
    )
    .await;
    assert!(
        redirect
            .header("location")
            .unwrap()
            .starts_with("https://mcp.example.com/oauth/login?session="),
        "{:?}",
        redirect.header("location")
    );
    // A host that isn't listed is still refused.
    assert_eq!(
        send(
            &app,
            at(
                "evil.example",
                Request::get("/.well-known/oauth-authorization-server")
            )
        )
        .await
        .status,
        StatusCode::MISDIRECTED_REQUEST
    );

    // `*`: the request's own address, for the hosts MCP_ALLOWED_HOSTS lets in.
    let any = router(
        engine(),
        &with("*", vec!["x.trycloudflare.com".into()]),
        CancellationToken::new(),
    )
    .unwrap();
    let resource = send(
        &any,
        at(
            "x.trycloudflare.com",
            Request::get("/.well-known/oauth-protected-resource/mcp"),
        ),
    )
    .await;
    assert_eq!(
        resource.json()["resource"],
        "https://x.trycloudflare.com/mcp"
    );
    assert_eq!(
        send(
            &any,
            at(
                "evil.example",
                Request::get("/.well-known/oauth-protected-resource/mcp")
            )
        )
        .await
        .status,
        StatusCode::MISDIRECTED_REQUEST,
        "* names addresses, it doesn't let hosts in"
    );
}

/// OmniMem Cloud's tunnel's listener: the tunnel's address is one more
/// base URL, so a client that came through it is shown documents and a
/// challenge naming it, and a token issued for it opens `/mcp` there and
/// only there. The address that was set answers as before.
#[tokio::test]
async fn the_tunnels_address_is_answered_as_one_more_base_url() {
    const TUNNEL: &str = "keen-beaver-t.omnimem.cloud";
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(Engine::new(
        store.clone(),
        Arc::new(Flat),
        EngineConfig::default(),
    ));
    let mut config = ServerConfig {
        oauth: OAuthSetup::On(OAuthConfig::new(
            "https://mcp.example.com",
            "admin",
            "secret123",
        )),
        ..ServerConfig::default()
    };
    config.also_reached_at(&format!("https://{TUNNEL}"));
    let app = router(engine, &config, CancellationToken::new()).unwrap();
    let at = |host: &str, request: axum::http::request::Builder| {
        request
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap()
    };
    for host in [TUNNEL, HOST] {
        let server = send(
            &app,
            at(
                host,
                Request::get("/.well-known/oauth-authorization-server"),
            ),
        )
        .await;
        assert_eq!(server.status, StatusCode::OK, "{host}");
        assert_eq!(server.json()["issuer"], format!("https://{host}/"));
        let resource = send(
            &app,
            at(
                host,
                Request::get("/.well-known/oauth-protected-resource/mcp"),
            ),
        )
        .await
        .json();
        assert_eq!(resource["resource"], format!("https://{host}/mcp"));
        let challenge = send(&app, at(host, Request::post("/mcp"))).await;
        assert_eq!(
            challenge.header("www-authenticate"),
            Some(
                format!(
                    r#"Bearer resource_metadata="https://{host}/.well-known/oauth-protected-resource/mcp""#
                )
                .as_str()
            )
        );
    }

    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        + 3600.0;
    store
        .with_oauth(|o| {
            o.save_token(
                omnimem_store::TokenKind::Access,
                "through-the-tunnel",
                &serde_json::json!({
                    "client_id": "client-abc",
                    "resource": format!("https://{TUNNEL}/mcp"),
                }),
                expires,
            )
        })
        .unwrap();
    let initialise = |host: &str| {
        Request::post("/mcp")
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, "Bearer through-the-tunnel")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(
                r#"{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}"#,
            ))
            .unwrap()
    };
    assert_eq!(send(&app, initialise(TUNNEL)).await.status, StatusCode::OK);
    assert_eq!(
        send(&app, initialise(HOST)).await.status,
        StatusCode::UNAUTHORIZED,
        "a token is for the address it was issued at"
    );
}

/// Register, authorise, sign in and exchange the code: the client and its
/// tokens.
async fn signed_in(app: &Router, registration: &str) -> (Value, Value) {
    let client = send(app, json_post("/register", registration)).await.json();
    let client_id = client["client_id"].as_str().unwrap();
    let verifier = "v".repeat(50);
    let authorised = send(
        app,
        get(&format!(
            "/authorize?{}",
            encode(&[
                ("client_id", client_id),
                ("response_type", "code"),
                ("code_challenge", &challenge(&verifier)),
            ])
        )),
    )
    .await;
    assert_eq!(authorised.status, StatusCode::FOUND, "{}", authorised.body);
    let session = authorised
        .header("location")
        .unwrap()
        .split("session=")
        .nth(1)
        .unwrap()
        .to_owned();
    let back = send(
        app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "secret123"),
            ],
        ),
    )
    .await;
    assert_eq!(back.status, StatusCode::FOUND, "{}", back.body);
    let code = back
        .header("location")
        .unwrap()
        .split("code=")
        .nth(1)
        .unwrap()
        .to_owned();
    let mut exchange = Request::post("/token")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("client_id", client_id),
        ("code_verifier", verifier.as_str()),
    ];
    match client["token_endpoint_auth_method"].as_str() {
        Some("client_secret_basic") => {
            exchange = exchange.header(header::AUTHORIZATION, basic(&client));
        }
        Some("client_secret_post") => {
            pairs.push(("client_secret", client["client_secret"].as_str().unwrap()));
        }
        _ => {}
    }
    let tokens = send(app, exchange.body(Body::from(encode(&pairs))).unwrap()).await;
    assert_eq!(tokens.status, StatusCode::OK, "{}", tokens.body);
    assert_eq!(tokens.header("cache-control"), Some("no-store"));
    (client.clone(), tokens.json())
}

/// The client's ID and secret as an HTTP Basic `Authorization` value.
fn basic(client: &Value) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            client["client_id"].as_str().unwrap(),
            client["client_secret"].as_str().unwrap()
        ))
    )
}

#[tokio::test]
async fn a_client_registered_for_basic_authentication_uses_the_authorization_header() {
    let app = app();
    let (client, tokens) = signed_in(
        &app,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "token_endpoint_auth_method": "client_secret_basic"}"#,
    )
    .await;
    let bearer = format!("Bearer {}", tokens["access_token"].as_str().unwrap());
    assert_eq!(
        send(&app, mcp_post(Some(&bearer))).await.status,
        StatusCode::OK
    );

    let revoke = |authorization: Option<String>| {
        let mut request = Request::post("/revoke")
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        request
            .body(Body::from(encode(&[
                ("token", tokens["access_token"].as_str().unwrap()),
                ("client_id", client["client_id"].as_str().unwrap()),
            ])))
            .unwrap()
    };
    // Without the header the client hasn't said who it is, and the
    // revocation endpoint has its own name for that.
    let anonymous = send(&app, revoke(None)).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        anonymous.json(),
        serde_json::json!({
            "error": "unauthorized_client",
            "error_description": "Missing or invalid Basic authentication in Authorization header",
        })
    );
    assert_eq!(
        send(&app, mcp_post(Some(&bearer))).await.status,
        StatusCode::OK,
        "a refused revocation revokes nothing"
    );

    let revoked = send(&app, revoke(Some(basic(&client)))).await;
    assert_eq!(revoked.status, StatusCode::OK);
    assert_eq!(revoked.header("cache-control"), Some("no-store"));
    assert_eq!(revoked.header("pragma"), Some("no-cache"));
    assert_eq!(
        send(&app, mcp_post(Some(&bearer))).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_preflight_for_a_method_or_header_the_route_does_not_take_is_refused() {
    let app = app();
    let preflight = |method: &str, headers: &str| {
        Request::options("/token")
            .header(header::HOST, HOST)
            .header(header::ORIGIN, "https://chat.mistral.ai")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, method)
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, headers)
            .body(Body::empty())
            .unwrap()
    };
    let allowed = send(
        &app,
        preflight("POST", "Content-Type, MCP-Protocol-Version"),
    )
    .await;
    assert_eq!(allowed.status, StatusCode::OK);
    assert_eq!(allowed.header("access-control-allow-origin"), Some("*"));
    assert_eq!(
        allowed.header("access-control-allow-methods"),
        Some("POST, OPTIONS")
    );
    assert_eq!(allowed.header("access-control-max-age"), Some("600"));

    for (method, headers, said) in [
        ("DELETE", "content-type", "Disallowed CORS method"),
        ("POST", "x-secret", "Disallowed CORS headers"),
        ("PUT", "authorization", "Disallowed CORS method, headers"),
    ] {
        let refused = send(&app, preflight(method, headers)).await;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{method} {headers}"
        );
        assert_eq!(refused.body, said);
        assert_eq!(refused.header("access-control-allow-origin"), Some("*"));
    }

    // The request itself, from a browser, is answered for any origin.
    let from_browser = Request::post("/token")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "https://chat.mistral.ai")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("grant_type=authorization_code"))
        .unwrap();
    let answered = send(&app, from_browser).await;
    assert_eq!(answered.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answered.header("access-control-allow-origin"), Some("*"));
}

#[tokio::test]
async fn sign_in_takes_a_posted_form_and_refuses_a_body_too_large_to_be_one() {
    let app = app();
    let client = send(
        &app,
        json_post(
            "/register",
            r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "client_name": "<b>Tide</b> & Tables"}"#,
        ),
    )
    .await
    .json();
    let code_challenge = challenge(&"v".repeat(50));

    // /authorize by POST reads the same parameters from the form.
    let authorised = send(
        &app,
        form(
            "/authorize",
            &[
                ("client_id", client["client_id"].as_str().unwrap()),
                ("response_type", "code"),
                ("code_challenge", &code_challenge),
                ("state", "from a form"),
            ],
        ),
    )
    .await;
    assert_eq!(authorised.status, StatusCode::FOUND, "{}", authorised.body);
    assert_eq!(authorised.header("cache-control"), Some("no-store"));
    let location = authorised.header("location").unwrap();
    assert!(
        location.starts_with("https://mcp.example.com/oauth/login?session="),
        "{location}"
    );
    let session = location.split("session=").nth(1).unwrap().to_owned();

    // The page says who is asking and where the browser goes, escaped.
    let page = send(&app, get(&format!("/oauth/login?session={session}"))).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("<strong>&lt;b&gt;Tide&lt;/b&gt; &amp; Tables</strong>"),
        "the client's name, escaped"
    );
    assert!(page.body.contains("<strong>claude.ai</strong>"));

    // A wrong password keeps the sign-in open and says so on the page.
    let wrong = send(
        &app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "nope"),
            ],
        ),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(wrong.body.contains("Invalid username or password."));
    assert!(wrong.body.contains(&session), "the form keeps its session");

    let back = send(
        &app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "secret123"),
            ],
        ),
    )
    .await;
    assert_eq!(back.status, StatusCode::FOUND);
    assert!(
        back.header("location")
            .unwrap()
            .ends_with("&state=from+a+form"),
        "{:?}",
        back.header("location")
    );
    // The same form again: the sign-in has been used.
    let again = send(
        &app,
        form(
            "/oauth/login",
            &[
                ("session", &session),
                ("username", "admin"),
                ("password", "secret123"),
            ],
        ),
    )
    .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert!(again.body.contains("Session expired. Please try again."));

    // Nothing here is bigger than a form, so nothing bigger is read.
    let huge = "x".repeat(65 * 1024);
    for path in ["/authorize", "/oauth/login"] {
        let refused = send(&app, form(path, &[("state", &huge)])).await;
        assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(refused.body, "Request body too large", "{path}");
    }
    let registration =
        format!(r#"{{"redirect_uris": ["https://a.example/cb"], "client_name": "{huge}"}}"#);
    let refused = send(&app, json_post("/register", &registration)).await;
    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// HTTP/2 and absolute-form requests carry the address in the request
/// target, with no Host header: the guard and the documents read it there.
#[tokio::test]
async fn a_request_with_no_host_header_is_answered_for_the_address_in_its_target() {
    let app = app();
    let discovery = Request::get("https://mcp.example.com/.well-known/oauth-authorization-server")
        .body(Body::empty())
        .unwrap();
    let reply = send(&app, discovery).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.json()["issuer"], "https://mcp.example.com/");

    let elsewhere = Request::get("https://evil.example/.well-known/oauth-authorization-server")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, elsewhere).await.status,
        StatusCode::MISDIRECTED_REQUEST
    );
    let nowhere = Request::get("/.well-known/oauth-authorization-server")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, nowhere).await.status,
        StatusCode::MISDIRECTED_REQUEST
    );
}

/// With OAuth on and `MCP_AUTH_TOKEN` set as well, the shared token still
/// opens `/mcp`, and a wrong one is told where to sign in.
#[tokio::test]
async fn the_shared_token_opens_mcp_beside_oauth() {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    ));
    let config = ServerConfig {
        auth_token: Some("s3cret".into()),
        oauth: OAuthSetup::On(OAuthConfig::new(
            "https://mcp.example.com",
            "admin",
            "secret123",
        )),
        ..ServerConfig::default()
    };
    let app = router(engine, &config, CancellationToken::new()).unwrap();
    for scheme in ["Bearer", "bearer", "BEARER"] {
        assert_eq!(
            send(&app, mcp_post(Some(&format!("{scheme} s3cret"))))
                .await
                .status,
            StatusCode::OK,
            "{scheme}"
        );
    }
    let wrong = send(&app, mcp_post(Some("Bearer guess"))).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let challenge = wrong.header("www-authenticate").unwrap();
    assert!(
        challenge.starts_with(r#"Bearer error="invalid_token""#)
            && challenge.ends_with(
                r#"resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp""#
            ),
        "{challenge}"
    );
    assert_eq!(wrong.json()["error"], "invalid_token");
    // An empty token is no token, whatever the shared one is.
    assert_eq!(
        send(&app, mcp_post(Some("Bearer "))).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_base_url_oauth_cannot_serve_refuses_to_build_the_router() {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        EngineConfig::default(),
    ));
    let config = ServerConfig {
        oauth: OAuthSetup::On(OAuthConfig::new(
            "http://mcp.example.com",
            "admin",
            "secret123",
        )),
        ..ServerConfig::default()
    };
    let refused = router(engine, &config, CancellationToken::new()).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "refusing to start: OAUTH_BASE_URL=http://mcp.example.com must use https (plain http \
         only for localhost)"
    );
}
