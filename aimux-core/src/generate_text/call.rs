//! Non-streaming text generation (`generate_text`).

use std::time::Instant;

use tracing::Instrument;

use super::convert_content::{
    build_generated_step, convert_generated_content, ms_between, tool_choice_violation,
};
use super::generate_text_result::{GenerateTextResult, generate_output};
use super::options::GenerateTextOptions;
use super::parse_tool_call::parse_tool_call;
use crate::message::{ModelMessage, ModelPrompt};
use crate::operation::OperationSettings;
use crate::prompt::{
    convert_with_downloaded_assets, download_assets, may_need_downloads, standardize_prompt,
};
use crate::util::download::create_default_download_function;
use crate::util::{retry, timeout};
use aimux_provider::AbortSignal;
use aimux_provider::download::DownloadFunction;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateContent, GenerateResult};

/// The provider id the prompt conversion gets: `'openai'` for `'openai.chat'`
/// (upstream passes `model.provider.split('.')[0]`, `ai`
/// `generate-text/generate-text.ts:970` and
/// `generate-text/stream-language-model-call.ts:311`).
fn provider_id(model: &dyn LanguageModel) -> Option<&str> {
    model.provider().split('.').next()
}

/// Generate text (non-streaming).
///
/// # Example
///
/// ```no_run
/// use aimux_core::prelude::*;
/// use aimux_provider::prelude::*;
///
/// # async fn example(model: &dyn LanguageModel) -> Result<(), AiMuxError> {
/// let result = generate_text(
///     model,
///     "What is Rust?",
///     GenerateTextOptions::default(),
/// ).await?;
///
/// println!("{}", result.text());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns the error produced by the model's `do_generate` call (provider API,
/// network, or abort), and the output's parse error when the final step's
/// text does not parse.
pub async fn generate_text(
    model: &dyn LanguageModel,
    prompt: impl Into<ModelPrompt>,
    options: GenerateTextOptions,
) -> Result<GenerateTextResult, AiMuxError> {
    let settings = options.operation_settings();
    settings
        .clone()
        .scope(generate_in_operation(
            model,
            OperationPrompt::User(prompt.into()),
            options,
            settings,
        ))
        .await
}

// Replay already has a provider prompt. Keep it intact instead of converting
// through user content, which cannot represent every provider part.
pub(crate) async fn generate_text_from_language_model_prompt(
    model: &dyn LanguageModel,
    lm_prompt: LanguageModelPrompt,
    messages: Vec<ModelMessage>,
    options: GenerateTextOptions,
) -> Result<GenerateTextResult, AiMuxError> {
    let settings = options.operation_settings();
    settings
        .clone()
        .scope(generate_in_operation(
            model,
            OperationPrompt::Model {
                prompt: lm_prompt,
                messages,
            },
            options,
            settings,
        ))
        .await
}

/// The prompt of a text operation.
enum OperationPrompt {
    /// A user prompt, prepared inside the operation ([`prepare_prompt`]).
    User(ModelPrompt),
    /// A model prompt sent as it is (replay), with the user messages it was
    /// made from.
    Model {
        prompt: LanguageModelPrompt,
        messages: Vec<ModelMessage>,
    },
}

/// Standardize a user prompt, download the file URLs the model does not
/// fetch itself, and convert it for the model: the AI SDK's
/// `convertToLanguageModelPrompt` with the model's `supportedUrls` and the
/// operation's `experimental_download` (ai@7.0.127
/// `prompt/convert-to-language-model-prompt.ts:36-55`,
/// `generate-text/generate-text.ts:963-971`).
///
/// It runs inside the operation, before the model call: the download
/// observes the caller's abort signal and the operation timeout.
pub(super) async fn prepare_prompt(
    model: &dyn LanguageModel,
    prompt: ModelPrompt,
    instructions: Option<&str>,
    download: Option<DownloadFunction>,
    abort_signal: Option<&AbortSignal>,
    operation_timeout: timeout::OperationTimeout,
    retain_messages: bool,
) -> Result<(LanguageModelPrompt, Vec<ModelMessage>), AiMuxError> {
    let (messages, instructions) = standardize_prompt(prompt, instructions)?;
    // A prompt without file parts plans no download, so the default download
    // function has nothing to do and the model's supported URLs (a map of
    // compiled patterns, cloned per call) are not needed. A caller's own
    // download function is still called, as before, even with nothing planned.
    let assets = if download.is_none() && !may_need_downloads(&messages) {
        Default::default()
    } else {
        let supported_urls = timeout::run(
            async { Ok(model.supported_urls().await) },
            abort_signal,
            operation_timeout,
        )
        .await?;
        let download = download
            .unwrap_or_else(|| create_default_download_function(None, abort_signal.cloned()));
        timeout::run(
            download_assets(&messages, &download, &supported_urls),
            abort_signal,
            operation_timeout,
        )
        .await?
    };
    let lm_prompt =
        convert_with_downloaded_assets(&messages, instructions, provider_id(model), &assets)?;
    // The messages are kept only as the context of a tool-call repair; without
    // a repair function nothing reads them again, so they are released here
    // rather than held for the whole call (a stream holds them until it ends).
    Ok((
        lm_prompt,
        if retain_messages {
            messages
        } else {
            Vec::new()
        },
    ))
}

// The operation body runs inside its settings' scope, where the model, the
// composite children and the recorder read them.
async fn generate_in_operation(
    model: &dyn LanguageModel,
    prompt: OperationPrompt,
    options: GenerateTextOptions,
    settings: OperationSettings,
) -> Result<GenerateTextResult, AiMuxError> {
    let include = options.include.unwrap_or_default();
    let repair_tool_call = options.repair_tool_call.clone();
    let tools = options.tools.clone();
    let operation_instructions = options.instructions.clone();
    let output = options.output.clone();
    if let Some(output) = &output {
        output.validate()?;
    }
    let operation_timeout = timeout::OperationTimeout::new(settings.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();

    // 1. Convert the user prompt to the provider-facing prompt.
    let (lm_prompt, messages) = match prompt {
        OperationPrompt::User(prompt) => {
            prepare_prompt(
                model,
                prompt,
                operation_instructions.as_deref(),
                options.download.clone(),
                abort_signal.as_ref(),
                operation_timeout,
                repair_tool_call.is_some(),
            )
            .await?
        }
        OperationPrompt::Model { prompt, messages } => (prompt, messages),
    };

    // 2. Build CallOptions.
    let call_options = options.into_call_options(lm_prompt);
    let retries = retry::prepare_retries(settings.max_retries, abort_signal.clone());

    // 2a. RFC-0023: 关闭时零成本(M2 评审)——仅在录制开启时生成 call_id
    //     并绑定 recorder 快照;传输封闭由层 A 收尾声明(P1 无层 B,barrier
    //     前提;P2 移交层 B)。
    let context = crate::recording::recorder().map(|recorder| {
        let ctx =
            crate::recording::RecordingContext::new(crate::recording::new_call_id(), recorder);
        ctx.recorder.record_input(
            &ctx.call_id,
            &call_options,
            model.provider(),
            model.model_id(),
        );
        ctx.recorder.record_provider(
            &ctx.call_id,
            &crate::recording::ProviderRecord::from_model(model.provider(), model.model_id()),
        );
        // 层 A 早发 closed(defense-in-depth):无 HTTP 的调用(mock/local)也
        // 能完成 barrier;真实 HTTP 的骨架 finalized=false 仍会挡写,由层 B
        // 结束再发 closed 完成。双发幂等。
        ctx.recorder.record_transport_closed(&ctx.call_id);
        ctx
    });
    let call_id = context.as_ref().map(|c| c.call_id.clone());
    let recorder = context.as_ref().map(|c| c.recorder.clone());

    // 2b. Session grouping (RFC-0024): explicit session_id first, opt-in
    //     prompt-prefix inference as fallback. Recorded before the call so
    //     failures are still part of the session. No-op unless a
    //     SessionStore is registered (init_session_store); the resolution
    //     and store lookups are cheap (once-locked env check + two RwLock
    //     reads) when no store / inferer is registered.
    if let (Some((session_id, source)), Some(store)) = (
        crate::session::resolve_session_id(settings.session_id.as_deref(), &call_options.prompt),
        crate::session::session_store(),
    ) {
        let call = store.append(&session_id, call_id.as_deref(), source);
        // RFC-0024 P3: 录制带上会话归组信息(仅录制开启时有效;
        // recorder/call_id 同时存在才可能被写入)。
        if let (Some(recorder), Some(call_id)) = (&recorder, &call_id) {
            recorder.record_session(call_id, &session_id, call.step);
        }
    }

    // 3. Call provider, inside the "generate" span (RFC-0014 §4.1 span tree).
    //    The http layer's `http_request` span nests under this one.
    //    `stepStartTimestampMs` (generate-text.ts:1023) is taken before the
    //    retry loop, so the response time includes retries (:1068).
    let started = Instant::now();
    let span = tracing::info_span!(
        target: "aimux_core::generate",
        "generate",
        provider = %model.provider(),
        model = %model.model_id(),
        modality = "text",
    );
    let operation = crate::recording::RecordingContext::scope(
        context.clone(),
        retries.retry(|| {
            if let Some(context) = &context {
                let _ = context.start_attempt();
            }
            do_generate_with_logging(
                model,
                &call_options,
                include.response_body(),
                span.clone(),
                started,
            )
        }),
    );
    let result = match timeout::run(operation, abort_signal.as_ref(), operation_timeout).await {
        Ok(r) => r,
        Err(e) => {
            if let (Some(rec), Some(call_id)) = (&recorder, &call_id) {
                rec.record_outcome(call_id, &crate::recording::OutcomeRecord::from_error(&e));
            }
            return Err(e);
        }
    };
    let response_time_ms = ms_between(started, Instant::now());

    // 4. Parse tool calls, build the step and parse the output. Parsing,
    //    repair and file resolution are part of the user operation: the
    //    outcome is recorded once this phase has completed within the same
    //    deadline/cancellation scope as the provider call.
    let step = async {
        let mut tool_calls = Vec::new();
        for content in &result.content {
            if let GenerateContent::ToolCall(call) = content {
                let parsed = timeout::run(
                    async {
                        Ok(parse_tool_call(
                            call.clone(),
                            tools.as_deref(),
                            repair_tool_call.as_ref(),
                            &messages,
                            operation_instructions.as_deref(),
                        )
                        .await)
                    },
                    abort_signal.as_ref(),
                    operation_timeout,
                )
                .await?;
                tool_calls.push(parsed);
            }
        }
        if let Some(error) = tool_choice_violation(
            call_options.tool_choice.as_ref(),
            tool_calls.iter().map(|call| call.tool_name.as_str()),
            result.finish_reason.unified,
            model,
            || result.content.clone(),
        ) {
            return Err(error);
        }
        // The step time ends after tool handling and before content
        // conversion (generate-text.ts:1382, :1437-1446).
        let step_time_ms = ms_between(started, Instant::now());
        let content = convert_generated_content(
            &result,
            &tool_calls,
            tools.as_deref(),
            abort_signal.as_ref(),
            operation_timeout,
        )
        .await?;
        Ok::<_, AiMuxError>(build_generated_step(
            model,
            call_id.clone(),
            result,
            content,
            response_time_ms,
            step_time_ms,
            include,
        ))
    }
    .await;
    let outcome = step.and_then(|step| {
        let output = generate_output(&step, output.as_ref())?;
        Ok(GenerateTextResult::from_steps(vec![step], output))
    });
    if let (Some(rec), Some(call_id)) = (&recorder, &call_id) {
        rec.record_outcome(
            call_id,
            &match &outcome {
                Ok(result) => crate::recording::OutcomeRecord::success(
                    result.finish_reason(),
                    &result.final_step().usage,
                ),
                Err(error) => crate::recording::OutcomeRecord::from_error(error),
            },
        );
    }
    outcome
}

tokio::task_local! {
    static PROVIDER_RESPONSE_BODY: bool;
}

/// The generation operation's response-body preference, including its default.
/// Direct model calls retain the provider's default.
#[doc(hidden)]
#[must_use]
pub fn provider_response_body_preference() -> Option<bool> {
    PROVIDER_RESPONSE_BODY.try_with(|include| *include).ok()
}

/// Run `do_generate` inside the RFC-0014 `generate` span and emit the
/// `generate_end` event. A plain async fn (rather than an inline async block)
/// so the `?` error type is pinned by the declared return type.
async fn do_generate_with_logging(
    model: &dyn LanguageModel,
    call_options: &CallOptions,
    response_body: bool,
    span: tracing::Span,
    started: Instant,
) -> Result<GenerateResult, AiMuxError> {
    let r = PROVIDER_RESPONSE_BODY
        .scope(response_body, model.do_generate(call_options))
        .instrument(span)
        .await?;
    tracing::info!(
        target: "aimux_core::generate",
        ok = true,
        duration_ms = started.elapsed().as_millis() as u64,
        finish_reason = ?r.finish_reason.unified,
        "generate_end"
    );
    Ok(r)
}
