//! `convert-cohere-usage.ts`: the `CohereUsage` shape and `convertCohereUsage`.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

use aimux_provider::types::Usage;

/// One `Usage` document: `tokens` are the token counts, `billed_units` a
/// different measure returned in `providerMetadata.cohere.billedUnits`, and
/// `cached_tokens` the cached share of the input tokens. Every field is
/// optional in Cohere's spec.
#[derive(Debug)]
pub struct UsageResponse {
    pub tokens: Option<TokenPair>,
    pub billed_units: Option<BilledUnits>,
    pub cached_tokens: Option<f64>,
    pub raw: Value,
}

impl<'de> Deserialize<'de> for UsageResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `tokens` and its counts are nullish upstream; `billed_units` is
        // validated but never used as a token count.
        let raw = Value::deserialize(deserializer)?;
        #[derive(Deserialize)]
        struct Validated {
            #[serde(default)]
            billed_units: Option<BilledUnits>,
            #[serde(default)]
            tokens: Option<TokenPair>,
            #[serde(default)]
            cached_tokens: Option<f64>,
        }
        let validated: Validated =
            serde_json::from_value(raw.clone()).map_err(serde::de::Error::custom)?;
        Ok(Self {
            tokens: validated.tokens,
            billed_units: validated.billed_units,
            cached_tokens: validated.cached_tokens,
            raw,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TokenPair {
    #[serde(default)]
    pub input_tokens: Option<u32>,
    #[serde(default)]
    pub output_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning_tokens: Option<u32>,
}

/// `usage.billed_units`: the units Cohere bills for the call.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BilledUnits {
    #[serde(default)]
    pub input_tokens: Option<u32>,
    #[serde(default)]
    pub output_tokens: Option<u32>,
    #[serde(default)]
    pub search_units: Option<u32>,
    #[serde(default)]
    pub classifications: Option<u32>,
}

/// Convert Cohere `tokens` usage into the core `Usage` type.
///
/// Mirrors the TS `convertCohereUsage`:
/// - only `tokens` is a token count; `billed_units` is a different measure
///   returned in `providerMetadata.cohere.billedUnits`
/// - `input.total = tokens.input_tokens`, `input.cache_read = cached_tokens`,
///   `input.no_cache = total - cache_read`
/// - `output.total = tokens.output_tokens`; when `reasoning_tokens` is
///   reported, it is `output.reasoning` and `output.text` is the rest
/// - an absent count stays `None` rather than falling back to `billed_units`
pub(super) fn convert_usage(usage: &UsageResponse) -> Usage {
    let input = usage.tokens.as_ref().and_then(|tokens| tokens.input_tokens);
    let output = usage
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.output_tokens);
    let reasoning = usage
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reasoning_tokens);
    let text = match (output, reasoning) {
        (Some(output), Some(reasoning)) => Some(output.saturating_sub(reasoning)),
        _ => output,
    };
    let cache_read = usage
        .cached_tokens
        .filter(|cached| *cached >= 0.0)
        .map(|cached| cached as u32);
    let no_cache = input.map(|input| match cache_read {
        Some(cache_read) => input.saturating_sub(cache_read),
        None => input,
    });
    Usage {
        input_tokens: aimux_provider::types::InputTokenUsage {
            total: input,
            no_cache,
            cache_read,
            cache_write: None,
        },
        output_tokens: aimux_provider::types::OutputTokenUsage {
            total: output,
            text,
            reasoning,
        },
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: usage.raw.as_object().cloned(),
    }
}
