//! The token usage of a chat response (`convert-openai-compatible-chat-usage.ts`).

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};
use serde_json::Value;

use super::api_types::UsageResponse;

/// Core usage from a parsed OpenAI-shaped `usage` object.
///
/// `raw` is the provider's original object, kept verbatim in `Usage.raw`.
/// Cache reads and writes come from `prompt_tokens_details`, as in the
/// upstream converter.
pub(crate) fn convert_usage(usage: &UsageResponse, raw: Option<&Value>) -> Usage {
    let prompt_tokens = usage.prompt_tokens;
    let completion_tokens = usage.completion_tokens;

    let cached = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cached_tokens);
    let cache_write = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cache_write_tokens);

    // A count the provider did not report stays unknown; a reported zero is
    // reported as zero. Saturating: some servers report more cached, cache
    // write or reasoning tokens than prompt or completion tokens.
    let no_cache = prompt_tokens.map(|total| {
        total
            .saturating_sub(cached.unwrap_or(0))
            .saturating_sub(cache_write.unwrap_or(0))
    });
    let reasoning_tokens = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens);

    Usage {
        input_tokens: InputTokenUsage {
            total: prompt_tokens,
            no_cache,
            cache_read: cached,
            cache_write,
        },
        output_tokens: OutputTokenUsage {
            total: completion_tokens,
            text: completion_tokens
                .map(|total| total.saturating_sub(reasoning_tokens.unwrap_or(0))),
            reasoning: reasoning_tokens,
        },
        raw: raw.and_then(Value::as_object).cloned(),
    }
}

/// Usage from a raw `usage` value.
pub(crate) fn usage_from_raw(raw: Option<&Value>) -> Usage {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Usage::default();
    };
    match serde_json::from_value::<UsageResponse>(raw.clone()) {
        Ok(parsed) => convert_usage(&parsed, Some(raw)),
        Err(_) => Usage {
            raw: raw.as_object().cloned(),
            ..Usage::default()
        },
    }
}
