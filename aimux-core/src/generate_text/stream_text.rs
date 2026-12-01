//! Streaming text generation (`stream_text`).

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Instant;

use futures::Stream;
use tracing::Instrument;

use super::call::prepare_prompt;
use super::content_part::{GeneratedFileOutput, ToolApprovalRequestOutput};
use super::convert_content::{
    invalid_tool_call_error, provider_tool_result_part, resolve_file, response_metadata_defaults,
    tool_choice_violation_error,
};
use super::options::GenerateTextOptions;
use super::parse_tool_call::parse_tool_call;
use super::step_result::StepModel;
use super::stream_step::{
    StreamStep, StreamedContent, aborted_stream_part, check_active_stream_part,
    exceeded_deadline_error, spawn_stream_pump,
};
use super::stream_text_result::StreamTextResult;
use super::text_stream_part::{
    StreamPartPayload, TextStreamPart, into_text_stream_part, split_stream_part_payload,
    widen_stream_part,
};
use super::tool_call::ToolCall;
use crate::message::ModelPrompt;
use crate::operation::OperationSettings;
use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::result::StreamResult;
use aimux_provider::shared::RequestInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::FinishReasonUnified;

/// Stream text from the model.
///
/// # Example
///
/// ```no_run
/// use aimux_core::prelude::*;
/// use aimux_provider::prelude::*;
/// use futures::StreamExt;
///
/// # async fn example(model: &dyn LanguageModel) -> Result<(), AiMuxError> {
/// let result = stream_text(
///     model,
///     "Write a haiku about Rust.",
///     GenerateTextOptions::default(),
/// ).await?;
///
/// let mut stream = result.stream;
/// while let Some(part) = stream.next().await {
///     if let TextStreamPart::TextDelta { text, .. } = part? {
///         print!("{}", text);
///     }
/// }
/// # Ok(())
/// # }
/// ```
///
/// The stream is framed as the AI SDK's `fullStream`
/// (`stream-text.ts:1855`, `:2830-2840`, `:3015-3135`): `Start`, then
/// `StartStep` on the step's first chunk, the content parts, `FinishStep` and
/// `Finish`. Aborting ends it with an `Abort` part (`:1860-1882`).
///
/// # Errors
///
/// Returns setup failures from the model's `do_stream` call. Provider error
/// events surface as `Ok(TextStreamPart::Error { .. })`; transport failures
/// and Core timeouts surface as `Err(AiMuxError)` stream items.
pub async fn stream_text(
    model: &dyn LanguageModel,
    prompt: impl Into<ModelPrompt>,
    options: GenerateTextOptions,
) -> Result<StreamTextResult, AiMuxError> {
    let settings = options.operation_settings();
    settings
        .clone()
        .scope(stream_in_operation(model, prompt.into(), options, settings))
        .await
}

// The stream setup runs inside the operation settings' scope, like
// `generate_in_operation`. The pump task that drives the returned stream
// calls no model and does not read them.
async fn stream_in_operation(
    model: &dyn LanguageModel,
    prompt: ModelPrompt,
    options: GenerateTextOptions,
    settings: OperationSettings,
) -> Result<StreamTextResult, AiMuxError> {
    // 1. Convert user prompt to provider-facing prompt.
    let include = options.include.unwrap_or_default();
    let repair_tool_call = options.repair_tool_call.clone();
    let tools = options.tools.clone();
    let operation_instructions = options.instructions.clone();
    let output = options.output.clone();
    if let Some(output) = &output {
        output.validate()?;
    }
    let stream_timeout = settings.timeout.unwrap_or_default();
    let operation_timeout = timeout::OperationTimeout::new(stream_timeout)?;
    let (lm_prompt, messages) = prepare_prompt(
        model,
        prompt,
        operation_instructions.as_deref(),
        options.download.clone(),
        options.abort_signal.as_ref(),
        operation_timeout,
        repair_tool_call.is_some(),
    )
    .await?;

    // 2. Build CallOptions.
    let call_options = options.into_call_options(lm_prompt);
    // Armed before the model call (after the prompt's downloads, which only
    // the total and step deadlines bound): providers await their first SSE
    // event inside do_stream, so the first-chunk budget must already be
    // counting there — a 200-then-silence server is otherwise unbounded when
    // only first_chunk_ms is configured.
    let first_chunk_deadline = stream_timeout
        .first_chunk_ms
        .map(|duration_ms| timeout::TimeoutDeadline::from_now("First chunk", duration_ms))
        .transpose()?;
    let abort_signal = call_options.abort_signal.clone();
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
    let step_call_id = call_id
        .clone()
        .unwrap_or_else(crate::recording::new_call_id);
    let step_model = StepModel {
        provider: model.provider().to_owned(),
        model_id: model.model_id().to_owned(),
    };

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
    //    The step starts before the retry loop (`stepStartTimestampMs`,
    //    stream-text.ts:2399); each attempt restarts the model call's clock
    //    (`callStartTimestampMs`, stream-language-model-call.ts:348).
    let span = tracing::info_span!(
        target: "aimux_core::generate",
        "generate",
        provider = %model.provider(),
        model = %model.model_id(),
        modality = "text",
    );
    let step_started = Instant::now();
    let attempt_started = Mutex::new(step_started);
    let operation = crate::recording::RecordingContext::scope(
        context.clone(),
        retries.retry(|| {
            if let Some(context) = &context {
                let _ = context.start_attempt();
            }
            *attempt_started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
            // Call-level retry boundary: once do_stream returns a stream, retry
            // no longer recreates the provider request; the returned stream is
            // consumed by the stream-step timeout logic below.
            model.do_stream(&call_options).instrument(span.clone())
        }),
    );
    let setup_deadline = timeout::min_deadline(operation_timeout.deadline(), first_chunk_deadline);
    let result: StreamResult =
        match timeout::run_until(operation, abort_signal.as_ref(), setup_deadline).await {
            Ok(r) => r,
            Err(e) => {
                if let (Some(rec), Some(call_id)) = (&recorder, &call_id) {
                    rec.record_outcome(call_id, &crate::recording::OutcomeRecord::from_error(&e));
                }
                return Err(e);
            }
        };
    let call_started = *attempt_started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 解构避免部分 move(result 各字段去向不同)。
    let StreamResult {
        stream,
        request,
        response,
    } = result;
    let request_body = request
        .and_then(|request| request.body)
        .filter(|_| include.request_body());
    let response = response.unwrap_or_default();
    let response_headers = response.headers;
    let response_body = response.body.filter(|_| include.response_body());

    // The consumption phase keeps observing the same deadlines: the
    // first-chunk budget armed at operation start continues until the first
    // output chunk.
    let operation_deadline = operation_timeout.deadline();
    // A pump task drives the provider stream, so the deadlines below measure
    // when provider output *arrives*: a deadline observed only inside
    // `poll_next` keeps elapsing while nobody polls, charging the provider
    // for the consumer's latency. The channel is bounded to provide
    // backpressure when a slow consumer lags behind a high-throughput stream;
    // `chunk_deadline` is armed only after `tx.send` completes so consumer
    // backpressure time is not charged against the provider chunk timeout, and
    // any terminal timeout error that arrives while the channel is full is
    // preserved in `overflow_error` and delivered once buffered items drain.
    // Each item is stamped with its arrival time, which the step's performance
    // uses.
    //
    // Spawned even with no abort signal or deadlines armed: the pump is also
    // the stream's terminal fuse — `Finish` and non-recoverable errors must
    // end the stream under every configuration, or a provider that keeps the
    // connection open after `Finish` hangs a consumer reading to end-of-stream.
    // The pump runs in its own task, which does not inherit the recording
    // scope; the stream carries it into every poll.
    let provider_stream = crate::recording::RecordingContext::scope_stream(context.clone(), stream);
    let (pump, mut rx, overflow_error) = spawn_stream_pump(
        provider_stream,
        abort_signal.clone(),
        operation_deadline,
        first_chunk_deadline,
        stream_timeout.chunk_ms,
    );
    let file_abort_signal = abort_signal.clone();
    let tool_choice = call_options.tool_choice.clone();
    let needs_streamed_content = matches!(
        tool_choice,
        Some(
            aimux_provider::tool::LanguageModelV4ToolChoice::Required
                | aimux_provider::tool::LanguageModelV4ToolChoice::Tool { .. }
        )
    );
    let step_provider = model.provider().to_owned();
    let step_model_id = model.model_id().to_owned();
    let response_metadata = response_metadata_defaults(
        aimux_provider::types::ResponseMetadata::default(),
        model.model_id(),
    );
    let stream_response_headers = response_headers.clone();
    let mut step_request = Some(RequestInfo {
        body: request_body.clone(),
    });
    let stream: Pin<Box<dyn Stream<Item = Result<TextStreamPart, AiMuxError>> + Send>> = Box::pin(
        async_stream::stream! {
            let _pump = pump;
            let mut step = StreamStep::new(call_started, response_metadata);
            let mut tool_calls: HashMap<String, ToolCall> = HashMap::new();
            // The text and reasoning parts started and not yet ended
            // (`activeTextContent`, `activeReasoningContent`).
            let mut active_text: Vec<String> = Vec::new();
            let mut active_reasoning: Vec<String> = Vec::new();
            let mut content = needs_streamed_content.then(StreamedContent::default);
            yield Ok(TextStreamPart::Start {});
            loop {
                let next = tokio::select! {
                    biased;
                    () = timeout::wait_for_abort(abort_signal.as_ref()) => {
                        yield Ok(aborted_stream_part(abort_signal.as_ref()));
                        return;
                    }
                    item = rx.recv() => item.or_else(|| {
                        overflow_error
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                            .map(|(ts, err)| (ts, Err(err)))
                    }),
                };
                let Some((arrived, item)) = next else { break };
                let part = match item {
                    Ok(part) => part,
                    Err(error) => {
                        let terminal = !error.is_recoverable_stream_error();
                        yield Err(error);
                        if terminal { return; }
                        continue;
                    }
                };
                // `model-call-start` only carries the warnings; every other
                // chunk first opens the step (stream-text.ts:2822-2840).
                if !matches!(part, StreamPart::StreamStart { .. }) {
                    if !step.started {
                        step.started = true;
                        yield Ok(TextStreamPart::StartStep {
                            request: step_request.take().unwrap_or_default(),
                            warnings: step.warnings.clone(),
                        });
                    }
                    step.record_chunk(&part, arrived);
                    if let Some(content) = &mut content {
                        content.observe(&part);
                    }
                }
                match split_stream_part_payload(part) {
                    StreamPartPayload::ToolCall(raw) => {
                        let parsed = tokio::select! {
                            biased;
                            () = timeout::wait_for_abort(abort_signal.as_ref()) => {
                                yield Ok(aborted_stream_part(abort_signal.as_ref()));
                                return;
                            }
                            // Poll parse_tool_call before the deadline so an
                            // already-ready synchronous parse is not dropped
                            // if the consumer polls slowly after pump exit,
                            // while a pending async repair still loses to an
                            // expired deadline.
                            parsed = parse_tool_call(
                                raw,
                                tools.as_deref(),
                                repair_tool_call.as_ref(),
                                &messages,
                                operation_instructions.as_deref(),
                            ) => parsed,
                            () = timeout::wait_for_deadline(operation_timeout.deadline()) => {
                                yield Err(exceeded_deadline_error(operation_timeout.deadline()));
                                return;
                            }
                        };
                        tool_calls.insert(parsed.tool_call_id.clone(), parsed.clone());
                        let tool_error = invalid_tool_call_error(&parsed);
                        yield Ok(TextStreamPart::ToolCall(parsed));
                        if let Some(error) = tool_error {
                            yield Ok(TextStreamPart::ToolError(error));
                        }
                    }
                    StreamPartPayload::File(file) => {
                        match timeout::run(resolve_file(file, file_abort_signal.as_ref()), file_abort_signal.as_ref(), operation_timeout).await {
                            Ok(output) => yield Ok(TextStreamPart::File(output)),
                            Err(error) => yield Ok(TextStreamPart::Error { error }),
                        }
                    }
                    StreamPartPayload::ToolApprovalRequest(approval) => {
                        if let Some(call) = tool_calls.get(&approval.tool_call_id) {
                            yield Ok(TextStreamPart::ToolApprovalRequest(ToolApprovalRequestOutput {
                                approval_id: approval.approval_id, tool_call: call.clone(),
                                reason: None, is_automatic: None, signature: None, input_schema_input: None,
                            }));
                        } else {
                            yield Ok(TextStreamPart::Error { error: AiMuxError::ToolCallNotFoundForApproval {
                                tool_call_id: approval.tool_call_id, approval_id: approval.approval_id,
                            }});
                        }
                    }
                    StreamPartPayload::ReasoningFile(file) => {
                        match timeout::run(resolve_file(file, file_abort_signal.as_ref()), file_abort_signal.as_ref(), operation_timeout).await {
                            Ok(output) => yield Ok(TextStreamPart::ReasoningFile(output)),
                            Err(error) => yield Ok(TextStreamPart::Error { error }),
                        }
                    }
                    StreamPartPayload::Other(part) => match part {
                        StreamPart::StreamStart { warnings } => step.warnings = warnings,
                        StreamPart::ResponseMetadata(metadata) => step.response_metadata(metadata),
                        // `stream-language-model-call.ts:644-687`: a response that
                        // breaks an enforced tool choice finishes the model call
                        // with an `error` finish reason (the raw reason is kept),
                        // followed by an error part.
                        StreamPart::Finish { mut finish_reason, usage, provider_metadata } => {
                            let violation = tool_choice_violation_error(
                                tool_choice.as_ref(),
                                tool_calls.values().map(|call| call.tool_name.as_str()),
                                finish_reason.unified,
                                &step_provider,
                                &step_model_id,
                                || content.as_mut().map(|c| std::mem::take(&mut c.content)).unwrap_or_default(),
                            );
                            if violation.is_some() {
                                finish_reason.unified = FinishReasonUnified::Error;
                            }
                            step.finish(finish_reason, &usage, provider_metadata, arrived);
                            if let Some(error) = violation {
                                yield Ok(TextStreamPart::Error { error });
                            }
                        }
                        StreamPart::Error { error } => {
                            step.terminal = true;
                            step.finish_reason = FinishReasonUnified::Error;
                            yield Ok(TextStreamPart::Error { error });
                        }
                        StreamPart::ToolResult(result) => {
                            let input = tool_calls.get(&result.tool_call_id).map(|call| call.input.clone());
                            yield Ok(provider_tool_result_part(result, input));
                        }
                        // An empty text delta without provider metadata is not
                        // forwarded (stream-text.ts:2881-2891); providers emit
                        // one, e.g. OpenAI chat's opening `"content": ""`.
                        StreamPart::TextDelta { delta, provider_metadata: None, .. } if delta.is_empty() => {}
                        part => {
                            if let Some(part) = into_text_stream_part(
                                widen_stream_part::<
                                    ToolCall,
                                    ToolApprovalRequestOutput,
                                    GeneratedFileOutput,
                                >(part),
                            ) {
                                let missing = check_active_stream_part(
                                    &part,
                                    &mut active_text,
                                    &mut active_reasoning,
                                );
                                yield Ok(part);
                                if let Some(message) = missing {
                                    yield Ok(TextStreamPart::Error {
                                        error: AiMuxError::other(message),
                                    });
                                }
                            }
                        }
                    },
                }
            }
            // An incomplete model stream without output is an error, not an
            // empty step; one with partial output keeps it
            // (stream-text.ts:3015-3030).
            if !step.terminal && !step.saw_output {
                yield Ok(TextStreamPart::Error { error: AiMuxError::no_output_generated(
                    "No output generated. The model stream ended without a finish chunk.",
                ) });
                return;
            }
            let (finish_step, finish) = step.into_parts(stream_response_headers, step_started);
            yield Ok(finish_step);
            yield Ok(finish);
        },
    );

    let stream = crate::recording::RecordingOutcomeStream::new(
        stream,
        recorder.clone(),
        call_id.unwrap_or_default(),
    );

    // 4. Return wrapped stream to user (request_body/response_headers kept for
    //    debugging / cache probing, RFC-0015).
    Ok(StreamTextResult {
        stream: Box::pin(stream),
        request_body,
        response_headers,
        call_id: step_call_id,
        model: step_model,
        response_body,
        output,
    })
}
