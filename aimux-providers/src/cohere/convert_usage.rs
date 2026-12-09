//! `convert-cohere-usage.ts`: the `CohereUsage` shape and `convertCohereUsage`.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

use aimux_provider::types::Usage;

/// One `Usage` document: `tokens` are the token counts, `billed_units` a
/// different measure kept in `raw` only, and `cached_tokens` the cached share
/// of the input tokens. Every field is optional in Cohere's spec.
#[derive(Debug)]
pub struct UsageResponse {
    pub tokens: Option<TokenPair>,
    pub cached_tokens: Option<f64>,
    pub raw: Value,
}

impl<'de> Deserialize<'de> for UsageResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `tokens` and its counts are nullish upstream; `billed_units` is
        // accepted but never used as a token count.
        let raw = Value::deserialize(deserializer)?;
        #[derive(Deserialize)]
        struct Validated {
            /// Accepted and validated, but never used as a token count.
            #[serde(default)]
            #[allow(dead_code, reason = "validated only; kept in raw")]
            billed_units: Option<TokenPair>,
            #[serde(default)]
            tokens: Option<TokenPair>,
            #[serde(default)]
            cached_tokens: Option<f64>,
        }
        let validated: Validated =
            serde_json::from_value(raw.clone()).map_err(serde::de::Error::custom)?;
        Ok(Self {
            tokens: validated.tokens,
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
}

/// Convert Cohere `tokens` usage into the core `Usage` type.
///
/// Mirrors the TS `convertCohereUsage`:
/// - only `tokens` is a token count; `billed_units` is a different measure and
///   stays in `raw`
/// - `input.total = tokens.input_tokens`, `input.cache_read = cached_tokens`,
///   `input.no_cache = total - cache_read`
/// - `output.total = output.text = tokens.output_tokens`
/// - an absent count stays `None` rather than falling back to `billed_units`
pub(super) fn convert_usage(usage: &UsageResponse) -> Usage {
    let input = usage.tokens.as_ref().and_then(|tokens| tokens.input_tokens);
    let output = usage
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.output_tokens);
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
            text: output,
            ..Default::default()
        },
        // RFC-0015 P0-3: keep the raw provider usage payload.
        raw: usage.raw.as_object().cloned(),
    }
}
