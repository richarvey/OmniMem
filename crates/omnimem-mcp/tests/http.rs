//! A real MCP session over streamable HTTP: initialize, list tools,
//! remember, recall. Uses a deterministic fake embedder and in-memory SQLite.

use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{ServerConfig, serve};
use omnimem_store::Store;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

struct Words;

impl TextEmbedder for Words {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0.0f32; VECTOR_DIM];
                for w in t.split_whitespace() {
                    let h = w
                        .bytes()
                        .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
                    v[(h % VECTOR_DIM as u64) as usize] += 1.0;
                }
                let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                v.iter().map(|x| x / n).collect()
            })
            .collect())
    }
}

async fn start(auth_token: Option<&str>) -> (String, CancellationToken) {
    start_with(auth_token, Vec::new()).await
}

async fn start_with(
    auth_token: Option<&str>,
    extra_hosts: Vec<String>,
) -> (String, CancellationToken) {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig::default(),
    ));
    start_engine(engine, auth_token, extra_hosts).await
}

async fn start_engine(
    engine: Arc<Engine>,
    auth_token: Option<&str>,
    extra_hosts: Vec<String>,
) -> (String, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = ServerConfig {
        port,
        auth_token: auth_token.map(str::to_owned),
        extra_hosts,
        ..ServerConfig::default()
    };
    let shutdown = CancellationToken::new();
    tokio::spawn(serve(engine, config, Some(listener), shutdown.clone()));
    (format!("http://127.0.0.1:{port}"), shutdown)
}

/// The JSON-RPC message in a response, whether sent as JSON or as SSE.
fn message(body: &str) -> Value {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        return v;
    }
    let data: String = body
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("");
    serde_json::from_str(&data).unwrap_or_else(|e| panic!("unparseable response {body:?}: {e}"))
}

struct Session {
    client: reqwest::Client,
    base: String,
    token: Option<String>,
    id: Option<String>,
    next_id: u64,
}

impl Session {
    async fn post(&mut self, body: Value) -> (reqwest::StatusCode, String) {
        let mut request = self
            .client
            .post(format!("{}/mcp", self.base))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(id) = &self.id {
            request = request.header("mcp-session-id", id);
        }
        let response = request.send().await.unwrap();
        if let Some(id) = response.headers().get("mcp-session-id") {
            self.id = Some(id.to_str().unwrap().to_owned());
        }
        let status = response.status();
        (status, response.text().await.unwrap())
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let (status, body) = self
            .post(json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}))
            .await;
        assert!(status.is_success(), "{method}: {status} {body}");
        message(&body)
    }

    async fn initialise(&mut self) -> Value {
        let init = self
            .rpc(
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
            )
            .await;
        self.post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        init
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> (bool, Value) {
        let reply = self
            .rpc("tools/call", json!({"name": tool, "arguments": arguments}))
            .await;
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let is_error = result["isError"].as_bool().unwrap_or(false);
        (
            is_error,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }
}

fn session(base: &str, token: Option<&str>) -> Session {
    Session {
        client: reqwest::Client::new(),
        base: base.to_owned(),
        token: token.map(str::to_owned),
        id: None,
        next_id: 0,
    }
}

#[tokio::test]
async fn a_request_larger_than_the_limit_is_refused_and_the_server_carries_on() {
    let (base, shutdown) = start(None).await;
    let mut s = session(&base, None);
    s.initialise().await;
    // 33 MiB of JSON: a caller doesn't get to decide how much is held.
    let huge = json!({"jsonrpc": "2.0", "id": 99, "method": "tools/call",
        "params": {"name": "remember", "arguments": {"content": "x".repeat(33 * 1024 * 1024)}}});
    let (status, _) = s.post(huge).await;
    assert_eq!(status, reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    // And an ordinary one after it is answered as usual.
    let tools = s.rpc("tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 50);
    shutdown.cancel();
}

#[tokio::test]
async fn a_session_remembers_and_recalls() {
    let (base, shutdown) = start(None).await;
    let mut s = session(&base, None);

    let init = s.initialise().await;
    assert_eq!(init["result"]["serverInfo"]["name"], "omnimem");
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("OmniMem")
    );

    let tools = s.rpc("tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        names.contains(&"remember") && names.contains(&"recall"),
        "{names:?}"
    );

    let (is_error, stored) = s
        .call(
            "remember",
            json!({"content": "sqlite replaces valkey in omnimem seven", "mode": "raw"}),
        )
        .await;
    assert!(!is_error, "{stored}");
    let key = stored["key"].as_str().unwrap().to_owned();

    let (_, recalled) = s
        .call(
            "recall",
            json!({"query": "sqlite replaces valkey in omnimem seven"}),
        )
        .await;
    assert_eq!(recalled[0]["key"], key.as_str());

    let (is_error, message) = s.call("remember", json!({"content": "   "})).await;
    assert!(is_error);
    assert_eq!(message, "Content cannot be empty");

    shutdown.cancel();
}

#[tokio::test]
async fn a_tool_call_is_attributed_to_the_client_that_made_it() {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig {
            audit_log: omnimem_engine::AuditLevel::Writes,
            ..EngineConfig::default()
        },
    ));
    let (base, shutdown) = start_engine(engine.clone(), Some("s3cret"), Vec::new()).await;
    let mut s = session(&base, Some("s3cret"));
    s.initialise().await;
    let (_, stored) = s
        .call(
            "remember",
            json!({"content": "an audited memory", "mode": "raw"}),
        )
        .await;
    let key = stored["key"].as_str().unwrap().to_owned();
    let (_, archived) = s
        .call(
            "archive",
            json!({"key_or_query": key, "reason": "done with it"}),
        )
        .await;
    assert!(archived["affected"].is_array(), "{archived}");
    // Reads leave nothing behind.
    s.call("recall", json!({"query": "an audited memory"}))
        .await;
    let (_, explained) = s.call("explain_memory", json!({"key": key})).await;

    let rows = engine
        .store()
        .audit_entries(&omnimem_store::AuditQuery::default())
        .unwrap();
    assert_eq!(rows.len(), 2, "{rows:#?}");
    for row in &rows {
        assert_eq!(row.actor, "mcp");
        // The name the client gave in `initialize` (a shared bearer token has no OAuth id).
        assert_eq!(row.client, "test");
    }
    assert_eq!(rows[0].action, "transition");
    assert_eq!(rows[0].reason, "done with it");
    assert_eq!(explained["history"][0]["client"], "test");
    assert_eq!(explained["history"].as_array().unwrap().len(), 2);
    shutdown.cancel();
}

/// Planted in a submitted turn. In pieces so the repository's own secret
/// scan passes this file; made up, never live.
const CANARY: &str = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");

#[tokio::test]
async fn an_agent_can_report_its_own_session_and_a_secret_in_it_goes_no_further() {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig {
            audit_log: omnimem_engine::AuditLevel::Full,
            ..EngineConfig::default()
        },
    ));
    let (base, shutdown) = start_engine(engine.clone(), None, Vec::new()).await;
    let mut s = session(&base, None);
    s.initialise().await;
    let tools = s.rpc("tools/list", json!({})).await;
    let listed = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 50, "the 50th tool");
    let tool = listed
        .iter()
        .find(|t| t["name"] == "submit_session_log")
        .expect("it is listed");
    assert!(tool["inputSchema"]["properties"]["turns"].is_object());

    let report = json!({
        "client": "claude-ai",
        "model": "claude-opus-5-5",
        "project": "tide-tables",
        "turns": [
            {"role": "user", "text": format!("Deploy it. The token is {CANARY}.")},
            {"role": "assistant", "text": "Deploying.", "tool": "run_command", "input": format!("flyctl deploy --access-token {CANARY}"),
             "output": format!("Error: 503 from the registry (token {CANARY})"), "outcome": "error", "exit_code": 1},
            {"role": "assistant", "text": "The registry is refusing the push."},
        ],
    });
    let (is_error, done) = s.call("submit_session_log", report.clone()).await;
    assert!(!is_error, "{done}");
    assert_eq!(done["status"], "recorded");
    assert_eq!(done["turns"], 3);
    // Nothing in the answer says what the gate found: a count of what was
    // redacted would confirm a guess at a secret OmniMem knows.
    assert!(done.get("redacted").is_none(), "{done}");
    assert_eq!(
        done["signals"], 2,
        "the failure, and that the session ended on it"
    );
    assert!(
        !done.to_string().contains(CANARY),
        "the answer echoed a secret"
    );

    // Recorded as the agent's own account, which counts half.
    let session_id = done["session_id"].as_str().unwrap();
    let recorded = engine
        .store()
        .transcript_session_lookup("claude-ai", session_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (recorded.origin, recorded.project.as_str()),
        (omnimem_store::Origin::AgentReported, "tide-tables")
    );
    assert_eq!(recorded.models, ["claude-opus-5-5"]);

    // The same report again is the same session.
    let (_, again) = s.call("submit_session_log", report).await;
    assert_eq!(again["status"], "already_recorded");
    assert_eq!(engine.store().transcript_session_count().unwrap(), 1);

    // Nothing the store holds has the secret in it, the audit log at its
    // fullest included.
    let dump = engine.store().dump().unwrap();
    let all = format!(
        "{}{}{}",
        serde_json::to_string(&dump.data).unwrap(),
        serde_json::to_string(&dump.daydream).unwrap(),
        serde_json::to_string(&engine.store().export_audit().unwrap()).unwrap()
    );
    assert!(
        !all.contains(CANARY) && !all.contains(&CANARY[8..24]),
        "a submitted secret reached the store"
    );
    assert!(all.contains("[redacted:"));

    // What isn't a report is refused, without repeating it.
    let (bad, message) = s
        .call(
            "submit_session_log",
            json!({"client": "netscape", "turns": [{"role": "user", "text": CANARY}]}),
        )
        .await;
    assert!(bad);
    assert!(
        message.to_string().contains("client must be one of")
            && !message.to_string().contains(CANARY)
    );
    // Arguments of the wrong shape are refused in OmniMem's own words: the
    // parser's would quote the value, which is session text.
    let (wrong, message) = s
        .call(
            "submit_session_log",
            json!({"client": "lumo", "turns": format!("the whole session as one string, {CANARY}")}),
        )
        .await;
    assert!(wrong);
    assert!(
        message.to_string().contains("turns is a list") && !message.to_string().contains(CANARY),
        "{message}"
    );
    let (empty, _) = s
        .call("submit_session_log", json!({"client": "lumo", "turns": []}))
        .await;
    assert!(empty);
    shutdown.cancel();
}

#[tokio::test]
async fn a_bearer_token_is_required_when_configured() {
    let (base, shutdown) = start(Some("s3cret")).await;

    let mut anonymous = session(&base, None);
    let (status, _) = anonymous
        .post(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .await;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);

    let mut wrong = session(&base, Some("guess"));
    let (status, _) = wrong
        .post(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .await;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);

    let mut authorised = session(&base, Some("s3cret"));
    assert_eq!(
        authorised.initialise().await["result"]["serverInfo"]["name"],
        "omnimem"
    );

    let health = reqwest::get(format!("{base}/healthz")).await.unwrap();
    assert!(
        health.status().is_success(),
        "the health check needs no token"
    );

    // Every method on /mcp sits behind the token, not only POST: the GET
    // event stream and DELETE (session close) included.
    let client = reqwest::Client::new();
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let response = client
            .request(method.clone(), format!("{base}/mcp"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{method} /mcp without a token"
        );
    }
    shutdown.cancel();
}

async fn post_as_host(base: &str, host: &str, token: Option<&str>) -> reqwest::StatusCode {
    let mut request = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("host", host)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}"#);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.send().await.unwrap().status()
}

#[tokio::test]
async fn a_host_that_isnt_allowed_gets_421_before_authentication() {
    let (base, shutdown) = start(Some("s3cret")).await;
    // Without a token too, so a probe can't mistake the 401 for health.
    for token in [None, Some("s3cret")] {
        assert_eq!(
            post_as_host(&base, "mcp.example.com", token).await,
            reqwest::StatusCode::MISDIRECTED_REQUEST
        );
    }
    let port = base.rsplit(':').next().unwrap();
    assert!(
        post_as_host(&base, &format!("localhost:{port}"), Some("s3cret"))
            .await
            .is_success()
    );
    shutdown.cancel();
}

#[tokio::test]
async fn allowed_hosts_take_a_port_and_a_wildcard() {
    let (base, shutdown) = start_with(
        Some("s3cret"),
        vec!["10.0.0.5:8765".into(), "mcp.example.com".into()],
    )
    .await;
    let ok = |s: reqwest::StatusCode| s.is_success();
    assert!(ok(
        post_as_host(&base, "10.0.0.5:8765", Some("s3cret")).await
    ));
    assert!(ok(post_as_host(
        &base,
        "mcp.example.com:443",
        Some("s3cret")
    )
    .await));
    assert!(!ok(
        post_as_host(&base, "10.0.0.5:9999", Some("s3cret")).await
    ));
    shutdown.cancel();

    // `*.example.com`: rmcp has no wildcards, so its own check must stand
    // aside, or every name under the domain gets its 403.
    let (base, shutdown) = start_with(Some("s3cret"), vec!["*.trycloudflare.com".into()]).await;
    assert!(ok(post_as_host(
        &base,
        "a-b-c.trycloudflare.com",
        Some("s3cret")
    )
    .await));
    assert_eq!(
        post_as_host(&base, "evil.example", Some("s3cret")).await,
        reqwest::StatusCode::MISDIRECTED_REQUEST
    );
    shutdown.cancel();

    let (base, shutdown) = start_with(Some("s3cret"), vec!["*".into()]).await;
    assert!(ok(
        post_as_host(&base, "anything.example", Some("s3cret")).await
    ));
    shutdown.cancel();
}

/// `MCP_ALLOWED_ORIGINS` reaches both origin checks in front of `/mcp`, the
/// guard and rmcp's own: an initialize from a browser on chat.mistral.ai is
/// refused without it and answered with it.
#[tokio::test]
async fn an_allowed_origin_reaches_mcp_through_both_checks() {
    async fn initialize_from_mistral(extra_origins: Vec<String>) -> (u16, String) {
        let engine = Arc::new(Engine::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(Words),
            EngineConfig::default(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = ServerConfig {
            port,
            auth_token: Some("s3cret".into()),
            extra_origins,
            ..ServerConfig::default()
        };
        let shutdown = CancellationToken::new();
        tokio::spawn(serve(engine, config, Some(listener), shutdown.clone()));
        let response = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/mcp"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("authorization", "Bearer s3cret")
            .header("origin", "https://chat.mistral.ai")
            .body(
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "lechat", "version": "1"}}})
                    .to_string(),
            )
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = response.text().await.unwrap();
        shutdown.cancel();
        (status, body)
    }

    let (status, body) = initialize_from_mistral(Vec::new()).await;
    assert_eq!(status, 403, "{body}");
    for allowed in ["https://chat.mistral.ai", "HTTPS://Chat.Mistral.ai/"] {
        let (status, body) = initialize_from_mistral(vec![allowed.into()]).await;
        assert_eq!(status, 200, "{allowed}: {body}");
        assert_eq!(
            message(&body)["result"]["serverInfo"]["name"],
            "omnimem",
            "{allowed}"
        );
    }
}

#[tokio::test]
async fn the_bearer_scheme_may_be_written_in_lower_case() {
    let (base, shutdown) = start(Some("s3cret")).await;
    let initialise = |authorization: &'static str| {
        let base = base.clone();
        async move {
            reqwest::Client::new()
                .post(format!("{base}/mcp"))
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("authorization", authorization)
                .body(r#"{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}"#)
                .send()
                .await
                .unwrap()
        }
    };
    assert!(initialise("bearer s3cret").await.status().is_success());
    assert!(initialise("Bearer  s3cret ").await.status().is_success());

    for wrong in ["Basic s3cret", "s3cret", "Bearer", "Bearer "] {
        let refused = initialise(wrong).await;
        assert_eq!(
            refused.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{wrong:?}"
        );
        assert_eq!(refused.headers()["www-authenticate"], "Bearer");
        assert_eq!(
            message(&refused.text().await.unwrap()),
            json!({"error": "invalid_token", "error_description": "Authentication required"})
        );
    }
    shutdown.cancel();
}

fn engine() -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig::default(),
    ))
}

#[tokio::test]
async fn without_a_listener_the_configured_address_is_bound_or_the_failure_names_it() {
    // A port something else holds: this test's own listener.
    let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = taken.local_addr().unwrap().port();
    let config = ServerConfig {
        port,
        ..ServerConfig::default()
    };
    let refused = serve(engine(), config.clone(), None, CancellationToken::new()).await;
    match refused {
        Err(omnimem_mcp::ServerError::Bind { addr, .. }) => {
            assert_eq!(addr, format!("127.0.0.1:{port}"));
        }
        other => panic!("expected the bind to fail, got {other:?}"),
    }

    // Once it is free, the same configuration serves there.
    drop(taken);
    let shutdown = CancellationToken::new();
    let served = tokio::spawn(serve(engine(), config, None, shutdown.clone()));
    let mut answered = false;
    for _ in 0..100 {
        if let Ok(response) = reqwest::get(format!("http://127.0.0.1:{port}/healthz")).await {
            assert_eq!(response.text().await.unwrap(), r#"{"status": "ok"}"#);
            answered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(answered, "nothing answered on the configured port");
    shutdown.cancel();
    assert!(matches!(served.await, Ok(Ok(()))));
}

#[tokio::test]
async fn a_bind_beyond_loopback_with_no_authentication_never_listens() {
    let config = ServerConfig {
        host: "0.0.0.0".into(),
        port: 0,
        ..ServerConfig::default()
    };
    let refused = serve(engine(), config, None, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .starts_with("refusing to start: MCP_HOST=0.0.0.0 is not loopback"),
        "{refused}"
    );
}

/// The settings panel's routes sit beside `/mcp`: inside the Host guard, and
/// outside the MCP token, which must never be what opens them.
#[tokio::test]
async fn routes_mounted_beside_mcp_get_the_host_guard_but_not_the_mcp_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = ServerConfig {
        port,
        auth_token: Some("s3cret".into()),
        ..ServerConfig::default()
    };
    let panel = axum::Router::new().route(
        "/admin/ping",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            // What the panel would see of an MCP credential: it is passed
            // through untouched, and it is the panel that must ignore it.
            if headers.contains_key("authorization") {
                "pong, with a token"
            } else {
                "pong"
            }
        }),
    );
    let shutdown = CancellationToken::new();
    tokio::spawn(omnimem_mcp::serve_with(
        engine(),
        config,
        Some(listener),
        shutdown.clone(),
        Some(panel),
    ));
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    let open = client
        .get(format!("{base}/admin/ping"))
        .send()
        .await
        .unwrap();
    assert_eq!(open.status(), reqwest::StatusCode::OK);
    assert_eq!(open.text().await.unwrap(), "pong");

    let foreign = client
        .get(format!("{base}/admin/ping"))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), reqwest::StatusCode::MISDIRECTED_REQUEST);
    let cross_site = client
        .get(format!("{base}/admin/ping"))
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(cross_site.text().await.unwrap(), "Forbidden Origin");

    // And /mcp beside it still wants its token.
    let mut anonymous = session(&base, None);
    let (status, _) = anonymous
        .post(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .await;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    shutdown.cancel();
}

/// Listening on every interface with only loopback names allowed: a remote
/// client's Host is refused with 421, which the startup hint explains.
#[tokio::test]
async fn a_server_on_every_interface_still_answers_only_to_the_names_it_goes_by() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = ServerConfig {
        host: "0.0.0.0".into(),
        port,
        auth_token: Some("s3cret".into()),
        ..ServerConfig::default()
    };
    let shutdown = CancellationToken::new();
    tokio::spawn(serve(engine(), config, Some(listener), shutdown.clone()));
    let base = format!("http://127.0.0.1:{port}");
    assert_eq!(
        post_as_host(&base, "192.0.2.10:8765", Some("s3cret")).await,
        reqwest::StatusCode::MISDIRECTED_REQUEST
    );
    // The wildcard address is not a name anyone is reached by.
    assert_eq!(
        post_as_host(&base, "0.0.0.0", Some("s3cret")).await,
        reqwest::StatusCode::MISDIRECTED_REQUEST
    );
    assert!(
        post_as_host(&base, &format!("127.0.0.1:{port}"), Some("s3cret"))
            .await
            .is_success()
    );
    shutdown.cancel();
}

/// OAuth over a real connection, with and without the shared token beside
/// it: discovery needs neither, and `/mcp` says where to sign in.
#[tokio::test]
async fn oauth_is_served_over_a_real_connection() {
    for auth_token in [None, Some("s3cret".to_owned())] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = ServerConfig {
            port,
            auth_token: auth_token.clone(),
            oauth: omnimem_mcp::OAuthSetup::On(omnimem_mcp::OAuthConfig::new(
                format!("http://127.0.0.1:{port}"),
                "admin",
                "secret123",
            )),
            ..ServerConfig::default()
        };
        let shutdown = CancellationToken::new();
        tokio::spawn(serve(engine(), config, Some(listener), shutdown.clone()));
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();

        let resource = client
            .get(format!("{base}/.well-known/oauth-protected-resource/mcp"))
            .send()
            .await
            .unwrap();
        assert_eq!(resource.status(), reqwest::StatusCode::OK);
        assert_eq!(
            message(&resource.text().await.unwrap())["resource"],
            format!("{base}/mcp")
        );

        let unauthenticated = client.post(format!("{base}/mcp")).send().await.unwrap();
        assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthenticated.headers()["www-authenticate"]
                .to_str()
                .unwrap(),
            format!(
                r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource/mcp""#
            )
        );

        // A registration is counted against the address it came from.
        let registered = client
            .post(format!("{base}/register"))
            .header("content-type", "application/json")
            .body(r#"{"redirect_uris": ["http://localhost:3000/cb"]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(registered.status(), reqwest::StatusCode::CREATED);

        if let Some(token) = auth_token {
            assert!(
                post_as_host(&base, &format!("127.0.0.1:{port}"), Some(&token))
                    .await
                    .is_success()
            );
        }
        shutdown.cancel();
    }
}
