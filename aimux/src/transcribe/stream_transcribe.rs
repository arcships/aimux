use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::{
    TranscriptionModel, TranscriptionStreamOptions, TranscriptionStreamResult,
};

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
    let Some(stream) = model.do_stream(options) else {
        return Err(AiMuxError::UnsupportedFunctionality(format!(
            "The {} model \"{}\" does not support streaming transcription.",
            model.provider(),
            model.model_id()
        )));
    };
    stream.await
}
