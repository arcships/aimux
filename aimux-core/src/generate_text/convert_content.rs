//! Provider-to-call-layer content conversion, step assembly, and tool-choice checks.

use std::time::Instant;

use serde_json::Value;

use super::content_part::{
    GeneratedFile, GeneratedFileOutput, ToolApprovalRequestOutput, TypedToolError, TypedToolResult,
};
use super::options::IncludeOptions;
use super::step_result::{StepModel, StepResponse, StepResult, StepResultPerformance};
use super::text_stream_part::TextStreamPart;
use super::to_response_messages::{ResponseMessageBuilder, ResponseMessages};
use super::tool_call::ToolCall;
use super::usage::as_language_model_usage;
use crate::util::timeout;
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::result::{GenerateContent, GenerateResult, LanguageModelFile};
use aimux_provider::tool::{Tool, ToolResult};

pub(super) fn response_metadata_defaults(
    mut metadata: aimux_provider::types::ResponseMetadata,
    model_id: &str,
) -> aimux_provider::types::ResponseMetadata {
    metadata.id.get_or_insert_with(|| {
        use rand::Rng;
        rand::thread_rng()
            .sample_iter(rand::distributions::Alphanumeric)
            .take(16)
            .map(char::from)
            .collect()
    });
    metadata
        .timestamp
        .get_or_insert_with(aimux_provider::timestamp::Timestamp::now);
    metadata.model_id.get_or_insert_with(|| model_id.to_owned());
    metadata
}

/// Milliseconds between two instants, the unit of the AI SDK's step timing
/// (`util/now.ts` reads `performance.now()`).
pub(super) fn ms_between(start: Instant, end: Instant) -> f64 {
    end.saturating_duration_since(start).as_secs_f64() * 1000.0
}

/// The text-generation file part for a provider file: its URL is downloaded,
/// the file is `{ base64, mediaType }`, and the part keeps the provider
/// metadata (`convert-language-model-content.ts:55-70`,
/// `stream-language-model-call.ts:569-590`).
pub(super) async fn resolve_file(
    file: LanguageModelFile,
    abort_signal: Option<&AbortSignal>,
) -> Result<GeneratedFileOutput, AiMuxError> {
    Ok(GeneratedFileOutput {
        file: GeneratedFile {
            data: crate::util::download::resolve_generated_file_data(&file.data, abort_signal)
                .await?,
            media_type: file.media_type,
            provider_metadata: None,
        },
        provider_metadata: file.provider_metadata,
    })
}

/// The tool error that follows a client tool call that could not be parsed
/// (`stream-language-model-call.ts:709-725`): the call's input, its error
/// message, and `dynamic`.
pub(crate) fn invalid_tool_call_error(call: &ToolCall) -> Option<TypedToolError> {
    (call.invalid == Some(true) && call.provider_executed != Some(true)).then(|| TypedToolError {
        tool_call_id: call.tool_call_id.clone(),
        tool_name: call.tool_name.clone(),
        input: Some(call.input.clone()),
        error: Value::String(
            call.error
                .as_ref()
                .map_or_else(|| "unknown error".to_owned(), ToString::to_string),
        ),
        provider_executed: None,
        provider_metadata: None,
        dynamic: Some(true),
    })
}

/// A provider's tool result as a stream part
/// (`stream-language-model-call.ts:760-792`): a tool error when the provider
/// marks it as one, otherwise a tool result, with the input of the call it
/// answers (`None` when the call is not in this stream).
///
/// Upstream drops the provider's `preliminary` flag here; aimux keeps it so
/// that, as on the generated path, a preliminary result does not enter the
/// step content.
pub(super) fn provider_tool_result_part(
    result: ToolResult,
    input: Option<Value>,
) -> TextStreamPart {
    if result.is_error == Some(true) {
        TextStreamPart::ToolError(TypedToolError {
            tool_call_id: result.tool_call_id,
            tool_name: result.tool_name,
            input,
            error: result.result,
            provider_executed: Some(true),
            provider_metadata: result.provider_metadata,
            dynamic: result.dynamic,
        })
    } else {
        TextStreamPart::ToolResult(TypedToolResult {
            tool_call_id: result.tool_call_id,
            tool_name: result.tool_name,
            input,
            output: result.result,
            provider_executed: Some(true),
            provider_metadata: result.provider_metadata,
            dynamic: result.dynamic,
            preliminary: result.preliminary,
        })
    }
}

/// The content of a generated model call with parsed tool calls and
/// resolved files, and its response messages (the AI SDK's
/// `convertLanguageModelContent` and `toResponseMessages`,
/// `generate-text.ts:1437-1455`).
///
/// A provider tool result whose call is not in this response is a deferred
/// result. It is accepted only for a provider tool of that name that sets
/// `supportsDeferredResults`, and otherwise fails with `Tool call {id} not
/// found.` (`convert-language-model-content.ts:87-104`).
pub(super) async fn convert_generated_content(
    result: &GenerateResult,
    tool_calls: &[ToolCall],
    tools: Option<&[Tool]>,
    abort_signal: Option<&AbortSignal>,
    operation_timeout: timeout::OperationTimeout,
) -> Result<ResponseMessages, AiMuxError> {
    let mut rm = ResponseMessageBuilder::new();
    for content in &result.content {
        match content {
            GenerateContent::Text {
                text,
                provider_metadata,
            } => rm.text(text, provider_metadata.as_ref()),
            GenerateContent::ToolCall(call) => {
                let parsed = tool_calls
                    .iter()
                    .find(|parsed| parsed.tool_call_id == call.tool_call_id)
                    .expect("every tool call was parsed above");
                rm.tool_call(parsed);
            }
            GenerateContent::Reasoning(reasoning) => rm.reasoning(reasoning),
            GenerateContent::Source(source) => rm.source(source.clone()),
            GenerateContent::File(file) => {
                let output = timeout::run(
                    resolve_file(file.clone(), abort_signal),
                    abort_signal,
                    operation_timeout,
                )
                .await?;
                rm.file(output, false);
            }
            GenerateContent::ReasoningFile(file) => {
                let output = timeout::run(
                    resolve_file(file.clone(), abort_signal),
                    abort_signal,
                    operation_timeout,
                )
                .await?;
                rm.file(output, true);
            }
            GenerateContent::Custom {
                kind,
                provider_metadata,
            } => rm.custom(kind.clone(), provider_metadata.clone()),
            GenerateContent::ToolApprovalRequest(approval) => {
                let call = tool_calls
                    .iter()
                    .find(|call| call.tool_call_id == approval.tool_call_id)
                    .ok_or_else(|| AiMuxError::ToolCallNotFoundForApproval {
                        tool_call_id: approval.tool_call_id.clone(),
                        approval_id: approval.approval_id.clone(),
                    })?;
                rm.approval(&ToolApprovalRequestOutput {
                    approval_id: approval.approval_id.clone(),
                    tool_call: call.clone(),
                    reason: None,
                    is_automatic: None,
                    signature: None,
                    input_schema_input: None,
                });
            }
            GenerateContent::ToolResult(result) => {
                let has_call = tool_calls
                    .iter()
                    .any(|call| call.tool_call_id == result.tool_call_id);
                let deferred_allowed = tools.unwrap_or_default().iter().any(|tool| {
                    matches!(tool, Tool::Provider(tool)
                        if tool.name == result.tool_name
                            && tool.supports_deferred_results == Some(true))
                });
                if !has_call && !deferred_allowed {
                    return Err(AiMuxError::other(format!(
                        "Tool call {} not found.",
                        result.tool_call_id
                    )));
                }
                rm.tool_result(result.clone());
            }
        }
    }
    // A tool call that could not be parsed gets a tool error, after the
    // model's content (`generate-text.ts:1303-1323`,
    // `convert-language-model-content.ts:208-214`).
    for call in tool_calls.iter().filter(|call| call.dynamic == Some(true)) {
        if let Some(error) = invalid_tool_call_error(call) {
            rm.tool_error(error);
        }
    }
    Ok(rm.finish())
}

/// The step of a generated model call (`generate-text.ts:1382-1401`,
/// `:1457-1490`). A generated call has no first-output timing.
pub(super) fn build_generated_step(
    model: &dyn LanguageModel,
    call_id: Option<String>,
    result: GenerateResult,
    content: ResponseMessages,
    response_time_ms: f64,
    step_time_ms: f64,
    include: IncludeOptions,
) -> StepResult {
    let GenerateResult {
        finish_reason,
        usage,
        warnings,
        provider_metadata,
        request,
        response,
        ..
    } = result;
    let mut request = request.unwrap_or_default();
    if !include.request_body() {
        request.body = None;
    }
    let response = response.unwrap_or_default();
    let metadata = response_metadata_defaults(
        aimux_provider::types::ResponseMetadata {
            id: response.id,
            timestamp: response.timestamp,
            model_id: response.model_id,
        },
        model.model_id(),
    );
    let usage = as_language_model_usage(&usage);
    let performance = StepResultPerformance::new(&usage, response_time_ms, step_time_ms, None, &[]);
    StepResult {
        call_id: call_id.unwrap_or_else(crate::observation::new_call_id),
        step_number: 0,
        model: StepModel {
            provider: model.provider().to_owned(),
            model_id: model.model_id().to_owned(),
        },
        content: content.content,
        finish_reason: finish_reason.unified,
        raw_finish_reason: finish_reason.raw,
        usage,
        performance,
        warnings,
        request,
        response: StepResponse {
            id: metadata.id.unwrap_or_default(),
            timestamp: metadata
                .timestamp
                .unwrap_or_else(aimux_provider::timestamp::Timestamp::now),
            model_id: metadata.model_id.unwrap_or_default(),
            headers: response.headers,
            body: response.body.filter(|_| include.response_body()),
            messages: content.messages,
        },
        provider_metadata,
    }
}

/// The AI SDK's tool choice check after a model call (`generate-text.ts:1155-1176`,
/// `stream-language-model-call.ts:644-662`): a `required` tool choice needs
/// some tool call, a `tool` choice a call to that tool. Every parsed call
/// counts, invalid ones too.
pub(super) fn tool_choice_violation<'a>(
    tool_choice: Option<&aimux_provider::tool::LanguageModelV4ToolChoice>,
    tool_names: impl IntoIterator<Item = &'a str>,
    finish_reason: aimux_provider::types::FinishReasonUnified,
    model: &dyn LanguageModel,
    content: impl FnOnce() -> Vec<GenerateContent>,
) -> Option<AiMuxError> {
    tool_choice_violation_error(
        tool_choice,
        tool_names,
        finish_reason,
        model.provider(),
        model.model_id(),
        content,
    )
}

pub(super) fn tool_choice_violation_error<'a>(
    tool_choice: Option<&aimux_provider::tool::LanguageModelV4ToolChoice>,
    tool_names: impl IntoIterator<Item = &'a str>,
    finish_reason: aimux_provider::types::FinishReasonUnified,
    provider: &str,
    model_id: &str,
    content: impl FnOnce() -> Vec<GenerateContent>,
) -> Option<AiMuxError> {
    use aimux_provider::tool::LanguageModelV4ToolChoice as Choice;
    // An interrupted stream has no completion signal; it cannot satisfy a
    // tool choice and must not be reported as a violation either.
    if finish_reason == aimux_provider::types::FinishReasonUnified::Interrupted {
        return None;
    }
    let tool_choice = tool_choice?;
    let satisfied = match tool_choice {
        Choice::Required => tool_names.into_iter().next().is_some(),
        Choice::Tool { tool_name } => tool_names.into_iter().any(|name| name == tool_name),
        Choice::Auto | Choice::None => return None,
    };
    (!satisfied).then(|| {
        AiMuxError::ToolChoiceViolation(Box::new(aimux_provider::error::ToolChoiceViolationError {
            tool_choice: tool_choice.clone(),
            finish_reason,
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
            content: content(),
        }))
    })
}
