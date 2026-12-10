use crate::observation::{
    CallInput, CallOutcome, OperationKind, SimpleCallContext, run_simple_operation,
};
use crate::operation::OperationSettings;
use aimux_provider::error::AiMuxError;
use aimux_provider::speech_model::{SpeechCallOptions, SpeechModel, SpeechResult};

/// User-facing speech generation with Core-owned retry and timeout.
///
/// # Errors
///
/// Returns the provider failure, retry exhaustion, timeout, or caller abort.
pub async fn generate_speech(
    model: &dyn SpeechModel,
    options: SpeechCallOptions,
) -> Result<SpeechResult, AiMuxError> {
    let ctx = SimpleCallContext {
        kind: OperationKind::Speech,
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
        |opts| CallInput::Speech { options: opts },
        |result| CallOutcome::Speech { result },
        || model.do_generate(&options),
    )
    .await
}
