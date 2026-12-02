//! The `Provider` trait — a factory that creates model instances for every
//! modality a vendor offers.
//!
//! Mirrors the AI SDK's `ProviderV4`: three required model constructors
//! (language / embedding / image), four optional ones that default to "not
//! offered", and a `files()` accessor. Runtime model discovery lives on the
//! separate [`ProviderDiscovery`] trait.

use std::sync::Arc;

use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::decision_model::DecisionModel;
use crate::embedding_model::EmbeddingModel;
use crate::error::AiMuxError;
use crate::files_model::Files;
use crate::image_model::ImageModel;
use crate::language_model::LanguageModel;
use crate::reranking_model::RerankingModel;
use crate::search_model::SearchModel;
use crate::skills_model::Skills;
use crate::speech_model::SpeechModel;
use crate::transcription_model::TranscriptionModel;
use crate::video_model::VideoModel;

/// Language-model API variant exposed on a [`Provider`] alongside the default
/// [`Provider::language_model`] constructor.
// `#[non_exhaustive]`: more APIs (e.g. `Interactions`) may be added later, so
// `match` outside this crate requires a wildcard arm. (Kept out of the doc
// comment, which becomes part of the codegen manifest schema.)
#[non_exhaustive]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum LanguageApi {
    Chat,
    Responses,
    Completion,
    Messages,
}

impl LanguageApi {
    /// Canonical wire name (`"chat"`, `"responses"`, `"completion"`, `"messages"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Responses => "responses",
            Self::Completion => "completion",
            Self::Messages => "messages",
        }
    }
}

/// A provider factory.
///
/// Holds API keys / config and creates model instances by model id. The
/// shape follows AI SDK `ProviderV4`:
///
/// - [`language_model`](Self::language_model),
///   [`embedding_model`](Self::embedding_model) and
///   [`image_model`](Self::image_model) are required. A vendor that does not
///   offer a modality returns [`AiMuxError::NoSuchModel`] carrying the
///   matching `model_type` (`"languageModel"`, `"embeddingModel"`,
///   `"imageModel"`). Credential or settings errors are never reported as
///   `NoSuchModel`.
/// - [`transcription_model`](Self::transcription_model),
///   [`speech_model`](Self::speech_model),
///   [`reranking_model`](Self::reranking_model) and [`files`](Self::files)
///   are optional: `None` means the vendor does not offer that modality.
/// - [`decision_model`](Self::decision_model) is optional too. It is not a
///   member of `ProviderV4` but the AI SDK's structural `DecisionProvider`
///   extension, which the registry looks up
///   (`ai@7.0.128 src/decide/decision-provider.ts:7-11`).
/// - [`video_model`](Self::video_model) and
///   [`search_model`](Self::search_model) are aimux extensions; they are not
///   members of `ProviderV4`.
///
/// A provider has no `name()`: the name it was registered under belongs to
/// whoever holds the registry, and each model reports its own
/// [`LanguageModel::provider`] string.
pub trait Provider: Send + Sync {
    /// Specification version (always `"v4"`).
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    /// Create a language model by its id (e.g. `"gpt-4o"`).
    ///
    /// # Errors
    ///
    /// Returns [`AiMuxError::NoSuchModel`] with `model_type: "languageModel"`
    /// when the vendor offers no language models; implementations may also
    /// return lookup/auth errors for ids they cannot serve.
    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError>;

    /// Create an embedding model by its id (e.g. `"text-embedding-3-large"`).
    ///
    /// # Errors
    ///
    /// Returns [`AiMuxError::NoSuchModel`] with `model_type: "embeddingModel"`
    /// when the vendor offers no embedding models.
    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError>;

    /// Create an image model by its id (e.g. `"dall-e-3"`).
    ///
    /// # Errors
    ///
    /// Returns [`AiMuxError::NoSuchModel`] with `model_type: "imageModel"`
    /// when the vendor offers no image models.
    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError>;

    /// Create a transcription (STT) model; `None` when not offered.
    fn transcription_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// Create a speech (TTS) model; `None` when not offered.
    fn speech_model(&self, id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// Create a reranking model; `None` when not offered.
    fn reranking_model(&self, id: &str) -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// Create an experimental decision model
    /// (`DecisionProvider.decisionModel`); `None` when not offered.
    fn decision_model(&self, id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// The vendor's file-management interface; `None` when not offered.
    fn files(&self) -> Option<Arc<dyn Files>> {
        None
    }

    /// The vendor's skill-management interface; `None` when not offered.
    fn skills(&self) -> Option<Arc<dyn Skills>> {
        None
    }

    /// Create a video-generation model; `None` when not offered.
    ///
    /// aimux extension — not a member of AI SDK `ProviderV4`.
    fn video_model(&self, id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// Create a web-search model; `None` when not offered.
    ///
    /// aimux extension — not a member of AI SDK `ProviderV4`.
    fn search_model(&self, id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        let _ = id;
        None
    }

    /// aimux extension: construct a language model using an explicit
    /// [`LanguageApi`] variant (such as [`LanguageApi::Chat`] or
    /// [`LanguageApi::Responses`]).
    ///
    /// Returns `None` when this provider does not expose `api`.
    fn language_model_with_api(
        &self,
        api: LanguageApi,
        id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        let _ = (api, id);
        None
    }

    /// aimux extension: this provider's model-discovery side, when it has one
    /// (see [`ProviderDiscovery`]). `None` for vendors without a `/models`
    /// endpoint.
    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        None
    }
}

/// Token / request limits for a model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelLimits {
    /// Maximum total context window (input + output), in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// Maximum output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    /// Maximum input tokens (when distinct from `context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
}

/// A model entry returned by a provider's `/models` endpoint (the sparse,
/// account-level truth of "what this key can call").
///
/// Carries only what the provider's list response declares: always `id`, and
/// `owned_by`, `created` and the token `limits` when the provider sends them.
/// Configuration comes from `ModelSpec` (community knowledge); the host
/// merges the two as needed (RFC-0027). aimux itself does not combine them.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeModel {
    /// Model identifier, e.g. `"gpt-4o"`.
    pub id: String,
    /// `owned_by` field from OpenAI-compatible `/models` responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    /// `created` unix timestamp from OpenAI-compatible `/models` responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
    /// The token limits the provider declared for the model in the same list
    /// response (OpenRouter's `context_length` and
    /// `top_provider.max_completion_tokens`, vLLM's `max_model_len`). Absent
    /// when the provider declared none; never filled from the community
    /// catalogue or inferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ModelLimits>,
}

/// Runtime model discovery, implemented by providers that expose a
/// model-list endpoint (RFC-0027).
///
/// Separate from [`Provider`] because `ProviderV4` has no equivalent and most
/// vendors cannot list models.
pub trait ProviderDiscovery: Send + Sync {
    /// List the models this account can call on this provider, via the
    /// provider's `/models` endpoint.
    ///
    /// Returns **only the provider's official data** (`RuntimeModel`: id,
    /// owned_by, created, and the `limits` the list response declares) — no
    /// community catalogue enrichment. To supplement with model specs
    /// (capabilities, reasoning portrait, limits the list does not declare),
    /// call `get_model_specs` separately and merge in the host (RFC-0027).
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>>;
}

/// A reference to a provider is a provider, so a `&'static` default instance
/// (`openai()`, `anthropic()`, ...) can be registered as it is.
impl<P: Provider + ?Sized> Provider for &P {
    fn specification_version(&self) -> &'static str {
        (**self).specification_version()
    }

    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        (**self).language_model(id)
    }
    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        (**self).embedding_model(id)
    }
    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        (**self).image_model(id)
    }
    fn transcription_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        (**self).transcription_model(id)
    }
    fn speech_model(&self, id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        (**self).speech_model(id)
    }
    fn reranking_model(&self, id: &str) -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>> {
        (**self).reranking_model(id)
    }
    fn decision_model(&self, id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        (**self).decision_model(id)
    }
    fn files(&self) -> Option<Arc<dyn Files>> {
        (**self).files()
    }
    fn skills(&self) -> Option<Arc<dyn Skills>> {
        (**self).skills()
    }
    fn video_model(&self, id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        (**self).video_model(id)
    }
    fn search_model(&self, id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        (**self).search_model(id)
    }
    fn language_model_with_api(
        &self,
        api: LanguageApi,
        id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        (**self).language_model_with_api(api, id)
    }
    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        (**self).discovery()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_model_construction() {
        let r = RuntimeModel {
            id: "gpt-4o".into(),
            owned_by: Some("openai".into()),
            created: Some(1715367049),
            limits: None,
        };
        assert_eq!(r.id, "gpt-4o");
        assert_eq!(r.owned_by.as_deref(), Some("openai"));
    }
}
