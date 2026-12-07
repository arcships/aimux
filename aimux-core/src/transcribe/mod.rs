mod stream_transcribe;

pub use stream_transcribe::stream_transcribe;

use crate::util::download::create_download;
use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::{
    AudioInput, TranscriptionCallOptions, TranscriptionModel, TranscriptionResult,
};

/// User-facing non-streaming transcription with Core-owned retry and timeout.
///
/// An [`AudioInput::Url`] is downloaded first, once, with
/// [`TranscriptionCallOptions::download`] (AI SDK `transcribe`,
/// `transcribe.ts:192-199`); the download counts against the operation
/// timeout and observes the abort signal.
///
/// # Errors
///
/// Returns the download failure, the provider failure, retry exhaustion,
/// timeout, or caller abort.
pub async fn transcribe(
    model: &dyn TranscriptionModel,
    mut options: TranscriptionCallOptions,
) -> Result<TranscriptionResult, AiMuxError> {
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
    let scope = crate::recording::unrecorded_operation_scope(
        "transcription-model",
        model.provider(),
        model.model_id(),
    );
    let prepare_scope = scope
        .clone()
        .with_phase(aimux_provider_utils::ExchangePhase::Prepare);
    let operation = async {
        if let AudioInput::Url(url) = &options.audio {
            let download = options
                .download
                .clone()
                .unwrap_or_else(|| create_download(None));
            let file = aimux_provider_utils::DiagnosticScope::scope(
                Some(prepare_scope),
                download.download(url, abort_signal.as_ref()),
            )
            .await?;
            options.audio = AudioInput::Binary(file.data);
            if let Some(media_type) = file.media_type.as_deref().and_then(audio_media_type) {
                options.media_type = media_type;
            }
        }
        retries.retry(|| model.do_generate(&options)).await
    };
    timeout::run(
        aimux_provider_utils::DiagnosticScope::scope(Some(scope), operation),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}

/// A downloaded `Content-Type` normalized to a full `audio/<subtype>` type:
/// parameters are dropped and the value is lowercased. Generic or mislabeled
/// types (`application/octet-stream`, `binary/octet-stream`, `text/plain`)
/// return `None` so the media type stays the caller's (`transcribe.ts:305-320`).
fn audio_media_type(content_type: &str) -> Option<String> {
    let media_type = content_type.split(';').next()?.trim().to_ascii_lowercase();
    let (top_level, subtype) = media_type.split_once('/')?;
    (top_level == "audio" && !subtype.is_empty() && subtype != "*").then_some(media_type)
}

#[cfg(test)]
mod tests;
