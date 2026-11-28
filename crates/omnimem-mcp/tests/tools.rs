//! Every tool, called over a real MCP session: what each answers, what an
//! invalid argument gets, and what the server counts about the call.

use std::path::PathBuf;
use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{ServerConfig, serve};
use omnimem_store::Store;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// A word the test embedder refuses, to see what a failure inside the
/// engine looks like to a client.
const UNEMBEDDABLE: &str = "unembeddable";

struct Words;

impl TextEmbedder for Words {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        if texts.iter().any(|t| t.contains(UNEMBEDDABLE)) {
            return Err("the model fell over".into());
        }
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

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omnimem-mcp-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start(config: EngineConfig) -> (Arc<Engine>, Session, CancellationToken) {
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig {
            skill_scan_interval_hours: 0.0,
            ..config
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = ServerConfig {
        port,
        ..ServerConfig::default()
    };
    let shutdown = CancellationToken::new();
    tokio::spawn(serve(
        engine.clone(),
        config,
        Some(listener),
        shutdown.clone(),
    ));
    let mut session = Session {
        client: reqwest::Client::new(),
        base: format!("http://127.0.0.1:{port}"),
        id: None,
        next_id: 0,
    };
    session.initialise("2025-06-18").await;
    (engine, session, shutdown)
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

    async fn initialise(&mut self, protocol: &str) -> Value {
        let init = self
            .rpc(
                "initialize",
                json!({"protocolVersion": protocol, "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
            )
            .await;
        self.post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        init
    }

    /// A tool's answer, and whether it was a tool error.
    async fn call(&mut self, tool: &str, arguments: Value) -> (bool, Value) {
        let reply = self
            .rpc("tools/call", json!({"name": tool, "arguments": arguments}))
            .await;
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool} gave no text: {reply}"))
            .to_owned();
        let is_error = result["isError"].as_bool().unwrap_or(false);
        (
            is_error,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// A call that has to succeed.
    async fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let (is_error, answer) = self.call(tool, arguments).await;
        assert!(!is_error, "{tool} failed: {answer}");
        answer
    }

    /// A call that has to be refused, and what the agent is told.
    async fn refused(&mut self, tool: &str, arguments: Value) -> String {
        let (is_error, answer) = self.call(tool, arguments).await;
        assert!(is_error, "{tool} should have been refused: {answer}");
        answer
            .as_str()
            .map_or_else(|| answer.to_string(), str::to_owned)
    }
}

const TIDES: &str = "the tide tables service caches harbour data in sqlite";

#[tokio::test]
async fn a_memory_is_stored_found_changed_and_forgotten() {
    let (_, mut s, stop) = start(EngineConfig::default()).await;

    let stored = s
        .ok(
            "remember",
            json!({
                "content": TIDES, "project": "tide-tables", "tags": ["rust", "decision"],
                "mode": "raw", "licence": "open", "provenance": "asserted",
                "valid_from": "2026-04-01T00:00:00Z",
            }),
        )
        .await;
    let key = stored["key"].as_str().unwrap().to_owned();
    assert_eq!(
        stored,
        json!({
            "key": key, "namespace": "episodic", "licence": "open", "provenance": "asserted",
            "valid_from": "1775001600.0",
        })
    );

    // The same words again are a duplicate unless the caller insists.
    let again = json!({"content": TIDES, "project": "tide-tables", "mode": "raw"});
    assert_eq!(
        s.ok("remember", again.clone()).await,
        json!({
            "status": "duplicate_found", "existing_key": key, "existing_content": TIDES,
            "similarity": 1.0,
        })
    );
    let mut forced = again;
    forced["force"] = json!(true);
    let copy = s.ok("remember", forced).await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(copy, key);
    let duplicates = s
        .ok(
            "find_duplicates",
            json!({"threshold": 0.9, "project_filter": "tide-tables"}),
        )
        .await;
    assert_eq!(duplicates["namespace"], "episodic");
    let cluster: Vec<&str> = duplicates["clusters"][0]["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["key"].as_str())
        .collect();
    assert_eq!(cluster, [key.as_str(), copy.as_str()]);
    assert_eq!(
        s.refused("find_duplicates", json!({"namespace": "nonsense"}))
            .await,
        "Invalid namespace 'nonsense'. Must be one of: episodic, knowledge, preference, project"
    );

    // Forgetting shows what would go before anything does.
    let preview = s.ok("forget", json!({"key_or_query": copy})).await;
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["targets"], json!([{"key": copy, "content": TIDES}]));
    assert!(preview["hint"].as_str().unwrap().contains("confirm=true"));
    assert_eq!(
        s.ok("forget", json!({"key_or_query": copy, "confirm": true}))
            .await,
        json!({"status": "deleted", "deleted_keys": [copy]})
    );

    let hits = s
        .ok(
            "recall",
            json!({
                "query": TIDES, "top_k": 3, "namespaces": ["episodic"],
                "project_filter": "tide-tables", "expand_queries": false,
            }),
        )
        .await;
    let hits = hits.as_array().unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let hit = &hits[0];
    assert_eq!(hit["key"], key.as_str());
    assert_eq!(hit["content"], TIDES);
    assert_eq!(hit["tags"], json!(["rust", "decision"]));
    assert_eq!(
        (&hit["trust"], &hit["licence"], &hit["provenance"]),
        (&json!("accepted"), &json!("open"), &json!("asserted"))
    );
    assert_eq!(hit["valid_from"], "2026-04-01T00:00:00Z");
    assert!(hit["similarity"].as_f64().unwrap() > 0.9, "{hit}");
    assert!(hit.get("valid_to").is_none(), "{hit}");

    // Bi-temporal: before it was true, and before OmniMem knew it.
    let early = json!({"query": TIDES, "valid_at": "2026-01-01T00:00:00Z"});
    assert_eq!(s.ok("recall", early).await, json!([]));
    let unknown = json!({"query": TIDES, "known_at": "2020-01-01T00:00:00Z"});
    assert_eq!(s.ok("recall", unknown.clone()).await, json!([]));
    assert_eq!(
        s.ok("recall_index", unknown).await,
        json!({"results": [], "token_estimate": {"index": 0, "full": 0}})
    );
    for tool in ["recall", "recall_index"] {
        let refused = s
            .refused(tool, json!({"query": TIDES, "valid_at": "zz"}))
            .await;
        assert!(
            refused.starts_with("Could not read valid_at 'zz' as a date."),
            "{tool}: {refused}"
        );
    }

    let index = s
        .ok(
            "recall_index",
            json!({
                "query": TIDES, "top_k": 2, "namespaces": ["episodic"],
                "project_filter": "tide-tables", "snippet_length": 50, "expand_queries": false,
            }),
        )
        .await;
    let listed = &index["results"][0];
    assert_eq!(listed["key"], key.as_str());
    assert_eq!(
        listed["snippet"],
        "the tide tables service caches harbour data in sql..."
    );
    assert!(listed.get("content").is_none(), "an index holds no content");
    assert!(index["token_estimate"]["index"].as_i64().unwrap() > 0);

    let detail = s
        .ok("recall_detail", json!({"keys": [key, "mem:episodic:nope"]}))
        .await;
    assert_eq!(detail[0]["content"], TIDES);
    assert_eq!(detail[0]["valid_from"], "2026-04-01T00:00:00Z");
    assert_eq!(
        detail[1],
        json!({"key": "mem:episodic:nope", "status": "not_found"})
    );

    let transition = |from: &str, to: &str, score: f64| {
        json!({"affected": [{
            "key": key, "previous_state": from, "new_state": to, "surface_score": score,
        }]})
    };
    assert_eq!(
        s.ok(
            "deprioritise",
            json!({"key_or_query": key, "reason": "superseded", "reinstate_hints": ["harbour"]}),
        )
        .await,
        transition("active", "deprioritised", 0.2)
    );
    assert_eq!(
        s.ok("reinstate", json!({"key_or_query": key})).await,
        transition("deprioritised", "active", 1.0)
    );
    assert_eq!(
        s.ok("archive", json!({"key_or_query": key})).await,
        transition("active", "archived", 0.0)
    );
    assert_eq!(
        s.ok("reinstate", json!({"key_or_query": key})).await,
        transition("archived", "active", 1.0)
    );
    assert!(
        s.refused("deprioritise", json!({"key_or_query": key}))
            .await
            .contains("missing field `reason`")
    );

    assert_eq!(
        s.ok(
            "retag",
            json!({"key": key, "add": ["sqlite"], "remove": ["decision"]})
        )
        .await,
        json!({
            "status": "updated", "key": key, "tags": ["rust", "sqlite"],
            "previous_tags": ["rust", "decision"],
        })
    );
    assert_eq!(
        s.ok("retag", json!({"key": key, "tags": ["rust", "gotcha"]}))
            .await["tags"],
        json!(["rust", "gotcha"])
    );
    assert_eq!(
        s.refused("retag", json!({"key": key})).await,
        "Nothing to do — pass tags, add, or remove"
    );

    assert_eq!(
        s.ok(
            "set_licence",
            json!({"licence": "restricted", "keys": [key], "note": "vendor material"})
        )
        .await,
        json!({
            "licence": "restricted", "licence_note": "vendor material", "classified": 1,
            "keys": [key],
        })
    );
    let bogus = s
        .ok("set_licence", json!({"licence": "bogus", "keys": [key]}))
        .await;
    assert!(
        bogus["error"]
            .as_str()
            .unwrap()
            .starts_with("Unrecognised licence 'bogus'."),
        "{bogus}"
    );
    assert_eq!(
        s.ok(
            "set_provenance",
            json!({"provenance": "concluded", "keys": [key]})
        )
        .await,
        json!({"provenance": "concluded", "classified": 1, "keys": [key]})
    );
    assert_eq!(
        s.ok(
            "set_provenance",
            json!({"provenance": "guessed", "keys": [key]})
        )
        .await,
        json!({"error": "Unrecognised provenance 'guessed'. Use one of retrieved, concluded, asserted."})
    );

    // Ending its validity leaves it findable for the time it was true.
    assert_eq!(
        s.ok(
            "end_validity",
            json!({"key": key, "valid_to": "2026-06-01T00:00:00Z", "reason": "moved to postgres"})
        )
        .await,
        json!({"status": "ended", "key": key, "valid_to": "2026-06-01T00:00:00Z"})
    );
    assert_eq!(
        s.refused("end_validity", json!({"key": "mem:episodic:nope"}))
            .await,
        "Memory key not found: mem:episodic:nope"
    );
    let during = json!({"query": TIDES, "valid_at": "2026-05-01T00:00:00Z"});
    assert_eq!(s.ok("recall", during).await[0]["key"], key.as_str());
    let after = json!({"query": TIDES, "valid_at": "2026-07-01T00:00:00Z"});
    assert_eq!(s.ok("recall", after).await, json!([]));

    let explained = s.ok("explain_memory", json!({"key": key})).await;
    assert_eq!(explained["status"], "found");
    assert_eq!(explained["tags"], json!(["rust", "gotcha"]));
    assert_eq!(
        (&explained["licence"], &explained["provenance"]),
        (&json!("restricted"), &json!("concluded"))
    );
    assert_eq!(explained["reinstate_hints"], json!(["harbour"]));
    assert_eq!(explained["valid_to"], "2026-06-01T00:00:00Z");
    let history = explained["history"].as_array().unwrap();
    assert!(
        history
            .iter()
            .any(|h| h["reason"] == "superseded" && h["client"] == "test"),
        "{history:?}"
    );

    let why = s.ok("why_did_you_mention", json!({"query": TIDES})).await;
    assert_eq!(why["status"], "found");
    assert_eq!(why["log_query"], TIDES);

    let document = s
        .ok(
            "remember_document",
            json!({
                "content": "First paragraph about lighthouse rota planning.\n\nSecond paragraph \
                    about foghorn maintenance schedules.\n\nThird paragraph about buoy painting.",
                "project": "tide-tables", "tags": ["docs"], "mode": "raw", "chunk_size": 60,
                "licence": "restricted", "provenance": "retrieved",
            }),
        )
        .await;
    assert_eq!(document["chunks_stored"], 3, "{document}");
    assert_eq!(document["keys"].as_array().unwrap().len(), 3);
    assert_eq!(
        (
            &document["namespace"],
            &document["mode"],
            &document["licence"]
        ),
        (&json!("episodic"), &json!("raw"), &json!("restricted"))
    );
    assert_eq!(document["provenance"], "retrieved");
    assert!(
        s.refused(
            "remember_document",
            json!({"content": "words", "chunk_strategy": "by-vibes"})
        )
        .await
        .contains("chunk_strategy")
    );

    let audit = s
        .ok(
            "memory_audit",
            json!({
                "project": "tide-tables", "namespace": "episodic", "include_archived": true,
                "limit": 2, "offset": 1,
            }),
        )
        .await;
    assert_eq!(
        audit["summary"],
        json!({"active": 4, "deprioritised": 0, "archived": 0, "deleted": 0})
    );
    assert_eq!(audit["trust"], json!({"accepted": 4}));
    assert_eq!(
        (&audit["matching_total"], &audit["offset"], &audit["limit"]),
        (&json!(4), &json!(1), &json!(2))
    );
    assert_eq!(
        (&audit["returned"], &audit["has_more"]),
        (&json!(2), &json!(true))
    );
    let everything = s.ok("memory_audit", json!({})).await;
    assert_eq!(
        (&everything["limit"], &everything["offset"]),
        (&json!(100), &json!(0))
    );
    assert_eq!(everything["has_more"], false);

    let reindexed = s.ok("reindex", json!({"namespace": "episodic"})).await;
    assert_eq!(reindexed["status"], "ok");
    assert_eq!(
        reindexed["reindexed"],
        json!([{
            "namespace": "episodic", "before_num_docs": 4, "after_num_docs": 4,
            "actual_records": 4, "removed_phantoms": 0,
        }])
    );
    let all = s.ok("reindex", json!({})).await;
    assert_eq!(all["reindexed"].as_array().unwrap().len(), 5);
    stop.cancel();
}

#[tokio::test]
async fn a_topic_is_suppressed_listed_and_let_back() {
    let (_, mut s, stop) = start(EngineConfig::default()).await;
    assert_eq!(
        s.ok("list_suppressions", json!({})).await,
        json!({"suppressed_topics": []})
    );
    assert_eq!(
        s.ok(
            "suppress_topic",
            json!({"topic": "foghorn", "reason": "too loud"})
        )
        .await,
        json!({"topic": "foghorn", "reason": "too loud"})
    );
    s.ok("suppress_topic", json!({"topic": "bilge"})).await;
    assert_eq!(
        s.ok("list_suppressions", json!({})).await,
        json!({"suppressed_topics": ["bilge", "foghorn"], "reasons": {"foghorn": "too loud"}})
    );
    assert_eq!(
        s.ok("unsuppress_topic", json!({"topic": "foghorn"})).await,
        json!({"topic": "foghorn"})
    );
    assert_eq!(
        s.ok("list_suppressions", json!({})).await,
        json!({"suppressed_topics": ["bilge"]})
    );
    assert!(
        s.refused("suppress_topic", json!({}))
            .await
            .contains("missing field `topic`")
    );
    stop.cancel();
}

#[tokio::test]
async fn experience_and_dead_ends_are_recorded_and_warned_about() {
    let (_, mut s, stop) = start(EngineConfig::default()).await;
    let key = s
        .ok(
            "remember",
            json!({"content": TIDES, "project": "tide-tables", "mode": "raw"}),
        )
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        s.ok("warn_if_abandoned", json!({"query": "redis-cache"}))
            .await,
        json!({"status": "clear"})
    );

    let recorded = s
        .ok(
            "record_experience",
            json!({
                "key": key, "effort_score": 4, "outcome": "pivoted", "iterations": 3,
                "abandoned_approaches": [
                    {"name": "redis-cache", "type": "library", "reason": "needs a second process"},
                ],
                "breakthrough": "sqlite in process", "gotchas": "wal mode needs a checkpoint",
                "lesson": "prefer in-process stores for small services",
            }),
        )
        .await;
    assert_eq!(
        (
            &recorded["key"],
            &recorded["effort_score"],
            &recorded["outcome"]
        ),
        (&json!(key), &json!(4), &json!("pivoted"))
    );
    assert!(recorded["experience_weight"].as_f64().unwrap() > 1.0);
    assert_eq!(
        s.refused(
            "record_experience",
            json!({"key": key, "effort_score": 9, "outcome": "pivoted"})
        )
        .await,
        "effort_score must be 1-5, got 9"
    );

    let logged = s
        .ok(
            "log_abandoned",
            json!({"key": key, "name": "memcached", "type": "tool", "reason": "no persistence"}),
        )
        .await;
    assert_eq!(logged["abandoned_count"], 2);
    assert_eq!(logged["latest_entry"]["name"], "memcached");
    assert_eq!(logged["latest_entry"]["type"], "tool");
    assert!(
        s.refused(
            "log_abandoned",
            json!({"key": key, "name": "memcached", "kind": "tool", "reason": "no persistence"})
        )
        .await
        .contains("missing field `type`"),
        "the argument keeps 6.x's name"
    );

    let experience = s.ok("get_experience", json!({"key": key})).await;
    assert_eq!(experience["status"], "found");
    assert_eq!(experience["iterations"], 3);
    assert_eq!(experience["breakthrough"], "sqlite in process");
    assert_eq!(experience["gotchas"], "wal mode needs a checkpoint");
    assert_eq!(
        experience["lesson"],
        "prefer in-process stores for small services"
    );
    let names: Vec<&str> = experience["abandoned_approaches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert_eq!(names, ["redis-cache", "memcached"]);

    let graveyard = json!([
        {"name": "redis-cache", "type": "library", "reason": "needs a second process", "effort_score": 4},
        {"name": "memcached", "type": "tool", "reason": "no persistence", "effort_score": 4},
    ]);
    for arguments in [json!({"project": "tide-tables"}), json!({})] {
        let summary = s.ok("experience_summary", arguments).await;
        assert_eq!(summary["memories_with_experience"], 1);
        assert_eq!(summary["average_effort_score"], 4.0);
        assert_eq!(
            summary["outcome_breakdown"],
            json!({"succeeded": 0, "pivoted": 1, "abandoned": 0})
        );
        assert_eq!(summary["top_5_most_effortful"][0]["key"], key.as_str());
        assert_eq!(summary["graveyard"], graveyard);
    }
    assert_eq!(
        s.ok("experience_summary", json!({"project": "elsewhere"}))
            .await["memories_with_experience"],
        0
    );

    assert_eq!(
        s.ok("warn_if_abandoned", json!({"query": "redis-cache"}))
            .await,
        json!({"status": "warning", "matches": [{
            "memory_key": key, "abandoned_name": "redis-cache",
            "reason": "needs a second process", "effort_score": 4, "project": "tide-tables",
        }]})
    );
    assert_eq!(
        s.ok("warn_if_abandoned", json!({"query": "postgres"}))
            .await,
        json!({"status": "clear"})
    );
    stop.cancel();
}

#[tokio::test]
async fn a_project_has_context_domains_and_bulk_changes() {
    let (_, mut s, stop) = start(EngineConfig::default()).await;
    let key = s
        .ok(
            "remember",
            json!({"content": TIDES, "project": "tide-tables", "tags": ["rust", "sqlite"], "mode": "raw"}),
        )
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();

    // No project declares the domain yet, which the answer says outright.
    let unrouted = s
        .ok(
            "recall",
            json!({"query": TIDES, "domain_filter": ["sailing"]}),
        )
        .await;
    assert_eq!(unrouted[0]["result_type"], "domain_filter_notice");
    assert_eq!(unrouted[0]["applied"], false);
    assert_eq!(unrouted[0]["unmatched_domains"], json!(["sailing"]));
    assert_eq!(unrouted[1]["key"], key.as_str());

    // Domains as a list, and as one comma-separated string.
    assert_eq!(
        s.ok(
            "set_project_context",
            json!({
                "project_name": "tide-tables", "description": "Harbour tide predictions",
                "stack": "rust, sqlite", "goals": "ship v1", "current_state": "prototype",
                "notes": "ask the harbour master", "domains": ["rust", "sailing"],
            })
        )
        .await,
        json!({"project_name": "tide-tables", "domains": ["rust", "sailing"]})
    );
    assert_eq!(
        s.ok(
            "set_project_context",
            json!({
                "project_name": "chart room", "description": "Paper charts", "stack": "python",
                "goals": "scan them", "current_state": "idea", "domains": "sailing, paper",
            })
        )
        .await,
        json!({"project_name": "chart room", "domains": ["sailing", "paper"]})
    );
    assert!(
        s.refused(
            "set_project_context",
            json!({"project_name": "half", "description": "no stack or goals"})
        )
        .await
        .starts_with("Invalid arguments: missing field")
    );

    let context = s
        .ok(
            "get_project_context",
            json!({"project_name": "tide-tables"}),
        )
        .await;
    assert_eq!(context["status"], "found");
    assert_eq!(context["stack"], "rust, sqlite");
    assert_eq!(context["goals"], "ship v1");
    assert_eq!(context["current_state"], "prototype");
    assert_eq!(context["notes"], "ask the harbour master");
    assert_eq!(context["domains"], json!(["rust", "sailing"]));
    assert_eq!(
        s.ok("get_project_context", json!({"project_name": "nope"}))
            .await,
        json!({"status": "not_found"})
    );

    let projects = s.ok("list_projects", json!({})).await;
    let names: Vec<&str> = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["project_name"].as_str())
        .collect();
    assert_eq!(names, ["chart room", "tide-tables"]);
    let rust = s.ok("list_projects", json!({"domain": "rust"})).await;
    assert_eq!(rust["domain"], "rust");
    assert_eq!(rust["projects"].as_array().unwrap().len(), 1);
    assert_eq!(rust["projects"][0]["project_name"], "tide-tables");

    // A domain routes recall to the projects that declare it, and one that
    // nobody declares is reported, not dropped quietly.
    let routed = s
        .ok(
            "recall",
            json!({"query": TIDES, "domain_filter": ["rust", "astrology"]}),
        )
        .await;
    assert_eq!(routed[0]["applied"], true);
    assert_eq!(routed[0]["projects"], json!(["tide-tables"]));
    assert_eq!(routed[0]["unmatched_domains"], json!(["astrology"]));
    assert_eq!(routed[1]["key"], key.as_str());
    let nowhere = s
        .ok(
            "recall_index",
            json!({"query": TIDES, "project_filter": "tide-tables", "domain_filter": "paper"}),
        )
        .await;
    assert_eq!(nowhere["results"], json!([]));
    assert_eq!(nowhere["domain_filter"]["applied"], true);
    assert_eq!(nowhere["domain_filter"]["projects"], json!([]));

    let suggested = s
        .ok(
            "compile_project_domains",
            json!({"project_name": "tide-tables"}),
        )
        .await;
    assert_eq!(suggested["status"], "compiled");
    assert_eq!(suggested["existing_domains"], json!(["rust", "sailing"]));
    assert_eq!(suggested["suggested_domains"], json!(["sqlite"]));
    assert!(suggested.get("auto_saved").is_none(), "{suggested}");
    let saved = s
        .ok(
            "compile_project_domains",
            json!({"project_name": "tide-tables", "auto_save": true}),
        )
        .await;
    assert_eq!(saved["auto_saved"], true);
    assert_eq!(
        s.ok(
            "get_project_context",
            json!({"project_name": "tide-tables"})
        )
        .await["domains"],
        json!(["rust", "sailing", "sqlite"])
    );

    assert_eq!(
        s.ok(
            "update_project_state",
            json!({"project_name": "tide-tables", "current_state": "beta", "notes": "charts next"})
        )
        .await,
        json!({"project_name": "tide-tables"})
    );
    assert_eq!(
        s.ok(
            "update_project_state",
            json!({"project_name": "nope", "current_state": "beta"})
        )
        .await,
        json!({"status": "not_found"})
    );

    let draft = s
        .ok(
            "compile_project_context",
            json!({"project_name": "tide-tables"}),
        )
        .await;
    assert_eq!(draft["memory_count"], 1);
    assert_eq!(draft["draft"]["current_state"], TIDES);
    assert_eq!(draft["existing_context"]["current_state"], "beta");
    assert_eq!(draft["existing_context"]["notes"], "charts next");
    assert!(draft.get("auto_saved").is_none(), "{draft}");
    let compiled = s
        .ok(
            "compile_project_context",
            json!({"project_name": "tide-tables", "auto_save": true}),
        )
        .await;
    assert_eq!(compiled["auto_saved"], true);

    let briefing = s
        .ok(
            "briefing",
            json!({"project": "tide-tables", "include_knowledge": false}),
        )
        .await;
    assert_eq!(briefing["project_context"]["name"], "tide-tables");
    assert!(briefing.get("update_available").is_none(), "{briefing}");
    let general = s.ok("briefing", json!({})).await;
    assert!(general.get("project_context").is_none(), "{general}");

    // Bulk changes preview first, and leave the context alone unless asked.
    assert_eq!(
        s.ok(
            "deprioritise_project",
            json!({"project_name": "tide-tables"})
        )
        .await,
        json!({
            "status": "preview", "project_name": "tide-tables",
            "would_deprioritise": {"episodic": 1}, "total": 1,
            "note": "Call again with confirm=True to deprioritise.",
        })
    );
    assert_eq!(
        s.ok(
            "deprioritise_project",
            json!({
                "project_name": "tide-tables", "confirm": true, "reason": "on hold",
                "include_context": true,
            })
        )
        .await,
        json!({
            "status": "deprioritised", "project_name": "tide-tables",
            "deprioritised": {"episodic": 1, "project": 1}, "total": 2,
        })
    );
    assert_eq!(
        s.ok("reinstate_project", json!({"project_name": "tide-tables"}))
            .await["would_reinstate"],
        json!({"episodic": 1})
    );
    assert_eq!(
        s.ok(
            "reinstate_project",
            json!({"project_name": "tide-tables", "confirm": true, "include_context": true})
        )
        .await,
        json!({
            "status": "reinstated", "project_name": "tide-tables",
            "reinstated": {"episodic": 1, "project": 1}, "total": 2,
        })
    );
    let preview = s
        .ok("delete_project", json!({"project_name": "tide-tables"}))
        .await;
    assert_eq!(preview["status"], "preview", "{preview}");
    assert_eq!(
        s.ok(
            "delete_project",
            json!({"project_name": "tide-tables", "confirm": true, "include_context": true})
        )
        .await,
        json!({
            "status": "deleted", "project_name": "tide-tables",
            "deleted": {"episodic": 1, "project": 1}, "total": 2,
        })
    );
    assert_eq!(
        s.ok("delete_project", json!({"project_name": "tide-tables"}))
            .await,
        json!({"status": "not_found", "project_name": "tide-tables"})
    );
    assert_eq!(
        s.ok("recall_detail", json!({"keys": [key]})).await[0]["status"],
        "not_found"
    );
    stop.cancel();
}

#[tokio::test]
async fn the_store_is_backed_up_and_restored_and_reports_its_health() {
    let backups = scratch("backups");
    let (_, mut s, stop) = start(EngineConfig {
        backup_dir: backups.clone(),
        ..EngineConfig::default()
    })
    .await;
    assert_eq!(
        s.ok("version", json!({})).await,
        json!({"version": env!("CARGO_PKG_VERSION")})
    );
    assert_eq!(
        s.ok("list_backups", json!({})).await,
        json!({"backups": []})
    );
    let key = s
        .ok("remember", json!({"content": TIDES, "mode": "raw"}))
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();

    let health = s.ok("health", json!({})).await;
    assert_eq!(health["database_connected"], true);
    assert_eq!(health["model_loaded"], true);
    assert_eq!(health["records"]["episodic"], 1);
    assert_eq!(health["vectors"]["episodic"], 1);
    assert_eq!(s.ok("queue_status", json!({})).await, json!({"pending": 0}));

    let dump = s
        .ok("dump_to_file", json!({"filename": "before.json"}))
        .await;
    assert_eq!(dump["filename"], "before.json");
    assert!(backups.join("before.json").is_file());
    let total = dump["total_keys"].as_i64().unwrap();
    assert!(total >= 1, "{dump}");
    // Without a name the file is dated.
    let dated = s.ok("dump_to_file", json!({})).await;
    let name = dated["filename"].as_str().unwrap();
    assert!(
        name.starts_with("memory_backup_") && name.ends_with(".json"),
        "{name}"
    );
    let listed = s.ok("list_backups", json!({})).await;
    // Both were written within the same moment, so which comes first is
    // down to the file system's clock.
    let mut files: Vec<&str> = listed["backups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["filename"].as_str())
        .collect();
    files.sort_unstable();
    assert_eq!(files, ["before.json", name]);

    s.ok("forget", json!({"key_or_query": key, "confirm": true}))
        .await;
    // A restore is a dry run unless the caller says otherwise.
    let dry = s
        .ok("restore_from_file", json!({"filename": "before.json"}))
        .await;
    assert_eq!(dry["status"], "dry_run");
    assert_eq!(dry["total_keys_in_backup"], total);
    assert_eq!(dry["metadata"]["namespaces"]["episodic"], 1);
    assert_eq!(
        s.ok("recall_detail", json!({"keys": [key]})).await[0]["status"],
        "not_found"
    );
    let restored = s
        .ok(
            "restore_from_file",
            json!({"filename": "before.json", "dry_run": false}),
        )
        .await;
    assert_eq!(restored["status"], "restored");
    assert_eq!(restored["filename"], "before.json");
    assert_eq!(
        restored["restored_keys"].as_i64().unwrap() + restored["skipped_keys"].as_i64().unwrap(),
        total
    );
    assert_eq!(
        s.ok("recall_detail", json!({"keys": [key]})).await[0]["content"],
        TIDES
    );

    assert_eq!(
        s.ok("restore_from_file", json!({"filename": "missing.json"}))
            .await,
        json!({"status": "error", "message": "Backup file not found"})
    );
    let escape = s
        .ok(
            "restore_from_file",
            json!({"filename": "../escape.json", "dry_run": false}),
        )
        .await;
    assert_eq!(escape["status"], "error");
    assert!(
        escape["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid filename."),
        "{escape}"
    );
    assert!(
        s.refused("restore_from_file", json!({}))
            .await
            .contains("missing field `filename`")
    );
    stop.cancel();
    let _ = std::fs::remove_dir_all(&backups);
}

const ARTICLE: &str = "mem:knowledge:01ARTICLE";

/// A feed article, as the RSS worker stores one.
fn seed_article(engine: &Engine) {
    let content = "Spring tides run highest just after a new moon";
    let now = omnimem_engine::pyfmt::now_str();
    let fields: omnimem_store::Fields = [
        ("content", content),
        ("title", "Reading the spring tides"),
        ("state", "active"),
        ("created_at", now.as_str()),
        ("updated_at", now.as_str()),
        ("feed_name", "Harbour News"),
        ("topics", r#"["tides"]"#),
        ("source_url", "https://harbour.example/spring-tides"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    let vector = engine.embed_texts(&[content]).unwrap().remove(0);
    engine
        .store()
        .upsert(ARTICLE, &fields, Some(&vector))
        .unwrap();
}

#[tokio::test]
async fn knowledge_is_listed_classified_and_promoted_into_a_skill() {
    let exports = scratch("skills");
    // The gate itself is tests/approval.rs; here the agent's write commits.
    let (engine, mut s, stop) = start(EngineConfig {
        human_approval: omnimem_engine::HumanApproval::Agent,
        skill_export_dir: exports.clone(),
        ..EngineConfig::default()
    })
    .await;
    assert_eq!(s.ok("recent_knowledge", json!({})).await, json!([]));
    seed_article(&engine);

    let recent = s
        .ok(
            "recent_knowledge",
            json!({"days": 30, "feed_name": "Harbour News", "topics": ["tides"], "limit": 5}),
        )
        .await;
    assert_eq!(recent.as_array().unwrap().len(), 1, "{recent}");
    assert_eq!(recent[0]["key"], ARTICLE);
    assert_eq!(recent[0]["title"], "Reading the spring tides");
    assert_eq!(recent[0]["topics"], json!(["tides"]));
    assert_eq!(
        (&recent[0]["licence"], &recent[0]["provenance"]),
        (&json!("unknown"), &json!("retrieved"))
    );
    let other_topic = json!({"topics": ["knots"]});
    assert_eq!(s.ok("recent_knowledge", other_topic).await, json!([]));
    let open = json!({"licence": "open"});
    assert_eq!(s.ok("recent_knowledge", open.clone()).await, json!([]));
    assert_eq!(
        s.refused("recent_knowledge", json!({"licence": "bogus"}))
            .await,
        "Invalid licence class 'bogus'. Must be one of own, open, restricted, unknown."
    );

    // A whole feed is classified in one call.
    let classified = s
        .ok(
            "set_licence",
            json!({"licence": "open", "feed_name": "Harbour News", "note": "published under OGL"}),
        )
        .await;
    assert_eq!(
        (&classified["feed_name"], &classified["classified"]),
        (&json!("Harbour News"), &json!(1))
    );
    assert_eq!(classified["licence_note"], "published under OGL");
    assert_eq!(s.ok("recent_knowledge", open).await[0]["key"], ARTICLE);
    assert_eq!(
        s.ok(
            "set_licence",
            json!({"licence": "open", "feed_name": "No Such Feed"})
        )
        .await,
        json!({"error": "No knowledge articles found for feed 'No Such Feed'"})
    );

    // Promotion takes a knowledge key, a domain, and rules of a known kind.
    let episodic = s
        .ok(
            "remember",
            json!({"content": TIDES, "tags": ["sailing"], "mode": "raw"}),
        )
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        s.ok(
            "promote_knowledge",
            json!({"key": episodic, "domain": "sailing"})
        )
        .await,
        json!({"error": format!("Key must be in the knowledge namespace: {episodic}")})
    );
    assert_eq!(
        s.ok(
            "promote_knowledge",
            json!({"key": ARTICLE, "domain": "sailing", "rules": [{"text": "leave on the ebb"}]})
        )
        .await,
        json!({"error": "rules kind must be one of do/watch/dont/note, got ''"})
    );
    let promoted = s
        .ok(
            "promote_knowledge",
            json!({
                "key": ARTICLE, "domain": "sailing",
                "rules": [{"text": "leave on the ebb", "kind": "do"}],
            }),
        )
        .await;
    assert_eq!(promoted["promoted"], true);
    assert_eq!(promoted["skill_domains"], json!(["sailing"]));
    assert_eq!(
        promoted["reference_rules"],
        json!([{"kind": "do", "text": "leave on the ebb"}])
    );

    assert_eq!(
        s.ok("bless", json!({"memory_key": episodic})).await["status"],
        "blessed"
    );
    assert_eq!(
        s.ok("bless", json!({"memory_key": "mem:episodic:nope"}))
            .await,
        json!({"status": "not_found", "key": "mem:episodic:nope"})
    );

    assert_eq!(
        s.ok("find_skills", json!({"query_or_domain": "sailing"}))
            .await["skills"],
        json!([])
    );
    assert_eq!(
        s.ok("get_skill", json!({"skill_id": "sailing"})).await,
        json!({
            "status": "not_found",
            "tried": ["mem:skill:sailing", "mem:skill:gen:sailing", "mem:skill:gen:sailing-local"],
        })
    );
    assert_eq!(
        s.refused(
            "compile_skill",
            json!({"domain": "sailing", "mode": "dry_run"})
        )
        .await,
        "mode must be 'propose' or 'write', got 'dry_run'"
    );
    let empty = s.ok("compile_skill", json!({"domain": "knots"})).await;
    assert_eq!(empty["status"], "no_candidates");

    let proposal = s
        .ok(
            "compile_skill",
            json!({
                "domain": "sailing", "description": "Leaving harbour", "min_reinforcement": 1,
                "include_graveyard": false,
            }),
        )
        .await;
    assert_eq!(proposal["status"], "proposal", "{proposal}");
    assert_eq!(proposal["description"], "Leaving harbour");
    assert_eq!(proposal["rules"]["ref"], 1);
    let written = s
        .ok(
            "compile_skill",
            json!({"domain": "sailing", "mode": "write", "export_path": "sailing.md"}),
        )
        .await;
    assert_eq!(written["status"], "written", "{written}");
    assert_eq!(written["skill_id"], "mem:skill:gen:sailing-local");
    let exported = exports.join("sailing.md");
    assert_eq!(written["exported_to"], exported.to_str().unwrap());

    let found = s
        .ok("find_skills", json!({"query_or_domain": "sailing"}))
        .await;
    assert_eq!(
        found["skills"][0]["skill_id"],
        "mem:skill:gen:sailing-local"
    );
    assert_eq!(found["skills"][0]["match"], "domain");
    let skill = s.ok("get_skill", json!({"skill_id": "sailing"})).await;
    assert_eq!(skill["status"], "found");
    // The blessed memory is a source beside the promoted article.
    assert_eq!(skill["source_manifest"], json!([episodic, ARTICLE]));
    assert_eq!(skill["body"], proposal["draft"]);
    assert_eq!(
        std::fs::read_to_string(&exported).unwrap(),
        skill["body"].as_str().unwrap()
    );
    assert!(
        skill["body"]
            .as_str()
            .unwrap()
            .contains("Do: leave on the ebb"),
        "{skill}"
    );

    assert_eq!(
        s.ok("promote_knowledge", json!({"key": ARTICLE, "demote": true}))
            .await,
        json!({"error": "demote requires a domain to remove"})
    );
    assert_eq!(
        s.ok(
            "promote_knowledge",
            json!({"key": ARTICLE, "domain": "sailing", "demote": true})
        )
        .await["demoted_from"],
        "sailing"
    );
    stop.cancel();
    let _ = std::fs::remove_dir_all(&exports);
}

fn metrics(engine: &Engine, tool: &str) -> Option<omnimem_store::Fields> {
    engine
        .store()
        .hash_get_all(&format!("meta:tool_metrics:{tool}"))
        .unwrap()
}

#[tokio::test]
async fn a_bad_call_is_told_why_and_every_call_is_counted() {
    let (engine, mut s, stop) = start(EngineConfig::default()).await;

    // Not a tool at all: a protocol error, and nothing is counted for it.
    let unknown = s
        .rpc(
            "tools/call",
            json!({"name": "no_such_tool", "arguments": {}}),
        )
        .await;
    assert_eq!(
        unknown["error"],
        json!({"code": -32602, "message": "Unknown tool: no_such_tool"})
    );
    assert!(metrics(&engine, "no_such_tool").is_none());

    // Arguments of the wrong shape: a tool error the agent reads.
    assert_eq!(
        s.refused("remember", json!({})).await,
        "Invalid arguments: missing field `content`"
    );
    assert_eq!(
        s.refused("remember", json!({"content": 5})).await,
        "Invalid arguments: invalid type: integer `5`, expected a string"
    );
    // The engine refusing the value: its own words, with no prefix.
    assert_eq!(
        s.refused("remember", json!({"content": "   "})).await,
        "Content cannot be empty"
    );
    // Something breaking underneath: named as a failure of the tool.
    assert_eq!(
        s.refused(
            "remember",
            json!({"content": format!("something {UNEMBEDDABLE}"), "mode": "raw"})
        )
        .await,
        "Error calling tool 'remember': embedding failed: the model fell over"
    );
    // A call with no arguments object is a call with none.
    let bare = s.rpc("tools/call", json!({"name": "version"})).await;
    assert_eq!(bare["result"]["isError"], false);

    let stored = s
        .ok("remember", json!({"content": TIDES, "mode": "raw"}))
        .await;
    let counted = metrics(&engine, "remember").unwrap();
    assert_eq!(counted["call_count"], "5");
    assert_eq!(counted["error_count"], "4");
    assert_eq!(
        counted["total_response_chars"],
        stored.to_string().chars().count().to_string()
    );
    assert!(counted.contains_key("total_duration_ms"));
    assert!(counted["last_called_at"].parse::<f64>().unwrap() > 0.0);
    let version = metrics(&engine, "version").unwrap();
    assert_eq!(version["call_count"], "1");
    assert!(!version.contains_key("error_count"));

    // The scan is the default, whatever blank a client sends as the mode.
    for mode in [json!(""), json!(" check "), Value::Null] {
        assert_eq!(
            s.ok(
                "check_contradictions",
                json!({
                    "query": "tide tables", "namespace": "episodic",
                    "project_filter": "tide-tables", "use_api": false, "mode": mode,
                })
            )
            .await,
            json!({"contradictions": []})
        );
    }
    stop.cancel();
}

/// Protocol 2026-07-28 has no handshake: each request says who is asking,
/// and a list has to say how long it may be cached.
#[tokio::test]
async fn a_tool_list_carries_cache_hints_only_where_the_protocol_has_them() {
    let (_, mut s, stop) = start(EngineConfig::default()).await;
    let older = s.rpc("tools/list", json!({})).await;
    assert_eq!(older["result"]["tools"].as_array().unwrap().len(), 50);
    assert!(older["result"].get("ttlMs").is_none());
    assert!(older["result"].get("cacheScope").is_none());

    let response = s
        .client
        .post(format!("{}/mcp", s.base))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/list")
        .body(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "newer", "version": "1"},
                "io.modelcontextprotocol/clientCapabilities": {},
            }}})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let newer = message(&response.text().await.unwrap());
    assert_eq!(newer["result"]["tools"].as_array().unwrap().len(), 50);
    assert_eq!(newer["result"]["ttlMs"], 0);
    assert_eq!(newer["result"]["cacheScope"], "public");
    stop.cancel();
}
