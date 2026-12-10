use crate::observation::{
    CallInput, CallOutcome, OperationKind, SimpleCallContext, run_simple_operation,
};
use crate::operation::OperationSettings;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::{ImageCallOptions, ImageModel, ImageResult};

/// User-facing image generation with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn generate_image(
    model: &dyn ImageModel,
    options: ImageCallOptions,
) -> Result<ImageResult, AiMuxError> {
    let ctx = SimpleCallContext {
        kind: OperationKind::Image,
        provider: model.provider(),
        model_id: model.model_id(),
        settings: OperationSettings {
            max_retries: options.max_retries,
            timeout: options.timeout,
            session_id: None,
        },
        abort_signal: options.abort_signal.clone(),
        options: &options,
    };
    run_simple_operation(
        ctx,
        |opts| CallInput::Image { options: opts },
        |result| CallOutcome::Image { result },
        || model.do_generate(&options),
    )
    .await
}
