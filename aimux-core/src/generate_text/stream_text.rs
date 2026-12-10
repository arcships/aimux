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
use crate::observation::{CallInput, ObservedStream, OperationKind, enter_operation, scope_call};
use crate::operation::OperationSettings;
use crate::util::{retry, timeout};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::result::StreamResult;
use aimux_provider::shared::RequestInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::FinishReasonUnified;
use aimux_provider_utils::message::ModelPrompt;
use aimux_provider_utils::{DiagnosticScope, ExchangePhase};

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
    let mut active = enter_operation(
        OperationKind::LanguageModel,
        model.provider(),
        model.model_id(),
        &settings,
    );
    let recorder = crate::recording::attach_legacy_recorder(&mut active);
    let call_id = active.call_id().to_owned();
    let mut legacy_input_recorded = false;

    let include = options.include.unwrap_or_default();
    let repair_tool_call = options.repair_tool_call.clone();
    let tools = options.tools.clone();
    let operation_instructions = options.instructions.clone();
    let output = options.output.clone();
    let stream_timeout = settings.timeout.unwrap_or_default();

    let setup = async {
        if let Some(output) = &output {
            output.validate()?;
        }
        let operation_timeout = timeout::OperationTimeout::new(stream_timeout)?;
        let (lm_prompt, messages) = active
            .run_phase(
                ExchangePhase::Prepare,
                prepare_prompt(
                    model,
                    prompt,
                    operation_instructions.as_deref(),
                    options.download.clone(),
                    options.abort_signal.as_ref(),
                    operation_timeout,
                    repair_tool_call.is_some(),
                ),
            )
            .await?;

        let call_options = options.into_call_options(lm_prompt);
        let first_chunk_deadline = stream_timeout
            .first_chunk_ms
            .map(|duration_ms| timeout::TimeoutDeadline::from_now("First chunk", duration_ms))
            .transpose()?;
        let abort_signal = call_options.abort_signal.clone();
        let retries = retry::prepare_retries(settings.max_retries, abort_signal.clone());
        active.emit_input(CallInput::LanguageModel {
            options: &call_options,
            settings: &settings,
        });

        if let Some(rec) = &recorder {
            rec.record_input(&call_id, &call_options, model.provider(), model.model_id());
            rec.record_provider(
                &call_id,
                &crate::recording::ProviderRecord::from_model(model.provider(), model.model_id()),
            );
            rec.record_transport_closed(&call_id);
            legacy_input_recorded = true;
        }

        if let (Some((session_id, source)), Some(store)) = (
            crate::session::resolve_session_id(
                settings.session_id.as_deref(),
                &call_options.prompt,
            ),
            crate::session::session_store(),
        ) {
            let call = store.append(&session_id, Some(call_id.as_str()), source);
            if let Some(rec) = &recorder {
                rec.record_session(&call_id, &session_id, call.step);
            }
        }

        let span = tracing::info_span!(
            target: "aimux_core::generate",
            "generate",
            provider = %model.provider(),
            model = %model.model_id(),
            modality = "text",
            call_id = %call_id,
        );
        let step_started = Instant::now();
        let attempt_started = Mutex::new(step_started);
        let winning_scope = Mutex::new(active.diagnostic_scope());
        let operation = active.run_scoped(retries.retry(|| {
            if let Some(current) = DiagnosticScope::current() {
                *winning_scope
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = current;
            }
            *attempt_started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
            model.do_stream(&call_options).instrument(span.clone())
        }));
        let setup_deadline =
            timeout::min_deadline(operation_timeout.deadline(), first_chunk_deadline);
        let result = timeout::run_until(operation, abort_signal.as_ref(), setup_deadline).await?;
        let call_started = *attempt_started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream_scope = winning_scope
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok::<_, AiMuxError>((
            result,
            operation_timeout,
            first_chunk_deadline,
            abort_signal,
            messages,
            call_options.tool_choice,
            step_started,
            call_started,
            stream_scope,
        ))
    }
    .await;

    let (
        result,
        operation_timeout,
        first_chunk_deadline,
        abort_signal,
        messages,
        tool_choice,
        step_started,
        call_started,
        stream_scope,
    ) = match setup {
        Ok(parts) => parts,
        Err(error) => {
            if legacy_input_recorded && let Some(rec) = &recorder {
                rec.record_outcome(
                    &call_id,
                    &crate::recording::OutcomeRecord::from_error(&error),
                );
            }
            active.finish_error(&error);
            return Err(error);
        }
    };

    let step_call_id = call_id.clone();
    let step_model = StepModel {
        provider: model.provider().to_owned(),
        model_id: model.model_id().to_owned(),
    };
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

    let operation_deadline = operation_timeout.deadline();
    let mut aux_scope = Some(stream_scope.clone());
    let aux_call_scope = active.inner_call_scope();
    let provider_stream = DiagnosticScope::scope_stream(Some(stream_scope), stream);
    let (pump, mut rx, overflow_error) = spawn_stream_pump(
        provider_stream,
        abort_signal.clone(),
        operation_deadline,
        first_chunk_deadline,
        stream_timeout.chunk_ms,
    );
    let file_abort_signal = abort_signal.clone();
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
            let mut active_text: Vec<String> = Vec::new();
            let mut active_reasoning: Vec<String> = Vec::new();
            let mut content = needs_streamed_content.then(StreamedContent::default);
            yield Ok(TextStreamPart::Start {});
            loop {
                let next = tokio::select! {
                    biased;
                    () = timeout::wait_for_abort(abort_signal.as_ref()) => {
                        drop(aux_scope.take());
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
                        if terminal {
                            drop(aux_scope.take());
                        }
                        yield Err(error);
                        if terminal { return; }
                        continue;
                    }
                };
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
                                drop(aux_scope.take());
                                yield Ok(aborted_stream_part(abort_signal.as_ref()));
                                return;
                            }
                            parsed = scope_call(
                                aux_call_scope.clone(),
                                DiagnosticScope::scope(
                                    aux_scope.clone(),
                                    parse_tool_call(
                                        raw,
                                        tools.as_deref(),
                                        repair_tool_call.as_ref(),
                                        &messages,
                                        operation_instructions.as_deref(),
                                    ),
                                ),
                            ) => parsed,
                            () = timeout::wait_for_deadline(operation_timeout.deadline()) => {
                                drop(aux_scope.take());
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
                        let file_scope = aux_scope.as_ref().map(|s| s.clone().with_phase(ExchangePhase::Auxiliary));
                        match timeout::run(
                            scope_call(aux_call_scope.clone(), DiagnosticScope::scope(file_scope, resolve_file(file, file_abort_signal.as_ref()))),
                            file_abort_signal.as_ref(),
                            operation_timeout,
                        ).await {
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
                        let file_scope = aux_scope.as_ref().map(|s| s.clone().with_phase(ExchangePhase::Auxiliary));
                        match timeout::run(
                            scope_call(aux_call_scope.clone(), DiagnosticScope::scope(file_scope, resolve_file(file, file_abort_signal.as_ref()))),
                            file_abort_signal.as_ref(),
                            operation_timeout,
                        ).await {
                            Ok(output) => yield Ok(TextStreamPart::ReasoningFile(output)),
                            Err(error) => yield Ok(TextStreamPart::Error { error }),
                        }
                    }
                    StreamPartPayload::Other(part) => match part {
                        StreamPart::StreamStart { warnings } => step.warnings = warnings,
                        StreamPart::ResponseMetadata(metadata) => step.response_metadata(metadata),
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
            // Drop generator's DiagnosticScope clone before yielding terminal parts so
            // `ObservedStream::poll_next` releases the final `ScopeCloseGuard` synchronously.
            drop(aux_scope.take());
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

    let stream: Pin<Box<dyn Stream<Item = Result<TextStreamPart, AiMuxError>> + Send>> =
        if recorder.is_some() {
            Box::pin(crate::recording::RecordingOutcomeStream::new(
                stream, recorder, call_id,
            ))
        } else {
            stream
        };
    let stream = if active.is_active() {
        Box::pin(ObservedStream::new(stream, active.into_guard(), None))
            as Pin<Box<dyn Stream<Item = Result<TextStreamPart, AiMuxError>> + Send>>
    } else {
        stream
    };

    Ok(StreamTextResult {
        stream,
        request_body,
        response_headers,
        call_id: step_call_id,
        model: step_model,
        response_body,
        output,
    })
}
