use std::sync::Arc;

use async_trait::async_trait;

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::language_model_middleware::{LanguageModelMiddleware, LanguageModelOperation};
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};

struct WrappedLanguageModel {
    model: Arc<dyn LanguageModel>,
    middleware: Arc<dyn LanguageModelMiddleware>,
    provider: String,
    model_id: String,
}

/// Apply middleware in input order: the first entry is the outermost wrapper.
#[must_use]
pub fn wrap_language_model(
    model: Arc<dyn LanguageModel>,
    middleware: &[Arc<dyn LanguageModelMiddleware>],
    model_id: Option<&str>,
    provider_id: Option<&str>,
) -> Arc<dyn LanguageModel> {
    middleware.iter().rev().fold(model, |model, middleware| {
        let model = middleware.wrap_model(model.clone()).unwrap_or(model);
        let provider = provider_id
            .map(str::to_string)
            .or_else(|| middleware.override_provider(model.as_ref()))
            .unwrap_or_else(|| model.provider().to_string());
        let model_id = model_id
            .map(str::to_string)
            .or_else(|| middleware.override_model_id(model.as_ref()))
            .unwrap_or_else(|| model.model_id().to_string());
        Arc::new(WrappedLanguageModel {
            model,
            middleware: Arc::clone(middleware),
            provider,
            model_id,
        })
    })
}

#[async_trait]
impl LanguageModel for WrappedLanguageModel {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    /// The middleware's override, else the wrapped model's value, as
    /// `overrideSupportedUrls?.({ model }) ?? model.supportedUrls`
    /// (ai@7.0.127 `wrap-language-model.ts:79`), resolved when read.
    async fn supported_urls(&self) -> SupportedUrls {
        match self
            .middleware
            .override_supported_urls(self.model.as_ref())
            .await
        {
            Some(urls) => urls,
            None => self.model.supported_urls().await,
        }
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let params = self
            .middleware
            .transform_params(
                LanguageModelOperation::Generate,
                options.clone(),
                self.model.as_ref(),
            )
            .await?;
        let do_generate = || self.model.do_generate(&params);
        let do_stream = || self.model.do_stream(&params);
        self.middleware
            .wrap_generate(&params, self.model.as_ref(), &do_generate, &do_stream)
            .await
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let params = self
            .middleware
            .transform_params(
                LanguageModelOperation::Stream,
                options.clone(),
                self.model.as_ref(),
            )
            .await?;
        let do_generate = || self.model.do_generate(&params);
        let do_stream = || self.model.do_stream(&params);
        self.middleware
            .wrap_stream(&params, self.model.as_ref(), &do_generate, &do_stream)
            .await
    }
}
