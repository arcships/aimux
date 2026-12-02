use crate::util::{retry, timeout};
use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingModel, EmbeddingResult};
use aimux_provider::error::AiMuxError;
use aimux_provider_utils::DiagnosticScope;

/// User-facing embedding operation with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn embed(
    model: &dyn EmbeddingModel,
    options: EmbeddingCallOptions,
) -> Result<EmbeddingResult, AiMuxError> {
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
    let scope = crate::recording::unrecorded_operation_scope(
        "embedding",
        model.provider(),
        model.model_id(),
    );
    timeout::run(
        DiagnosticScope::scope(Some(scope), retries.retry(|| model.do_embed(&options))),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
