use crate::observation::{
    CallInput, CallOutcome, OperationKind, SimpleCallContext, run_simple_operation,
};
use crate::operation::OperationSettings;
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
    let ctx = SimpleCallContext {
        kind: OperationKind::Search,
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
        |opts| CallInput::Search { options: opts },
        |result| CallOutcome::Search { result },
        || model.do_search(&options),
    )
    .await
}
