//! `convert-huggingface-responses-usage.ts`.

use serde_json::Value;

use aimux_provider::types::Usage;

/// Convert a Hugging Face Responses usage object to the unified [`Usage`].
///
/// Mirrors the TS `convertHuggingFaceResponsesUsage`. `None` / null usage
/// produces an all-`None` `Usage` (matching the TS undefined-fields case).
pub(super) fn convert_usage(usage: Option<&Value>) -> Usage {
    let u = match usage {
        None | Some(Value::Null) => return Usage::default(),
        Some(u) => u,
    };

    let clamp_u32 = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    let input_tokens = u
        .get("input_tokens")
        .and_then(serde_json::Value::as_u64)
        .map_or(0, clamp_u32);
    let output_tokens = u
        .get("output_tokens")
        .and_then(serde_json::Value::as_u64)
        .map_or(0, clamp_u32);
    let cached_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(serde_json::Value::as_u64)
        .map_or(0, clamp_u32);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(serde_json::Value::as_u64)
        .map_or(0, clamp_u32);

    Usage {
        input_tokens: aimux_provider::types::InputTokenUsage {
            total: Some(input_tokens),
            no_cache: Some(input_tokens.saturating_sub(cached_tokens)),
            cache_read: Some(cached_tokens),
            cache_write: None,
        },
        output_tokens: aimux_provider::types::OutputTokenUsage {
            total: Some(output_tokens),
            text: Some(output_tokens.saturating_sub(reasoning_tokens)),
            reasoning: Some(reasoning_tokens),
        },
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: u.as_object().cloned(),
    }
}
