//! Structured JSON object generation (deprecated wrapper over `generate_text`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::generate_text::{GenerateTextOptions, LanguageModelUsage, Output, generate_text};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::shared::{RequestInfo, SharedHeaders};
use aimux_provider::types::{FinishReasonUnified, ProviderMetadata, Warning};
use aimux_provider_utils::message::ModelPrompt;

/// Result of the deprecated [`generate_object`]: the AI SDK's
/// `GenerateObjectResult` (`generate-object/generate-object-result.ts`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GenerateObjectResult {
    /// The generated object, as parsed by the output.
    pub object: Value,
    /// The reasoning text, `None` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Why the model call finished.
    pub finish_reason: FinishReasonUnified,
    /// Token usage of the model call.
    pub usage: LanguageModelUsage,
    /// Warnings of the model call.
    #[serde(default)]
    pub warnings: Vec<Warning>,
    /// The request of the model call.
    #[serde(default)]
    pub request: RequestInfo,
    /// The response of the model call, without messages.
    pub response: GenerateObjectResponse,
    /// Provider metadata of the model call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

/// `GenerateObjectResult.response`: the AI SDK's
/// `Omit<LanguageModelResponseMetadata, 'messages'>`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GenerateObjectResponse {
    pub id: String,
    pub timestamp: aimux_provider::timestamp::Timestamp,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// Generate a structured JSON value: a deprecated wrapper over
/// [`generate_text`] with [`GenerateTextOptions::output`], as the AI SDK
/// deprecates `generateObject` for `generateText({ output })`
/// (`generate-object/generate-object.ts:120`).
///
/// `options.output` describes the value; without one the JSON output
/// (`Output::Json`, any JSON value) applies. The object is the result's
/// output, so the model's text must parse and match the schema, with the
/// output's errors.
///
/// # Example
/// ```
/// # #![allow(deprecated)]
/// # use aimux_core::prelude::*;
/// # async fn example(model: &dyn aimux_provider::LanguageModel) -> Result<(), aimux_provider::error::AiMuxError> {
/// let result = generate_object(
///     model,
///     "Extract: John is 25 years old.",
///     GenerateTextOptions {
///         output: Some(Output::Object {
///             schema: serde_json::json!({
///                 "type": "object",
///                 "properties": { "name": { "type": "string" }, "age": { "type": "number" } },
///                 "required": ["name", "age"]
///             }),
///             name: None,
///             description: None,
///         }),
///         ..Default::default()
///     },
/// ).await?;
/// assert_eq!(result.object["name"], "John");
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Propagates `generate_text` failures, including the output's parse
/// errors; `NoOutputGenerated` when the model call finished without a
/// parsed output (for example with tool calls).
#[deprecated(
    note = "use `generate_text` with `GenerateTextOptions::output`, as the AI SDK \
                     deprecates `generateObject` for `generateText({ output })`"
)]
pub async fn generate_object(
    model: &dyn LanguageModel,
    prompt: impl Into<ModelPrompt>,
    mut options: GenerateTextOptions,
) -> Result<GenerateObjectResult, AiMuxError> {
    options.output.get_or_insert(Output::Json {
        name: None,
        description: None,
    });
    let result = generate_text(model, prompt, options).await?;
    let object = result.output()?.clone();
    let step = result.final_step();
    Ok(GenerateObjectResult {
        object,
        reasoning: step.reasoning_text(),
        finish_reason: step.finish_reason,
        usage: step.usage.clone(),
        warnings: step.warnings.clone(),
        request: step.request.clone(),
        response: GenerateObjectResponse {
            id: step.response.id.clone(),
            timestamp: step.response.timestamp,
            model_id: step.response.model_id.clone(),
            headers: step.response.headers.clone(),
            body: step.response.body.clone(),
        },
        provider_metadata: step.provider_metadata.clone(),
    })
}
