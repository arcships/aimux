use crate::observation::{CallInput, ObservedStream, OperationKind, enter_operation};
use crate::operation::OperationSettings;
use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::{
    TranscriptionModel, TranscriptionStreamOptions, TranscriptionStreamResult,
};
use aimux_provider_utils::DiagnosticScope;

/// Start user-facing live transcription.
///
/// The live audio stream cannot be replayed, so session setup is attempted
/// once. The provider session applies the supplied abort signal and streaming
/// timeouts throughout connect, send, and receive.
///
/// # Errors
///
/// Returns [`AiMuxError::UnsupportedFunctionality`] when the model has no
/// streaming method (as `experimental_streamTranscribe`, `ai@7.0.127
/// src/transcribe/stream-transcribe.ts:125-138`), else the provider's
/// session-establishment error.
pub async fn stream_transcribe(
    model: &dyn TranscriptionModel,
    options: TranscriptionStreamOptions,
) -> Result<TranscriptionStreamResult, AiMuxError> {
    let settings = OperationSettings {
        max_retries: None,
        timeout: options.timeout,
        session_id: None,
    };
    let active = enter_operation(
        OperationKind::TranscriptionStream,
        model.provider(),
        model.model_id(),
        &settings,
    );
    let setup = active
        .run_scoped(async {
            active.emit_input(CallInput::TranscriptionStream { options: &options });
            let Some(stream) = model.do_stream(options) else {
                return Err(AiMuxError::UnsupportedFunctionality(format!(
                    "The {} model \"{}\" does not support streaming transcription.",
                    model.provider(),
                    model.model_id()
                )));
            };
            stream.await
        })
        .await;

    match setup {
        Err(error) => {
            active.finish_error(&error);
            Err(error)
        }
        Ok(mut result) => {
            if active.is_active() {
                let inner_call_scope = active.inner_call_scope();
                result.stream = Box::pin(ObservedStream::new(
                    result.stream,
                    active.into_guard(),
                    Some(inner_call_scope),
                ));
            } else if active.has_fetch_observers() {
                let scope = active.into_diagnostic_scope();
                result.stream = Box::pin(DiagnosticScope::scope_stream(Some(scope), result.stream));
            }
            Ok(result)
        }
    }
}
