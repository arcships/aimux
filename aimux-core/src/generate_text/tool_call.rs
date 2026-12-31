//! Call-layer parsed tool call types (`ai/src/generate-text/tool-call.ts`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use aimux_provider::error::AiMuxError;
use aimux_provider::types::ProviderMetadata;

/// A tool call requested by the model.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Provider-assigned call id.
    pub tool_call_id: String,
    /// Tool name.
    pub tool_name: String,
    /// Parsed arguments, or the original string when `invalid` is true and the
    /// provider input was not valid JSON.
    pub input: Value,
    /// Whether the tool call will be executed by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Whether the tool is dynamic (defined at runtime, e.g. MCP tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
    /// Additional provider-specific metadata associated with this call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
    /// Set when lookup, JSON parsing, or schema validation still failed after
    /// the optional repair attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalid: Option<bool>,
    /// Typed failure associated with an invalid tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AiMuxError>,
}

/// A standalone tool call is the AI SDK's `TypedToolCall`, tagged
/// `{type: 'tool-call', ...}` (`ai` `generate-text/tool-call.ts:8-14`).
impl aimux_provider::wire::TypeTag for ToolCall {
    const TYPE: &'static str = "tool-call";
}

/// A tool call outside `content` (a text result's `toolCalls`, an approval
/// request's `toolCall`): a [`ToolCall`] with its `type` tag, the AI SDK's
/// `TypedToolCall` (`ai` `generate-text/tool-call.ts:8-14`).
///
/// Schema view of the tag written by [`aimux_provider::wire::typed`].
#[derive(JsonSchema)]
#[allow(
    dead_code,
    reason = "these fields describe tagged JSON for schema generation only"
)]
#[schemars(schema_with = "aimux_provider::wire::tagged_schema::<ToolCall>")]
pub struct TypedToolCall {
    #[schemars(rename = "type", with = "String", extend("const" = "tool-call"))]
    tag: (),
    #[schemars(flatten)]
    call: ToolCall,
}
