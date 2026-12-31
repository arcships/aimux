//! Parallel AI provider.
//!
//! Implements the native Parallel Decisions protocol
//! (`@ai-sdk/parallel@3.0.26`, `POST {base_url}/decisions` with default
//! `https://api.parallel.ai/v1`) and the established Parallel AI web search
//! protocol (`POST {base_url}/v1/search` with default `https://api.parallel.ai`).
//!
//! Parallel AI is a modality-specific provider: it exposes a web-grounded
//! decision model (Boolean, Choice and Score questions against one shared
//! state) and a web search model, and does not support language models.
//!
//! [`create_parallel_ai`] takes [`ParallelAiProviderSettings`], validates the base URL, fixes
//! the provider name and returns a [`ParallelAiProvider`]. The credential is not read
//! there: it is loaded for every request, from the setting or from `PARALLEL_API_KEY`.
//! [`parallel_ai()`] is the default instance; it reads nothing and cannot fail.

#[cfg(feature = "parallel-ai-decision")]
mod decision_api;
#[cfg(feature = "parallel-ai-decision")]
mod decision_model;
#[cfg(feature = "parallel-ai-decision")]
mod decision_model_options;
#[cfg(feature = "parallel-ai-decision")]
mod model_capabilities;
#[cfg(feature = "parallel-ai-decision")]
mod model_catalog;
mod provider;
#[cfg(feature = "parallel-ai-search")]
mod search_model;

use std::sync::Arc;

#[cfg(feature = "parallel-ai-decision")]
use aimux_provider::decision_model::DecisionModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
#[cfg(feature = "parallel-ai-search")]
use aimux_provider::search_model::SearchModel;

#[cfg(feature = "parallel-ai-decision")]
pub use decision_api::ParallelCitation;
#[cfg(feature = "parallel-ai-decision")]
pub use decision_model::ParallelDecisionModel;
#[cfg(feature = "parallel-ai-decision")]
pub use decision_model_options::{
    ParallelDecisionModelId, ParallelDecisionModelOptions, ParallelDecisionProviderMetadata,
};
#[cfg(feature = "parallel-ai-decision")]
pub use model_capabilities::parallel_model_capabilities;
#[cfg(feature = "parallel-ai-decision")]
pub use model_catalog::{PARALLEL_DECISION_MODEL_IDS, PARALLEL_SUPPORTED_QUESTION_TYPES};
pub use provider::{
    ParallelAiProvider, ParallelAiProviderSettings, create_parallel_ai, parallel_ai,
};
#[cfg(feature = "parallel-ai-search")]
pub use search_model::ParallelAiSearchModel;

impl ParallelAiProvider {
    #[cfg(feature = "parallel-ai-search")]
    /// The search model (`POST {base_url}/v1/search`); `provider()` is
    /// `"{name}.search"`.
    #[must_use]
    pub fn search_model(&self) -> ParallelAiSearchModel {
        ParallelAiSearchModel::from_config(self.search_model_config(), provider::SEARCH_PATH)
    }

    #[cfg(feature = "parallel-ai-decision")]
    /// A Parallel Decisions model (`POST {base_url}/decisions`); `provider()`
    /// is `"parallel.decision"` for the default provider, or
    /// `"{name}.decision"` for a custom name.
    #[must_use]
    pub fn decision(&self, model_id: &str) -> ParallelDecisionModel {
        let name = match self.configured_name() {
            "parallel_ai" => "parallel",
            other => other,
        };
        ParallelDecisionModel::from_config(
            model_id.to_owned(),
            self.decision_model_config(format!("{name}.decision")),
            provider::DECISIONS_PATH,
        )
    }
}

impl Provider for ParallelAiProvider {
    aimux_provider_utils::__unsupported_required_model!(
        language_model,
        LanguageModel,
        "languageModel"
    );
    aimux_provider_utils::__unsupported_required_model!(
        embedding_model,
        EmbeddingModel,
        "embeddingModel"
    );
    aimux_provider_utils::__unsupported_required_model!(image_model, ImageModel, "imageModel");

    #[cfg(feature = "parallel-ai-search")]
    fn search_model(&self, _id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.search_model())))
    }

    #[cfg(feature = "parallel-ai-decision")]
    /// A Parallel Decisions model (`POST {base_url}/decisions`). An empty
    /// model id is rejected with `NoSuchModel`, as upstream `decisionModel`
    /// throws `NoSuchModelError`.
    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        if model_id.is_empty() {
            return Some(Err(AiMuxError::no_such_model(model_id, "decisionModel")));
        }
        Some(Ok(Arc::new(self.decision(model_id))))
    }
}

#[cfg(all(test, feature = "parallel-ai-decision"))]
mod tests;
