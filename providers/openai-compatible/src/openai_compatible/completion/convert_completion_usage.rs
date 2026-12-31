//! The token usage of a completion response
//! (`convert-openai-compatible-completion-usage.ts`).

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};
use serde_json::{Map, Value};

pub(crate) fn usage(raw: Option<Map<String, Value>>) -> Usage {
    let Some(raw) = raw else {
        return Usage::default();
    };
    let input = raw.get("prompt_tokens").and_then(Value::as_u64);
    let output = raw.get("completion_tokens").and_then(Value::as_u64);
    // Missing counts remain unknown and reported zeroes stay zero (#478).
    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(input, None, None),
        output_tokens: OutputTokenUsage::from_inclusive_total(output, None),
        raw: Some(raw),
    }
}
