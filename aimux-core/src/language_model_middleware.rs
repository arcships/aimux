//! Language-model middleware and wrapping, aligned with the upstream V4 hooks.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;

use crate::error::AiMuxError;
use crate::language_model::{LanguageModel, SupportedUrls};
use crate::options::CallOptions;
use crate::result::{GenerateResult, StreamResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageModelOperation {
    Generate,
    Stream,
}

/// Optional hooks for transforming parameters and wrapping either operation.
/// The supplied callbacks invoke either operation using the transformed parameters.
#[async_trait]
pub trait LanguageModelMiddleware: Send + Sync {
    /// Optional construction-time decorator for middleware that must retain the
    /// model, such as tracing. Ordinary parameter and operation hooks then wrap
    /// this decorated model.
    fn wrap_model(&self, _model: Arc<dyn LanguageModel>) -> Option<Arc<dyn LanguageModel>> {
        None
    }

    fn override_provider(&self, _model: &dyn LanguageModel) -> Option<String> {
        None
    }

    fn override_model_id(&self, _model: &dyn LanguageModel) -> Option<String> {
        None
    }

    /// Replaces the wrapped model's supported URLs. Async, as the AI SDK's
    /// `overrideSupportedUrls` may return a `PromiseLike` (provider@4.0.21
    /// `language-model-v4-middleware.ts:33-35`).
    async fn override_supported_urls(&self, _model: &dyn LanguageModel) -> Option<SupportedUrls> {
        None
    }

    async fn transform_params(
        &self,
        _operation: LanguageModelOperation,
        params: CallOptions,
        _model: &dyn LanguageModel,
    ) -> Result<CallOptions, AiMuxError> {
        Ok(params)
    }

    async fn wrap_generate(
        &self,
        _params: &CallOptions,
        _model: &dyn LanguageModel,
        do_generate: &(dyn Fn() -> BoxFuture<'_, Result<GenerateResult, AiMuxError>> + Send + Sync),
        _do_stream: &(dyn Fn() -> BoxFuture<'_, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<GenerateResult, AiMuxError> {
        do_generate().await
    }

    async fn wrap_stream(
        &self,
        _params: &CallOptions,
        _model: &dyn LanguageModel,
        _do_generate: &(
             dyn Fn() -> BoxFuture<'_, Result<GenerateResult, AiMuxError>> + Send + Sync
         ),
        do_stream: &(dyn Fn() -> BoxFuture<'_, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<StreamResult, AiMuxError> {
        do_stream().await
    }
}

pub use crate::middleware::wrap_language_model;
