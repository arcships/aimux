//! What the vendor `doStream` transformers share.
//!
//! A vendor stream is a [`Transformer`](aimux_provider_utils::Transformer)
//! struct: the read-only [`StreamContext`] of its request plus the state it
//! accumulates between chunks. The OpenAI-style chat streams also share
//! [`ChatToolCalls`].

mod chat_tool_calls;
#[cfg(test)]
mod chat_tool_calls_tests;
mod strict;
#[cfg(test)]
mod strict_tests;
mod tool_call_arguments;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use aimux_provider::options::CallOptions;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified, Warning};
use aimux_provider_utils::TransformStreamController;

pub(crate) use chat_tool_calls::{ChatToolCalls, ToolCallDelta};
pub(crate) use strict::{guard as strict_guard, strict_error};

/// The request a stream answers, fixed before the first chunk: the
/// warnings `start` hands out, whether raw chunks are forwarded, what an
/// in-stream error reports (the URL, the request body and the response
/// headers) and the model's id generator. A stream that reports none of
/// these leaves them empty.
pub(crate) struct StreamContext {
    pub(crate) warnings: Vec<Warning>,
    /// `includeRawChunks`.
    pub(crate) include_raw_chunks: bool,
    pub(crate) url: String,
    pub(crate) request_body: Value,
    pub(crate) response_headers: HashMap<String, String>,
    /// The model's `generateId`; [`aimux_provider_utils::generate_id`] unless
    /// the provider settings replace it.
    pub(crate) generate_id: GenerateId,
    /// Strict stream mode (`CallOptions.strict_stream`).
    pub(crate) strict: bool,
}

/// A model's id generator.
pub(crate) type GenerateId = Arc<dyn Fn() -> String + Send + Sync>;

impl Default for StreamContext {
    fn default() -> Self {
        Self {
            warnings: Vec::new(),
            include_raw_chunks: false,
            url: String::new(),
            request_body: Value::Null,
            response_headers: HashMap::new(),
            generate_id: Arc::new(aimux_provider_utils::generate_id),
            strict: false,
        }
    }
}

/// How an SSE byte stream ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SseStreamEnd {
    /// EOF reached cleanly at an event boundary without `data: [DONE]`.
    #[default]
    CleanEof,
    /// Explicit `data: [DONE]` sentinel received cleanly.
    Done,
    /// EOF reached while a non-empty `data:` frame remained buffered without
    /// a terminating blank line.
    TruncatedFrame,
}

/// Summary of what an OpenAI-style chat stream observed before `flush`.
pub(crate) struct ChatStreamTerminalState {
    /// A `finish_reason` was seen on a choice, or an error part was already
    /// reported.
    pub(crate) terminal_seen: bool,
    /// How the SSE stream ended (`Done`, `TruncatedFrame`, or `CleanEof`).
    pub(crate) sse_end: SseStreamEnd,
    /// At least one non-empty text or reasoning delta was emitted.
    pub(crate) has_output: bool,
    /// At least one client tool call (started or pending) was observed.
    pub(crate) has_tool_calls: bool,
    /// At least one started client tool call has incomplete structured JSON
    /// arguments.
    pub(crate) has_incomplete_tool_arguments: bool,
}

/// Outcome of the strict missing-`finish_reason` check on an OpenAI-style
/// chat stream at flush time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrictChatFlush {
    /// Proceed with the stream's normal flush (either not strict, or a
    /// `finish_reason` / error was already observed).
    Proceed,
    /// `strict_stream: true` failed the stream via `controller.error(...)`;
    /// flush must return immediately without emitting anything else.
    Failed,
    /// `strict_stream: true` saw a clean `[DONE]` with non-empty text or
    /// reasoning output and no tool calls or errors; finish with
    /// [`FINISH_INTERRUPTED`].
    RecoverInterrupted,
}

impl StreamContext {
    pub(crate) fn new(
        options: &CallOptions,
        warnings: Vec<Warning>,
        url: String,
        request_body: &Value,
        response_headers: &HashMap<String, String>,
    ) -> Self {
        Self {
            warnings,
            include_raw_chunks: options.include_raw_chunks == Some(true),
            strict: options.strict_stream == Some(true),
            url,
            request_body: request_body.clone(),
            response_headers: response_headers.clone(),
            ..Self::default()
        }
    }

    /// The `stream-start` part every stream begins with.
    pub(crate) fn start(&mut self, controller: &mut Controller) {
        controller.enqueue(StreamPart::StreamStart {
            warnings: std::mem::take(&mut self.warnings),
        });
    }

    /// In strict stream mode, fail a stream that ended without the protocol's
    /// terminal event, named by `terminal` (`"a finish_reason"`), instead of
    /// finishing it. Returns whether the stream failed; the caller's flush
    /// then emits nothing more. A stream that reported an error of its own
    /// already finishes with an error and is left alone.
    pub(crate) fn fail_without_terminal(
        &self,
        terminal_seen: bool,
        terminal: &str,
        controller: &mut Controller,
    ) -> bool {
        if self.strict && !terminal_seen {
            controller.error(strict::strict_error(format!(
                "the stream ended without {terminal}"
            )));
            return true;
        }
        false
    }

    /// In strict stream mode, evaluate an OpenAI-style chat stream at flush
    /// time when `finish_reason` is absent.
    ///
    /// - Fails on truncated trailing SSE frames, bare EOF without `[DONE]`,
    ///   client tool calls (including incomplete arguments), or empty streams
    ///   with no text/reasoning output.
    /// - Recovers cleanly to [`StrictChatFlush::RecoverInterrupted`] when
    ///   `data: [DONE]` arrived cleanly after non-empty text/reasoning output
    ///   with no tool calls or errors.
    pub(crate) fn check_chat_stream_terminal(
        &self,
        state: ChatStreamTerminalState,
        controller: &mut Controller,
    ) -> StrictChatFlush {
        if !self.strict || state.terminal_seen {
            return StrictChatFlush::Proceed;
        }
        let problem = match state.sse_end {
            SseStreamEnd::TruncatedFrame => {
                Some("the stream ended mid-SSE-frame without a finish_reason")
            }
            SseStreamEnd::CleanEof => Some("the stream ended without a finish_reason or [DONE]"),
            SseStreamEnd::Done if state.has_incomplete_tool_arguments => Some(
                "the stream ended with incomplete tool call arguments and without a finish_reason",
            ),
            SseStreamEnd::Done if state.has_tool_calls => {
                Some("the stream ended without a finish_reason")
            }
            SseStreamEnd::Done if !state.has_output => {
                Some("the stream ended without output or a finish_reason")
            }
            SseStreamEnd::Done => None,
        };
        if let Some(problem) = problem {
            controller.error(strict::strict_error(problem));
            return StrictChatFlush::Failed;
        }
        StrictChatFlush::RecoverInterrupted
    }

    /// Forward `chunk` as a `raw` part when raw chunks were asked for.
    pub(crate) fn raw(&self, chunk: &Value, controller: &mut Controller) {
        if self.include_raw_chunks {
            controller.enqueue(StreamPart::Raw {
                raw_value: chunk.clone(),
            });
        }
    }
}

/// Serde's borrowing annotation handles a direct Cow, but an Option
/// must deserialize through a borrowing field to keep unescaped strings borrowed.
pub(crate) fn deserialize_optional_cow<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<Option<std::borrow::Cow<'a, str>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Borrowed<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

    Ok(Option::<Borrowed<'a>>::deserialize(deserializer)?.map(|value| value.0))
}

/// Decode directly from the SSE frame. On a schema error, recover the raw
/// object for in-band provider errors or distinguish invalid JSON from an
/// invalid chunk. The successful path builds a full tree only for raw output.
pub(crate) fn decode_sse_event<'a, T>(
    data: &'a str,
    include_raw: bool,
) -> (Option<Value>, Result<T, aimux_provider::AiMuxError>)
where
    T: serde::Deserialize<'a>,
{
    let parsed = serde_json::from_str(data);
    if !include_raw && parsed.is_ok() {
        return (None, parsed.map_err(Into::into));
    }
    match aimux_provider_utils::parse_sse_json::<Value>(data) {
        Ok(raw) => (
            Some(raw),
            parsed.map_err(|error| aimux_provider::AiMuxError::InvalidResponseData {
                message: error.to_string(),
                cause: Some(aimux_provider::ErrorCause::source(&error)),
            }),
        ),
        Err(error) => (None, Err(error)),
    }
}

/// The finish reason of a stream that ended without one.
pub(crate) const FINISH_OTHER: FinishReason = FinishReason {
    unified: FinishReasonUnified::Other,
    raw: None,
};

/// The finish reason of a stream that ended cleanly without the provider's
/// completion signal.
pub(crate) const FINISH_INTERRUPTED: FinishReason = FinishReason {
    unified: FinishReasonUnified::Interrupted,
    raw: None,
};

/// The finish reason after an error the stream reported.
pub(crate) const FINISH_ERROR: FinishReason = FinishReason {
    unified: FinishReasonUnified::Error,
    raw: None,
};

/// What a vendor stream writes its parts to.
pub(crate) type Controller = TransformStreamController<StreamPart>;

/// One-line forms of the parts a stream emits without provider metadata.
pub(crate) trait Emit {
    fn text_start(&mut self, id: impl Into<String>);
    fn text_delta(&mut self, id: impl Into<String>, delta: impl Into<String>);
    fn text_end(&mut self, id: impl Into<String>);
    fn reasoning_start(&mut self, id: impl Into<String>);
    fn reasoning_delta(&mut self, id: impl Into<String>, delta: impl Into<String>);
    fn reasoning_end(&mut self, id: impl Into<String>);
    /// A client-side tool call's input starts.
    fn tool_input_start(&mut self, id: impl Into<String>, tool_name: impl Into<String>);
    fn tool_input_delta(&mut self, id: impl Into<String>, delta: impl Into<String>);
    fn tool_input_end(&mut self, id: impl Into<String>);
}

impl Emit for Controller {
    fn text_start(&mut self, id: impl Into<String>) {
        self.enqueue(StreamPart::TextStart {
            id: id.into(),
            provider_metadata: None,
        });
    }

    fn text_delta(&mut self, id: impl Into<String>, delta: impl Into<String>) {
        self.enqueue(StreamPart::TextDelta {
            id: id.into(),
            delta: delta.into(),
            provider_metadata: None,
        });
    }

    fn text_end(&mut self, id: impl Into<String>) {
        self.enqueue(StreamPart::TextEnd {
            id: id.into(),
            provider_metadata: None,
        });
    }

    fn reasoning_start(&mut self, id: impl Into<String>) {
        self.enqueue(StreamPart::ReasoningStart {
            id: id.into(),
            provider_metadata: None,
        });
    }

    fn reasoning_delta(&mut self, id: impl Into<String>, delta: impl Into<String>) {
        self.enqueue(StreamPart::ReasoningDelta {
            id: id.into(),
            delta: delta.into(),
            provider_metadata: None,
        });
    }

    fn reasoning_end(&mut self, id: impl Into<String>) {
        self.enqueue(StreamPart::ReasoningEnd {
            id: id.into(),
            provider_metadata: None,
        });
    }

    fn tool_input_start(&mut self, id: impl Into<String>, tool_name: impl Into<String>) {
        self.enqueue(StreamPart::ToolInputStart {
            id: id.into(),
            tool_name: tool_name.into(),
            provider_executed: None,
            dynamic: None,
            title: None,
            provider_metadata: None,
        });
    }

    fn tool_input_delta(&mut self, id: impl Into<String>, delta: impl Into<String>) {
        self.enqueue(StreamPart::ToolInputDelta {
            id: id.into(),
            delta: delta.into(),
            provider_metadata: None,
        });
    }

    fn tool_input_end(&mut self, id: impl Into<String>) {
        self.enqueue(StreamPart::ToolInputEnd {
            id: id.into(),
            provider_metadata: None,
        });
    }
}

/// Driving a stream's `Transformer` synchronously, without HTTP or SSE.
#[cfg(test)]
pub(crate) mod testing {
    use aimux_provider::error::AiMuxError;
    use aimux_provider::stream_part::StreamPart;
    use aimux_provider_utils::{SseFrame, Transformer};
    use serde_json::Value;

    use super::Controller;

    /// Adapts a framed `Value` transformer into a plain `Result<Value, AiMuxError>`
    /// transformer for synchronous chunk-by-chunk unit harnesses.
    pub(crate) fn value_stream<T>(
        stream: T,
    ) -> impl Transformer<Input = Result<Value, AiMuxError>, Output = StreamPart>
    where
        T: Transformer<Input = Result<SseFrame<Value>, AiMuxError>, Output = StreamPart>,
    {
        struct ValueStream<T>(T);

        impl<T> Transformer for ValueStream<T>
        where
            T: Transformer<Input = Result<SseFrame<Value>, AiMuxError>, Output = StreamPart>,
        {
            type Input = Result<Value, AiMuxError>;
            type Output = StreamPart;

            fn start(&mut self, controller: &mut Controller) {
                self.0.start(controller);
            }

            fn transform(&mut self, event: Self::Input, controller: &mut Controller) {
                self.0.transform(event.map(SseFrame::Data), controller);
            }

            fn flush(self, controller: &mut Controller) {
                self.0.flush(controller);
            }
        }

        ValueStream(stream)
    }

    /// What `pipe_through` would emit for `input`, one line per item: `start`,
    /// `transform` per chunk until the stream is closed, then `flush` unless
    /// it was.
    pub(crate) fn run<T: Transformer<Output = StreamPart>>(
        mut stream: T,
        input: impl IntoIterator<Item = T::Input>,
    ) -> Vec<String> {
        let mut controller = Controller::new();
        stream.start(&mut controller);
        for chunk in input {
            if controller.is_closed() {
                break;
            }
            stream.transform(chunk, &mut controller);
        }
        if !controller.is_closed() {
            stream.flush(&mut controller);
        }
        controller.drain().map(describe).collect()
    }

    /// The kind of an item and the fields a test tells parts apart by.
    pub(crate) fn describe(item: Result<StreamPart, AiMuxError>) -> String {
        let part = match item {
            Ok(part) => part,
            Err(error) => return format!("err {error}"),
        };
        match part {
            StreamPart::StreamStart { .. } => "stream-start".to_string(),
            StreamPart::ResponseMetadata(metadata) => {
                format!("response-metadata {}", metadata.id.unwrap_or_default())
            }
            StreamPart::TextStart { id, .. } => format!("text-start {id}"),
            StreamPart::TextDelta { id, delta, .. } => format!("text-delta {id} {delta}"),
            StreamPart::TextEnd { id, .. } => format!("text-end {id}"),
            StreamPart::ReasoningStart { id, .. } => format!("reasoning-start {id}"),
            StreamPart::ReasoningDelta { id, delta, .. } => {
                format!("reasoning-delta {id} {delta}")
            }
            StreamPart::ReasoningEnd { id, .. } => format!("reasoning-end {id}"),
            StreamPart::ToolInputStart { id, tool_name, .. } => {
                format!("tool-input-start {id} {tool_name}")
            }
            StreamPart::ToolInputDelta { id, delta, .. } => {
                format!("tool-input-delta {id} {delta}")
            }
            StreamPart::ToolInputEnd { id, .. } => format!("tool-input-end {id}"),
            StreamPart::ToolCall(call) => format!(
                "tool-call {} {} {}",
                call.tool_call_id, call.tool_name, call.input
            ),
            StreamPart::Error { error } => format!("error {error}"),
            StreamPart::Finish { finish_reason, .. } => {
                format!("finish {:?}", finish_reason.unified)
            }
            other => format!("{other:?}"),
        }
    }
}
