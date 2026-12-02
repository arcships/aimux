//! Result handle for `stream_text`.

use std::collections::HashMap;
use std::pin::Pin;

use futures::{Stream, StreamExt};
use serde_json::Value;

use super::generate_text_result::{GenerateTextResult, stream_output};
use super::output::Output;
use super::step_result::{StepModel, StepResponse, StepResult};
use super::text_stream_part::TextStreamPart;
use super::to_response_messages::ResponseMessageBuilder;
use super::usage::LanguageModelUsage;
use aimux_provider::error::AiMuxError;
use aimux_provider::shared::RequestInfo;
use aimux_provider::types::Warning;

/// Result of `stream_text` (user-facing).
pub struct StreamTextResult {
    /// The stream of `TextStreamPart` items.
    pub stream: Pin<Box<dyn Stream<Item = Result<TextStreamPart, AiMuxError>> + Send>>,
    /// The request body that was sent (for debugging / cache probing, RFC-0015).
    pub request_body: Option<serde_json::Value>,
    /// Response headers.
    pub response_headers: Option<HashMap<String, String>>,
    pub(super) call_id: String,
    pub(super) model: StepModel,
    pub(super) response_body: Option<Value>,
    pub(super) output: Option<Output>,
}

impl std::fmt::Debug for StreamTextResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamTextResult")
            .field("stream", &"<stream>")
            .field("request_body", &self.request_body)
            .field("response_headers", &self.response_headers)
            .field("call_id", &self.call_id)
            .field("model", &self.model)
            .field("output", &self.output)
            .finish()
    }
}

impl StreamTextResult {
    /// Consume the stream and return the text of the final step.
    ///
    /// # Errors
    ///
    /// The errors of [`consume`](Self::consume).
    pub async fn text(self) -> Result<String, AiMuxError> {
        self.consume().await.map(|result| result.text())
    }

    /// Consume the stream and return the result, as the AI SDK's
    /// `StreamTextResult` promises resolve once the stream has finished.
    ///
    /// Each step is recorded from the parts between its `StartStep` and
    /// `FinishStep` (the event processor of `stream-text.ts:1480-1700`); the
    /// total usage comes from `Finish`.
    ///
    /// # Errors
    ///
    /// The first error part or recoverable stream error, once the stream has
    /// ended; a transport error, timeout or abort error at once. A stream that
    /// recorded no step fails with the abort error when it was aborted and
    /// with `NoOutputGenerated` ("No output generated. Check the stream for
    /// errors.") otherwise (`stream-text.ts:1724-1736`).
    pub async fn consume(self) -> Result<GenerateTextResult, AiMuxError> {
        let Self {
            stream,
            call_id,
            model,
            mut response_body,
            output,
            ..
        } = self;
        let mut steps: Vec<StepResult> = Vec::new();
        let mut rm = ResponseMessageBuilder::new();
        let mut request = RequestInfo::default();
        let mut warnings: Vec<Warning> = Vec::new();
        let mut total_usage: Option<LanguageModelUsage> = None;
        let mut aborted: Option<AiMuxError> = None;
        let mut first_error: Option<AiMuxError> = None;
        let mut stream = stream;
        while let Some(part) = stream.next().await {
            let part = match part {
                Ok(part) => part,
                // A recoverable frame error is data on this stream (core keeps
                // the stream alive past it); fold it into the same first-error
                // slot as an error part and keep consuming so the trailing
                // Finish still lands (usage, recording).
                Err(error) if error.is_recoverable_stream_error() => {
                    first_error.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            match part {
                TextStreamPart::StartStep {
                    request: step_request,
                    warnings: step_warnings,
                } => {
                    rm = ResponseMessageBuilder::new();
                    request = step_request;
                    warnings = step_warnings;
                }
                TextStreamPart::TextStart {
                    id,
                    provider_metadata,
                } => rm.text_start(id, provider_metadata),
                TextStreamPart::TextDelta {
                    id,
                    text,
                    provider_metadata,
                } => rm.text_delta(&id, &text, provider_metadata),
                TextStreamPart::TextEnd {
                    id,
                    provider_metadata,
                } => rm.text_end(&id, provider_metadata),
                TextStreamPart::ReasoningStart {
                    id,
                    provider_metadata,
                } => rm.reasoning_start(id, provider_metadata),
                TextStreamPart::ReasoningDelta {
                    id,
                    text,
                    provider_metadata,
                } => rm.reasoning_delta(&id, &text, provider_metadata),
                TextStreamPart::ReasoningEnd {
                    id,
                    provider_metadata,
                } => rm.reasoning_end(&id, provider_metadata),
                TextStreamPart::ToolCall(call) => rm.tool_call(&call),
                // Tool results (not preliminary ones), tool errors and
                // approval responses enter the step content as they arrive
                // (stream-text.ts:1529-1538, :1648-1650).
                TextStreamPart::ToolResult(result) => rm.typed_tool_result(result),
                TextStreamPart::ToolError(error) => rm.tool_error(error),
                TextStreamPart::ToolApprovalResponse(response) => rm.approval_response(response),
                TextStreamPart::Source(source) => rm.source(source),
                TextStreamPart::File(output) => rm.file(output, false),
                TextStreamPart::ReasoningFile(output) => rm.file(output, true),
                TextStreamPart::Custom {
                    kind,
                    provider_metadata,
                } => rm.custom(kind, provider_metadata),
                TextStreamPart::ToolApprovalRequest(approval) => rm.approval(&approval),
                TextStreamPart::FinishStep {
                    response,
                    usage,
                    performance,
                    finish_reason,
                    raw_finish_reason,
                    provider_metadata,
                } => {
                    let assembled = std::mem::take(&mut rm).finish();
                    steps.push(StepResult {
                        call_id: call_id.clone(),
                        step_number: u32::try_from(steps.len()).unwrap_or(u32::MAX),
                        model: model.clone(),
                        content: assembled.content,
                        finish_reason,
                        raw_finish_reason,
                        usage,
                        performance,
                        warnings: std::mem::take(&mut warnings),
                        request: std::mem::take(&mut request),
                        response: StepResponse {
                            id: response.id,
                            timestamp: response.timestamp,
                            model_id: response.model_id,
                            headers: response.headers,
                            body: response_body.take(),
                            messages: assembled.messages,
                        },
                        provider_metadata,
                    });
                }
                TextStreamPart::Finish {
                    total_usage: usage, ..
                } => {
                    total_usage = Some(usage);
                    break;
                }
                // stream-text.ts:1725-1757: an abort after a recorded step
                // resolves the result (null total usage without `finish`);
                // only a stream that recorded no step fails with the abort
                // (:1729-1740). stream_text itself yields FinishStep and
                // Finish back to back, so this order only comes from a
                // caller-supplied stream.
                TextStreamPart::Abort { reason } => {
                    aborted = Some(AiMuxError::Aborted(
                        reason.unwrap_or_else(|| "request aborted".into()),
                    ));
                    break;
                }
                // Keep consuming after an error part: a trailing Finish still
                // carries usage for the recording layer. The error is
                // returned once the stream reaches its end.
                TextStreamPart::Error { error } => {
                    first_error.get_or_insert(error);
                }
                TextStreamPart::ToolInputStart { .. }
                | TextStreamPart::ToolInputDelta { .. }
                | TextStreamPart::ToolInputEnd { .. }
                | TextStreamPart::ToolOutputDenied(_)
                | TextStreamPart::Start {}
                | TextStreamPart::Raw { .. } => {}
            }
        }

        if let Some(error) = first_error {
            return Err(error);
        }
        if steps.is_empty() {
            return Err(aborted.unwrap_or_else(|| {
                AiMuxError::no_output_generated("No output generated. Check the stream for errors.")
            }));
        }
        let output = stream_output(steps.last().expect("checked above"), output.as_ref());
        Ok(GenerateTextResult::with_total_usage(
            steps,
            total_usage.unwrap_or_default(),
            output,
        ))
    }
}
