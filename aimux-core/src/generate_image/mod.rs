use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::{ImageCallOptions, ImageModel, ImageResult};
use aimux_provider_utils::DiagnosticScope;

/// User-facing image generation with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn generate_image(
    model: &dyn ImageModel,
    options: ImageCallOptions,
) -> Result<ImageResult, AiMuxError> {
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
    let scope = crate::recording::unrecorded_operation_scope(
        "image-model",
        model.provider(),
        model.model_id(),
    );
    timeout::run(
        DiagnosticScope::scope(Some(scope), retries.retry(|| model.do_generate(&options))),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
