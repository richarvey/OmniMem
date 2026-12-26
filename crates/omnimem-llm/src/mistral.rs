//! Mistral's chat completions API, the alternative to Anthropic for the
//! one-question features. A model setting asks for it with a `mistral:`
//! prefix (`FACT_EXTRACTION_MODEL=mistral:mistral-small-latest`).
//!
//! It sends the same single user message as the Anthropic client, with the
//! same retries: connection failures, 408, 409, 429 and 5xx, honouring
//! `retry-after` when it is there. A reply's content is a string, or for a
//! reasoning model a list of chunks, of which only the text ones count.

use std::time::Duration;

use omnimem_core::{LanguageModel, LlmError};
use serde_json::{Value, json};
use thiserror::Error;

use crate::{Attempt, retry_after, retryable_status, with_retries};

const DEFAULT_BASE_URL: &str = "https://api.mistral.ai";

#[derive(Clone)]
pub struct MistralConfig {
    pub api_key: String,
    /// `MISTRAL_BASE_URL`, for a proxy or a self-hosted deployment that
    /// speaks the same API.
    pub base_url: String,
    pub timeout: Duration,
    pub max_retries: u32,
}

/// The key never appears in a log line, whatever formats the config.
impl std::fmt::Debug for MistralConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MistralConfig")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl MistralConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_mins(2),
            max_retries: 2,
        }
    }

    /// From `MISTRAL_API_KEY` and `MISTRAL_BASE_URL`. `None` when no key is
    /// set.
    pub fn from_env() -> Option<Self> {
        let key = omnimem_core::env::var("MISTRAL_API_KEY")?;
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        let mut config = Self::new(key);
        if let Some(base) = omnimem_core::env::var("MISTRAL_BASE_URL")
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
pub enum MistralError {
    #[error("could not build the HTTP client: {0}")]
    Client(String),
    #[error("request failed: {0}")]
    Http(String),
    #[error("Mistral API returned {status}: {message}")]
    Status { status: u16, message: String },
    #[error("unexpected response: {0}")]
    Response(String),
}

pub struct MistralClient {
    config: MistralConfig,
    http: reqwest::blocking::Client,
}

/// What an error body says, in whichever of the shapes Mistral answers
/// with: `{"message": ...}`, `{"error": {"message": ...}}`, or a
/// validation error's `{"detail": ...}`, which may be a list.
fn error_message(text: &str) -> String {
    let parsed = serde_json::from_str::<Value>(text).ok();
    let said = parsed.as_ref().and_then(|v| {
        v["message"]
            .as_str()
            .or_else(|| v["error"]["message"].as_str())
            .or_else(|| v["detail"].as_str())
            .map(str::to_owned)
            .or_else(|| {
                v["detail"].as_array().map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            item["msg"]
                                .as_str()
                                .map_or_else(|| item.to_string(), str::to_owned)
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                })
            })
    });
    said.unwrap_or_else(|| text.chars().take(200).collect())
}

/// The reply's text: the content string, or the text chunks of a list,
/// joined. Thinking chunks are left out.
fn reply_text(reply: &Value) -> Option<String> {
    let content = &reply["choices"][0]["message"]["content"];
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let text: String = content
        .as_array()?
        .iter()
        .filter(|chunk| chunk["type"] == "text")
        .filter_map(|chunk| chunk["text"].as_str())
        .collect();
    (!text.is_empty()).then_some(text)
}

impl MistralClient {
    pub fn new(config: MistralConfig) -> Result<Self, MistralError> {
        let http = reqwest::blocking::Client::builder()
            .user_agent(concat!("omnimem/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(30))
            .timeout(config.timeout)
            .build()
            .map_err(|e| MistralError::Client(e.to_string()))?;
        Ok(Self { config, http })
    }

    fn attempt(&self, body: &Value) -> Result<String, Attempt<MistralError>> {
        let response = self
            .http
            .post(format!("{}/v1/chat/completions", self.config.base_url))
            .bearer_auth(&self.config.api_key)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(body.to_string())
            .send()
            .map_err(|e| Attempt {
                retryable: e.is_connect() || e.is_timeout() || e.is_request(),
                error: MistralError::Http(e.to_string()),
                retry_after: None,
            })?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().map_err(|e| Attempt {
            retryable: true,
            error: MistralError::Http(e.to_string()),
            retry_after: None,
        })?;
        if !status.is_success() {
            let code = status.as_u16();
            return Err(Attempt {
                retryable: retryable_status(code),
                error: MistralError::Status {
                    status: code,
                    message: error_message(&text),
                },
                retry_after: retry_after(&headers),
            });
        }
        let reply: Value = serde_json::from_str(&text).map_err(|e| Attempt {
            retryable: false,
            error: MistralError::Response(e.to_string()),
            retry_after: None,
        })?;
        reply_text(&reply).ok_or_else(|| Attempt {
            retryable: false,
            error: MistralError::Response("no text in the reply".into()),
            retry_after: None,
        })
    }
}

impl LanguageModel for MistralClient {
    /// `model` is Mistral's own name, without the `mistral:` prefix.
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        let body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": prompt}],
        });
        with_retries("mistral", model, self.config.max_retries, || {
            self.attempt(&body)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_are_read_from_each_shape() {
        assert_eq!(
            error_message(r#"{"object": "error", "message": "Unauthorized"}"#),
            "Unauthorized"
        );
        assert_eq!(
            error_message(r#"{"error": {"message": "slow down"}}"#),
            "slow down"
        );
        assert_eq!(
            error_message(r#"{"detail": "Invalid model"}"#),
            "Invalid model"
        );
        assert_eq!(
            error_message(r#"{"detail": [{"msg": "field required"}, {"msg": "too long"}]}"#),
            "field required; too long"
        );
        assert_eq!(
            error_message("<html>gateway</html>"),
            "<html>gateway</html>"
        );
    }

    #[test]
    fn a_reasoning_reply_gives_its_text_chunks_only() {
        let reply = json!({"choices": [{"message": {"content": [
            {"type": "thinking", "thinking": [{"type": "text", "text": "hmm"}]},
            {"type": "text", "text": "[\"a\", "},
            {"type": "text", "text": "\"b\"]"},
        ]}}]});
        assert_eq!(reply_text(&reply).as_deref(), Some(r#"["a", "b"]"#));
        let thinking_only = json!({"choices": [{"message": {"content": [
            {"type": "thinking", "thinking": [{"type": "text", "text": "hmm"}]},
        ]}}]});
        assert_eq!(reply_text(&thinking_only), None);
        assert_eq!(
            reply_text(&json!({"choices": [{"message": {"content": null}}]})),
            None
        );
    }
}
