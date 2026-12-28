//! Convert Bedrock usage to the core usage (convert-amazon-bedrock-usage.ts).

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

use super::api_types::BedrockUsage;

/// Convert Bedrock usage to the core `Usage` type.
///
/// Mirrors the TS `convertAmazonBedrockUsage(usage: AmazonBedrockUsage |
/// undefined | null)`: a `None`/null/undefined usage yields an all-`None`
/// `Usage` (the TS `undefined` fields). The original provider payload is
/// retained in `raw`; `outputTokens.text` mirrors the TS field.
#[must_use]
pub fn convert_usage(usage: Option<&BedrockUsage>) -> Usage {
    let Some(usage) = usage else {
        return Usage::default();
    };

    let input = usage.input_tokens.unwrap_or(0);
    let output = usage.output_tokens.unwrap_or(0);
    let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
    let cache_write = usage.cache_write_input_tokens.unwrap_or(0);

    Usage {
        input_tokens: InputTokenUsage::from_parts(Some(input), Some(cache_read), Some(cache_write)),
        output_tokens: OutputTokenUsage::from_inclusive_total(Some(output), None),
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: usage.raw.clone().or_else(|| {
            serde_json::to_value(usage)
                .ok()
                .and_then(|value| value.as_object().cloned())
        }),
    }
}
