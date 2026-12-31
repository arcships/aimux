//! `convert-google-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

/// Convert a `GoogleUsageMetadata` into the core `Usage` type.
///
/// Mirrors `convertGoogleUsage`:
/// - `input.total = promptTokenCount + toolUsePromptTokenCount`
/// - `input.noCache = input.total - cachedContentTokenCount`
/// - `input.cacheRead = cachedContentTokenCount`
/// - `output.total = candidatesTokenCount + thoughtsTokenCount`
#[must_use]
pub fn convert_usage(usage: &super::api_types::GoogleUsageMetadata) -> Usage {
    let prompt = usage
        .prompt_token_count
        .unwrap_or(0)
        .saturating_add(usage.tool_use_prompt_token_count.unwrap_or(0));
    let candidates = usage.candidates_token_count.unwrap_or(0);
    let cached = usage.cached_content_token_count.unwrap_or(0);
    let thoughts = usage.thoughts_token_count.unwrap_or(0);

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(Some(prompt), Some(cached), None),
        output_tokens: OutputTokenUsage::from_parts(Some(candidates), Some(thoughts)),
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: serde_json::to_value(usage)
            .ok()
            .and_then(|value| value.as_object().cloned()),
    }
}
