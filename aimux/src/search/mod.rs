use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{SearchCallOptions, SearchModel, SearchResult};
use aimux_provider_utils::DiagnosticScope;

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
    let scope = crate::recording::unrecorded_operation_scope(
        "search-model",
        model.provider(),
        model.model_id(),
    );
    timeout::run(
        DiagnosticScope::scope(Some(scope), retries.retry(|| model.do_search(&options))),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
