//! `convert-xai-responses-usage.ts`.

use super::responses_api::XaiResponsesUsage;

#[must_use]
pub fn convert_xai_responses_usage(usage: &XaiResponsesUsage) -> aimux_provider::types::Usage {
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

    let input_includes_cached = cache_read <= usage.input_tokens;
    let input_total = if input_includes_cached {
        usage.input_tokens
    } else {
        usage.input_tokens.saturating_add(cache_read)
    };
    let input_no_cache = if input_includes_cached {
        usage.input_tokens.saturating_sub(cache_read)
    } else {
        usage.input_tokens
    };
    let output_text = usage.output_tokens.saturating_sub(reasoning);

    aimux_provider::types::Usage {
        input_tokens: aimux_provider::types::InputTokenUsage {
            total: Some(clamp_u32(input_total)),
            no_cache: Some(clamp_u32(input_no_cache)),
            cache_read: Some(clamp_u32(cache_read)),
            cache_write: None,
        },
        output_tokens: aimux_provider::types::OutputTokenUsage {
            total: Some(clamp_u32(usage.output_tokens)),
            text: Some(clamp_u32(output_text)),
            reasoning: Some(clamp_u32(reasoning)),
        },
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: serde_json::to_value(usage)
            .ok()
            .and_then(|value| value.as_object().cloned()),
    }
}

fn clamp_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
