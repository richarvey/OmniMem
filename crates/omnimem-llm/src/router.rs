//! Which provider answers which model setting.
//!
//! Every model setting (`FACT_EXTRACTION_MODEL`, `QUERY_EXPANSION_MODEL`,
//! `CONTRADICTION_MODEL`, `RSS_SUMMARY_MODEL`) is a model name, optionally
//! with a provider in front: `mistral:mistral-small-latest` goes to Mistral,
//! and a bare name, or one starting `anthropic:`, to Anthropic as before.
//! So each feature can use either, and a setting nobody has touched still
//! means Claude Haiku.

use omnimem_core::{LanguageModel, LlmError};

use crate::{
    AnthropicClient, AnthropicConfig, AnthropicError, MistralClient, MistralConfig, MistralError,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    Mistral,
}

impl Provider {
    /// The provider a model setting names, and the model name to send it.
    pub fn of(model: &str) -> (Self, &str) {
        let model = model.trim();
        if let Some(name) = strip_prefix_ignoring_case(model, "mistral:") {
            (Self::Mistral, name.trim())
        } else if let Some(name) = strip_prefix_ignoring_case(model, "anthropic:") {
            (Self::Anthropic, name.trim())
        } else {
            (Self::Anthropic, model)
        }
    }

    /// The setting that holds this provider's key.
    pub fn key_setting(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Mistral => "MISTRAL_API_KEY",
        }
    }
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

/// The clients there are keys for. A request for a provider with no client
/// fails, and [`LanguageModel::serves`] says so beforehand, so a feature
/// set to one without a key is off rather than failing on every call.
#[derive(Default)]
pub struct Models {
    anthropic: Option<AnthropicClient>,
    mistral: Option<MistralClient>,
}

#[derive(Debug, thiserror::Error)]
#[error("{model} needs {setting}, which isn't set")]
struct NoKey {
    model: String,
    setting: &'static str,
}

impl Models {
    #[must_use]
    pub fn with_anthropic(mut self, client: AnthropicClient) -> Self {
        self.anthropic = Some(client);
        self
    }

    #[must_use]
    pub fn with_mistral(mut self, client: MistralClient) -> Self {
        self.mistral = Some(client);
        self
    }

    /// A client for each provider whose key is set, or `None` when neither
    /// is.
    pub fn from_env() -> Result<Option<Self>, ModelsError> {
        let mut models = Self::default();
        if let Some(config) = AnthropicConfig::from_env() {
            models = models.with_anthropic(AnthropicClient::new(config)?);
        }
        if let Some(config) = MistralConfig::from_env() {
            models = models.with_mistral(MistralClient::new(config)?);
        }
        Ok((!models.providers().is_empty()).then_some(models))
    }

    /// The providers there are clients for, Anthropic first.
    pub fn providers(&self) -> Vec<Provider> {
        let mut on = Vec::new();
        if self.anthropic.is_some() {
            on.push(Provider::Anthropic);
        }
        if self.mistral.is_some() {
            on.push(Provider::Mistral);
        }
        on
    }

    fn client(&self, provider: Provider) -> Option<&dyn LanguageModel> {
        match provider {
            Provider::Anthropic => self.anthropic.as_ref().map(|c| c as &dyn LanguageModel),
            Provider::Mistral => self.mistral.as_ref().map(|c| c as &dyn LanguageModel),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ModelsError {
    #[error("starting the Anthropic client: {0}")]
    Anthropic(#[from] AnthropicError),
    #[error("starting the Mistral client: {0}")]
    Mistral(#[from] MistralError),
}

impl LanguageModel for Models {
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        let (provider, name) = Provider::of(model);
        match self.client(provider) {
            Some(client) => client.complete(name, prompt, max_tokens),
            None => Err(Box::new(NoKey {
                model: model.trim().to_owned(),
                setting: provider.key_setting(),
            })),
        }
    }

    fn serves(&self, model: &str) -> bool {
        self.client(Provider::of(model).0).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_picks_the_provider_and_a_bare_name_is_anthropic() {
        assert_eq!(
            Provider::of("mistral:mistral-small-latest"),
            (Provider::Mistral, "mistral-small-latest")
        );
        assert_eq!(
            Provider::of(" Mistral: mistral-large "),
            (Provider::Mistral, "mistral-large")
        );
        assert_eq!(
            Provider::of("anthropic:claude-haiku-5-5"),
            (Provider::Anthropic, "claude-haiku-5-5")
        );
        assert_eq!(
            Provider::of("claude-haiku-5-5"),
            (Provider::Anthropic, "claude-haiku-5-5")
        );
        // A Mistral model named without the prefix is an Anthropic name:
        // nothing guesses, and Anthropic's error says the model is unknown.
        assert_eq!(
            Provider::of("mistral-small-latest"),
            (Provider::Anthropic, "mistral-small-latest")
        );
    }

    #[test]
    fn a_provider_without_a_key_is_not_served_and_says_which_key() {
        let models = Models::default()
            .with_anthropic(AnthropicClient::new(AnthropicConfig::new("sk-test")).unwrap());
        assert!(models.serves("claude-haiku-5-5"));
        assert!(!models.serves("mistral:mistral-small-latest"));
        let error = models
            .complete("mistral:mistral-small-latest", "p", 10)
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "mistral:mistral-small-latest needs MISTRAL_API_KEY, which isn't set"
        );
        assert_eq!(models.providers(), [Provider::Anthropic]);
    }
}
