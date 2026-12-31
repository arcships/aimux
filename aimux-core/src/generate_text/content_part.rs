//! Call-layer content and tool-output types for text generation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::generate_text::tool_call::{ToolCall, TypedToolCall};
#[cfg(doc)]
use aimux_provider::result::GenerateContent;
use aimux_provider::result::{ReasoningOutput, Source};
use aimux_provider::shared::FileBytes;
use aimux_provider::types::{NamespacedKind, ProviderMetadata};

/// A part of the content text generation returns: the AI SDK's core
/// `ContentPart` (`ai` `generate-text/content-part.ts:12-33`), eleven kinds,
/// separate from the provider's [`GenerateContent`].
///
/// Tool calls are parsed, a provider tool result is a [`TypedToolResult`]
/// or, when the provider marks it as an error, a [`TypedToolError`], and a
/// generated file is wrapped as `{ file, providerMetadata }`, as upstream's
/// `convertLanguageModelContent` builds them
/// (`generate-text/convert-language-model-content.ts`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ContentPart {
    /// Generated text.
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// Provider-specific content.
    Custom {
        kind: NamespacedKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// A reasoning segment.
    Reasoning(ReasoningOutput),
    /// A file generated as part of reasoning.
    ReasoningFile(GeneratedFileOutput),
    /// A source / citation.
    Source(Source),
    /// A generated file.
    File {
        file: GeneratedFile,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<ProviderMetadata>,
    },
    /// A parsed tool call.
    ToolCall(ToolCall),
    /// A tool result.
    ToolResult(TypedToolResult),
    /// A tool error: a provider tool result marked as an error, or the
    /// failure of a tool call that could not be parsed.
    ToolError(TypedToolError),
    /// A tool call that needs approval.
    ToolApprovalRequest(ToolApprovalRequestOutput),
    /// The answer to a tool approval request.
    ToolApprovalResponse(ToolApprovalResponseOutput),
}

/// A tool result (the AI SDK's `TypedToolResult`, `ai`
/// `generate-text/tool-result.ts:10-42`).
///
/// aimux has no user-level tool definitions, so upstream's `toolMetadata`
/// and `title`, which come from them, are absent. Its `type` tag is written
/// by the union that holds it (`content`, the text stream) or, in a result's
/// `toolResults`, by [`aimux_provider::wire::typed_vec`] ([`TaggedToolResult`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypedToolResult {
    pub tool_call_id: String,
    pub tool_name: String,
    /// The input of the tool call the result answers; absent for a deferred
    /// provider result, whose call is not in this response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
    pub output: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preliminary: Option<bool>,
}

impl aimux_provider::wire::TypeTag for TypedToolResult {
    const TYPE: &'static str = "tool-result";
}

/// A tool result in a text result's `toolResults`: a [`TypedToolResult`]
/// with its `type` tag, as the AI SDK writes it (`ai`
/// `generate-text/tool-result.ts:12`, `generate-text-result.ts:93`).
///
/// Schema view of the tag written by [`aimux_provider::wire::typed_vec`].
#[derive(JsonSchema)]
#[allow(
    dead_code,
    reason = "these fields describe tagged JSON for schema generation only"
)]
#[schemars(schema_with = "aimux_provider::wire::tagged_schema::<TypedToolResult>")]
pub struct TaggedToolResult {
    #[schemars(rename = "type", with = "String", extend("const" = "tool-result"))]
    tag: (),
    #[schemars(flatten)]
    result: TypedToolResult,
}

/// A tool error (the AI SDK's `TypedToolError`, `ai`
/// `generate-text/tool-error.ts:6-36`). `toolMetadata` and `title` are
/// absent, as on [`TypedToolResult`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypedToolError {
    pub tool_call_id: String,
    pub tool_name: String,
    /// The input of the tool call; absent for a deferred provider result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
    pub error: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
}

/// The answer to a tool approval request (the AI SDK's
/// `ToolApprovalResponseOutput`, `ai`
/// `generate-text/tool-approval-response-output.ts:7-35`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalResponseOutput {
    pub approval_id: String,
    /// The answered call, with its `type` tag (`TypedToolCall`,
    /// `tool-approval-response-output.ts:18`).
    #[serde(with = "aimux_provider::wire::typed")]
    #[schemars(with = "TypedToolCall", extend("x-aimux-codec" = "tagged"))]
    pub tool_call: ToolCall,
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
}

/// The output of a tool whose execution was denied (the AI SDK's
/// `StaticToolOutputDenied`, `ai` `generate-text/tool-output-denied.ts:7-15`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutputDenied {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<bool>,
}

/// Approval request exposed by text generation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalRequestOutput {
    pub approval_id: String,
    /// The call to approve, with its `type` tag (`ai`
    /// `generate-text/tool-approval-request-output.ts:20`).
    #[serde(with = "aimux_provider::wire::typed")]
    #[schemars(with = "TypedToolCall", extend("x-aimux-codec" = "tagged"))]
    pub tool_call: ToolCall,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_automatic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The tool input before input-schema validation (upstream keeps it on
    /// the tool call, `tool-call.ts:64-86`). Rust-side only: not part of
    /// this type's JSON. The response message's `tool-approval-request` part
    /// carries it only when it differs from `tool_call.input`
    /// (`to-response-messages.ts:133-146`). aimux's parse validates without
    /// transforming the input, so text generation leaves it `None`.
    #[serde(skip)]
    pub input_schema_input: Option<serde_json::Value>,
}

/// A source in a text result's `sources`: a [`Source`] with its `type` tag,
/// the AI SDK's `Source` (`ai` `generate-text/generate-text-result.ts:73`).
///
/// Schema view of the tag written by [`aimux_provider::wire::typed_vec`].
#[derive(JsonSchema)]
#[allow(
    dead_code,
    reason = "these fields describe tagged JSON for schema generation only"
)]
#[schemars(schema_with = "aimux_provider::wire::tagged_schema::<Source>")]
pub struct TypedSource {
    #[schemars(rename = "type", with = "String", extend("const" = "source"))]
    tag: (),
    #[schemars(flatten)]
    source: Source,
}

/// A generated file (`ai` `generate-text/generated-file.ts:10-32`), the
/// element of the text results' `files`.
///
/// Its JSON is `{ base64, mediaType, providerMetadata? }`: the AI SDK's
/// `GeneratedFile` exposes the bytes as `base64` and as `uint8Array`, and the
/// JSON carries them once, as the base64 string. Text generation downloads a
/// provider's URL file before it builds one (`resolve-generated-file-data.ts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedFile {
    /// The file's bytes, `base64` in the JSON.
    #[serde(rename = "base64")]
    pub data: FileBytes,
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl GeneratedFile {
    /// The file as a base64 string (`GeneratedFile.base64`).
    #[must_use]
    pub fn base64(&self) -> std::borrow::Cow<'_, str> {
        match &self.data {
            FileBytes::Base64(text) => std::borrow::Cow::Borrowed(text),
            FileBytes::Binary(bytes) => {
                std::borrow::Cow::Owned(aimux_provider::wire::encode_base64(bytes))
            }
        }
    }

    /// The file's bytes (`GeneratedFile.uint8Array`).
    ///
    /// # Errors
    ///
    /// Returns the decode error when the base64 text is not base64.
    pub fn bytes(&self) -> Result<std::borrow::Cow<'_, [u8]>, base64::DecodeError> {
        match &self.data {
            FileBytes::Binary(bytes) => Ok(std::borrow::Cow::Borrowed(bytes)),
            FileBytes::Base64(text) => {
                aimux_provider::wire::decode_base64(text).map(std::borrow::Cow::Owned)
            }
        }
    }
}

/// A file part of text generation, `{ file, providerMetadata? }` under the
/// `file` or `reasoning-file` tag (`ai`
/// `generate-text/convert-language-model-content.ts:55-70`,
/// `stream-language-model-call.ts:569-590`). The part carries the provider
/// metadata; the file itself has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedFileOutput {
    pub file: GeneratedFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

/// Text or a generated file produced during reasoning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ReasoningPart {
    #[serde(rename = "reasoning")]
    Text(ReasoningOutput),
    #[serde(rename = "reasoning-file")]
    File(GeneratedFileOutput),
}
