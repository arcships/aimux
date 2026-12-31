//! Shared value types: FinishReason, Usage, Warning, ResponseMetadata.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Unified finish reason (why the model stopped generating).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinishReason {
    /// The unified reason.
    pub unified: FinishReasonUnified,
    /// The raw provider-specific reason string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// Unified finish reason enum (aligned with V4 `LanguageModelV4FinishReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FinishReasonUnified {
    Stop,
    Length,
    ContentFilter,
    ToolCalls,
    Error,
    /// The provider stream ended without a completion signal; output may be
    /// incomplete.
    Interrupted,
    Other,
}

impl std::fmt::Display for FinishReasonUnified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stop => f.write_str("stop"),
            Self::Length => f.write_str("length"),
            Self::ContentFilter => f.write_str("content-filter"),
            Self::ToolCalls => f.write_str("tool-calls"),
            Self::Error => f.write_str("error"),
            Self::Interrupted => f.write_str("interrupted"),
            Self::Other => f.write_str("other"),
        }
    }
}

impl std::str::FromStr for FinishReasonUnified {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "stop" => Ok(Self::Stop),
            "length" => Ok(Self::Length),
            "content-filter" => Ok(Self::ContentFilter),
            "tool-calls" => Ok(Self::ToolCalls),
            "error" => Ok(Self::Error),
            "interrupted" => Ok(Self::Interrupted),
            "other" => Ok(Self::Other),
            other => Err(format!("unknown finish reason: {other}")),
        }
    }
}

/// Token usage statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: InputTokenUsage,
    pub output_tokens: OutputTokenUsage,
    /// Raw usage information from the provider (opaque, provider-specific).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Map<String, Value>>,
}

/// Input token usage detail.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InputTokenUsage {
    /// Total tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Tokens that were not served from cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_cache: Option<u64>,
    /// Tokens served from cache (read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    /// Tokens written to cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
}

/// Output token usage detail.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutputTokenUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Text (non-reasoning) tokens (output side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<u64>,
    /// Reasoning tokens (output side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
}

/// Saturate a non-negative finite `f64` token count into `u64`, returning
/// `None` for negative or non-finite values.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "negative counts are rejected and fractional tokens are discarded"
)]
pub fn clamp_token_count_f64(count: f64) -> Option<u64> {
    if !count.is_finite() || count < 0.0 {
        return None;
    }
    if count >= 18_446_744_073_709_551_616.0_f64 {
        Some(u64::MAX)
    } else {
        Some(count as u64)
    }
}

impl InputTokenUsage {
    /// Build input token usage when `total` includes cached counts.
    ///
    /// `no_cache` saturates to `0` if `cache_read + cache_write > total`, and
    /// stays `None` when `total` is absent.
    #[must_use]
    pub fn from_inclusive_total(
        total: Option<u64>,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
    ) -> Self {
        let no_cache = total.map(|t| {
            t.saturating_sub(cache_read.unwrap_or(0))
                .saturating_sub(cache_write.unwrap_or(0))
        });
        Self {
            total,
            no_cache,
            cache_read,
            cache_write,
        }
    }

    /// Build input token usage from mutually exclusive parts whose saturating
    /// sum forms `total`.
    #[must_use]
    pub fn from_parts(
        no_cache: Option<u64>,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
    ) -> Self {
        let total = if no_cache.is_some() || cache_read.is_some() || cache_write.is_some() {
            Some(
                no_cache
                    .unwrap_or(0)
                    .saturating_add(cache_read.unwrap_or(0))
                    .saturating_add(cache_write.unwrap_or(0)),
            )
        } else {
            None
        };
        Self {
            total,
            no_cache,
            cache_read,
            cache_write,
        }
    }
}

impl OutputTokenUsage {
    /// Build output token usage when `total` includes `reasoning`.
    ///
    /// `text` saturates to `0` if `reasoning > total`, and stays `None` when
    /// `total` is absent.
    #[must_use]
    pub fn from_inclusive_total(total: Option<u64>, reasoning: Option<u64>) -> Self {
        let text = total.map(|t| t.saturating_sub(reasoning.unwrap_or(0)));
        Self {
            total,
            text,
            reasoning,
        }
    }

    /// Build output token usage from mutually exclusive `text` and `reasoning`
    /// parts whose saturating sum forms `total`.
    #[must_use]
    pub fn from_parts(text: Option<u64>, reasoning: Option<u64>) -> Self {
        let total = if text.is_some() || reasoning.is_some() {
            Some(text.unwrap_or(0).saturating_add(reasoning.unwrap_or(0)))
        } else {
            None
        };
        Self {
            total,
            text,
            reasoning,
        }
    }
}

/// Reasoning effort level (aligned with V4 `reasoning` option).
///
/// Controls how much reasoning/thinking the model performs. Maps to
/// OpenAI `reasoning_effort` and Anthropic `thinking` config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
pub enum ReasoningEffort {
    /// Provider default — no explicit reasoning config sent.
    #[default]
    ProviderDefault,
    /// No reasoning.
    None,
    /// Minimal reasoning (maps to lowest supported level).
    Minimal,
    /// Low reasoning effort.
    Low,
    /// Medium reasoning effort.
    Medium,
    /// High reasoning effort.
    High,
    /// Extra-high reasoning effort (maps to max on some providers).
    Xhigh,
    /// Maximum reasoning effort.
    Max,
}

impl ReasoningEffort {
    /// Whether this is an explicit (custom) effort level rather than the
    /// "provider default" sentinel.
    ///
    /// Replaces the per-provider `is_custom_reasoning` helpers that were
    /// copy-pasted across openai/anthropic/xai convert modules (issue M10).
    #[must_use]
    pub fn is_custom(self) -> bool {
        !matches!(self, ReasoningEffort::ProviderDefault)
    }
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReasoningEffort::ProviderDefault => write!(f, "provider-default"),
            ReasoningEffort::None => write!(f, "none"),
            ReasoningEffort::Minimal => write!(f, "minimal"),
            ReasoningEffort::Low => write!(f, "low"),
            ReasoningEffort::Medium => write!(f, "medium"),
            ReasoningEffort::High => write!(f, "high"),
            ReasoningEffort::Xhigh => write!(f, "xhigh"),
            ReasoningEffort::Max => write!(f, "max"),
        }
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "provider-default" => Ok(ReasoningEffort::ProviderDefault),
            "none" => Ok(ReasoningEffort::None),
            "minimal" => Ok(ReasoningEffort::Minimal),
            "low" => Ok(ReasoningEffort::Low),
            "medium" => Ok(ReasoningEffort::Medium),
            "high" => Ok(ReasoningEffort::High),
            "xhigh" => Ok(ReasoningEffort::Xhigh),
            "max" => Ok(ReasoningEffort::Max),
            other => Err(format!("unknown reasoning effort: {other}")),
        }
    }
}

/// A warning issued by the provider (e.g. unsupported parameter).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Warning {
    /// A feature is not supported by this provider.
    Unsupported {
        feature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<String>,
    },
    /// A feature has compatibility issues.
    Compatibility {
        feature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<String>,
    },
    /// A deprecated setting was used.
    Deprecated { setting: String, message: String },
    /// Other warning.
    Other { message: String },
}

/// Metadata about the API response.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResponseMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<crate::timestamp::Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// Provider-specific metadata: namespace -> JSON object.
pub type ProviderMetadata = crate::shared::SharedProviderMetadata;

/// A `${string}.${string}` identifier, `<provider-id>.<name>`: the V4
/// provider tool `id` (`@ai-sdk/provider@4.0.21
/// src/language-model/v4/language-model-v4-provider-tool.ts:17`) and custom
/// content `kind` (`language-model-v4-custom-content.ts:13`,
/// `language-model-v4-prompt.ts:138`).
///
/// The TypeScript type admits any string with a `.`; a value without one
/// does not construct or deserialize.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(transparent)]
#[schemars(with = "String", extend("pattern" = "\\."))]
pub struct NamespacedKind(String);

impl NamespacedKind {
    /// Checks that `value` has the `${string}.${string}` shape.
    ///
    /// # Errors
    ///
    /// [`AiMuxError::invalid_argument`](crate::error::AiMuxError::invalid_argument)
    /// when `value` has no `.`.
    pub fn new(value: impl Into<String>) -> Result<Self, crate::error::AiMuxError> {
        let value = value.into();
        if value.contains('.') {
            Ok(Self(value))
        } else {
            Err(crate::error::AiMuxError::invalid_argument(format!(
                "expected a `<provider-id>.<name>` identifier, got {value:?}"
            )))
        }
    }

    /// The identifier text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NamespacedKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for NamespacedKind {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for NamespacedKind {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for NamespacedKind {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl From<NamespacedKind> for String {
    fn from(kind: NamespacedKind) -> Self {
        kind.0
    }
}

impl TryFrom<String> for NamespacedKind {
    type Error = crate::error::AiMuxError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for NamespacedKind {
    type Error = crate::error::AiMuxError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl std::str::FromStr for NamespacedKind {
    type Err = crate::error::AiMuxError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for NamespacedKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_token_count_f64_handles_bounds_and_non_finite() {
        assert_eq!(clamp_token_count_f64(-1.0), None);
        assert_eq!(clamp_token_count_f64(f64::NAN), None);
        assert_eq!(clamp_token_count_f64(f64::INFINITY), None);
        assert_eq!(clamp_token_count_f64(0.0), Some(0));
        assert_eq!(clamp_token_count_f64(12.9), Some(12));
        assert_eq!(clamp_token_count_f64(1e30), Some(u64::MAX));
    }

    #[test]
    fn input_from_inclusive_total_saturates_and_preserves_unknown() {
        let underflow = InputTokenUsage::from_inclusive_total(Some(10), Some(15), Some(5));
        assert_eq!(underflow.total, Some(10));
        assert_eq!(underflow.no_cache, Some(0));
        assert_eq!(underflow.cache_read, Some(15));
        assert_eq!(underflow.cache_write, Some(5));

        let unknown = InputTokenUsage::from_inclusive_total(None, Some(5), None);
        assert_eq!(unknown.total, None);
        assert_eq!(unknown.no_cache, None);
        assert_eq!(unknown.cache_read, Some(5));
    }

    #[test]
    fn input_from_parts_saturates_sum_and_preserves_all_none() {
        let saturated = InputTokenUsage::from_parts(Some(u64::MAX), Some(10), Some(20));
        assert_eq!(saturated.total, Some(u64::MAX));

        let empty = InputTokenUsage::from_parts(None, None, None);
        assert_eq!(empty.total, None);
    }

    #[test]
    fn output_constructors_saturate_and_preserve_unknown() {
        let underflow = OutputTokenUsage::from_inclusive_total(Some(9), Some(110));
        assert_eq!(underflow.total, Some(9));
        assert_eq!(underflow.text, Some(0));
        assert_eq!(underflow.reasoning, Some(110));

        let unknown = OutputTokenUsage::from_inclusive_total(None, Some(10));
        assert_eq!(unknown.total, None);
        assert_eq!(unknown.text, None);

        let parts = OutputTokenUsage::from_parts(Some(u64::MAX), Some(5));
        assert_eq!(parts.total, Some(u64::MAX));
        assert_eq!(OutputTokenUsage::from_parts(None, None).total, None);
    }
}
