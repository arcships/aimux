use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{SearchCallOptions, SearchModel, SearchResult};

/// User-facing search with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn search(
    model: &dyn SearchModel,
    options: SearchCallOptions,
) -> Result<SearchResult, AiMuxError> {
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
    timeout::run(
        retries.retry(|| model.do_search(&options)),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
