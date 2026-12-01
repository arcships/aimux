//! Tool / function-calling types.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::shared::SharedProviderOptions;
use crate::types::{NamespacedKind, ProviderMetadata};

/// A tool definition passed to the model in `CallOptions.tools`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FunctionTool {
    /// Unique tool name.
    pub name: String,
    /// Human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema describing the tool's parameters.
    pub input_schema: Value,
    /// Whether the tool supports strict schema enforcement (OpenAI strict mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Provider-specific options, keyed by provider name
    /// (e.g. `{"anthropic": {"eagerInputStreaming": true}}`). Aligned with the
    /// V4 `providerOptions` field on function tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<SharedProviderOptions>,
    /// Example inputs for the tool (V4 `inputExamples`), used by some providers
    /// to emit `input_examples` in the request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_examples: Option<Vec<FunctionToolInputExample>>,
}

/// An example input for a function tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FunctionToolInputExample {
    pub input: Map<String, Value>,
}

impl FunctionTool {
    /// Create a `FunctionTool` with the required fields and all optional fields
    /// set to `None`. Combined with struct-update syntax this avoids spelling
    /// out every `None` field in tests.
    pub fn new(name: impl Into<String>, input_schema: Value) -> Self {
        FunctionTool {
            name: name.into(),
            description: None,
            input_schema,
            strict: None,
            provider_options: None,
            input_examples: None,
        }
    }

    /// Builder-style setter for `description`.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Builder-style setter for `strict`.
    #[must_use]
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = Some(strict);
        self
    }
}

/// A provider-defined tool (e.g. `anthropic.web_search_20250305`,
/// `google.googleSearch`). Mirrors the V4 `LanguageModelV4ProviderTool`
/// (`@ai-sdk/provider@4.0.21
/// src/language-model/v4/language-model-v4-provider-tool.ts:8-28`).
///
/// Provider tools are specific to a certain provider. The input and output
/// schemas are defined by the provider, and some are executed on the provider's
/// servers (e.g. web search, code execution).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTool {
    /// The ID of the tool, following the format `<provider-id>.<unique-tool-name>`.
    pub id: NamespacedKind,
    /// The name of the tool, unique within this model call.
    pub name: String,
    /// The arguments for configuring the tool. Must match the expected
    /// arguments defined by the provider for this tool.
    pub args: Map<String, Value>,
    /// Whether a result of this tool may arrive in a later response than its
    /// call (a deferred result, as in programmatic tool calling). The AI SDK
    /// tool's `supportsDeferredResults` (provider-utils@5.0.55
    /// `src/types/tool.ts:316-326`), which the provider's tool factory sets;
    /// absent means `false`. It is not sent to the provider.
    #[serde(
        rename = "supportsDeferredResults",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_deferred_results: Option<bool>,
}

/// A tool that can be either a user-defined function tool or a
/// provider-defined tool. Mirrors the V4
/// `Array<LanguageModelV4FunctionTool | LanguageModelV4ProviderTool>`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Tool {
    /// A user-defined function tool.
    Function(FunctionTool),
    /// A provider-defined tool.
    Provider(ProviderTool),
}

impl From<FunctionTool> for Tool {
    fn from(ft: FunctionTool) -> Self {
        Tool::Function(ft)
    }
}

/// Provider-facing tool call before Core parses and validates its input.
///
/// The wire shape matches [`ToolCall`] field for field, except that `input`
/// is the provider's raw argument *text* rather than a parsed value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RawToolCall {
    pub tool_call_id: String,
    pub tool_name: String,
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

/// The repair argument's tool call is a `LanguageModelV4ToolCall`, tagged
/// `{type: 'tool-call', ...}` (`provider`
/// `language-model/v4/language-model-v4-tool-call.ts:7`).
impl crate::wire::TypeTag for RawToolCall {
    const TYPE: &'static str = "tool-call";
}

/// A tool result produced by a provider-executed tool (e.g. xAI `file_search`,
/// web search), carried next to the [`RawToolCall`] it answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    /// Must match the corresponding call's `tool_call_id`.
    pub tool_call_id: String,
    pub tool_name: String,
    /// The tool's output: any JSON value but `null`, as the V4
    /// `result: NonNullable<JSONValue>` (`@ai-sdk/provider@4.0.21
    /// src/language-model/v4/language-model-v4-tool-result.ts:23`); a `null`
    /// result does not deserialize.
    #[serde(deserialize_with = "non_null_json")]
    #[schemars(schema_with = "non_null_json_schema")]
    pub result: Value,
    /// Whether the result is an error or error message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Whether the result is preliminary (replaces prior, e.g. image previews).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preliminary: Option<bool>,
    /// Whether the tool is dynamic (defined at runtime, e.g. MCP tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
    /// Additional provider-specific metadata for the tool result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

/// A JSON value other than `null` (`NonNullable<JSONValue>`).
fn non_null_json<'de, D>(deserializer: D) -> Result<Value, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Null => Err(serde::de::Error::custom(
            "a tool result's `result` must not be null",
        )),
        value => Ok(value),
    }
}

/// A raw provider call with its required wire tag.
#[derive(JsonSchema)]
#[schemars(schema_with = "crate::wire::tagged_schema::<RawToolCall>")]
pub struct TaggedRawToolCall;

/// A replacement raw call whose tag is optional on input.
#[derive(JsonSchema)]
#[schemars(schema_with = "crate::wire::read_tagged_schema::<RawToolCall>")]
pub struct RepairedToolCall;

fn non_null_json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "not": { "type": "null" }
    })
}

/// How a model call should choose tools: the V4 `LanguageModelV4ToolChoice`
/// (`@ai-sdk/provider@4.0.21
/// src/language-model/v4/language-model-v4-tool-choice.ts:1-5`), carried by
/// [`CallOptions::tool_choice`](crate::options::CallOptions::tool_choice).
///
/// Always an object tagged by `type`, unlike the user-level [`ToolChoice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum LanguageModelV4ToolChoice {
    /// The model decides whether to call a tool.
    Auto,
    /// The model must not call a tool.
    None,
    /// The model must call one of the available tools.
    Required,
    /// The model must call the named tool.
    Tool {
        #[serde(rename = "toolName")]
        tool_name: String,
    },
}

pub use crate::generate_text::{ToolCall, TypedToolCall};
pub use crate::prompt::{ToolChoice, ToolChoiceMode, ToolChoiceTool, prepare_tool_choice};
