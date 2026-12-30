//! Call-layer `TextStreamPart` and conversion from provider `StreamPart`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::generate_text::content_part::{
    GeneratedFileOutput, ToolApprovalRequestOutput, ToolApprovalResponseOutput, ToolOutputDenied,
    TypedToolError, TypedToolResult,
};
use crate::generate_text::step_result::{StepResponseMetadata, StepResultPerformance};
use crate::generate_text::tool_call::ToolCall;
use crate::generate_text::usage::LanguageModelUsage;
use aimux_provider::error::AiMuxError;
use aimux_provider::result::Source;
use aimux_provider::shared::RequestInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReasonUnified, NamespacedKind, ProviderMetadata, Warning};

/// A public call-layer stream chunk: the AI SDK's `TextStreamPart`
/// (ai@7.0.127 `generate-text/stream-text-result.ts:581-607`).
///
/// `stream_text` turns the provider's [`StreamPart`]s into these: tool calls
/// are parsed, text and reasoning deltas carry `text` (the provider part's
/// `delta`), the provider's `stream-start` and `response-metadata` become
/// `StartStep` and the `FinishStep` response, and the call is framed by
/// `Start` ... `Finish`. A provider's tool result becomes `ToolResult` or,
/// when it reports an error, `ToolError`, both carrying the input of the call
/// they answer; an invalid client tool call is followed by a `ToolError`
/// (`stream-language-model-call.ts:709-725`, `:760-792`).
/// `ToolOutputDenied` and `ToolApprovalResponse` complete the AI SDK's set;
/// aimux's stream does not produce them yet. Upstream answers approvals and
/// reports denied tools when it executes tools (`execute-tools-from-stream.ts`
/// `:170-210`), which aimux does not, and reports the approvals denied in the
/// prompt's last tool message, provider-executed ones included, before the
/// first model call (`stream-text.ts:2030-2090`), which needs the prompt's
/// approval collection (`collect-tool-approvals.ts`), not ported.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum TextStreamPart {
    // ── text ──
    /// Start of a text segment.
    TextStart {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// End of a text segment.
    TextEnd {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// A piece of generated text.
    TextDelta {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
        text: String,
    },

    // ── reasoning ──
    ReasoningStart {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    ReasoningEnd {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// A piece of reasoning text.
    ReasoningDelta {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
        id: String,
        text: String,
    },

    /// Provider-specific content.
    Custom {
        kind: NamespacedKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },

    // ── tool input ──
    /// Start of a tool call's input streaming.
    ToolInputStart {
        id: String,
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
        /// Whether the tool call will be executed by the provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_executed: Option<bool>,
        /// Whether the tool is dynamic (defined at runtime, e.g. MCP tools).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dynamic: Option<bool>,
        /// Optional title for the tool call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// End of a tool call's input streaming.
    ToolInputEnd {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// A piece of tool call input (partial JSON); the field stays `delta`.
    ToolInputDelta {
        id: String,
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },

    // ── content ──
    /// A source / citation (e.g. URL citation from search-preview models).
    Source(Source),
    /// A file generated by the model (e.g. an image or document),
    /// `{ file, providerMetadata? }` (`stream-language-model-call.ts:569-590`).
    File(GeneratedFileOutput),
    /// A file generated as part of reasoning, `{ file, providerMetadata? }`.
    ReasoningFile(GeneratedFileOutput),
    /// A parsed tool call.
    ToolCall(ToolCall),
    /// A tool result (provider-executed tools).
    ToolResult(TypedToolResult),
    /// A tool error: a provider-executed tool's error result, or an invalid
    /// tool call.
    ToolError(TypedToolError),
    /// A tool whose execution was denied.
    ToolOutputDenied(ToolOutputDenied),
    /// A request to approve a tool call.
    ToolApprovalRequest(ToolApprovalRequestOutput),
    /// The answer to a tool approval request.
    ToolApprovalResponse(ToolApprovalResponseOutput),

    // ── lifecycle ──
    /// A model call (step) begins: the request and the call's warnings.
    StartStep {
        request: RequestInfo,
        warnings: Vec<Warning>,
    },
    /// A model call (step) completed.
    FinishStep {
        /// Response metadata without the messages and the body.
        response: StepResponseMetadata,
        usage: LanguageModelUsage,
        performance: StepResultPerformance,
        finish_reason: FinishReasonUnified,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_finish_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// The call begins.
    Start {},
    /// The call completed.
    Finish {
        finish_reason: FinishReasonUnified,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_finish_reason: Option<String>,
        /// Usage summed over every step.
        total_usage: LanguageModelUsage,
    },
    /// The caller aborted the call; the stream ends after this part.
    Abort {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// An error occurred mid-stream.
    Error { error: AiMuxError },
    /// A raw chunk from the provider (for debugging, when `include_raw_chunks` is set).
    Raw { raw_value: Value },
}

/// Convert content chunks from a provider [`StreamPart`] into a call-layer
/// [`TextStreamPart`]. `None` for the parts the call layer absorbs
/// (`StreamStart`, `ResponseMetadata`, `Finish`) and for `ToolResult`,
/// which needs the input of the call it answers (see `stream_text`).
#[must_use]
pub fn into_text_stream_part(
    part: StreamPart<ToolCall, ToolApprovalRequestOutput, GeneratedFileOutput>,
) -> Option<TextStreamPart> {
    macro_rules! carry {
        ($($variant:ident { $($field:ident),* })*) => {
            match part {
                StreamPart::StreamStart { .. }
                | StreamPart::ResponseMetadata(_)
                | StreamPart::Finish { .. }
                | StreamPart::Ping
                | StreamPart::ToolResult(_) => None,
                StreamPart::TextDelta { id, delta, provider_metadata } => {
                    Some(TextStreamPart::TextDelta { id, provider_metadata, text: delta })
                }
                StreamPart::ReasoningDelta { id, delta, provider_metadata } => {
                    Some(TextStreamPart::ReasoningDelta { provider_metadata, id, text: delta })
                }
                StreamPart::ToolCall(value) => Some(TextStreamPart::ToolCall(value)),
                StreamPart::ToolApprovalRequest(value) => Some(TextStreamPart::ToolApprovalRequest(value)),
                StreamPart::File(value) => Some(TextStreamPart::File(value)),
                StreamPart::ReasoningFile(value) => Some(TextStreamPart::ReasoningFile(value)),
                StreamPart::Source(value) => Some(TextStreamPart::Source(value)),
                $(StreamPart::$variant { $($field),* } => Some(TextStreamPart::$variant { $($field),* }),)*
            }
        };
    }
    carry! {
        TextStart { id, provider_metadata }
        TextEnd { id, provider_metadata }
        Error { error }
        ToolInputStart { id, tool_name, provider_executed, dynamic, title, provider_metadata }
        ToolInputDelta { id, delta, provider_metadata }
        ToolInputEnd { id, provider_metadata }
        ReasoningStart { id, provider_metadata }
        ReasoningEnd { id, provider_metadata }
        Custom { kind, provider_metadata }
        Raw { raw_value }
    }
}

/// A [`StreamPart`] split by whether it carries one of its generic payloads.
#[cfg(any(test, feature = "generate-text"))]
#[allow(
    clippy::large_enum_variant,
    reason = "matched where it is made, never stored"
)]
pub(super) enum StreamPartPayload<C, A, R> {
    ToolCall(C),
    ToolApprovalRequest(A),
    File(R),
    ReasoningFile(R),
    /// Any other part; its payload types are uninhabited.
    Other(StreamPart<std::convert::Infallible, std::convert::Infallible, std::convert::Infallible>),
}

/// Split off the variants that carry `C`, `A` or `R`, so `stream_text` can
/// handle those and pass the rest on without a payload to convert.
#[cfg(any(test, feature = "generate-text"))]
pub(super) fn split_stream_part_payload<C, A, R>(
    part: StreamPart<C, A, R>,
) -> StreamPartPayload<C, A, R> {
    macro_rules! carry {
        ($($variant:ident { $($field:ident),* })*) => {
            match part {
                StreamPart::ToolCall(value) => StreamPartPayload::ToolCall(value),
                StreamPart::ToolApprovalRequest(value) => StreamPartPayload::ToolApprovalRequest(value),
                StreamPart::ReasoningFile(value) => StreamPartPayload::ReasoningFile(value),
                StreamPart::ToolResult(result) => StreamPartPayload::Other(StreamPart::ToolResult(result)),
                StreamPart::File(value) => StreamPartPayload::File(value),
                StreamPart::ResponseMetadata(meta) => StreamPartPayload::Other(StreamPart::ResponseMetadata(meta)),
                StreamPart::Source(source) => StreamPartPayload::Other(StreamPart::Source(source)),
                StreamPart::Ping => StreamPartPayload::Other(StreamPart::Ping),
                $(StreamPart::$variant { $($field),* } => StreamPartPayload::Other(StreamPart::$variant { $($field),* }),)*
            }
        };
    }
    carry! {
        TextStart { id, provider_metadata }
        TextDelta { id, delta, provider_metadata }
        TextEnd { id, provider_metadata }
        StreamStart { warnings }
        Finish { finish_reason, usage, provider_metadata }
        Error { error }
        ToolInputStart { id, tool_name, provider_executed, dynamic, title, provider_metadata }
        ToolInputDelta { id, delta, provider_metadata }
        ToolInputEnd { id, provider_metadata }
        ReasoningStart { id, provider_metadata }
        ReasoningDelta { id, delta, provider_metadata }
        ReasoningEnd { id, provider_metadata }
        Custom { kind, provider_metadata }
        Raw { raw_value }
    }
}

/// Re-type a payload-free [`StreamPart`] under any payload types.
#[cfg(any(test, feature = "generate-text"))]
pub(super) fn widen_stream_part<C, A, R>(
    part: StreamPart<std::convert::Infallible, std::convert::Infallible, std::convert::Infallible>,
) -> StreamPart<C, A, R> {
    part.map_payloads(|never| match never {}, |never| match never {})
        .map_file(|never| match never {})
}
