//! A real MCP session on a pair of streams, as `omnimem stdio` serves one on
//! stdin and stdout: a message a line, each way. The client here writes and
//! reads those lines itself, so what is checked is what a client that starts
//! OmniMem would see, the human gate included.

use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_mcp::{ServerError, serve_streams};
use omnimem_store::{Fields, Store};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::task::JoinHandle;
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

const SKILL: &str = "mem:skill:gen:python-local";
const PROPOSAL: &str = "meta:skill:proposal:python-local";

fn engine() -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig::default(),
    ))
}

/// Two episodic lessons that recur, enough for a rule in the python domain.
fn seed(engine: &Engine) {
    let now = omnimem_engine::pyfmt::now_str();
    for (key, project) in [("mem:episodic:01A", "alpha"), ("mem:episodic:01B", "beta")] {
        let content = format!("work on {project}");
        let fields: Fields = [
            ("content", content.as_str()),
            ("state", "active"),
            ("created_at", now.as_str()),
            ("updated_at", now.as_str()),
            ("tags", r#"["python"]"#),
            ("project", project),
            ("outcome", "succeeded"),
            ("effort_score", "3"),
            (
                "lesson",
                "always use boring queues for python background work",
            ),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        let vector = engine.embed_texts(&[&content]).unwrap().remove(0);
        engine.store().upsert(key, &fields, Some(&vector)).unwrap();
    }
}

/// The client's end of the two streams, and the server running on the other.
struct Client {
    lines: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
    server: JoinHandle<Result<(), ServerError>>,
    next: u64,
}

impl Client {
    /// Start a server on one end of a pipe and initialise from the other,
    /// declaring elicitation or not.
    async fn connect(engine: Arc<Engine>, elicitation: bool, stop: CancellationToken) -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(theirs);
        let server = tokio::spawn(serve_streams(engine, server_read, server_write, stop));
        let (read, write) = tokio::io::split(ours);
        let mut client = Self {
            lines: BufReader::new(read).lines(),
            write,
            server,
            next: 0,
        };
        let capabilities = if elicitation {
            json!({"elicitation": {}})
        } else {
            json!({})
        };
        client
            .send(json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": capabilities,
                    "clientInfo": {"name": "stdio-test", "version": "1"},
                },
            }))
            .await;
        let hello = client.read().await;
        assert_eq!(hello["result"]["serverInfo"]["name"], "omnimem", "{hello}");
        assert!(
            hello["result"]["instructions"]
                .as_str()
                .is_some_and(|text| text.contains("OmniMem")),
            "the instructions come with the handshake"
        );
        client
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        client
    }

    async fn send(&mut self, message: Value) {
        self.write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    /// The next line, which must be one whole message: anything else on the
    /// stream would end a real client's session.
    async fn read(&mut self) -> Value {
        let line = self
            .lines
            .next_line()
            .await
            .unwrap()
            .expect("the server closed the stream");
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not a message: {line}"))
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.read().await;
            if message["id"] == id && message.get("method").is_none() {
                return message;
            }
        }
    }

    /// Call a tool. A question the server asks on the way is answered with
    /// `approve` and counted; the result is the tool's JSON text.
    async fn call(&mut self, tool: &str, arguments: Value, approve: bool) -> (Value, usize) {
        self.next += 1;
        let id = self.next;
        self.send(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        }))
        .await;
        let mut questions = 0;
        loop {
            let message = self.read().await;
            if message["method"] == "elicitation/create" {
                questions += 1;
                let action = if approve { "accept" } else { "decline" };
                self.send(json!({
                    "jsonrpc": "2.0", "id": message["id"],
                    "result": {"action": action, "content": {"approve": approve}},
                }))
                .await;
            } else if message["id"] == id && message.get("result").is_some() {
                let text = message["result"]["content"][0]["text"].as_str().unwrap();
                let parsed =
                    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into()));
                return (parsed, questions);
            }
        }
    }

    /// Close our end, as a client does when it has finished, and say how the
    /// server took it.
    async fn hang_up(self) -> Result<(), ServerError> {
        let Self {
            lines,
            mut write,
            server,
            ..
        } = self;
        write.shutdown().await.unwrap();
        drop(write);
        drop(lines);
        server.await.unwrap()
    }
}

fn stored_body(engine: &Engine) -> Option<String> {
    engine
        .store()
        .get(SKILL)
        .unwrap()
        .and_then(|f| f.get("body").cloned())
}

#[tokio::test]
async fn a_session_lists_the_tools_remembers_and_recalls_then_ends_with_the_stream() {
    // A new memory is a write, which the default level doesn't log.
    let engine = Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig {
            audit_log: omnimem_engine::AuditLevel::Writes,
            ..EngineConfig::default()
        },
    ));
    let mut client = Client::connect(engine.clone(), false, CancellationToken::new()).await;

    let tools = client.request("tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), omnimem_mcp::context_overhead().tool_count);
    assert!(names.contains(&"recall") && names.contains(&"submit_session_log"));

    let (stored, _) = client
        .call(
            "remember",
            json!({"content": "the deploy script needs the staging key first"}),
            false,
        )
        .await;
    let key = stored["key"].as_str().unwrap().to_owned();
    let (found, _) = client
        .call(
            "recall",
            json!({"query": "deploy script staging key"}),
            false,
        )
        .await;
    assert_eq!(found[0]["key"], key.as_str(), "{found}");

    // The audit log names the client as the one over HTTP is named: by what
    // it called itself when it said hello.
    let row = engine
        .store()
        .audit_entries(&omnimem_store::AuditQuery {
            key: Some(key),
            ..Default::default()
        })
        .unwrap()
        .remove(0);
    assert_eq!(row.actor, "mcp");
    assert_eq!(row.client, "stdio-test");

    assert!(client.hang_up().await.is_ok(), "a closed stream is the end");
}

#[tokio::test]
async fn a_skill_write_still_waits_for_a_person() {
    // A client that can't be asked: the write is a request and stays one.
    let engine = engine();
    seed(&engine);
    let mut client = Client::connect(engine.clone(), false, CancellationToken::new()).await;
    let propose = json!({"domain": "python", "mode": "propose"});
    let write = json!({"domain": "python", "mode": "write"});
    let (proposal, _) = client.call("compile_skill", propose.clone(), true).await;
    assert_eq!(proposal["status"], "proposal", "{proposal}");
    let (result, questions) = client.call("compile_skill", write.clone(), true).await;
    assert_eq!(result["status"], "awaiting_approval", "{result}");
    assert_eq!(questions, 0);
    assert!(stored_body(&engine).is_none(), "nothing is written");
    assert!(engine.store().hash_get_all(PROPOSAL).unwrap().is_some());
    client.hang_up().await.unwrap();

    // One that can: the person is asked on the same streams, and their no
    // and their yes are both taken.
    let mut client = Client::connect(engine.clone(), true, CancellationToken::new()).await;
    let (result, questions) = client.call("compile_skill", write.clone(), false).await;
    assert_eq!(result["status"], "declined", "{result}");
    assert_eq!(questions, 1);
    assert!(stored_body(&engine).is_none());
    let (result, questions) = client.call("compile_skill", write, true).await;
    assert_eq!(questions, 1);
    assert_ne!(result["status"], "awaiting_approval", "{result}");
    assert!(
        stored_body(&engine).is_some(),
        "an accepted draft is written"
    );
    client.hang_up().await.unwrap();
}

#[tokio::test]
async fn cancelling_ends_a_session_whose_client_is_still_there() {
    let stop = CancellationToken::new();
    let client = Client::connect(engine(), false, stop.clone()).await;
    stop.cancel();
    let Client { server, .. } = client;
    assert!(server.await.unwrap().is_ok());
}

#[tokio::test]
async fn a_client_that_leaves_before_saying_hello_is_an_error_not_a_hang() {
    let (ours, theirs) = tokio::io::duplex(1024);
    let (read, write) = tokio::io::split(theirs);
    drop(ours);
    let ended = serve_streams(engine(), read, write, CancellationToken::new()).await;
    assert!(matches!(&ended, Err(ServerError::Session(_))), "{ended:?}");
}
