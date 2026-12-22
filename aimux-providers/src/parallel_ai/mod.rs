//! Parallel AI provider.
//!
//! Implements the native Parallel Decisions protocol
//! (`@ai-sdk/parallel@3.0.26`, `POST {api_root}/decisions`) and the existing
//! Parallel AI web search protocol (`POST {api_root}/search`). A host-root
//! base URL gains the `/v1` API prefix when the provider is created.
//!
//! Parallel AI is a modality-specific provider: it exposes a web-grounded
//! decision model (Boolean, Choice and Score questions against one shared
//! state) and a web search model, and does not support language models.
//!
//! [`create_parallel_ai`] takes [`ParallelAiProviderSettings`], validates the base URL, fixes
//! the provider name and returns a [`ParallelAiProvider`]. The credential is not read
//! there: it is loaded for every request, from the setting or from `PARALLEL_API_KEY`.
//! [`parallel_ai()`] is the default instance; it reads nothing and cannot fail.

mod decision_api;
mod decision_model;
mod decision_model_options;
mod model_capabilities;
mod model_catalog;
mod provider;
mod search_model;

use std::sync::Arc;

use aimux_provider::decision_model::DecisionModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider::search_model::SearchModel;

pub use decision_api::ParallelCitation;
pub use decision_model::ParallelDecisionModel;
pub use decision_model_options::{
    ParallelDecisionModelId, ParallelDecisionModelOptions, ParallelDecisionProviderMetadata,
};
pub use model_capabilities::parallel_model_capabilities;
pub use model_catalog::{PARALLEL_DECISION_MODEL_IDS, PARALLEL_SUPPORTED_QUESTION_TYPES};
pub(crate) use provider::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};
pub use provider::{
    ParallelAiProvider, ParallelAiProviderSettings, create_parallel_ai, parallel_ai,
};
pub use search_model::ParallelAiSearchModel;

impl ParallelAiProvider {
    /// The search model; `provider()` is `"{name}.search"`.
    #[must_use]
    pub fn search_model(&self) -> ParallelAiSearchModel {
        ParallelAiSearchModel::from_config(self.search_model_config(), self.endpoints().search)
    }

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
            self.model_config_for(format!("{name}.decision")),
            self.endpoints().decisions,
        )
    }
}

impl Provider for ParallelAiProvider {
    crate::__unsupported_required_model!(language_model, LanguageModel, "languageModel");
    crate::__unsupported_required_model!(embedding_model, EmbeddingModel, "embeddingModel");
    crate::__unsupported_required_model!(image_model, ImageModel, "imageModel");

    fn search_model(&self, _id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.search_model())))
    }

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

#[cfg(test)]
mod tests;
