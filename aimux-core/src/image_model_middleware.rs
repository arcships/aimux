//! Image-model middleware and wrapping, aligned with the upstream V4 hooks.

use async_trait::async_trait;
use futures::future::BoxFuture;

use crate::error::AiMuxError;
use crate::image_model::{ImageCallOptions, ImageModel, ImageResult};

/// Optional hooks for overriding model properties and wrapping generation.
#[async_trait]
pub trait ImageModelMiddleware: Send + Sync {
    fn override_provider(&self, _model: &dyn ImageModel) -> Option<String> {
        None
    }

    fn override_model_id(&self, _model: &dyn ImageModel) -> Option<String> {
        None
    }

    fn override_max_images_per_call(&self, _model: &dyn ImageModel) -> Option<u32> {
        None
    }

    /// `Some(None)` overrides support to unknown; `None` leaves it unchanged.
    fn override_supports_file_inputs(&self, _model: &dyn ImageModel) -> Option<Option<bool>> {
        None
    }

    /// `Some(None)` overrides support to unknown; `None` leaves it unchanged.
    fn override_supports_mask_inputs(&self, _model: &dyn ImageModel) -> Option<Option<bool>> {
        None
    }

    /// Transform the parameters passed to the wrapped operation.
    ///
    /// # Errors
    /// Returns an error if the parameters cannot be transformed.
    async fn transform_params(
        &self,
        params: ImageCallOptions,
        _model: &dyn ImageModel,
    ) -> Result<ImageCallOptions, AiMuxError> {
        Ok(params)
    }

    /// Wrap generation, with a callback using the transformed parameters.
    ///
    /// # Errors
    /// Returns a middleware error or the underlying generation error.
    async fn wrap_generate(
        &self,
        _params: &ImageCallOptions,
        _model: &dyn ImageModel,
        do_generate: &(dyn Fn() -> BoxFuture<'_, Result<ImageResult, AiMuxError>> + Send + Sync),
    ) -> Result<ImageResult, AiMuxError> {
        do_generate().await
    }
}

pub use crate::middleware::wrap_image_model;
