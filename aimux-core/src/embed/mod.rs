use crate::observation::{
    CallInput, CallOutcome, OperationKind, SimpleCallContext, run_simple_operation,
};
use crate::operation::OperationSettings;
use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingModel, EmbeddingResult};
use aimux_provider::error::AiMuxError;

/// User-facing embedding operation with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn embed(
    model: &dyn EmbeddingModel,
    options: EmbeddingCallOptions,
) -> Result<EmbeddingResult, AiMuxError> {
    let ctx = SimpleCallContext {
        kind: OperationKind::Embedding,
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
        |opts| CallInput::Embedding { options: opts },
        |result| CallOutcome::Embedding { result },
        || model.do_embed(&options),
    )
    .await
}
