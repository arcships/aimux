//! Mirrors `convert-groq-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

use super::api_types::GroqUsage;

/// Convert Groq usage to the core `Usage`. A missing object is the null usage
/// (every count unknown).
pub(crate) fn convert_groq_usage(usage: Option<&GroqUsage>) -> Usage {
    let Some(usage) = usage else {
        return Usage::default();
    };

    // A count the provider did not report stays unknown; a reported zero is
    // reported as zero.
    let prompt_tokens = usage.prompt_tokens;
    let cache_read_tokens = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|details| details.cached_tokens);
    let completion_tokens = usage.completion_tokens;
    let reasoning_tokens = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|details| details.reasoning_tokens);

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(prompt_tokens, cache_read_tokens, None),
        output_tokens: OutputTokenUsage::from_inclusive_total(completion_tokens, reasoning_tokens),
        raw: Some(usage.raw.clone()),
    }
}
