//! Call-layer token usage types and helpers (`ai/src/types/usage.ts`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use aimux_provider::types::Usage;

/// Token usage of a generation step or a whole call: the AI SDK's
/// `LanguageModelUsage` (ai@7.0.127 `types/usage.ts:10-68`).
///
/// The user-facing counterpart of the provider-level [`Usage`]: flat totals
/// plus detail objects, converted with [`as_language_model_usage`] and summed
/// across steps with [`add_language_model_usage`]. Unknown counts stay `None`,
/// never zero, and are absent from the JSON, as `JSON.stringify` drops an
/// `undefined` count; the detail objects are always present.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LanguageModelUsage {
    /// Total input (prompt) tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    /// Breakdown of the input tokens.
    #[serde(default)]
    pub input_token_details: InputTokenDetails,
    /// Total output (completion) tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    /// Breakdown of the output tokens.
    #[serde(default)]
    pub output_token_details: OutputTokenDetails,
    /// Input plus output tokens, when either is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u32>,
    /// The provider's raw usage object, passed through unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Map<String, Value>>,
}

/// `LanguageModelUsage.inputTokenDetails`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InputTokenDetails {
    /// Input tokens that were not read from or written to a cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_cache_tokens: Option<u32>,
    /// Input tokens read from a cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u32>,
    /// Input tokens written to a cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u32>,
}

/// `LanguageModelUsage.outputTokenDetails`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutputTokenDetails {
    /// Output tokens of text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_tokens: Option<u32>,
    /// Output tokens spent on reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
}

/// The AI SDK's `addTokenCounts` (`types/usage.ts:157-164`): `None` only when
/// both counts are unknown.
fn add_token_counts(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    }
}

/// Convert provider usage to [`LanguageModelUsage`], as the AI SDK's
/// `asLanguageModelUsage` (`types/usage.ts:81-102`): totals and details are
/// copied, `total_tokens` is input plus output, `raw` passes through.
#[must_use]
pub fn as_language_model_usage(usage: &Usage) -> LanguageModelUsage {
    LanguageModelUsage {
        input_tokens: usage.input_tokens.total,
        input_token_details: InputTokenDetails {
            no_cache_tokens: usage.input_tokens.no_cache,
            cache_read_tokens: usage.input_tokens.cache_read,
            cache_write_tokens: usage.input_tokens.cache_write,
        },
        output_tokens: usage.output_tokens.total,
        output_token_details: OutputTokenDetails {
            text_tokens: usage.output_tokens.text,
            reasoning_tokens: usage.output_tokens.reasoning,
        },
        total_tokens: add_token_counts(usage.input_tokens.total, usage.output_tokens.total),
        raw: usage.raw.clone(),
    }
}

/// Sum two usages, as the AI SDK's `addLanguageModelUsage`
/// (`types/usage.ts`). Preserves `raw` when one operand is null/empty
/// (single-step total), and drops `raw` when both operands carry usage.
#[must_use]
pub fn add_language_model_usage(
    usage1: &LanguageModelUsage,
    usage2: &LanguageModelUsage,
) -> LanguageModelUsage {
    let raw = if is_null_language_model_usage(usage1) {
        usage2.raw.clone()
    } else if is_null_language_model_usage(usage2) {
        usage1.raw.clone()
    } else {
        None
    };

    LanguageModelUsage {
        input_tokens: add_token_counts(usage1.input_tokens, usage2.input_tokens),
        input_token_details: InputTokenDetails {
            no_cache_tokens: add_token_counts(
                usage1.input_token_details.no_cache_tokens,
                usage2.input_token_details.no_cache_tokens,
            ),
            cache_read_tokens: add_token_counts(
                usage1.input_token_details.cache_read_tokens,
                usage2.input_token_details.cache_read_tokens,
            ),
            cache_write_tokens: add_token_counts(
                usage1.input_token_details.cache_write_tokens,
                usage2.input_token_details.cache_write_tokens,
            ),
        },
        output_tokens: add_token_counts(usage1.output_tokens, usage2.output_tokens),
        output_token_details: OutputTokenDetails {
            text_tokens: add_token_counts(
                usage1.output_token_details.text_tokens,
                usage2.output_token_details.text_tokens,
            ),
            reasoning_tokens: add_token_counts(
                usage1.output_token_details.reasoning_tokens,
                usage2.output_token_details.reasoning_tokens,
            ),
        },
        total_tokens: add_token_counts(usage1.total_tokens, usage2.total_tokens),
        raw,
    }
}

fn is_null_language_model_usage(usage: &LanguageModelUsage) -> bool {
    usage.input_tokens.is_none()
        && usage.input_token_details.no_cache_tokens.is_none()
        && usage.input_token_details.cache_read_tokens.is_none()
        && usage.input_token_details.cache_write_tokens.is_none()
        && usage.output_tokens.is_none()
        && usage.output_token_details.text_tokens.is_none()
        && usage.output_token_details.reasoning_tokens.is_none()
        && usage.total_tokens.is_none()
        && usage.raw.is_none()
}
