//! The language models behind the features that ask one question: fact
//! extraction, query expansion, contradiction tier 2 and RSS summaries.
//! Anthropic's Messages API is the default; Mistral's chat completions
//! (`mistral.rs`) is the alternative, and [`Models`] (`router.rs`) sends
//! each request to whichever a model name asks for.
//!
//! 6.x used the Anthropic Python SDK. This keeps the parts of its behaviour
//! the features relied on: two retries on connection failures, 408, 409, 429
//! and 5xx, honouring `retry-after`, and otherwise an exponential backoff
//! from half a second capped at eight. The SDK's ten-minute request timeout
//! is two minutes here; no Haiku reply these features ask for comes close.

use std::time::Duration;

use omnimem_core::{LanguageModel, LlmError};
use serde_json::{Value, json};
use thiserror::Error;
use tracing::{debug, warn};

mod mistral;
mod router;

pub use mistral::{MistralClient, MistralConfig, MistralError};
pub use router::{Models, Provider};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2023-06-01";
const PLACEHOLDER_KEY: &str = "your_key_here";

#[derive(Clone)]
pub struct AnthropicConfig {
    pub api_key: String,
    /// `ANTHROPIC_BASE_URL`, as the SDK honoured it.
    pub base_url: String,
    pub timeout: Duration,
    pub max_retries: u32,
}

/// The key never appears in a log line, whatever formats the config.
impl std::fmt::Debug for AnthropicConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicConfig")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl AnthropicConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_mins(2),
            max_retries: 2,
        }
    }

    /// From `ANTHROPIC_API_KEY`. `None` when no usable key is set, which
    /// includes the `.env.example` placeholder 6.x also ignored.
    pub fn from_env() -> Option<Self> {
        let key = omnimem_core::env::var("ANTHROPIC_API_KEY")?;
        let key = key.trim();
        if key.is_empty() || key == PLACEHOLDER_KEY {
            return None;
        }
        let mut config = Self::new(key);
        if let Some(base) = omnimem_core::env::var("ANTHROPIC_BASE_URL")
            && !base.trim().is_empty()
        {
            base.trim()
                .trim_end_matches('/')
                .clone_into(&mut config.base_url);
        }
        Some(config)
    }
}

#[derive(Debug, Error)]
pub enum AnthropicError {
    #[error("could not build the HTTP client: {0}")]
    Client(String),
    #[error("request failed: {0}")]
    Http(String),
    #[error("Anthropic API returned {status}: {message}")]
    Status { status: u16, message: String },
    #[error("unexpected response: {0}")]
    Response(String),
}

pub struct AnthropicClient {
    config: AnthropicConfig,
    http: reqwest::blocking::Client,
}

/// One attempt's failure, and whether the SDK would have retried it.
pub(crate) struct Attempt<E> {
    pub(crate) error: E,
    pub(crate) retryable: bool,
    pub(crate) retry_after: Option<Duration>,
}

/// Run `once` until it succeeds, fails for good, or has been retried
/// `max_retries` times, backing off as the API asks or exponentially from
/// half a second capped at eight.
pub(crate) fn with_retries<E>(
    provider: &str,
    model: &str,
    max_retries: u32,
    mut once: impl FnMut() -> Result<String, Attempt<E>>,
) -> Result<String, LlmError>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let mut attempt = 0;
    loop {
        match once() {
            Ok(text) => return Ok(text),
            Err(failed) if failed.retryable && attempt < max_retries => {
                let backoff = failed.retry_after.unwrap_or_else(|| {
                    Duration::from_secs_f64((0.5 * 2f64.powi(attempt as i32)).min(8.0))
                });
                debug!(provider, attempt, error = %failed.error, ?backoff, "retrying model request");
                std::thread::sleep(backoff);
                attempt += 1;
            }
            Err(failed) => {
                warn!(provider, model, error = %failed.error, "model request failed");
                return Err(Box::new(failed.error));
            }
        }
    }
}

/// Whether a status is worth asking again: a timeout, a conflict, a rate
/// limit or anything on the server's side.
pub(crate) fn retryable_status(code: u16) -> bool {
    matches!(code, 408 | 409 | 429) || code >= 500
}

pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let millis = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|ms| ms / 1000.0);
    let seconds = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok());
    millis
        .or(seconds)
        .filter(|s| s.is_finite() && (0.0..=60.0).contains(s))
        .map(Duration::from_secs_f64)
}

impl AnthropicClient {
    pub fn new(config: AnthropicConfig) -> Result<Self, AnthropicError> {
        let http = reqwest::blocking::Client::builder()
            .user_agent(concat!("omnimem/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(30))
            .timeout(config.timeout)
            .build()
            .map_err(|e| AnthropicError::Client(e.to_string()))?;
        Ok(Self { config, http })
    }

    fn attempt(&self, body: &Value) -> Result<String, Attempt<AnthropicError>> {
        let response = self
            .http
            .post(format!("{}/v1/messages", self.config.base_url))
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(|e| Attempt {
                retryable: e.is_connect() || e.is_timeout() || e.is_request(),
                error: AnthropicError::Http(e.to_string()),
                retry_after: None,
            })?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().map_err(|e| Attempt {
            retryable: true,
            error: AnthropicError::Http(e.to_string()),
            retry_after: None,
        })?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| text.chars().take(200).collect());
            let should_retry = headers
                .get("x-should-retry")
                .and_then(|v| v.to_str().ok())
                .map(|v| v == "true");
            let code = status.as_u16();
            return Err(Attempt {
                retryable: should_retry.unwrap_or(retryable_status(code)),
                error: AnthropicError::Status {
                    status: code,
                    message,
                },
                retry_after: retry_after(&headers),
            });
        }
        let reply: Value = serde_json::from_str(&text).map_err(|e| Attempt {
            retryable: false,
            error: AnthropicError::Response(e.to_string()),
            retry_after: None,
        })?;
        // The first text block. 6.x read `content[0].text`, but newer models
        // can open with a block of another type (thinking, for one).
        reply["content"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|block| block["type"] == "text")
            .and_then(|block| block["text"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| Attempt {
                retryable: false,
                error: AnthropicError::Response("no text block in the reply".into()),
                retry_after: None,
            })
    }
}

impl LanguageModel for AnthropicClient {
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        let body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": prompt}],
        });
        with_retries("anthropic", model, self.config.max_retries, || {
            self.attempt(&body)
        })
    }
}
