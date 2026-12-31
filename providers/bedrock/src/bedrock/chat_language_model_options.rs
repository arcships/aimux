//! Settings and provider options of the Amazon Bedrock chat model
//! (amazon-bedrock-chat-language-model-options.ts).

use aimux_provider_utils::optional_field;
use serde::Deserialize;
use serde_json::{Map, Value};

/// The chat family override supported by the upstream provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AmazonBedrockChatModelFamily {
    Anthropic,
}

impl AmazonBedrockChatModelFamily {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
        }
    }
}

/// Optional family override for opaque inference-profile IDs.
#[derive(Clone, Debug, Default)]
pub struct AmazonBedrockChatModelSettings {
    pub model_family: Option<AmazonBedrockChatModelFamily>,
}

/// `amazonBedrockLanguageModelChatOptions`. Only checked here: the request
/// body is built from the namespace as given.
#[derive(Debug, Deserialize)]
struct ChatOptions {
    #[serde(
        default,
        rename = "structuredOutputMode",
        deserialize_with = "optional_field"
    )]
    _structured_output_mode: Option<StructuredOutputMode>,
    #[serde(
        default,
        rename = "additionalModelRequestFields",
        deserialize_with = "optional_field"
    )]
    _additional_model_request_fields: Option<Map<String, Value>>,
    #[serde(
        default,
        rename = "reasoningConfig",
        deserialize_with = "optional_field"
    )]
    _reasoning_config: Option<ReasoningConfig>,
    #[serde(default, rename = "anthropicBeta", deserialize_with = "optional_field")]
    _anthropic_beta: Option<Vec<String>>,
    #[serde(default, rename = "serviceTier", deserialize_with = "optional_field")]
    _service_tier: Option<ServiceTier>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StructuredOutputMode {
    OutputFormat,
    JsonTool,
    Auto,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ServiceTier {
    Reserved,
    Priority,
    Default,
    Flex,
}

#[derive(Debug, Deserialize)]
struct ReasoningConfig {
    #[serde(default, rename = "type", deserialize_with = "optional_field")]
    _kind: Option<ReasoningType>,
    #[serde(default, rename = "budgetTokens", deserialize_with = "optional_field")]
    _budget_tokens: Option<serde_json::Number>,
    #[serde(
        default,
        rename = "maxReasoningEffort",
        deserialize_with = "optional_field"
    )]
    _max_reasoning_effort: Option<MaxReasoningEffort>,
    #[serde(default, rename = "display", deserialize_with = "optional_field")]
    _display: Option<ReasoningDisplay>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReasoningType {
    Enabled,
    Disabled,
    Adaptive,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MaxReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReasoningDisplay {
    Omitted,
    Summarized,
}

/// Check the Bedrock namespace of `provider_options` against
/// `amazonBedrockLanguageModelChatOptions`
/// (amazon-bedrock-chat-language-model.ts:156-167).
///
/// # Errors
///
/// `InvalidArgument` "invalid amazonBedrock provider options" (or `bedrock`)
/// when it does not match.
pub(super) fn validate_options(
    provider_options: Option<&aimux_provider::shared::SharedProviderOptions>,
) -> Result<(), aimux_provider::AiMuxError> {
    super::options::parse::<ChatOptions>(provider_options).map(|_| ())
}

/// `amazonBedrockFilePartProviderOptions`: the options of a document or
/// text file part, and of a file in a tool result.
#[derive(Debug, Deserialize)]
pub(super) struct FilePartOptions {
    #[serde(default, rename = "citations", deserialize_with = "optional_field")]
    _citations: Option<Citations>,
}

/// `citations`: `z.object({ enabled: z.boolean() })`.
#[derive(Debug, Deserialize)]
struct Citations {
    #[serde(rename = "enabled")]
    _enabled: bool,
}

/// `amazonBedrockTextPartProviderOptions`: the options of a user text part.
#[derive(Debug, Deserialize)]
pub(super) struct TextPartOptions {
    #[serde(default, rename = "guardContent", deserialize_with = "optional_field")]
    _guard_content: Option<bool>,
    #[serde(
        default,
        rename = "guardContentQualifiers",
        deserialize_with = "optional_field"
    )]
    _guard_content_qualifiers: Option<Vec<GuardContentQualifier>>,
}

/// `guardContentQualifiers` items.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GuardContentQualifier {
    GroundingSource,
    Query,
    GuardContent,
}

/// `amazonBedrockImagePartProviderOptions`: the options of a user image part.
#[derive(Debug, Deserialize)]
pub(super) struct ImagePartOptions {
    #[serde(default, rename = "guardContent", deserialize_with = "optional_field")]
    _guard_content: Option<bool>,
}

/// `amazonBedrockReasoningMetadataSchema`
/// (amazon-bedrock-reasoning-metadata.ts): the options of an assistant
/// reasoning part.
#[derive(Debug, Deserialize)]
pub(super) struct ReasoningMetadata {
    #[serde(default, rename = "signature", deserialize_with = "optional_field")]
    _signature: Option<String>,
    #[serde(default, rename = "redactedData", deserialize_with = "optional_field")]
    _redacted_data: Option<String>,
    #[serde(
        default,
        rename = "redactedContent",
        deserialize_with = "optional_field"
    )]
    _redacted_content: Option<String>,
}
