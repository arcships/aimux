//! Anthropic API response types.

#![allow(dead_code)]

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ── Non-streaming response ──

#[derive(Debug, Deserialize)]
pub struct AnthropicResponse {
    pub id: String,
    #[serde(default)]
    pub model: String,
    pub content: Vec<ContentBlock>,
    pub stop_reason: Option<String>,
    pub usage: AnthropicUsage,
    /// The matched custom stop sequence, when generation ended on one
    /// (`providerMetadata.anthropic.stopSequence`).
    #[serde(default)]
    pub stop_sequence: Option<String>,
    /// The code-execution container of the turn, if any
    /// (`providerMetadata.anthropic.container`). Left opaque; the model layer
    /// maps it into the result-level provider metadata.
    #[serde(default)]
    pub container: Option<Value>,
    /// Optional `context_management` object echoed by the API, carrying
    /// `applied_edits`. Left opaque here; the model layer maps it into
    /// `providerMetadata.anthropic.contextManagement`.
    #[serde(default)]
    pub context_management: Option<Value>,
    #[serde(default)]
    pub stop_details: Option<Value>,
    #[serde(default)]
    pub input_transformations: Option<Value>,
    #[serde(default)]
    pub safeguard_results: Option<Value>,
    /// The tier the request was served at, when the API reports it at the
    /// response top level (`providerMetadata.anthropic.serviceTier`).
    #[serde(default)]
    pub service_tier: Option<String>,
}

/// Origin of an Anthropic programmatic tool call.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum ToolCallCaller {
    #[serde(rename = "code_execution_20250825")]
    CodeExecution20250825 { tool_id: String },
    #[serde(rename = "code_execution_20260120")]
    CodeExecution20260120 { tool_id: String },
    #[serde(rename = "direct")]
    Direct,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(default)]
        citations: Vec<Value>,
    },
    #[serde(rename = "container_upload")]
    ContainerUpload { file_id: String },
    #[serde(rename = "compaction")]
    Compaction {
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        signature: Option<String>,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(default)]
        toolset_name: Option<String>,
        #[serde(default)]
        caller: Option<ToolCallCaller>,
    },
    /// Anthropic extended-thinking block. Carries the reasoning text and an
    /// opaque `signature` (required to send the thinking block back in a
    /// multi-turn conversation).
    #[serde(rename = "thinking")]
    Thinking {
        thinking: String,
        #[serde(default)]
        signature: Option<String>,
    },

    // ── Provider-defined (server-side) tool content blocks ──
    //
    // Fields are decoded permissively (all `#[serde(default)]`, opaque `Value`
    // payloads) so a malformed block never fails the whole response; the model
    // layer decides how (or whether) to surface each kind.
    /// A tool call executed on Anthropic's servers (web_search, code_execution,
    /// web_fetch, advisor, tool_search, ...).
    #[serde(rename = "server_tool_use")]
    ServerToolUse {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        input: Value,
        #[serde(default)]
        caller: Option<ToolCallCaller>,
    },
    /// Result of a server-side web search. `content` is either an array of
    /// `web_search_result` objects or a `web_search_tool_result_error` object.
    #[serde(rename = "web_search_tool_result")]
    WebSearchToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
        #[serde(default)]
        caller: Option<ToolCallCaller>,
    },
    /// Result of a server-side web fetch.
    #[serde(rename = "web_fetch_tool_result")]
    WebFetchToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
        #[serde(default)]
        caller: Option<ToolCallCaller>,
    },
    /// Result of server-side code execution (20250522).
    #[serde(rename = "code_execution_tool_result")]
    CodeExecutionToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
    },
    /// Result of server-side code execution (20250825).
    #[serde(rename = "bash_code_execution_tool_result")]
    BashCodeExecutionToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
    },
    /// Result of server-side code execution (20250825, text-editor variant).
    #[serde(rename = "text_editor_code_execution_tool_result")]
    TextEditorCodeExecutionToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
    },
    /// Result of a server-side tool search.
    #[serde(rename = "tool_search_tool_result")]
    ToolSearchToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
    },
    /// Result of the advisor tool.
    #[serde(rename = "advisor_tool_result")]
    AdvisorToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
    },
    /// A tool call executed via an MCP server.
    #[serde(rename = "mcp_tool_use")]
    McpToolUse {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        input: Value,
        #[serde(default)]
        server_name: String,
    },
    /// Result of an MCP tool call.
    #[serde(rename = "mcp_tool_result")]
    McpToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: Value,
        #[serde(default)]
        is_error: Option<bool>,
    },
    /// Redacted thinking block.
    #[serde(rename = "redacted_thinking")]
    RedactedThinking {
        #[serde(default)]
        data: Value,
    },
    /// A server-side fallback boundary: the turn moved from the `from` model
    /// to the `to` model.
    #[serde(rename = "fallback")]
    Fallback {
        from: FallbackModel,
        to: FallbackModel,
    },
    /// Catch-all for any content-block type this SDK version does not yet model.
    /// Decoding never fails for an unknown
    /// `type` tag; the block is simply ignored by the model layer.
    #[serde(other)]
    Other,
}

/// A model of a `fallback` block (`{ "model": ... }`).
#[derive(Debug, Deserialize)]
pub struct FallbackModel {
    pub model: String,
}

/// Preserve the provider usage object verbatim, including explicit nulls and
/// unknown fields. Token accounting uses the separate typed view in `usage`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AnthropicUsage(pub Value);

// ── Streaming events ──

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum StreamEvent<'a> {
    #[serde(rename = "message_start")]
    MessageStart { message: MessageStartData },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: usize,
        content_block: ContentBlock,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta {
        index: usize,
        #[serde(borrow)]
        delta: DeltaBlock<'a>,
    },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: usize },
    #[serde(rename = "message_delta")]
    MessageDelta {
        delta: MessageDeltaBody,
        #[serde(default)]
        usage: Option<AnthropicUsage>,
        #[serde(default)]
        context_management: Option<Value>,
        #[serde(default)]
        input_transformations: Option<Value>,
    },
    #[serde(rename = "message_stop")]
    MessageStop,
    /// SSE heartbeat; forwarded as [`StreamPart::Ping`] only when
    /// `providerOptions.anthropic.includePings` is set.
    #[serde(rename = "ping")]
    Ping,
    /// Mid-stream error event: `{"type":"error","error":{"type":"...","message":"..."}}`.
    /// Anthropic emits these for overloaded errors and other in-stream failures
    /// (see the TS cases "first stream chunk is an overloaded error" and
    /// "forward overloaded error during streaming").
    #[serde(rename = "error")]
    Error { error: StreamErrorData },
    #[serde(other)]
    Other,
}

/// The `error` payload nested inside an Anthropic stream `error` event.
#[derive(Debug, Deserialize)]
pub struct StreamErrorData {
    #[serde(default, rename = "type")]
    pub error_type: Option<String>,
    pub message: String,
    /// A status the frame itself carries (upstream's error-chunk schema,
    /// @ai-sdk/anthropic 4.0.71 src/anthropic-api.ts:1450-1459). Present as
    /// `null`, it is `Some(Value::Null)`: the schema keeps the key.
    #[serde(default, rename = "statusCode", deserialize_with = "present")]
    pub status_code: Option<Value>,
    /// A retry flag the frame itself carries (same schema): `Some(None)` for
    /// an explicit `null`, `None` when absent.
    #[serde(default, rename = "isRetryable", deserialize_with = "present")]
    pub is_retryable: Option<Option<bool>>,
    /// A code the frame itself carries, a string or a number (same schema).
    /// Present as `null`, it is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "present")]
    pub code: Option<Value>,
    /// The frame's own `data`, kept apart from an absent one: present, even
    /// as `null`, it is the error's data (same schema).
    #[serde(default, deserialize_with = "present")]
    pub data: Option<Value>,
}

/// `Some` for a present field, `null` included; with `#[serde(default)]` an
/// absent field stays `None`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct MessageStartData {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub usage: Option<AnthropicUsage>,
    #[serde(default)]
    pub input_transformations: Option<Value>,
    #[serde(default)]
    pub container: Option<Value>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// The tier the request was served at, when reported at the message top
    /// level; `usage.service_tier` wins when both are present.
    #[serde(default)]
    pub service_tier: Option<String>,
    /// Blocks the message starts with: the `tool_use` blocks of deferred
    /// programmatic tool calls and deferred server tool results
    /// (anthropic-api.ts:1143-1157).
    #[serde(default)]
    pub content: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
pub struct DeltaBlock<'a> {
    #[serde(
        default,
        borrow,
        deserialize_with = "crate::stream::deserialize_optional_cow"
    )]
    pub text: Option<Cow<'a, str>>,
    #[serde(
        default,
        borrow,
        deserialize_with = "crate::stream::deserialize_optional_cow"
    )]
    pub partial_json: Option<Cow<'a, str>>,
    /// `thinking_delta` payload — incremental reasoning text.
    #[serde(
        default,
        borrow,
        deserialize_with = "crate::stream::deserialize_optional_cow"
    )]
    pub thinking: Option<Cow<'a, str>>,
    /// `signature_delta` payload — incremental signature text.
    #[serde(
        default,
        borrow,
        deserialize_with = "crate::stream::deserialize_optional_cow"
    )]
    pub signature: Option<Cow<'a, str>>,
    #[serde(
        default,
        borrow,
        deserialize_with = "crate::stream::deserialize_optional_cow"
    )]
    pub content: Option<Cow<'a, str>>,
    #[serde(default)]
    pub citation: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct MessageDeltaBody {
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub stop_sequence: Option<String>,
    #[serde(default)]
    pub container: Option<Value>,
    #[serde(default)]
    pub stop_details: Option<Value>,
    #[serde(default)]
    pub safeguard_results: Option<Value>,
}
