//! The HTTP side: streamable HTTP at `/mcp`, bearer and OAuth authentication,
//! the OAuth routes, the settings panel's `/admin` when the app mounts it,
//! Host and Origin allowlists, and the fail-closed rule for public binds.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use omnimem_engine::Engine;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::OmniMemServer;
use crate::acme;
use crate::oauth::{self, OAuth, OAuthSetup};
use crate::tls::{self, TlsSetup};

const LOOPBACK: [&str; 4] = ["127.0.0.1", "localhost", "::1", ""];

/// What FastMCP told a client whose bearer token it rejected, kept because
/// clients show it and it says what to do.
const INVALID_TOKEN: &str = "Authentication failed. The provided bearer token is invalid, \
    expired, or no longer recognized by the server. To resolve: clear authentication tokens in \
    your MCP client and reconnect. Your client should automatically re-register and obtain new \
    tokens.";

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(
        "refusing to start: MCP_HOST={0} is not loopback but no authentication is configured. \
         Set MCP_AUTH_TOKEN or turn on OAuth (OAUTH_ENABLED), or bind MCP_HOST to 127.0.0.1"
    )]
    Unauthenticated(String),
    #[error("refusing to start: {0}")]
    OAuth(String),
    #[error("refusing to start: {0}")]
    Tls(String),
    #[error("could not bind {addr}: {source}")]
    Bind {
        addr: String,
        source: std::io::Error,
    },
    #[error("server error: {0}")]
    Io(#[from] std::io::Error),
    /// A session on stdin and stdout that didn't start, or ended badly.
    #[error("the session on stdin and stdout failed: {0}")]
    Session(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// `MCP_HOST`
    pub host: String,
    /// `MCP_PORT`
    pub port: u16,
    /// `MCP_AUTH_TOKEN`: a shared bearer secret.
    pub auth_token: Option<String>,
    /// `OAUTH_ENABLED` and the settings that go with it.
    pub oauth: OAuthSetup,
    /// `OAUTH_BASE_URL` and `MCP_PUBLIC_URL`: their hosts and origins are trusted.
    pub public_urls: Vec<String>,
    /// `MCP_ALLOWED_HOSTS`
    pub extra_hosts: Vec<String>,
    /// `MCP_ALLOWED_ORIGINS`
    pub extra_origins: Vec<String>,
    /// `MCP_TLS_CERT` and `MCP_TLS_KEY`, or `MCP_ACME_DOMAIN`: answer HTTPS
    /// on the port, not HTTP.
    pub tls: TlsSetup,
    /// This listener is OmniMem Cloud's tunnel's: every request on it is
    /// marked [`omnimem_core::tunnel::ThroughTunnel`]. Never a setting.
    pub through_tunnel: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8765,
            auth_token: None,
            oauth: OAuthSetup::Off,
            public_urls: Vec::new(),
            extra_hosts: Vec::new(),
            extra_origins: Vec::new(),
            tls: TlsSetup::Off,
            through_tunnel: false,
        }
    }
}

pub(crate) fn var(name: &str) -> Option<String> {
    omnimem_core::env::var(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn list(name: &str) -> Vec<String> {
    var(name)
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// `scheme://host[:port]` and the bare host of a URL, without a URL crate.
fn split_url(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?.to_owned()
    } else {
        authority.split(':').next()?.to_owned()
    };
    Some((format!("{}://{authority}", scheme.to_lowercase()), host))
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            host: var("MCP_HOST").unwrap_or(defaults.host),
            port: var("MCP_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(defaults.port),
            auth_token: var("MCP_AUTH_TOKEN"),
            oauth: OAuthSetup::from_env(),
            public_urls: ["OAUTH_BASE_URL", "MCP_PUBLIC_URL"]
                .iter()
                .filter_map(|n| var(n))
                .collect(),
            extra_hosts: list("MCP_ALLOWED_HOSTS"),
            extra_origins: list("MCP_ALLOWED_ORIGINS"),
            tls: TlsSetup::from_env(),
            through_tunnel: false,
        }
    }

    /// The fail-closed rule: a non-loopback bind needs authentication, and
    /// OAuth that is switched on has to be usable.
    pub fn validate(&self) -> Result<(), ServerError> {
        if let Some(problem) = self.oauth.problem() {
            return Err(ServerError::OAuth(problem));
        }
        if let TlsSetup::Invalid(problem) = &self.tls {
            return Err(ServerError::Tls(problem.clone()));
        }
        if !self.authenticated() && !LOOPBACK.contains(&self.host.as_str()) {
            return Err(ServerError::Unauthenticated(self.host.clone()));
        }
        Ok(())
    }

    /// The public URLs, including every address `OAUTH_BASE_URL` lists (and
    /// `MCP_PUBLIC_URL`, which can list several the same way). A `*` names no
    /// host, so it trusts nothing: the Host guard's list, with
    /// `MCP_ALLOWED_HOSTS`, still decides which addresses get in.
    fn trusted_urls(&self) -> impl Iterator<Item = (String, String)> + '_ {
        let oauth_base = match &self.oauth {
            OAuthSetup::On(config) => config.base_url.as_str(),
            _ => "",
        };
        self.public_urls
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(oauth_base))
            .flat_map(|urls| urls.split(','))
            .map(str::trim)
            .filter(|url| !url.is_empty() && *url != "*")
            .filter_map(split_url)
    }

    fn allowed_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = ["localhost", "127.0.0.1", "::1"]
            .iter()
            .map(|h| (*h).to_owned())
            .collect();
        if !matches!(self.host.as_str(), "0.0.0.0" | "::" | "") {
            hosts.push(self.host.clone());
        }
        hosts.extend(self.trusted_urls().map(|(_, h)| h));
        // A name the certificate is for is a name the server goes by.
        hosts.extend(self.tls.domains().iter().cloned());
        hosts.extend(self.extra_hosts.iter().cloned());
        dedupe(hosts)
    }

    /// What to say at startup when the server listens on every interface
    /// but only loopback names will be accepted, so every remote client
    /// would get 421 and nothing else would say why.
    fn remote_host_hint(&self) -> Option<String> {
        let everywhere = matches!(self.host.as_str(), "0.0.0.0" | "::");
        let named = self.trusted_urls().next().is_some()
            || !self.extra_hosts.is_empty()
            || !self.tls.domains().is_empty();
        (everywhere && !named).then(|| {
            format!(
                "listening on {} but only localhost, 127.0.0.1 and ::1 are allowed as Host, so remote clients will get 421: set MCP_PUBLIC_URL to the address they use, or list it in MCP_ALLOWED_HOSTS",
                self.host
            )
        })
    }

    /// What the port answers: `https` with a certificate, else `http`.
    pub fn scheme(&self) -> &'static str {
        if self.tls.is_on() { "https" } else { "http" }
    }

    fn allowed_origins(&self) -> Vec<String> {
        let scheme = self.scheme();
        let mut origins: Vec<String> = ["localhost", "127.0.0.1"]
            .iter()
            .map(|h| format!("{scheme}://{h}:{}", self.port))
            .collect();
        origins.extend(self.trusted_urls().map(|(o, _)| o));
        origins.extend(
            self.tls
                .domains()
                .iter()
                .map(|name| format!("https://{name}")),
        );
        origins.extend(self.extra_origins.iter().cloned());
        dedupe(origins)
    }
}

/// `host:port` as `TcpListener::bind` wants it: an IPv6 address in brackets.
pub fn bind_address(host: &str, port: u16) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn dedupe(items: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Length-independent comparison, so a timing side channel can't recover a
/// secret byte by byte.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

/// What `/mcp` accepts: the shared token, OAuth access tokens, or either.
#[derive(Clone)]
struct McpAuth {
    token: Option<Arc<str>>,
    oauth: Option<Arc<OAuth>>,
}

impl McpAuth {
    fn shared_token_matches(&self, presented: &str) -> bool {
        self.token.as_deref().is_some_and(|token| {
            !presented.is_empty() && constant_time_eq(presented.as_bytes(), token.as_bytes())
        })
    }
}

fn unauthorised(body: String, challenge: &str) -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(challenge) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

async fn require_auth(State(auth): State<McpAuth>, mut request: Request, next: Next) -> Response {
    let presented_header = request.headers().get(header::AUTHORIZATION).cloned();

    let Some(oauth) = &auth.oauth else {
        let presented = presented_header
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
            .map(str::trim);
        if presented.is_some_and(|p| auth.shared_token_matches(p)) {
            return next.run(request).await;
        }
        return unauthorised(
            r#"{"error": "invalid_token", "error_description": "Authentication required"}"#.into(),
            "Bearer",
        );
    };

    let host = oauth::host_of(request.headers(), request.uri());
    let Some(value) = presented_header else {
        // RFC 6750 §3.1: a request with no credentials gets no error
        // attribute, only where to find out how to get some.
        info!(
            method = %request.method(),
            origin = oauth::header_text(request.headers(), header::ORIGIN),
            agent = oauth::header_text(request.headers(), header::USER_AGENT),
            "MCP request without credentials, pointing the client at OAuth sign-in"
        );
        let mut response = StatusCode::UNAUTHORIZED.into_response();
        if let Ok(challenge) = HeaderValue::from_str(&format!(
            r#"Bearer resource_metadata="{}""#,
            oauth.resource_metadata_url(&host)
        )) {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge);
        }
        return response;
    };
    let presented = value.to_str().ok().and_then(|v| {
        v.get(..7)
            .filter(|scheme| scheme.eq_ignore_ascii_case("bearer "))
            .map(|_| v[7..].to_owned())
    });
    if let Some(presented) = presented {
        if auth.shared_token_matches(presented.trim()) {
            return next.run(request).await;
        }
        // The token lookup reads SQLite, so it runs off the async runtime.
        let checker = oauth.clone();
        let target_host = host.clone();
        let verified =
            tokio::task::spawn_blocking(move || checker.access_client(&target_host, &presented))
                .await;
        match verified {
            Ok(Ok(Some(client_id))) => {
                // The audit log names the client a change came from.
                request
                    .extensions_mut()
                    .insert(crate::audit_client::OAuthClient(client_id));
                return next.run(request).await;
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                tracing::error!(error = %e, "could not check an OAuth access token");
                return (StatusCode::SERVICE_UNAVAILABLE, "Service Unavailable").into_response();
            }
            Err(e) => {
                tracing::error!(error = %e, "the OAuth token check panicked");
                return (StatusCode::SERVICE_UNAVAILABLE, "Service Unavailable").into_response();
            }
        }
    }
    unauthorised(
        format!(r#"{{"error": "invalid_token", "error_description": "{INVALID_TOKEN}"}}"#),
        &format!(
            r#"Bearer error="invalid_token", error_description="{INVALID_TOKEN}", resource_metadata="{}""#,
            oauth.resource_metadata_url(&host)
        ),
    )
}

/// The application: `/mcp` (authenticated when a token or OAuth is set), the
/// OAuth routes when OAuth is on, and an unauthenticated `/healthz` for
/// container health checks.
pub fn router(
    engine: Arc<Engine>,
    config: &ServerConfig,
    shutdown: CancellationToken,
) -> Result<Router, ServerError> {
    router_with(engine, config, shutdown, None)
}

/// [`router`] with the settings panel's routes beside `/mcp`. They sit
/// behind the Host and Origin guard but not the MCP authentication: the panel
/// signs people in itself, and an MCP token must never open it.
/// The most one request to `/mcp` may carry. A tool call is JSON, and the
/// largest a tool takes (a document, a session's turns) is a few megabytes;
/// without a limit a caller decides how much is held in memory.
const MCP_BODY_LIMIT: usize = 32 * 1024 * 1024;

async fn limit_body(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    match axum::body::to_bytes(body, MCP_BODY_LIMIT).await {
        Ok(bytes) => {
            next.run(Request::from_parts(parts, axum::body::Body::from(bytes)))
                .await
        }
        Err(_) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request is larger than OmniMem takes",
        )
            .into_response(),
    }
}

pub fn router_with(
    engine: Arc<Engine>,
    config: &ServerConfig,
    shutdown: CancellationToken,
    admin: Option<Router>,
) -> Result<Router, ServerError> {
    config.validate()?;
    let oauth = match &config.oauth {
        OAuthSetup::On(settings) => Some(Arc::new(
            OAuth::new(settings.clone(), engine.store().clone()).map_err(ServerError::OAuth)?,
        )),
        OAuthSetup::Off | OAuthSetup::Invalid(_) | OAuthSetup::NoBaseUrl(_) => None,
    };
    let server = OmniMemServer::new(engine);
    let hosts = config.allowed_hosts();
    let mut http_config = StreamableHttpServerConfig::default();
    // `*` accepts any Host, and `*.example.com` any name under it. rmcp has
    // no wildcards, so with either its own check is switched off (an empty
    // list) and the guard below decides alone. That guard ignores ports, so
    // `host:port` entries then allow the host on any port.
    http_config.allowed_hosts = if hosts.iter().any(|h| h.starts_with('*')) {
        Vec::new()
    } else {
        hosts.clone()
    };
    http_config.allowed_origins = config.allowed_origins();
    http_config.cancellation_token = shutdown;
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        http_config,
    );

    // Under the auth layer added next, so only a caller who is let in can
    // have a body read at all.
    let mut app = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(limit_body));
    if config.auth_token.is_some() || oauth.is_some() {
        app = app.layer(middleware::from_fn_with_state(
            McpAuth {
                token: config.auth_token.as_deref().map(Arc::from),
                oauth: oauth.clone(),
            },
            require_auth,
        ));
    }
    if let Some(admin) = admin {
        app = app.merge(admin);
    }
    // The Host and Origin guard sits outside authentication, so a refused
    // host gets 421 even without a token: a probe that only sees 401 looks
    // healthy while every real client is refused. rmcp's own check (403)
    // stays behind it and enforces a port given in `MCP_ALLOWED_HOSTS`.
    let allow = oauth::Allowlists::new(&hosts, &config.allowed_origins());
    app = app.layer(middleware::from_fn_with_state(allow.clone(), oauth::guard));
    app = app.route("/healthz", get(|| async { r#"{"status": "ok"}"# }));
    if let Some(oauth) = oauth {
        let (public, sign_in) = oauth::routes(oauth);
        app = app
            .merge(public.layer(middleware::from_fn_with_state(
                allow.clone(),
                oauth::host_guard,
            )))
            .merge(sign_in.layer(middleware::from_fn_with_state(allow, oauth::guard)));
    }
    // Outermost, so every route below (the panel, OAuth's sign-in, /mcp)
    // can tell a request that came through the tunnel.
    if config.through_tunnel {
        app = app.layer(axum::Extension(omnimem_core::tunnel::ThroughTunnel));
    }
    Ok(app)
}

/// Serve until `shutdown` is cancelled. Pass a listener to choose the socket
/// (tests bind port 0); otherwise `host:port` from the config is bound.
pub async fn serve(
    engine: Arc<Engine>,
    config: ServerConfig,
    listener: Option<TcpListener>,
    shutdown: CancellationToken,
) -> Result<(), ServerError> {
    serve_with(engine, config, listener, shutdown, None).await
}

impl ServerConfig {
    /// Whether anything authenticates a caller: a token or OAuth. A listener
    /// beyond this machine is refused without one.
    pub fn authenticated(&self) -> bool {
        self.auth_token.is_some() || matches!(self.oauth, OAuthSetup::On(_))
    }

    /// `url` as one more address clients reach the server at, as if
    /// `MCP_PUBLIC_URL` and, with OAuth on, `OAUTH_BASE_URL` listed it too:
    /// its host and origin are let in, and OAuth's documents for a request
    /// to it name it. What OmniMem Cloud's tunnel's listener serves.
    pub fn also_reached_at(&mut self, url: &str) {
        self.public_urls.push(url.to_owned());
        if let OAuthSetup::On(oauth) = &mut self.oauth {
            oauth.also_at(url);
        }
    }
}

/// A second way in to the same server, over plain HTTP whatever the main
/// listener answers: the loopback listener OmniMem Cloud's tunnel hands
/// requests to, where `cloudflared` does the encrypting and Cloudflare's
/// edge the HTTPS. It has a router of
/// its own, so an MCP session belongs to the listener it was opened on.
/// Refused without a token or OAuth, like any listener beyond this machine.
pub async fn serve_also(
    engine: Arc<Engine>,
    config: &ServerConfig,
    listener: TcpListener,
    shutdown: CancellationToken,
    admin: Option<Router>,
) -> Result<(), ServerError> {
    let local: SocketAddr = listener.local_addr()?;
    if !config.authenticated() {
        return Err(ServerError::Unauthenticated(local.ip().to_string()));
    }
    let app = router_with(engine, config, shutdown.clone(), admin)?;
    info!(address = %local, "OmniMem MCP server also listening on /mcp");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { shutdown.cancelled().await })
    .await?;
    Ok(())
}

/// [`serve`] with the settings panel mounted, as [`router_with`] does.
pub async fn serve_with(
    engine: Arc<Engine>,
    config: ServerConfig,
    listener: Option<TcpListener>,
    shutdown: CancellationToken,
    admin: Option<Router>,
) -> Result<(), ServerError> {
    let has_admin = admin.is_some();
    let app = router_with(engine, &config, shutdown.clone(), admin)?;
    // Before the port is taken, so a certificate that won't load, or a
    // setting no certificate could be fetched with, is the error, not
    // something a client finds out.
    let https = match &config.tls {
        TlsSetup::On(files) => {
            let loaded = tls::load(files).map_err(ServerError::Tls)?;
            tls::warn_if_key_is_public(files);
            Some(Https::Files(
                files.clone(),
                RustlsConfig::from_config(loaded),
            ))
        }
        TlsSetup::Acme(setup) => {
            let fetching = acme::start(setup).map_err(ServerError::Tls)?;
            let served = tls::served_by(
                fetching.certificates.clone(),
                &[b"http/1.1", acme::ACME_TLS],
            )
            .map_err(ServerError::Tls)?;
            Some(Https::Fetched(fetching, RustlsConfig::from_config(served)))
        }
        TlsSetup::Off | TlsSetup::Invalid(_) => None,
    };
    let listener = if let Some(l) = listener {
        l
    } else {
        let addr = bind_address(&config.host, config.port);
        TcpListener::bind(&addr)
            .await
            .map_err(|source| ServerError::Bind { addr, source })?
    };
    let local: SocketAddr = listener.local_addr()?;
    let auth = match (
        config.auth_token.is_some(),
        matches!(config.oauth, OAuthSetup::On(_)),
    ) {
        (true, true) => "OAuth and bearer",
        (false, true) => "OAuth",
        (true, false) => "bearer",
        (false, false) => "none (loopback)",
    };
    info!(address = %local, auth, scheme = config.scheme(), "OmniMem MCP server listening on /mcp");
    if has_admin {
        info!(address = %local, "settings panel at /admin");
    }
    if let Some(hint) = config.remote_host_hint() {
        warn!("{hint}");
    }
    // The client address feeds the OAuth login rate limit.
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    if let Some(https) = https {
        let (live, keeper) = match https {
            Https::Files(files, live) => {
                let watching = tls::watch(files, live.clone(), shutdown.clone());
                (live, tokio::spawn(watching))
            }
            Https::Fetched(fetching, live) => {
                if local.port() != 443 {
                    info!(
                        port = local.port(),
                        "the certificate authority checks each name on port 443, which has to reach this port"
                    );
                }
                (live, tokio::spawn(fetching.keep_renewed(shutdown.clone())))
            }
        };
        let handle = axum_server::Handle::new();
        tokio::spawn({
            let handle = handle.clone();
            async move {
                shutdown.cancelled().await;
                handle.graceful_shutdown(None);
            }
        });
        let acceptor = acme::ChallengesEndAtTheHandshake(RustlsAcceptor::new(live));
        let served = axum_server::from_tcp(listener.into_std()?)?
            .acceptor(acceptor)
            .handle(handle)
            .http1_only()
            .serve(service)
            .await;
        keeper.abort();
        return Ok(served?);
    }
    axum::serve(listener, service)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await?;
    Ok(())
}

/// Where the certificate being served comes from.
enum Https {
    /// Two files somebody else renews, watched for changes.
    Files(tls::TlsFiles, RustlsConfig),
    /// One OmniMem fetches and renews itself.
    Fetched(acme::Fetching, RustlsConfig),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OAuthConfig;

    #[test]
    fn urls_split_into_origin_and_host() {
        assert_eq!(
            split_url("https://mcp.example.com/path"),
            Some(("https://mcp.example.com".into(), "mcp.example.com".into()))
        );
        assert_eq!(
            split_url("HTTP://host.ts.net:8443"),
            Some(("http://host.ts.net:8443".into(), "host.ts.net".into()))
        );
        assert_eq!(split_url("not a url"), None);
        assert_eq!(split_url("https:///path"), None);
        // Credentials are no part of an origin, and an IPv6 host loses its
        // brackets and port.
        assert_eq!(
            split_url("https://user:pw@[::1]:8443/x?y#z"),
            Some(("https://[::1]:8443".into(), "::1".into()))
        );
    }

    #[test]
    fn allowlists_include_public_urls_and_extras() {
        let config = ServerConfig {
            host: "0.0.0.0".into(),
            port: 8765,
            auth_token: Some("t".into()),
            oauth: OAuthSetup::Off,
            public_urls: vec!["https://mcp.example.com".into()],
            extra_hosts: vec!["extra.local".into()],
            extra_origins: vec!["https://ui.example.com".into()],
            tls: TlsSetup::Off,
            through_tunnel: false,
        };
        let hosts = config.allowed_hosts();
        assert!(hosts.contains(&"mcp.example.com".to_owned()));
        assert!(hosts.contains(&"extra.local".to_owned()));
        assert!(!hosts.contains(&"0.0.0.0".to_owned()));
        let origins = config.allowed_origins();
        assert!(origins.contains(&"https://mcp.example.com".to_owned()));
        assert!(origins.contains(&"https://ui.example.com".to_owned()));
    }

    #[test]
    fn public_urls_and_the_oauth_base_url_can_each_list_several() {
        let config = ServerConfig {
            public_urls: vec!["https://a.example.com, https://b.example.com:8443,*".into()],
            oauth: OAuthSetup::On(OAuthConfig::new(
                "https://box.tail.ts.net,*,https://mcp.example.com",
                "admin",
                "pw",
            )),
            ..ServerConfig::default()
        };
        let hosts = config.allowed_hosts();
        for host in [
            "a.example.com",
            "b.example.com",
            "box.tail.ts.net",
            "mcp.example.com",
        ] {
            assert!(hosts.contains(&host.to_owned()), "{host}");
        }
        assert!(!hosts.contains(&"*".to_owned()), "a * names no address");
        let origins = config.allowed_origins();
        assert!(origins.contains(&"https://b.example.com:8443".to_owned()));
        assert!(origins.contains(&"https://box.tail.ts.net".to_owned()));
        assert!(!origins.iter().any(|o| o.contains('*')));
    }

    #[test]
    fn a_bind_on_every_interface_with_no_names_gets_a_startup_hint() {
        let bare = ServerConfig {
            host: "0.0.0.0".into(),
            auth_token: Some("t".into()),
            ..ServerConfig::default()
        };
        assert!(
            bare.remote_host_hint()
                .unwrap()
                .contains("MCP_ALLOWED_HOSTS")
        );
        let named = ServerConfig {
            public_urls: vec!["https://mcp.example.com".into()],
            ..bare.clone()
        };
        assert_eq!(named.remote_host_hint(), None);
        let listed = ServerConfig {
            extra_hosts: vec!["10.0.0.5".into()],
            ..bare
        };
        assert_eq!(listed.remote_host_hint(), None);
        assert_eq!(ServerConfig::default().remote_host_hint(), None);
    }

    #[test]
    fn oauth_counts_as_authentication_and_its_base_url_is_trusted() {
        let config = ServerConfig {
            host: "0.0.0.0".into(),
            oauth: OAuthSetup::On(OAuthConfig::new("https://oauth.example.com", "admin", "pw")),
            ..ServerConfig::default()
        };
        assert!(config.validate().is_ok());
        assert!(
            config
                .allowed_hosts()
                .contains(&"oauth.example.com".to_owned())
        );
        assert!(
            config
                .allowed_origins()
                .contains(&"https://oauth.example.com".to_owned())
        );
        let open = ServerConfig {
            host: "0.0.0.0".into(),
            ..ServerConfig::default()
        };
        assert!(matches!(
            open.validate(),
            Err(ServerError::Unauthenticated(_))
        ));
    }

    #[test]
    fn oauth_without_an_address_refuses_to_start_and_counts_for_nothing() {
        let config = ServerConfig {
            oauth: OAuthSetup::NoBaseUrl(OAuthConfig::new("", "admin", "pw")),
            ..ServerConfig::default()
        };
        assert!(!config.authenticated());
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("OAUTH_BASE_URL is missing"), "{error}");
    }

    #[test]
    fn another_address_is_trusted_and_oauth_answers_at_it() {
        let mut config = ServerConfig {
            oauth: OAuthSetup::On(OAuthConfig::new("https://oauth.example.com", "admin", "pw")),
            ..ServerConfig::default()
        };
        config.also_reached_at("https://keen-beaver-t.omnimem.cloud");
        assert!(
            config
                .allowed_hosts()
                .contains(&"keen-beaver-t.omnimem.cloud".to_owned())
        );
        let OAuthSetup::On(oauth) = &config.oauth else {
            panic!("OAuth went off");
        };
        assert_eq!(
            oauth.base_url,
            "https://oauth.example.com, https://keen-beaver-t.omnimem.cloud"
        );
        // Without OAuth it is a public URL alone.
        let mut plain = ServerConfig::default();
        plain.also_reached_at("https://keen-beaver-t.omnimem.cloud");
        assert_eq!(plain.oauth, OAuthSetup::Off);
        assert!(
            plain
                .allowed_origins()
                .contains(&"https://keen-beaver-t.omnimem.cloud".to_owned())
        );
    }

    #[test]
    fn misconfigured_oauth_refuses_to_start_even_on_loopback() {
        let config = ServerConfig {
            oauth: OAuthSetup::Invalid("OAUTH_BASE_URL is missing".into()),
            ..ServerConfig::default()
        };
        let error = config.validate().unwrap_err().to_string();
        assert_eq!(error, "refusing to start: OAUTH_BASE_URL is missing");
    }

    #[test]
    fn the_config_debug_never_shows_the_admin_password() {
        let config = OAuthConfig::new("https://oauth.example.com", "admin", "hunter2");
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn ipv6_hosts_are_bracketed_for_binding() {
        assert_eq!(bind_address("::1", 8765), "[::1]:8765");
        assert_eq!(bind_address("::", 8765), "[::]:8765");
        assert_eq!(bind_address("127.0.0.1", 8765), "127.0.0.1:8765");
        assert_eq!(bind_address("localhost", 8765), "localhost:8765");
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secrets"));
    }
}
