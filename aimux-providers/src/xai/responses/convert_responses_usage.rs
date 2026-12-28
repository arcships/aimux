//! `convert-xai-responses-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

use super::responses_api::XaiResponsesUsage;

#[must_use]
pub fn convert_xai_responses_usage(usage: &XaiResponsesUsage) -> Usage {
    let cache_read = usage
        .input_tokens_details
        .as_ref()
        .and_then(|d| d.cached_tokens)
        .unwrap_or(0);
    let reasoning = usage
        .output_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens)
        .unwrap_or(0);

    let input_tokens = if cache_read <= usage.input_tokens {
        InputTokenUsage::from_inclusive_total(Some(usage.input_tokens), Some(cache_read), None)
    } else {
        InputTokenUsage::from_parts(Some(usage.input_tokens), Some(cache_read), None)
    };

    Usage {
        input_tokens,
        output_tokens: OutputTokenUsage::from_inclusive_total(
            Some(usage.output_tokens),
            Some(reasoning),
        ),
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: serde_json::to_value(usage)
            .ok()
            .and_then(|value| value.as_object().cloned()),
    }
}
