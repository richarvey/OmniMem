//! The seam between the engine and a language model.
//!
//! Fact extraction, query expansion, the second contradiction tier and RSS
//! summaries ask a model a single question and read one text reply.
//! `omnimem-llm` implements this for the Anthropic API and Mistral's, routed
//! by the model setting; tests use a scripted fake, and an engine with no
//! model degrades exactly as 6.x did without an API key.

pub type LlmError = Box<dyn std::error::Error + Send + Sync>;

pub trait LanguageModel: Send + Sync {
    /// Send one user message to `model` and return the text of the reply.
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError>;

    /// Whether `model` can be asked at all: false when it names a provider
    /// there is no key for, so the feature is off rather than failing on
    /// every call.
    fn serves(&self, _model: &str) -> bool {
        true
    }
}
