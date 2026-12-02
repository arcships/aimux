use async_trait::async_trait;

use std::sync::Arc;

use super::super::wrap_provider::wrap_provider;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingResult};
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::image_model::{ImageCallOptions, ImageResult};
use aimux_provider::image_model_middleware::ImageModelMiddleware;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::options::CallOptions;
use aimux_provider::provider::Provider;
use aimux_provider::result::{GenerateResult, StreamResult};

struct Language;

#[async_trait]
impl LanguageModel for Language {
    fn provider(&self) -> &str {
        "mock.chat"
    }

    fn model_id(&self) -> &str {
        "language"
    }

    async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unreachable!("not called")
    }

    async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
        unreachable!("not called")
    }
}

struct Image;

#[async_trait]
impl ImageModel for Image {
    fn provider(&self) -> &str {
        "mock.image"
    }

    fn model_id(&self) -> &str {
        "image"
    }

    fn max_images_per_call(&self) -> Option<u32> {
        None
    }

    async fn do_generate(&self, _: &ImageCallOptions) -> Result<ImageResult, AiMuxError> {
        unreachable!("not called")
    }
}

struct Embedding;

#[async_trait]
impl EmbeddingModel for Embedding {
    fn provider(&self) -> &str {
        "mock.embedding"
    }

    fn model_id(&self) -> &str {
        "embedding"
    }

    fn max_embeddings_per_call(&self) -> Option<u32> {
        None
    }

    fn supports_parallel_calls(&self) -> bool {
        true
    }

    async fn do_embed(&self, _: &EmbeddingCallOptions) -> Result<EmbeddingResult, AiMuxError> {
        unreachable!("not called")
    }
}

struct Mock {
    image: Arc<dyn ImageModel>,
    embedding: Arc<dyn EmbeddingModel>,
}

impl Provider for Mock {
    fn language_model(&self, _: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(Arc::new(Language))
    }

    fn embedding_model(&self, _: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Ok(self.embedding.clone())
    }

    fn image_model(&self, _: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Ok(self.image.clone())
    }
}

struct RenameLanguage;

impl LanguageModelMiddleware for RenameLanguage {
    fn override_model_id(&self, model: &dyn LanguageModel) -> Option<String> {
        Some(format!("wrapped-{}", model.model_id()))
    }
}

struct RenameImage;

impl ImageModelMiddleware for RenameImage {
    fn override_model_id(&self, model: &dyn ImageModel) -> Option<String> {
        Some(format!("wrapped-{}", model.model_id()))
    }
}

fn mock() -> (
    Arc<dyn Provider>,
    Arc<dyn ImageModel>,
    Arc<dyn EmbeddingModel>,
) {
    let image: Arc<dyn ImageModel> = Arc::new(Image);
    let embedding: Arc<dyn EmbeddingModel> = Arc::new(Embedding);
    let provider = Arc::new(Mock {
        image: image.clone(),
        embedding: embedding.clone(),
    });
    (provider, image, embedding)
}

/// `wrapProvider` (ai@7.0.127 `wrap-provider.ts:31-52`): language models
/// are always wrapped, image models only when image middleware is given,
/// and every other member is the provider's own.
#[test]
fn language_models_are_wrapped_and_other_members_pass_through() {
    let (provider, image, embedding) = mock();
    let wrapped = wrap_provider(provider, &[Arc::new(RenameLanguage)], &[]);

    let language = wrapped.language_model("language").unwrap();
    assert_eq!(language.model_id(), "wrapped-language");
    assert_eq!(language.provider(), "mock.chat");
    assert!(Arc::ptr_eq(&wrapped.image_model("image").unwrap(), &image));
    assert!(Arc::ptr_eq(
        &wrapped.embedding_model("embedding").unwrap(),
        &embedding
    ));
    assert!(wrapped.transcription_model("t").is_none());
    assert!(wrapped.files().is_none());
    assert_eq!(wrapped.specification_version(), "v4");
}

#[test]
fn image_models_are_wrapped_when_image_middleware_is_given() {
    let (provider, _, _) = mock();
    let wrapped = wrap_provider(
        provider,
        &[Arc::new(RenameLanguage)],
        &[Arc::new(RenameImage)],
    );
    assert_eq!(
        wrapped.image_model("image").unwrap().model_id(),
        "wrapped-image"
    );
    assert_eq!(
        wrapped.language_model("language").unwrap().model_id(),
        "wrapped-language"
    );
}
