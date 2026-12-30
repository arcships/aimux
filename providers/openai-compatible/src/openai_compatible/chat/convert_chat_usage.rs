//! The token usage of a chat response (`convert-openai-compatible-chat-usage.ts`).

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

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

    let reasoning_tokens = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens);

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(prompt_tokens, cached, cache_write),
        output_tokens: OutputTokenUsage::from_inclusive_total(completion_tokens, reasoning_tokens),
        raw: raw.and_then(Value::as_object).cloned(),
    }
}

/// Usage from a raw `usage` value.
#[must_use]
pub fn usage_from_raw(raw: Option<&Value>) -> Usage {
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
