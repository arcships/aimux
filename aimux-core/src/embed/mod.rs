use crate::embedding_model::{EmbeddingCallOptions, EmbeddingModel, EmbeddingResult};
use crate::error::AiMuxError;
use crate::util::{retry, timeout};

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
    timeout::run(
        retries.retry(|| model.do_embed(&options)),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
