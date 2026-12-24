//! Live / model-level request re-execution from Schema 3 recordings (RFC-0048 §4.3).

use aimux_core::decide::{DecideOptions, DecideResult, decide};
use aimux_core::generate::{GenerateTextOptions, GenerateTextResult};
use aimux_core::generate_text::generate_text_from_language_model_prompt;
use aimux_core::operation::OperationSettings;
use aimux_core::output::Output;
use aimux_core::prompt::ToolChoice;
use aimux_provider::AbortSignal;
use aimux_provider::decision_model::DecisionModel;
use aimux_provider::download::DownloadFunction;
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::options::{CallOptions, ResponseFormat};
use aimux_provider::tool::LanguageModelV4ToolChoice;

use crate::recording::{InputRecord, Recording, RecordingOperation};

/// Optional field overrides applied when re-running a recorded language-model call.
#[derive(Debug, Clone, Default)]
pub struct ReplayOverrides {
    pub prompt: Option<LanguageModelPrompt>,
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u32>,
}

/// Re-executes a recorded language-model call against `model`.
///
/// # Errors
/// Returns [`AiMuxError`] if the recording is not a language-model call, lacks captured input, fails to decode recorded options, or the model call fails.
pub async fn replay_with_model(
    recording: &Recording,
    model: &dyn LanguageModel,
    overrides: Option<&ReplayOverrides>,
) -> Result<GenerateTextResult, AiMuxError> {
    replay_with_model_with_input(recording, model, overrides, None, None, false).await
}

/// Re-executes a language-model recording against `model` with an optional
/// explicit [`InputRecord`] override, [`AbortSignal`], and offline download guard.
///
/// # Errors
/// Returns [`AiMuxError`] if the recording is not a language-model call, lacks
/// input, fails to decode options, or the model call fails.
pub async fn replay_with_model_with_input(
    recording: &Recording,
    model: &dyn LanguageModel,
    overrides: Option<&ReplayOverrides>,
    input_override: Option<&InputRecord>,
    abort_signal: Option<AbortSignal>,
    block_downloads: bool,
) -> Result<GenerateTextResult, AiMuxError> {
    if recording.operation != RecordingOperation::LanguageModel {
        return Err(AiMuxError::invalid_argument(
            "language replay requires a language-model recording",
        ));
    }
    let input = match input_override {
        Some(custom) => custom,
        None => recording.input.as_captured().ok_or_else(|| {
            AiMuxError::invalid_argument(format!(
                "language replay requires captured input (found {})",
                recording.input.reason_slug()
            ))
        })?,
    };
    let mut call_options: CallOptions =
        serde_json::from_value(input.options.clone()).map_err(|e| AiMuxError::JsonParse {
            message: format!("replay: invalid recorded CallOptions: {e}"),
            cause: Some(ErrorCause::source(&e)),
        })?;
    let settings: OperationSettings =
        serde_json::from_value(input.options.clone()).map_err(|e| AiMuxError::JsonParse {
            message: format!("replay: invalid recorded OperationSettings: {e}"),
            cause: Some(ErrorCause::source(&e)),
        })?;
    if call_options.prompt.is_empty() && !input.prompt.is_empty() {
        call_options.prompt = input.prompt.clone();
    }

    if let Some(o) = overrides {
        if let Some(prompt) = &o.prompt {
            call_options.prompt = prompt.clone();
        }
        if o.temperature.is_some() {
            call_options.temperature = o.temperature;
        }
        if o.max_output_tokens.is_some() {
            call_options.max_output_tokens = o.max_output_tokens;
        }
    }

    let prompt = std::mem::take(&mut call_options.prompt);
    let mut options = generate_options_from_call_options(call_options, settings);
    options.abort_signal = abort_signal;
    if block_downloads {
        options.download = Some(reject_offline_download());
    }
    generate_text_from_language_model_prompt(model, prompt, Vec::new(), options).await
}

/// Re-executes a recorded decision call against `model`.
///
/// # Errors
/// Returns [`AiMuxError`] if the recording is not a decision call, lacks captured input, fails to decode recorded options, or the model call fails.
pub async fn replay_decision_with_model(
    recording: &Recording,
    model: &dyn DecisionModel,
) -> Result<DecideResult, AiMuxError> {
    replay_decision_with_model_with_input(recording, model, None, None, false).await
}

/// Re-executes a decision recording against `model` with optional explicit
/// [`InputRecord`] override, [`AbortSignal`], and offline download guard.
///
/// # Errors
/// Returns [`AiMuxError`] if the recording is not a decision call, lacks input,
/// fails to decode `DecideOptions`, or the model call fails.
pub async fn replay_decision_with_model_with_input(
    recording: &Recording,
    model: &dyn DecisionModel,
    input_override: Option<&InputRecord>,
    abort_signal: Option<AbortSignal>,
    block_downloads: bool,
) -> Result<DecideResult, AiMuxError> {
    if recording.operation != RecordingOperation::Decision {
        return Err(AiMuxError::invalid_argument(
            "decision replay requires a decision recording",
        ));
    }
    let input = match input_override {
        Some(custom) => custom,
        None => recording.input.as_captured().ok_or_else(|| {
            AiMuxError::invalid_argument(format!(
                "decision replay requires captured input (found {})",
                recording.input.reason_slug()
            ))
        })?,
    };
    let mut options: DecideOptions =
        serde_json::from_value(input.options.clone()).map_err(|e| AiMuxError::JsonParse {
            message: format!("decision replay: invalid recorded DecideOptions: {e}"),
            cause: Some(ErrorCause::source(&e)),
        })?;
    if abort_signal.is_some() {
        options.abort_signal = abort_signal;
    }
    if block_downloads {
        options.download = Some(reject_offline_download());
    }
    decide(model, options).await
}

fn reject_offline_download() -> DownloadFunction {
    DownloadFunction::new(|requests| async move {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        Err(AiMuxError::UnsupportedFunctionality(
            "offline replay does not support URL downloads".into(),
        ))
    })
}

fn user_tool_choice(choice: LanguageModelV4ToolChoice) -> ToolChoice {
    match choice {
        LanguageModelV4ToolChoice::Auto => ToolChoice::Auto,
        LanguageModelV4ToolChoice::None => ToolChoice::None,
        LanguageModelV4ToolChoice::Required => ToolChoice::Required,
        LanguageModelV4ToolChoice::Tool { tool_name } => ToolChoice::Tool { tool_name },
    }
}

fn generate_options_from_call_options(
    o: CallOptions,
    settings: OperationSettings,
) -> GenerateTextOptions {
    GenerateTextOptions {
        max_output_tokens: o.max_output_tokens,
        temperature: o.temperature,
        stop_sequences: o.stop_sequences,
        top_p: o.top_p,
        top_k: o.top_k,
        presence_penalty: o.presence_penalty,
        frequency_penalty: o.frequency_penalty,
        output: o.response_format.map(output_for_response_format),
        include: None,
        seed: o.seed,
        tools: o.tools,
        tool_choice: o.tool_choice.map(user_tool_choice),
        headers: o.headers,
        provider_options: o.provider_options,
        reasoning: o.reasoning,
        instructions: None,
        max_retries: settings.max_retries,
        timeout: settings.timeout,
        session_id: settings.session_id,
        abort_signal: None,
        include_raw_chunks: o.include_raw_chunks,
        strict_stream: o.strict_stream,
        repair_tool_call: None,
        download: None,
    }
}

fn output_for_response_format(format: ResponseFormat) -> Output {
    match format {
        ResponseFormat::Text => Output::Text {},
        ResponseFormat::Json {
            schema: Some(schema),
            name,
            description,
        } => Output::Object {
            schema,
            name,
            description,
        },
        ResponseFormat::Json {
            schema: None,
            name,
            description,
        } => Output::Json { name, description },
    }
}
