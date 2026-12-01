use crate::util::{retry, timeout};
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
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
    timeout::run(
        retries.retry(|| model.do_generate(&options)),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}
