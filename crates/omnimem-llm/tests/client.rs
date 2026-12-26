//! The client against a scripted local HTTP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use omnimem_core::LanguageModel;
use omnimem_llm::{AnthropicClient, AnthropicConfig, MistralClient, MistralConfig, Models};
use serde_json::Value;

struct Seen {
    headers: Vec<String>,
    body: Value,
}

/// Serve each scripted `(status, extra headers, body)` to one request, in order.
fn server(responses: Vec<(u16, &'static str, &'static str)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for (status, extra, body) in responses {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end().to_owned();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                headers.push(line.to_ascii_lowercase());
            }
            let mut raw = vec![0; length];
            reader.read_exact(&mut raw).unwrap();
            log.lock().unwrap().push(Seen {
                headers,
                body: serde_json::from_slice(&raw).unwrap(),
            });
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, seen)
}

fn client(url: &str) -> AnthropicClient {
    let mut config = AnthropicConfig::new("sk-test");
    url.clone_into(&mut config.base_url);
    AnthropicClient::new(config).unwrap()
}

const REPLY: &str = r#"{"content": [{"type": "text", "text": "[\"a\", \"b\"]"}]}"#;

#[test]
fn sends_a_messages_request_and_reads_the_first_text_block() {
    let (url, seen) = server(vec![(200, "", REPLY)]);
    let text = client(&url)
        .complete("claude-haiku-5-5", "hello", 512)
        .unwrap();
    assert_eq!(text, r#"["a", "b"]"#);
    let seen = seen.lock().unwrap();
    assert!(seen[0].headers.contains(&"x-api-key: sk-test".to_owned()));
    assert!(
        seen[0]
            .headers
            .contains(&"anthropic-version: 2023-06-01".to_owned())
    );
    assert_eq!(seen[0].body["model"], "claude-haiku-5-5");
    assert_eq!(seen[0].body["max_tokens"], 512);
    assert_eq!(seen[0].body["messages"][0]["content"], "hello");
}

#[test]
fn skips_blocks_before_the_first_text_block() {
    let reply = r#"{"content": [{"type": "thinking", "thinking": "hmm", "signature": "s"}, {"type": "text", "text": "answer"}, {"type": "text", "text": "more"}]}"#;
    let (url, _) = server(vec![(200, "", reply)]);
    let text = client(&url).complete("claude-haiku-5-5", "q", 64).unwrap();
    assert_eq!(text, "answer");
}

#[test]
fn a_reply_without_a_text_block_is_an_error() {
    let reply = r#"{"content": [{"type": "thinking", "thinking": "hmm", "signature": "s"}]}"#;
    let (url, _) = server(vec![(200, "", reply)]);
    let err = client(&url)
        .complete("claude-haiku-5-5", "q", 64)
        .unwrap_err();
    assert!(err.to_string().contains("no text block"), "{err}");
}

#[test]
fn retries_overload_and_rate_limits_then_succeeds() {
    let (url, seen) = server(vec![
        (
            529,
            "retry-after: 0\r\n",
            r#"{"error": {"message": "Overloaded"}}"#,
        ),
        (
            429,
            "retry-after-ms: 1\r\n",
            r#"{"error": {"message": "slow down"}}"#,
        ),
        (200, "", REPLY),
    ]);
    assert!(client(&url).complete("m", "p", 10).is_ok());
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn gives_up_after_two_retries_and_never_retries_a_bad_request() {
    let overloaded = (
        529,
        "retry-after: 0\r\n",
        r#"{"error": {"message": "Overloaded"}}"#,
    );
    let (url, seen) = server(vec![overloaded, overloaded, overloaded]);
    let error = client(&url).complete("m", "p", 10).unwrap_err().to_string();
    assert_eq!(error, "Anthropic API returned 529: Overloaded");
    assert_eq!(seen.lock().unwrap().len(), 3);

    let (url, seen) = server(vec![(400, "", r#"{"error": {"message": "bad model"}}"#)]);
    let error = client(&url).complete("m", "p", 10).unwrap_err().to_string();
    assert_eq!(error, "Anthropic API returned 400: bad model");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Tests that set `ANTHROPIC_*` hold this: tests run in parallel threads of
/// one process, and a setting one has put there would be read by another.
static ENV: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    ENV.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn the_placeholder_key_counts_as_no_key() {
    let _env = env_lock();
    // SAFETY: every test in this file that touches these variables holds `ENV`.
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", "your_key_here") };
    assert!(AnthropicConfig::from_env().is_none());
    // SAFETY: `_env` is still held.
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", " sk-real ") };
    assert_eq!(AnthropicConfig::from_env().unwrap().api_key, "sk-real");
    // SAFETY: as above.
    unsafe { std::env::remove_var("ANTHROPIC_API_KEY") };
}

#[test]
fn the_base_url_comes_from_the_environment_without_its_trailing_slash() {
    let _env = env_lock();
    // SAFETY: every test in this file that touches these variables holds `ENV`.
    unsafe {
        std::env::set_var("ANTHROPIC_API_KEY", "sk-real");
        std::env::set_var("ANTHROPIC_BASE_URL", " http://127.0.0.1:9/proxy/ ");
    }
    let proxied = AnthropicConfig::from_env().unwrap();
    // SAFETY: `_env` is still held, here and below.
    unsafe { std::env::set_var("ANTHROPIC_BASE_URL", "  ") };
    let blank = AnthropicConfig::from_env().unwrap();
    // SAFETY: as above.
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", "  ") };
    let no_key = AnthropicConfig::from_env();
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("ANTHROPIC_BASE_URL");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }
    assert_eq!(proxied.base_url, "http://127.0.0.1:9/proxy");
    assert_eq!(proxied.max_retries, 2);
    assert_eq!(proxied.timeout, Duration::from_secs(120));
    assert_eq!(blank.base_url, "https://api.anthropic.com");
    assert!(no_key.is_none(), "a blank key is no key");
}

#[test]
fn the_key_is_never_in_a_formatted_config() {
    let mut config = AnthropicConfig::new("sk-ant-very-secret");
    "http://127.0.0.1:9".clone_into(&mut config.base_url);
    let formatted = format!("{config:?} {config:#?}");
    assert!(!formatted.contains("sk-ant-very-secret"), "{formatted}");
    assert!(formatted.contains("<redacted>"), "{formatted}");
    assert!(formatted.contains("http://127.0.0.1:9"), "{formatted}");
}

/// Answer each connection with the scripted raw bytes, after reading its
/// request; `None` closes the connection without a word. Counts connections.
fn raw_server(responses: Vec<Option<String>>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            counter.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim_end().is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            if let Some(response) = response {
                let _ = stream.write_all(response.as_bytes());
            }
        }
    });
    (url, hits)
}

fn ok(body: &str) -> Option<String> {
    Some(format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    ))
}

fn client_with_retries(url: &str, max_retries: u32) -> AnthropicClient {
    let mut config = AnthropicConfig::new("sk-test");
    url.clone_into(&mut config.base_url);
    config.max_retries = max_retries;
    AnthropicClient::new(config).unwrap()
}

#[test]
fn a_dropped_connection_is_retried_after_the_backoff() {
    let (url, hits) = raw_server(vec![None, ok(REPLY)]);
    let started = Instant::now();
    let text = client_with_retries(&url, 1).complete("m", "p", 10).unwrap();
    assert_eq!(text, r#"["a", "b"]"#);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    // No retry-after to go by, so the first backoff: half a second.
    assert!(started.elapsed() >= Duration::from_millis(500));
}

#[test]
fn a_body_cut_short_is_retried() {
    let cut = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 400\r\nconnection: close\r\n\r\n{\"content\": [";
    let (url, hits) = raw_server(vec![Some(cut.to_owned()), ok(REPLY)]);
    let text = client_with_retries(&url, 1).complete("m", "p", 10).unwrap();
    assert_eq!(text, r#"["a", "b"]"#);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn nothing_listening_is_a_request_error_once_the_retries_run_out() {
    // Bind, note the port, drop: nothing answers there.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let error = client_with_retries(&url, 0)
        .complete("m", "p", 10)
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("request failed: "), "{error}");
}

#[test]
fn a_reply_that_is_not_json_is_an_error_and_is_not_asked_for_again() {
    let (url, hits) = raw_server(vec![ok("<html>not the API</html>"), ok(REPLY)]);
    let error = client_with_retries(&url, 2)
        .complete("m", "p", 10)
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("unexpected response: "), "{error}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn an_error_that_is_not_json_is_quoted_up_to_two_hundred_characters() {
    let page: &'static str =
        Box::leak(format!("<html>{}</html>", "x".repeat(400)).into_boxed_str());
    let (url, seen) = server(vec![(502, "", page)]);
    let error = client_with_retries(&url, 0)
        .complete("m", "p", 10)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        format!("Anthropic API returned 502: <html>{}", "x".repeat(194))
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn the_api_can_say_whether_to_retry() {
    // A 529 would be retried, and a 400 would not, were it not for the header.
    let (url, seen) = server(vec![
        (
            529,
            "x-should-retry: false\r\nretry-after: 0\r\n",
            r#"{"error": {"message": "Overloaded"}}"#,
        ),
        (200, "", REPLY),
    ]);
    let error = client(&url).complete("m", "p", 10).unwrap_err().to_string();
    assert_eq!(error, "Anthropic API returned 529: Overloaded");
    assert_eq!(seen.lock().unwrap().len(), 1);

    let (url, seen) = server(vec![
        (
            400,
            "x-should-retry: true\r\nretry-after: 0\r\n",
            r#"{"error": {"message": "try that again"}}"#,
        ),
        (200, "", REPLY),
    ]);
    assert!(client(&url).complete("m", "p", 10).is_ok());
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_retry_after_beyond_a_minute_is_ignored_for_the_backoff() {
    let (url, seen) = server(vec![
        (
            429,
            "retry-after: 3600\r\n",
            r#"{"error": {"message": "slow down"}}"#,
        ),
        (200, "", REPLY),
    ]);
    let started = Instant::now();
    assert!(client(&url).complete("m", "p", 10).is_ok());
    assert_eq!(seen.lock().unwrap().len(), 2);
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert!(waited < Duration::from_secs(30), "{waited:?}");
}

#[test]
fn no_retries_means_one_request() {
    let (url, seen) = server(vec![
        (
            529,
            "retry-after: 0\r\n",
            r#"{"error": {"message": "Overloaded"}}"#,
        ),
        (200, "", REPLY),
    ]);
    let error = client_with_retries(&url, 0)
        .complete("m", "p", 10)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "Anthropic API returned 529: Overloaded");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

// -- Mistral ------------------------------------------------------------------

fn mistral(url: &str) -> MistralClient {
    let mut config = MistralConfig::new("mistral-test-key");
    url.clone_into(&mut config.base_url);
    MistralClient::new(config).unwrap()
}

const MISTRAL_REPLY: &str = r#"{"id": "x", "object": "chat.completion", "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "[\"a\", \"b\"]"}}]}"#;

#[test]
fn mistral_sends_a_chat_completion_with_a_bearer_key_and_reads_the_content() {
    let (url, seen) = server(vec![(200, "", MISTRAL_REPLY)]);
    let text = mistral(&url)
        .complete("mistral-small-latest", "hello", 512)
        .unwrap();
    assert_eq!(text, r#"["a", "b"]"#);
    let seen = seen.lock().unwrap();
    assert!(
        seen[0]
            .headers
            .contains(&"authorization: bearer mistral-test-key".to_owned()),
        "{:?}",
        seen[0].headers
    );
    assert!(!seen[0].headers.iter().any(|h| h.starts_with("x-api-key")));
    assert_eq!(seen[0].body["model"], "mistral-small-latest");
    assert_eq!(seen[0].body["max_tokens"], 512);
    assert_eq!(seen[0].body["messages"][0]["role"], "user");
    assert_eq!(seen[0].body["messages"][0]["content"], "hello");
}

#[test]
fn mistral_retries_a_rate_limit_and_names_itself_in_errors() {
    let (url, seen) = server(vec![
        (
            429,
            "retry-after: 0\r\n",
            r#"{"object": "error", "message": "Requests rate limit exceeded"}"#,
        ),
        (200, "", MISTRAL_REPLY),
    ]);
    assert!(mistral(&url).complete("m", "p", 10).is_ok());
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (url, seen) = server(vec![(
        401,
        "",
        r#"{"message": "Unauthorized", "request_id": "r"}"#,
    )]);
    let error = mistral(&url)
        .complete("m", "p", 10)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "Mistral API returned 401: Unauthorized");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a bad key is not asked again"
    );
}

#[test]
fn the_mistral_key_and_endpoint_come_from_the_environment() {
    let _env = env_lock();
    // SAFETY: every test in this file that touches these variables holds `ENV`.
    unsafe {
        std::env::set_var("MISTRAL_API_KEY", " a-mistral-key ");
        std::env::set_var("MISTRAL_BASE_URL", " http://127.0.0.1:9/mistral/ ");
    }
    let config = MistralConfig::from_env().unwrap();
    // SAFETY: `_env` is still held.
    unsafe {
        std::env::remove_var("MISTRAL_BASE_URL");
        std::env::set_var("MISTRAL_API_KEY", "  ");
    }
    let blank = MistralConfig::from_env();
    // SAFETY: as above.
    unsafe { std::env::remove_var("MISTRAL_API_KEY") };
    assert_eq!(config.api_key, "a-mistral-key");
    assert_eq!(config.base_url, "http://127.0.0.1:9/mistral");
    assert!(blank.is_none(), "a blank key is no key");
    let formatted = format!("{config:?}");
    assert!(!formatted.contains("a-mistral-key"), "{formatted}");
}

#[test]
fn models_send_each_request_to_the_provider_its_setting_names() {
    let (anthropic_url, anthropic_seen) = server(vec![(200, "", REPLY), (200, "", REPLY)]);
    let (mistral_url, mistral_seen) = server(vec![(200, "", MISTRAL_REPLY)]);
    let models = Models::default()
        .with_anthropic(client(&anthropic_url))
        .with_mistral(mistral(&mistral_url));
    models.complete("claude-haiku-5-5", "facts", 10).unwrap();
    models
        .complete("mistral:mistral-small-latest", "facts", 10)
        .unwrap();
    models
        .complete("anthropic:claude-haiku-5-5", "facts", 10)
        .unwrap();
    let anthropic_seen = anthropic_seen.lock().unwrap();
    let mistral_seen = mistral_seen.lock().unwrap();
    assert_eq!(anthropic_seen.len(), 2);
    assert_eq!(
        anthropic_seen[1].body["model"], "claude-haiku-5-5",
        "the prefix is not sent"
    );
    assert_eq!(mistral_seen.len(), 1);
    assert_eq!(
        mistral_seen[0].body["model"], "mistral-small-latest",
        "the prefix is not sent"
    );
}
