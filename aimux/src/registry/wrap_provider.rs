//! Provider-level middleware: the AI SDK's `wrapProvider`
//! (ai@7.0.127 `middleware/wrap-provider.ts:20-53`).

use std::sync::Arc;

use crate::middleware::wrap_image_model;
use crate::middleware::wrap_language_model;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::files_model::Files;
use aimux_provider::image_model::ImageModel;
use aimux_provider::image_model_middleware::ImageModelMiddleware;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::provider::{LanguageApi, Provider, ProviderDiscovery};
use aimux_provider::reranking_model::RerankingModel;
use aimux_provider::search_model::SearchModel;
use aimux_provider::skills_model::Skills;
use aimux_provider::speech_model::SpeechModel;
use aimux_provider::transcription_model::TranscriptionModel;
use aimux_provider::video_model::VideoModel;

/// Wrap every language model of `provider` with `language_model_middleware`
/// and, when `image_model_middleware` is not empty, every image model with
/// it. The first middleware of each list is the outermost, as in
/// [`wrap_language_model`] and [`wrap_image_model`].
///
/// Every other member is the wrapped provider's own: embedding,
/// transcription, speech and reranking models, files and skills, as
/// upstream, and the aimux extensions (video, search and decision models,
/// discovery), which are members of [`Provider`] here.
#[must_use]
pub fn wrap_provider(
    provider: Arc<dyn Provider>,
    language_model_middleware: &[Arc<dyn LanguageModelMiddleware>],
    image_model_middleware: &[Arc<dyn ImageModelMiddleware>],
) -> Arc<dyn Provider> {
    Arc::new(WrappedProvider {
        provider,
        language_model_middleware: language_model_middleware.to_vec(),
        image_model_middleware: image_model_middleware.to_vec(),
    })
}

struct WrappedProvider {
    provider: Arc<dyn Provider>,
    language_model_middleware: Vec<Arc<dyn LanguageModelMiddleware>>,
    image_model_middleware: Vec<Arc<dyn ImageModelMiddleware>>,
}

impl Provider for WrappedProvider {
    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(wrap_language_model(
            self.provider.language_model(id)?,
            &self.language_model_middleware,
            None,
            None,
        ))
    }

    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        self.provider.embedding_model(id)
    }

    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Ok(wrap_image_model(
            self.provider.image_model(id)?,
            &self.image_model_middleware,
            None,
            None,
        ))
    }

    fn transcription_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        self.provider.transcription_model(id)
    }

    fn speech_model(&self, id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        self.provider.speech_model(id)
    }

    fn reranking_model(&self, id: &str) -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>> {
        self.provider.reranking_model(id)
    }

    fn files(&self) -> Option<Arc<dyn Files>> {
        self.provider.files()
    }

    fn skills(&self) -> Option<Arc<dyn Skills>> {
        self.provider.skills()
    }

    fn decision_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn aimux_provider::DecisionModel>, AiMuxError>> {
        self.provider.decision_model(id)
    }

    fn video_model(&self, id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        self.provider.video_model(id)
    }

    fn search_model(&self, id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        self.provider.search_model(id)
    }

    fn language_model_with_api(
        &self,
        api: LanguageApi,
        id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        self.provider.language_model_with_api(api, id).map(|res| {
            res.map(|model| wrap_language_model(model, &self.language_model_middleware, None, None))
        })
    }

    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        self.provider.discovery()
    }
}
