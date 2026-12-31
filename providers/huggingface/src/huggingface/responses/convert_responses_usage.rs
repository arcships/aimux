//! `convert-huggingface-responses-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use serde_json::Value;

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

/// Convert a Hugging Face Responses usage object to the unified [`Usage`].
///
/// Mirrors the TS `convertHuggingFaceResponsesUsage`. `None` / null usage
/// produces an all-`None` `Usage` (matching the TS undefined-fields case).
pub(super) fn convert_usage(usage: Option<&Value>) -> Usage {
    let u = match usage {
        None | Some(Value::Null) => return Usage::default(),
        Some(u) => u,
    };

    let input_tokens = u
        .get("input_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("output_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(
            Some(input_tokens),
            Some(cached_tokens),
            None,
        ),
        output_tokens: OutputTokenUsage::from_inclusive_total(
            Some(output_tokens),
            Some(reasoning_tokens),
        ),
        // RFC-0015 [P0-3](../../../../../docs/internal/cache-tracing/rounds/round-4-p0-integration-binding.md#p0-3-usageraw-填充13-处构造点)
        raw: u.as_object().cloned(),
    }
}
