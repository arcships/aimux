//! DeepSeek usage (`convert-to-deepseek-usage.ts`).

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use serde_json::Value;

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

fn count(usage: &Value, pointer: &str) -> Option<u64> {
    usage.pointer(pointer).and_then(Value::as_u64)
}

/// The usage of a DeepSeek `usage` object; no object is null usage. The object
/// is kept as `raw`.
pub(crate) fn convert_deepseek_usage(usage: Option<&Value>) -> Usage {
    let Some(usage) = usage.filter(|usage| !usage.is_null()) else {
        return Usage::default();
    };
    let prompt_tokens = count(usage, "/prompt_tokens");
    let completion_tokens = count(usage, "/completion_tokens");
    let cache_read_tokens = count(usage, "/prompt_cache_hit_tokens");
    let reasoning_tokens = count(usage, "/completion_tokens_details/reasoning_tokens");

    // An unreported token count differs from an explicit zero (#478).
    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(prompt_tokens, cache_read_tokens, None),
        output_tokens: OutputTokenUsage::from_inclusive_total(completion_tokens, reasoning_tokens),
        raw: usage.as_object().cloned(),
    }
}
