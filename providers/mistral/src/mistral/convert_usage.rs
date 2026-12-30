//! `convert-mistral-usage.ts`: `mistralUsageSchema` (the `UsageResponse`
//! deserializer) and `convertMistralUsage`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use serde::Deserialize;
use serde_json::Value;

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

#[derive(Debug)]
pub struct UsageResponse {
    pub fields: UsageFields,
    pub raw: Value,
}

impl<'de> Deserialize<'de> for UsageResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(deserializer)?;
        let fields = serde_json::from_value(raw.clone()).map_err(serde::de::Error::custom)?;
        Ok(Self { fields, raw })
    }
}

#[derive(Debug, Deserialize)]
pub struct UsageFields {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(rename = "total_tokens")]
    _total_tokens: u64,
    #[serde(rename = "prompt_audio_seconds")]
    _prompt_audio_seconds: Option<f64>,
    #[serde(rename = "request_count")]
    _request_count: Option<f64>,
    #[serde(rename = "service_tier")]
    _service_tier: Option<String>,
    pub num_cached_tokens: Option<u64>,
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    pub prompt_token_details: Option<PromptTokensDetails>,
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

#[derive(Debug, Deserialize)]
pub struct PromptTokensDetails {
    pub cached_tokens: Option<u64>,
    #[serde(rename = "audio_tokens")]
    _audio_tokens: Option<f64>,
    #[serde(rename = "messages")]
    _messages: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
pub struct CompletionTokensDetails {
    pub reasoning_tokens: Option<f64>,
}

/// Convert a Mistral `UsageResponse` into the core `Usage` type.
///
/// Mirrors the TS `convertMistralUsage`:
/// - `input.total = prompt_tokens`
/// - `input.noCache = prompt_tokens - cache_read_tokens`
/// - `input.cacheRead = cache_read_tokens` (or undefined when 0)
/// - `output.total = completion_tokens`
/// - `output.text = completion_tokens - reasoning_tokens`, clamped at 0
/// - `output.reasoning = completion_tokens_details.reasoning_tokens`
pub(super) fn convert_usage(usage: &UsageResponse) -> Usage {
    let raw = usage.raw.clone();
    let usage = &usage.fields;
    let prompt_tokens = usage.prompt_tokens;
    let completion_tokens = usage.completion_tokens;

    let cache_read = usage
        .num_cached_tokens
        .or_else(|| {
            usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
        })
        .or_else(|| {
            usage
                .prompt_token_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
        })
        .unwrap_or(0);

    let reasoning_tokens = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|details| details.reasoning_tokens)
        .map(|tokens| {
            if !tokens.is_finite() || tokens <= 0.0 {
                0
            } else {
                format!("{:.0}", tokens.trunc())
                    .parse::<u64>()
                    .unwrap_or(u64::MAX)
            }
        });

    Usage {
        input_tokens: InputTokenUsage::from_inclusive_total(
            Some(prompt_tokens),
            (cache_read > 0).then_some(cache_read),
            None,
        ),
        output_tokens: OutputTokenUsage::from_inclusive_total(
            Some(completion_tokens),
            reasoning_tokens,
        ),
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: raw.as_object().cloned(),
    }
}
