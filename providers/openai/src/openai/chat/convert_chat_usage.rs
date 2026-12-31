//! Convert Chat Completions usage to the core usage (convert-openai-chat-usage.ts).

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};
use serde_json::Value;

use crate::openai::chat::chat_api::UsageResponse;

/// Convert an OpenAI `UsageResponse` into the core `Usage` type.
///
/// Mirrors the TS `convertOpenAIChatUsage`:
/// - `input.total = prompt_tokens`
/// - `input.noCache = prompt_tokens - cached_tokens - cache_write_tokens`
/// - `input.cacheRead = cached_tokens`
/// - `input.cacheWrite = cache_write_tokens`
///
/// `usage_raw` is the provider's original `usage` JSON object, preserved
/// verbatim in `Usage.raw` (M10, RFC-0016). Vendor-specific fields not part
/// of `UsageResponse` (e.g. prompt-cache hit counters) survive only
/// through this raw value.
pub(crate) fn convert_usage(usage: &UsageResponse, usage_raw: Option<&Value>) -> Usage {
    // #478: a count the provider did not report stays unknown (the AI SDK
    // fills 0); a reported zero stays zero.
    let prompt_tokens = usage.prompt_tokens;
    let completion_tokens = usage.completion_tokens;

    // Cache-read tokens: only the nested `prompt_tokens_details.cached_tokens`
    // (upstream convert-openai-chat-usage.ts:28). A top-level `cached_tokens`
    // (Moonshot's wire format) stays in `usage.raw`; Moonshot is an
    // OpenAI-compatible preset with its own usage converter.
    let cached = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cached_tokens);

    let cache_write = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cache_write_tokens);

    // Reasoning tokens from completion_tokens_details.
    let reasoning_tokens = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens);

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(prompt_tokens, cached, cache_write),
        output_tokens: OutputTokenUsage::from_inclusive_total(completion_tokens, reasoning_tokens),
        // M10 (RFC-0016): keep the provider's original usage JSON verbatim —
        // vendor-specific fields (e.g. a top-level `cached_tokens`, prompt-cache
        // `prompt_cache_hit_tokens`) are otherwise lost for audit/billing.
        raw: usage_raw.and_then(|value| value.as_object().cloned()),
    }
}
