//! `custom_provider`: a provider assembled from alias tables, with an optional
//! fallback provider.
//!
//! Mirrors the AI SDK's `customProvider` (`ai/src/registry/custom-provider.ts`).
//! A lookup consults the alias table of its modality first, then the fallback
//! provider; with neither, it is [`AiMuxError::NoSuchModel`]. There are no
//! string aliases that resolve through a global default provider: Rust has
//! none.
//!
//! The aimux discovery extension ([`Provider::discovery`]) is forwarded the
//! way upstream forwards files and skills
//! (`ai@7.0.127 src/registry/custom-provider.ts:268-283`: the configured
//! interface, else the fallback provider's): the configured
//! [`CustomProviderOptions::discovery`], else the fallback provider's.

use std::collections::HashMap;
use std::sync::Arc;

use aimux_provider::decision_model::DecisionModel;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::files_model::Files;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider::reranking_model::RerankingModel;
use aimux_provider::search_model::SearchModel;
use aimux_provider::skills_model::Skills;
use aimux_provider::speech_model::SpeechModel;
use aimux_provider::transcription_model::TranscriptionModel;
use aimux_provider::video_model::VideoModel;

/// Options of [`custom_provider`]; every field is optional.
#[derive(Default)]
pub struct CustomProviderOptions {
    pub language_models: HashMap<String, Arc<dyn LanguageModel>>,
    pub embedding_models: HashMap<String, Arc<dyn EmbeddingModel>>,
    pub image_models: HashMap<String, Arc<dyn ImageModel>>,
    pub transcription_models: HashMap<String, Arc<dyn TranscriptionModel>>,
    pub speech_models: HashMap<String, Arc<dyn SpeechModel>>,
    pub reranking_models: HashMap<String, Arc<dyn RerankingModel>>,
    pub video_models: HashMap<String, Arc<dyn VideoModel>>,
    pub search_models: HashMap<String, Arc<dyn SearchModel>>,
    pub decision_models: HashMap<String, Arc<dyn DecisionModel>>,
    /// A files interface for uploading files.
    pub files: Option<Arc<dyn Files>>,
    /// A skills interface for uploading skills.
    pub skills: Option<Arc<dyn Skills>>,
    /// aimux extension: a model-discovery interface. Without one, the
    /// fallback provider's discovery is used.
    pub discovery: Option<Arc<dyn ProviderDiscovery>>,
    /// Consulted when a requested model is not in the alias tables.
    pub fallback_provider: Option<Arc<dyn Provider>>,
}

/// A provider built by [`custom_provider`].
pub struct CustomProvider {
    options: CustomProviderOptions,
    language_api_models:
        HashMap<aimux_provider::provider::LanguageApi, HashMap<String, Arc<dyn LanguageModel>>>,
}

/// Create a custom provider from alias tables and an optional fallback.
#[must_use]
pub fn custom_provider(options: CustomProviderOptions) -> CustomProvider {
    CustomProvider {
        options,
        language_api_models: HashMap::new(),
    }
}

impl CustomProvider {
    /// Register explicit models for a [`LanguageApi`](aimux_provider::provider::LanguageApi)
    /// constructor (no-op when `models` is empty), without falling back to
    /// `fallback_provider`.
    #[must_use]
    pub fn with_language_api_models(
        mut self,
        api: aimux_provider::provider::LanguageApi,
        models: HashMap<String, Arc<dyn LanguageModel>>,
    ) -> Self {
        if !models.is_empty() {
            self.language_api_models
                .entry(api)
                .or_default()
                .extend(models);
        }
        self
    }

    /// Register one explicit model for a [`LanguageApi`](aimux_provider::provider::LanguageApi)
    /// constructor without falling back to `fallback_provider`.
    #[must_use]
    pub fn with_language_api_model(
        mut self,
        api: aimux_provider::provider::LanguageApi,
        id: impl Into<String>,
        model: Arc<dyn LanguageModel>,
    ) -> Self {
        self.language_api_models
            .entry(api)
            .or_default()
            .insert(id.into(), model);
        self
    }
}

/// The aliased model, else what the fallback offers, else `NoSuchModel`.
fn resolve<T: ?Sized>(
    models: &HashMap<String, Arc<T>>,
    id: &str,
    model_type: &str,
    fallback: impl FnOnce() -> Option<Result<Arc<T>, AiMuxError>>,
) -> Result<Arc<T>, AiMuxError> {
    models
        .get(id)
        .map(|model| Ok(Arc::clone(model)))
        .or_else(fallback)
        .unwrap_or_else(|| Err(AiMuxError::no_such_model(id, model_type)))
}

impl Provider for CustomProvider {
    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        let o = &self.options;
        resolve(&o.language_models, id, "languageModel", || {
            o.fallback_provider.as_ref().map(|p| p.language_model(id))
        })
    }

    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        let o = &self.options;
        resolve(&o.embedding_models, id, "embeddingModel", || {
            o.fallback_provider.as_ref().map(|p| p.embedding_model(id))
        })
    }

    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        let o = &self.options;
        resolve(&o.image_models, id, "imageModel", || {
            o.fallback_provider.as_ref().map(|p| p.image_model(id))
        })
    }

    // The optional modalities are always defined here, as upstream: an id
    // neither table nor fallback serves is `NoSuchModel`, never `None`.

    fn transcription_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(
            &o.transcription_models,
            id,
            "transcriptionModel",
            || o.fallback_provider.as_ref()?.transcription_model(id),
        ))
    }

    fn speech_model(&self, id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(&o.speech_models, id, "speechModel", || {
            o.fallback_provider.as_ref()?.speech_model(id)
        }))
    }

    fn reranking_model(&self, id: &str) -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(&o.reranking_models, id, "rerankingModel", || {
            o.fallback_provider.as_ref()?.reranking_model(id)
        }))
    }

    fn video_model(&self, id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(&o.video_models, id, "videoModel", || {
            o.fallback_provider.as_ref()?.video_model(id)
        }))
    }

    fn search_model(&self, id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(&o.search_models, id, "searchModel", || {
            o.fallback_provider.as_ref()?.search_model(id)
        }))
    }

    /// `ai@7.0.128 src/registry/custom-provider.ts:241-258`: the alias, else
    /// the fallback provider's decision model, else `NoSuchModel`.
    fn decision_model(&self, id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        let o = &self.options;
        Some(resolve(&o.decision_models, id, "decisionModel", || {
            o.fallback_provider.as_ref()?.decision_model(id)
        }))
    }

    fn files(&self) -> Option<Arc<dyn Files>> {
        let o = &self.options;
        o.files
            .clone()
            .or_else(|| o.fallback_provider.as_ref()?.files())
    }

    fn skills(&self) -> Option<Arc<dyn Skills>> {
        let o = &self.options;
        o.skills
            .clone()
            .or_else(|| o.fallback_provider.as_ref()?.skills())
    }

    fn language_model_with_api(
        &self,
        api: aimux_provider::provider::LanguageApi,
        id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        let models = self.language_api_models.get(&api)?;
        if let Some(model) = models.get(id) {
            return Some(Ok(Arc::clone(model)));
        }
        Some(Err(AiMuxError::no_such_model(id, api.as_str())))
    }

    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        let o = &self.options;
        o.discovery
            .as_deref()
            .or_else(|| o.fallback_provider.as_ref()?.discovery())
    }
}
