use crate::observation::{
    CallInput, CallOutcome, OperationKind, SimpleCallContext, run_simple_operation,
};
use crate::operation::OperationSettings;
use aimux_provider::error::AiMuxError;
use aimux_provider::reranking_model::{RerankingCallOptions, RerankingModel, RerankingResult};

/// User-facing reranking with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn rerank(
    model: &dyn RerankingModel,
    options: RerankingCallOptions,
) -> Result<RerankingResult, AiMuxError> {
    let ctx = SimpleCallContext {
        kind: OperationKind::Rerank,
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
        |opts| CallInput::Rerank { options: opts },
        |result| CallOutcome::Rerank { result },
        || model.do_rerank(&options),
    )
    .await
}
