//! The panel as the HTTP server serves it: `/admin` behind sign-in.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_settings::{AccessConfig, Panel, mint_sign_in_code, sign_in_url};
use omnimem_store::Store;
use tower::ServiceExt;

struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|_| vec![0.0f32; VECTOR_DIM]).collect())
    }
}

struct Fixture {
    app: Router,
    store: Arc<Store>,
}

fn fixture(config: AccessConfig) -> Fixture {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(Engine::new(
        store.clone(),
        Arc::new(Flat),
        EngineConfig::default(),
    ));
    let panel = Panel::new();
    panel.set_engine(engine);
    Fixture {
        app: panel.admin_router(store.clone(), config),
        store,
    }
}

fn with_password() -> AccessConfig {
    AccessConfig {
        credentials: Some(("admin".into(), "hunter2".into())),
        max_attempts: 3,
        ..AccessConfig::default()
    }
}

const LOCAL: &str = "127.0.0.1:50000";
const REMOTE: &str = "203.0.113.9:50000";

fn request(method: &str, uri: &str, peer: &str) -> axum::http::request::Builder {
    let peer: SocketAddr = peer.parse().unwrap();
    Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:8765")
        .extension(ConnectInfo(peer))
}

async fn send(f: &Fixture, request: Request<Body>) -> Response<Body> {
    f.app.clone().oneshot(request).await.unwrap()
}

async fn get(f: &Fixture, uri: &str, cookie: Option<&str>) -> Response<Body> {
    let mut builder = request("GET", uri, LOCAL);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    send(f, builder.body(Body::empty()).unwrap()).await
}

fn location(response: &Response<Body>) -> String {
    response.headers()["location"].to_str().unwrap().to_owned()
}

/// `name=value` from the Set-Cookie header, as a browser would send it back.
fn session_cookie(response: &Response<Body>) -> String {
    let set = response.headers()["set-cookie"].to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

async fn text(response: Response<Body>) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn signed_in(f: &Fixture) -> String {
    let code = mint_sign_in_code(&f.store, Duration::from_secs(60)).unwrap();
    let response = get(f, &format!("/admin/sign-in?code={code}"), None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    session_cookie(&response)
}

#[tokio::test]
async fn a_visitor_without_a_session_is_sent_to_sign_in() {
    let f = fixture(AccessConfig::default());
    let response = get(&f, "/admin/memories?page=2", None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        location(&response),
        "/admin/login?next=/memories%3Fpage%3D2"
    );
    assert_eq!(response.headers()["x-frame-options"], "DENY");
    assert_eq!(
        response.headers()["referrer-policy"],
        "same-origin",
        "no-referrer makes browsers send Origin: null on form POSTs, which the Origin guard refuses"
    );

    let login = get(&f, "/admin/login", None).await;
    assert_eq!(login.status(), StatusCode::OK);
    let page = text(login).await;
    assert!(
        page.contains("omnimem admin-link"),
        "no password, so the page says how else: {page}"
    );
    assert!(!page.contains("type=\"password\""));
}

#[tokio::test]
async fn a_sign_in_link_works_once_and_its_session_opens_the_panel() {
    let f = fixture(AccessConfig::default());
    let code = mint_sign_in_code(&f.store, Duration::from_secs(60)).unwrap();
    assert_eq!(
        sign_in_url("http://127.0.0.1:8765/", &code),
        format!("http://127.0.0.1:8765/admin/sign-in?code={code}")
    );
    let response = get(&f, &format!("/admin/sign-in?code={code}"), None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/");
    let set = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Path=/admin"),
        "{set}"
    );
    assert!(
        !set.contains("Secure"),
        "plain HTTP on loopback can't carry a Secure cookie"
    );
    let cookie = session_cookie(&response);

    let page = get(&f, "/admin/", Some(&cookie)).await;
    let status = page.status();
    let html = text(page).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    assert!(
        html.contains("<title>Dashboard — OmniMem</title>"),
        "{html}"
    );
    assert_eq!(
        get(&f, "/admin", Some(&cookie)).await.status(),
        StatusCode::OK
    );

    let again = get(&f, &format!("/admin/sign-in?code={code}"), None).await;
    assert!(
        location(&again).starts_with("/admin/login?error="),
        "{}",
        location(&again)
    );
    assert!(again.headers().get("set-cookie").is_none());
}

#[tokio::test]
async fn an_expired_link_is_refused() {
    let f = fixture(AccessConfig::default());
    let code = mint_sign_in_code(&f.store, Duration::ZERO).unwrap();
    let response = get(&f, &format!("/admin/sign-in?code={code}"), None).await;
    assert!(location(&response).starts_with("/admin/login?error="));
}

#[tokio::test]
async fn an_mcp_bearer_token_or_a_made_up_cookie_opens_nothing() {
    let f = fixture(AccessConfig::default());
    let bearer = send(
        &f,
        request("GET", "/admin/", LOCAL)
            .header("authorization", "Bearer the-mcp-token")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bearer.status(), StatusCode::SEE_OTHER);
    assert!(location(&bearer).starts_with("/admin/login"));
    let forged = get(&f, "/admin/", Some("omnimem_admin=guess")).await;
    assert_eq!(forged.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn plain_http_from_another_machine_is_refused_unless_allowed() {
    let f = fixture(with_password());
    let remote = send(
        &f,
        request("GET", "/admin/login", REMOTE)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(remote.status(), StatusCode::FORBIDDEN);
    let refusal = text(remote).await;
    assert!(refusal.contains("ADMIN_ALLOW_HTTP"));
    assert!(!refusal.contains("<form"));

    // A proxy on this machine forwarding plain HTTP is still plain HTTP.
    let proxied = send(
        &f,
        request("GET", "/admin/login", LOCAL)
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(proxied.status(), StatusCode::FORBIDDEN);

    let untrusted = send(
        &f,
        request("GET", "/admin/login", REMOTE)
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "127.0.0.1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(untrusted.status(), StatusCode::FORBIDDEN);

    let unknown_peer = Request::get("/admin/login")
        .header("forwarded", "proto=https")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&f, unknown_peer).await.status(), StatusCode::FORBIDDEN);

    let allowed = fixture(AccessConfig {
        allow_http: true,
        ..with_password()
    });
    let remote = send(
        &allowed,
        request("GET", "/admin/login", REMOTE)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(remote.status(), StatusCode::OK);
    let session = send(&allowed, login(REMOTE, "admin", "hunter2")).await;
    assert!(
        !session.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("; Secure")
    );
}

#[tokio::test]
async fn with_its_own_https_the_panel_opens_to_another_machine_and_the_cookie_is_secure() {
    // MCP_TLS_CERT and MCP_TLS_KEY: nothing in front, so no forwarding
    // header says https, and every request that arrives came over it.
    let f = fixture(AccessConfig {
        tls: true,
        ..with_password()
    });
    let page = send(
        &f,
        request("GET", "/admin/login", REMOTE)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);

    let signed_in = send(
        &f,
        request("POST", "/admin/login", REMOTE)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("sec-fetch-site", "same-origin")
            .body(Body::from(
                "username=admin&password=hunter2&next=%2Fmemories",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(location(&signed_in), "/admin/memories");
    let set = signed_in.headers()["set-cookie"].to_str().unwrap();
    assert!(set.contains("; Secure"), "{set}");
}

fn login(peer: &str, user: &str, password: &str) -> Request<Body> {
    request("POST", "/admin/login", peer)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-proto", "https")
        .body(Body::from(format!(
            "username={user}&password={password}&next=%2Fmemories"
        )))
        .unwrap()
}

#[tokio::test]
async fn the_admin_password_signs_in_and_too_many_failures_lock_the_address_out() {
    let f = fixture(AccessConfig {
        trusted_proxies: vec![
            "203.0.113.9".parse().unwrap(),
            "198.51.100.4".parse().unwrap(),
        ],
        ..with_password()
    });
    let wrong = send(&f, login(REMOTE, "admin", "nope")).await;
    assert_eq!(wrong.status(), StatusCode::SEE_OTHER);
    assert!(
        location(&wrong).contains("error=That%20username"),
        "{}",
        location(&wrong)
    );
    assert!(wrong.headers().get("set-cookie").is_none());

    let right = send(&f, login(REMOTE, "admin", "hunter2")).await;
    assert_eq!(location(&right), "/admin/memories");
    let set = right.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(
        set.contains("; Secure"),
        "behind HTTPS the cookie is Secure: {set}"
    );

    for _ in 0..3 {
        send(&f, login(REMOTE, "admin", "nope")).await;
    }
    let blocked = send(&f, login(REMOTE, "admin", "hunter2")).await;
    assert!(
        location(&blocked).contains("Too%20many"),
        "{}",
        location(&blocked)
    );
    let elsewhere = send(&f, login("198.51.100.4:1", "admin", "hunter2")).await;
    assert_eq!(
        location(&elsewhere),
        "/admin/memories",
        "the limit is per address"
    );
}

#[tokio::test]
async fn without_a_password_the_login_form_signs_nobody_in() {
    let f = fixture(AccessConfig::default());
    let response = send(&f, login(LOCAL, "", "")).await;
    assert!(
        location(&response).contains("isn%27t%20set%20up"),
        "{}",
        location(&response)
    );
    assert!(response.headers().get("set-cookie").is_none());
}

#[tokio::test]
async fn a_change_must_come_from_the_panels_own_pages() {
    let f = fixture(AccessConfig::default());
    let cookie = signed_in(&f).await;
    let post = |site: Option<&'static str>, origin: Option<&'static str>| {
        let mut builder = request("POST", "/admin/suppressions/add", LOCAL)
            .header("cookie", cookie.clone())
            .header("content-type", "application/x-www-form-urlencoded");
        if let Some(site) = site {
            builder = builder.header("sec-fetch-site", site);
        }
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        builder.body(Body::from("topic=onnxruntime")).unwrap()
    };
    assert_eq!(
        send(&f, post(Some("cross-site"), None)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&f, post(None, Some("https://evil.example")))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&f, post(None, None)).await.status(),
        StatusCode::FORBIDDEN
    );
    let done = send(&f, post(Some("same-origin"), None)).await;
    assert_eq!(done.status(), StatusCode::OK, "the panel answered it");
    let list = text(get(&f, "/admin/suppressions", Some(&cookie)).await).await;
    assert!(list.contains("onnxruntime"), "{list}");
    let older_browser = send(&f, post(None, Some("http://127.0.0.1:8765"))).await;
    assert_eq!(older_browser.status(), StatusCode::OK);
}

/// The Telepathy page joins, pairs, syncs and leaves: it opens only with a panel
/// session, and each of its actions needs the panel's own pages too. A
/// refused one never reaches the app.
#[tokio::test]
async fn telepathy_opens_only_to_a_session_and_takes_changes_only_from_the_panel() {
    let f = fixture(AccessConfig::default());
    let page = get(&f, "/admin/cloud/telepathy", None).await;
    assert_eq!(page.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&page), "/admin/login?next=/cloud/telepathy");
    let cookie = signed_in(&f).await;
    for action in ["join", "join-pair", "pair", "sync", "leave"] {
        let uri = format!("/admin/cloud/telepathy/{action}");
        let post = |cookie: Option<&str>, site: &'static str| {
            let mut builder = request("POST", &uri, LOCAL)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("sec-fetch-site", site);
            if let Some(cookie) = cookie {
                builder = builder.header("cookie", cookie);
            }
            builder.body(Body::from("code=&pairing_code=")).unwrap()
        };
        let anonymous = send(&f, post(None, "same-origin")).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED, "{action}");
        let forged = send(&f, post(Some(&cookie), "cross-site")).await;
        assert_eq!(forged.status(), StatusCode::FORBIDDEN, "{action}");
        // Signed in and from the panel: the panel answers (here, with no
        // telepathy from the app, by saying so).
        let ours = send(&f, post(Some(&cookie), "same-origin")).await;
        assert_eq!(ours.status(), StatusCode::SEE_OTHER, "{action}");
        assert!(
            location(&ours).starts_with("/admin/cloud/telepathy?error="),
            "{action}: {}",
            location(&ours)
        );
    }
}

#[tokio::test]
async fn htmx_gets_a_redirect_header_instead_of_a_login_page_in_a_fragment() {
    let f = fixture(AccessConfig::default());
    let response = send(
        &f,
        request("GET", "/admin/nav-counts", LOCAL)
            .header("hx-request", "true")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()["hx-redirect"],
        "/admin/login?next=/nav-counts"
    );
}

#[tokio::test]
async fn signing_out_ends_the_session() {
    let f = fixture(AccessConfig::default());
    let cookie = signed_in(&f).await;
    let out = send(
        &f,
        request("POST", "/admin/logout", LOCAL)
            .header("cookie", cookie.clone())
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(location(&out), "/admin/login");
    assert!(
        out.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(
        get(&f, "/admin/", Some(&cookie)).await.status(),
        StatusCode::SEE_OTHER
    );
}

/// Only Daydream's Upload tab may compile WebAssembly (its in-browser scan),
/// and it says so in the header a browser enforces, not only in the page.
/// The page's other tabs run none, so they keep the panel's own policy.
#[tokio::test]
async fn only_the_upload_tab_is_allowed_webassembly() {
    let f = fixture(AccessConfig::default());
    let cookie = signed_in(&f).await;
    let policy = |response: &Response<Body>| {
        response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_owned()
    };
    let logs = get(&f, "/admin/daydream?tab=upload", Some(&cookie)).await;
    assert!(
        policy(&logs).contains("script-src 'self' 'wasm-unsafe-eval';"),
        "{}",
        policy(&logs)
    );
    assert!(
        !policy(&logs).contains("'unsafe-inline'; img")
            || policy(&logs).contains("style-src 'self' 'unsafe-inline'")
    );
    for other in [
        "/admin/",
        "/admin/daydream",
        "/admin/daydream?tab=sessions",
        "/admin/daydream?tab=sources",
        "/admin/daydream?tab=rules",
        "/admin/backups",
        "/admin/unconfirmed",
        "/admin/static/logs.js",
        "/admin/daydream/gate.json",
    ] {
        let response = get(&f, other, Some(&cookie)).await;
        assert!(
            policy(&response).contains("script-src 'self';"),
            "{other}: {}",
            policy(&response)
        );
        assert!(
            !policy(&response).contains("wasm"),
            "{other} may run WebAssembly"
        );
    }
    // And without a session there is no Daydream page at all.
    assert_eq!(
        get(&f, "/admin/daydream", None).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        get(&f, "/admin/daydream/gate.json", None).await.status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn the_stylesheet_and_logo_load_before_sign_in() {
    let f = fixture(AccessConfig::default());
    for path in [
        "/admin/static/style.css",
        "/admin/static/images/omnimem-logo-horizontal-dark.png",
        "/admin/static/fonts/onest-variable-latin.woff2",
    ] {
        let response = get(&f, path, None).await;
        assert!(response.headers().get("content-security-policy").is_some());
        let status = response.status();
        assert_eq!(status, StatusCode::OK, "{path}: {}", text(response).await);
    }
}

/// `Debug` names every field but never the password.
#[test]
fn access_configs_debug_names_everything_but_the_password() {
    let debugged = format!("{:?}", with_password());
    assert!(debugged.contains("AccessConfig"), "{debugged}");
    assert!(debugged.contains("user: Some(\"admin\")"), "{debugged}");
    assert!(!debugged.contains("hunter2"), "{debugged}");
    for field in [
        "session_seconds",
        "max_attempts",
        "window_seconds",
        "allow_http",
        "trusted_proxies",
        "tls",
    ] {
        assert!(debugged.contains(field), "{field} missing: {debugged}");
    }
    assert!(format!("{:?}", AccessConfig::default()).contains("user: None"));
}

/// `from_env` clamps a number to its range, falls back to the default on one
/// that isn't a number, reads a flag, and takes `ADMIN_TRUSTED_PROXIES`
/// literally.
#[test]
fn access_config_from_env_reads_numbers_flags_and_proxy_addresses() {
    const NAMES: [&str; 7] = [
        "OAUTH_ADMIN_USER",
        "OAUTH_ADMIN_PASSWORD",
        "ADMIN_SESSION_HOURS",
        "OAUTH_LOGIN_MAX_ATTEMPTS",
        "OAUTH_LOGIN_WINDOW_SECONDS",
        "ADMIN_ALLOW_HTTP",
        "ADMIN_TRUSTED_PROXIES",
    ];
    // SAFETY: no other test in this binary sets or reads these: only this
    // one calls `AccessConfig::from_env`, the others build their config.
    let set = |name: &str, value: &str| unsafe { std::env::set_var(name, value) };
    set("OAUTH_ADMIN_USER", "admin");
    set("OAUTH_ADMIN_PASSWORD", "hunter2");
    set("ADMIN_SESSION_HOURS", "two"); // not a whole number: the default, with a warning
    set("OAUTH_LOGIN_MAX_ATTEMPTS", "5000000"); // clamped to the 1,000,000 maximum
    set("OAUTH_LOGIN_WINDOW_SECONDS", "60");
    set("ADMIN_ALLOW_HTTP", "yes");
    set("ADMIN_TRUSTED_PROXIES", " 192.0.2.4 , not-an-ip, ::1 ");
    let config = AccessConfig::from_env();
    for name in NAMES {
        // SAFETY: as for `set` above.
        unsafe { std::env::remove_var(name) };
    }
    assert_eq!(
        config.credentials,
        Some(("admin".to_owned(), "hunter2".to_owned()))
    );
    assert_eq!(
        config.session_seconds,
        12 * 3600,
        "a number that isn't one uses the default"
    );
    assert_eq!(config.max_attempts, 1_000_000, "clamped to the maximum");
    assert_eq!(config.window_seconds, 60);
    assert!(config.allow_http, "`yes` is true");
    assert_eq!(
        config.trusted_proxies,
        vec![
            "192.0.2.4".parse::<std::net::IpAddr>().unwrap(),
            "::1".parse::<std::net::IpAddr>().unwrap()
        ]
    );

    // A negative is the minimum, 0, which switches the limit off: the same
    // value the OAuth sign-in page reads from the same settings.
    set("OAUTH_LOGIN_MAX_ATTEMPTS", "-1");
    set("OAUTH_LOGIN_WINDOW_SECONDS", "-1");
    let config = AccessConfig::from_env();
    assert_eq!(
        (config.max_attempts, config.window_seconds),
        (
            omnimem_core::env::login_max_attempts(),
            omnimem_core::env::login_window_seconds()
        )
    );
    for name in NAMES {
        // SAFETY: as for `set` above.
        unsafe { std::env::remove_var(name) };
    }
    assert_eq!((config.max_attempts, config.window_seconds), (0, 0));
}

/// The login limiter keeps 4096 addresses: once it is full, the one whose
/// last failure is oldest is forgotten, so no address is locked out forever.
#[tokio::test]
async fn the_login_limiter_forgets_the_oldest_address_once_full() {
    let f = fixture(AccessConfig {
        credentials: Some(("admin".into(), "hunter2".into())),
        max_attempts: 1,
        allow_http: true, // the addresses below are other machines
        ..AccessConfig::default()
    });
    let attempt = |ip: String| {
        request("POST", "/admin/login", &format!("{ip}:50000"))
            .header("content-type", "application/x-www-form-urlencoded")
            .header("sec-fetch-site", "same-origin")
            .body(Body::from("username=admin&password=nope"))
            .unwrap()
    };
    let wrong_password =
        |response: &Response<Body>| location(response).contains("error=That%20username");
    // Fill the limiter: 4096 addresses with one failure each, each blocked.
    for i in 0..4096 {
        let ip = format!("10.{}.{}.{}", i >> 16, (i >> 8) & 0xff, i & 0xff);
        let response = send(&f, attempt(ip)).await;
        assert!(wrong_password(&response), "{}", location(&response));
    }
    // One more address tips it over, and the oldest is the one forgotten.
    let response = send(&f, attempt("10.255.255.255".to_owned())).await;
    assert!(wrong_password(&response), "{}", location(&response));
    let mut forgotten = 0;
    for i in 0..64 {
        let response = send(&f, attempt(format!("10.0.0.{i}"))).await;
        if wrong_password(&response) {
            forgotten += 1;
        }
    }
    assert!(forgotten >= 1, "the oldest address was forgotten");
}

/// Only an address in `ADMIN_TRUSTED_PROXIES` may report the browser's
/// HTTPS, in either header format, and a `Forwarded` parameter with no `=`
/// is not a protocol.
#[tokio::test]
async fn a_trusted_proxy_reports_https_and_a_malformed_forwarded_header_does_not() {
    let f = fixture(AccessConfig {
        trusted_proxies: vec!["203.0.113.9".parse::<std::net::IpAddr>().unwrap()],
        ..with_password()
    });
    let via = |headers: &[(&str, &str)]| {
        let mut builder = request("GET", "/admin/login", REMOTE);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    };
    for headers in [
        &[("x-forwarded-proto", "https")][..],
        &[("x-forwarded-proto", "HTTPS")][..],
        &[("forwarded", "for=192.0.2.60;proto=https;host=example.com")][..],
        &[("forwarded", "proto=\"https\"")][..],
        &[("x-forwarded-proto", "https"), ("forwarded", "proto=https")][..],
    ] {
        let response = send(&f, via(headers)).await;
        assert_eq!(response.status(), StatusCode::OK, "{headers:?}");
    }
    for headers in [
        &[("x-forwarded-proto", "http")][..],
        &[("forwarded", "proto=http")][..],
        &[("forwarded", "for=192.0.2.60;https")][..], // a parameter with no `=`
        &[("forwarded", "proto=https, proto=http")][..], // two hops
        &[("x-forwarded-proto", "http"), ("forwarded", "proto=https")][..], // they disagree
    ] {
        let response = send(&f, via(headers)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{headers:?}");
    }
    // The same header from an address that isn't trusted says nothing, even
    // from this machine: a forwarding header makes the request a proxy's.
    let response = send(
        &f,
        request("GET", "/admin/login", LOCAL)
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// A no-op subscriber, so a warning's fields (the peer address) are actually
/// evaluated: with no subscriber installed, `tracing` skips them.
struct EveryLog;

impl tracing::Subscriber for EveryLog {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The refusal over plain HTTP logs which address it refused.
#[tokio::test]
async fn a_refusal_over_plain_http_logs_the_peer_address() {
    let _ = tracing::dispatcher::set_global_default(tracing::Dispatch::new(EveryLog));
    let f = fixture(with_password());
    let response = send(
        &f,
        request("GET", "/admin/login", REMOTE)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(text(response).await.contains("HTTPS"));
}

/// A signed-in page is forwarded to the panel's own router with its query
/// string whole.
#[tokio::test]
async fn a_signed_in_page_is_forwarded_with_its_query_string() {
    let f = fixture(AccessConfig::default());
    let cookie = signed_in(&f).await;
    let response = get(&f, "/admin/memories?page=2&q=rust", Some(&cookie)).await;
    let status = response.status();
    assert_eq!(status, StatusCode::OK, "{}", text(response).await);
}

/// A change without a session is a 401 with the reason, not a redirect (an
/// htmx fragment would follow one into the middle of a page).
#[tokio::test]
async fn a_change_without_a_session_gets_a_401() {
    let f = fixture(AccessConfig::default());
    let response = send(
        &f,
        request("POST", "/admin/suppressions/add", LOCAL)
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("topic=onnxruntime"))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(text(response).await, "Sign in to the settings panel first");
}

/// A login POST that isn't a form at all is a 400, not a sign-in.
#[tokio::test]
async fn a_login_post_that_isnt_a_form_is_refused() {
    let f = fixture(with_password());
    for content_type in ["text/plain", "application/json"] {
        let response = send(
            &f,
            request("POST", "/admin/login", LOCAL)
                .header("sec-fetch-site", "same-origin")
                .header("content-type", content_type)
                .body(Body::from("username=admin&password=hunter2"))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{content_type}");
        assert_eq!(text(response).await, "The login form didn't arrive whole");
    }
}

/// The sign-in link needs its code: without one the browser is sent to the
/// login page, with no session and no error.
#[tokio::test]
async fn a_sign_in_link_without_a_code_goes_to_the_login_page() {
    let f = fixture(AccessConfig::default());
    for uri in [
        "/admin/sign-in",
        "/admin/sign-in?code=",
        "/admin/sign-in?other=x",
    ] {
        let response = get(&f, uri, None).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{uri}");
        assert_eq!(location(&response), "/admin/login", "{uri}");
        assert!(response.headers().get("set-cookie").is_none(), "{uri}");
    }
}

/// Signing out with no session still clears the cookie and goes to the
/// login page.
#[tokio::test]
async fn signing_out_without_a_session_still_clears_the_cookie() {
    let f = fixture(AccessConfig::default());
    let response = send(
        &f,
        request("POST", "/admin/logout", LOCAL)
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/login");
    let set = response.headers()["set-cookie"].to_str().unwrap();
    assert!(
        set.contains("omnimem_admin=;") && set.contains("Max-Age=0"),
        "{set}"
    );
}

/// An empty session cookie value opens nothing, and the token is looked for
/// among every Cookie header.
#[tokio::test]
async fn an_empty_session_cookie_opens_nothing() {
    let f = fixture(AccessConfig::default());
    for cookie in [
        "omnimem_admin=",
        "omnimem_admin",
        "a=1; omnimem_admin=; b=2",
        "omnimem_admin=; omnimem_admin=real",
    ] {
        let response = get(&f, "/admin/", Some(cookie)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{cookie}");
        assert!(location(&response).starts_with("/admin/login"), "{cookie}");
    }
    let response = send(
        &f,
        request("GET", "/admin/", LOCAL)
            .header("cookie", "a=1")
            .header("cookie", "omnimem_admin=guess")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// `Origin: null` (what a page with `no-referrer` sends) is not the panel,
/// and one that matches the Host in any case, with a trailing slash, is.
#[tokio::test]
async fn origin_null_is_refused_and_a_matching_origin_in_any_case_is_accepted() {
    let f = fixture(AccessConfig::default());
    let cookie = signed_in(&f).await;
    let post = |origin: &str| {
        request("POST", "/admin/suppressions/add", LOCAL)
            .header("cookie", cookie.clone())
            .header("content-type", "application/x-www-form-urlencoded")
            .header("origin", origin)
            .body(Body::from("topic=onnxruntime"))
            .unwrap()
    };
    for origin in ["null", "127.0.0.1:8765"] {
        let response = send(&f, post(origin)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
    }
    let response = send(&f, post("HTTP://127.0.0.1:8765/")).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "case and a trailing slash don't matter"
    );
}

/// A request as OmniMem Cloud's tunnel hands it over: from `cloudflared` on
/// loopback, marked by the tunnel's listener, with Cloudflare's headers.
fn through_tunnel(method: &str, uri: &str) -> axum::http::request::Builder {
    request(method, uri, LOCAL)
        .header("cf-connecting-ip", "203.0.113.9")
        .header("x-forwarded-for", "203.0.113.9")
        .extension(omnimem_settings::ThroughTunnel)
}

#[tokio::test]
async fn the_tunnel_is_never_local_though_cloudflared_is_on_loopback() {
    let f = fixture(with_password());
    // HTTPS at Cloudflare's edge: it opens, and the cookie is Secure.
    let page = send(
        &f,
        through_tunnel("GET", "/admin/login")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let signed_in = send(
        &f,
        through_tunnel("POST", "/admin/login")
            .header("x-forwarded-proto", "https")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("sec-fetch-site", "same-origin")
            .body(Body::from("username=admin&password=hunter2&next=%2F"))
            .unwrap(),
    )
    .await;
    let set = signed_in.headers()["set-cookie"].to_str().unwrap();
    assert!(set.contains("; Secure"), "{set}");

    // Plain HTTP at the edge, or nothing said at all (a process on this
    // machine knocking on the tunnel's port): refused, loopback or not.
    for proto in [Some("http"), None] {
        let mut builder = through_tunnel("GET", "/admin/login");
        if let Some(proto) = proto {
            builder = builder.header("x-forwarded-proto", proto);
        }
        let refused = send(&f, builder.body(Body::empty()).unwrap()).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{proto:?}");
    }
    let bare = send(
        &f,
        request("GET", "/admin/login", LOCAL)
            .extension(omnimem_settings::ThroughTunnel)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bare.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_tunnels_https_counts_whatever_the_trusted_proxies_are() {
    let f = fixture(AccessConfig {
        trusted_proxies: vec!["10.0.0.5".parse().unwrap()],
        ..with_password()
    });
    let page = send(
        &f,
        through_tunnel("GET", "/admin/login")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    // The same headers on the main listener, from loopback, are a proxy
    // that isn't trusted: refused.
    let main = send(
        &f,
        request("GET", "/admin/login", LOCAL)
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(main.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn cloudflares_header_alone_makes_a_loopback_request_remote() {
    // Somebody's own cloudflared pointed at the main listener.
    let f = fixture(with_password());
    let forwarded = send(
        &f,
        request("GET", "/admin/login", LOCAL)
            .header("cf-connecting-ip", "203.0.113.9")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(forwarded.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        get(&f, "/admin/login", None).await.status(),
        StatusCode::OK,
        "plain loopback is still this machine"
    );
}

/// A sign-in as the given visitor, either through the tunnel or with the
/// same header sent straight to the main listener from this machine.
fn login_as(visitor: &str, tunnel: bool, password: &str) -> Request<Body> {
    let mut builder = request("POST", "/admin/login", LOCAL)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-proto", "https")
        .header("cf-connecting-ip", visitor);
    if tunnel {
        builder = builder.extension(omnimem_settings::ThroughTunnel);
    }
    builder
        .body(Body::from(format!(
            "username=admin&password={password}&next=%2Fmemories"
        )))
        .unwrap()
}

#[tokio::test]
async fn through_the_tunnel_each_visitor_has_a_sign_in_limit_of_their_own() {
    let f = fixture(with_password());
    for _ in 0..3 {
        send(&f, login_as("203.0.113.9", true, "nope")).await;
    }
    let blocked = send(&f, login_as("203.0.113.9", true, "hunter2")).await;
    assert!(
        location(&blocked).contains("Too%20many"),
        "{}",
        location(&blocked)
    );
    // Another visitor through the same cloudflared isn't locked out with them.
    let other = send(&f, login_as("198.51.100.4", true, "hunter2")).await;
    assert_eq!(location(&other), "/admin/memories");
}

#[tokio::test]
async fn on_the_main_listener_a_forged_visitor_header_changes_nothing() {
    // Loopback with every forwarding header the proxy (trusted by default)
    // would send: the limit is the peer's, whatever Cf-Connecting-Ip says.
    let f = fixture(with_password());
    for visitor in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        send(&f, login_as(visitor, false, "nope")).await;
    }
    let blocked = send(&f, login_as("203.0.113.4", false, "hunter2")).await;
    assert!(
        location(&blocked).contains("Too%20many"),
        "{}",
        location(&blocked)
    );
}
