//! Conversion from Anthropic usage objects to the unified `LanguageModelV4Usage`
//! shape.
//!
//! Faithful Rust port of the TypeScript `convertAnthropicUsage` in
//! `packages/anthropic/src/convert-anthropic-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use serde_json::Value;

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

use crate::anthropic::api::AnthropicUsage;

/// A single iteration entry inside an `AnthropicUsage` object.
///
/// Each token count remains `Option<u64>` so missing or malformed iteration
/// fields are distinguished from genuine `0` counts and never overwrite valid
/// top-level usage with a false zero.
#[derive(Debug, Default)]
pub struct AnthropicUsageIteration {
    pub itype: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl AnthropicUsageIteration {
    /// Read an iteration leniently from the raw wire object. Missing or
    /// malformed token fields remain `None` rather than synthesizing `0`.
    fn from_value(value: &Value) -> Self {
        let token = |key: &str| value.get(key).and_then(token_count);
        Self {
            itype: value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            input_tokens: token("input_tokens"),
            output_tokens: token("output_tokens"),
        }
    }
}

#[derive(Debug)]
pub struct AnthropicOutputTokensDetails {
    pub thinking_tokens: Option<u64>,
}

/// Typed view over the Anthropic usage JSON. Every field is optional so
/// missing/malformed values remain distinguishable from genuine `0` counts.
#[derive(Debug, Default)]
pub struct AnthropicUsageInput {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub output_tokens_details: Option<AnthropicOutputTokensDetails>,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub iterations: Option<Vec<AnthropicUsageIteration>>,
}

impl AnthropicUsageInput {
    /// Parse the usage object field by field so one malformed field (for
    /// example a non-integer token count or a malformed iteration) never
    /// discards the other totals.
    fn from_value(usage: &Value) -> Self {
        let token = |key: &str| usage.get(key).and_then(token_count);
        Self {
            input_tokens: token("input_tokens"),
            output_tokens: token("output_tokens"),
            output_tokens_details: usage
                .get("output_tokens_details")
                .and_then(Value::as_object)
                .map(|details| AnthropicOutputTokensDetails {
                    thinking_tokens: details.get("thinking_tokens").and_then(token_count),
                }),
            cache_creation_input_tokens: token("cache_creation_input_tokens"),
            cache_read_input_tokens: token("cache_read_input_tokens"),
            iterations: usage
                .get("iterations")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(AnthropicUsageIteration::from_value)
                        .collect()
                }),
        }
    }
}

/// A non-negative token count: an unsigned integer, or an integral JSON float
/// (JS numbers such as `10.0` are valid counts). Negative, fractional and
/// non-numeric values yield `None`.
fn token_count(value: &Value) -> Option<u64> {
    if let Some(tokens) = value.as_u64() {
        return Some(tokens);
    }
    let tokens = value.as_f64()?;
    if !tokens.is_finite() || tokens.fract() != 0.0 || tokens < 0.0 {
        return None;
    }
    if tokens == 0.0 {
        return Some(0);
    }
    format!("{tokens:.0}").parse::<u64>().ok()
}

/// Input-side token breakdown (mirrors `inputTokens` of `LanguageModelV4Usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicInputTokens {
    pub total: Option<u64>,
    pub no_cache: Option<u64>,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Output-side token breakdown (mirrors `outputTokens` of `LanguageModelV4Usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicOutputTokens {
    pub total: Option<u64>,
    pub text: Option<u64>,
    pub reasoning: Option<u64>,
}

/// Result of [`convert_anthropic_usage`]. Mirrors the TS `LanguageModelV4Usage`.
#[derive(Debug, Clone)]
pub struct AnthropicUsageResult {
    pub input_tokens: AnthropicInputTokens,
    pub output_tokens: AnthropicOutputTokens,
    /// `rawUsage ?? usage` — the raw usage object, as returned by the provider.
    pub raw: Value,
}

/// Convert an Anthropic usage object into the unified usage shape.
///
/// `raw_usage` corresponds to the TS `rawUsage` argument; when `None`, the
/// `usage` object itself is used as `raw`.
#[must_use]
pub fn convert_anthropic_usage(usage: &Value, raw_usage: Option<&Value>) -> AnthropicUsageResult {
    let u = AnthropicUsageInput::from_value(usage);

    let cache_creation = u.cache_creation_input_tokens.unwrap_or(0);
    let cache_read = u.cache_read_input_tokens.unwrap_or(0);
    let reasoning = u
        .output_tokens_details
        .as_ref()
        .and_then(|d| d.thinking_tokens);

    // When iterations is present (compaction or advisor), sum across executor
    // iterations per field when every executor iteration reports a valid count
    // for that field. Advisor (`advisor_message`) iterations are filtered out.
    // A turn served by a server-side fallback is the exception: the top-level
    // totals already reflect the fallback answer. If an executor field sum is
    // untrustworthy (any executor iteration has a missing/malformed count for
    // that field), preserve the valid top-level count or represent unknown
    // (`None`) rather than substituting a false zero.
    let served_by_fallback = u
        .iterations
        .as_ref()
        .is_some_and(|iters| iters.iter().any(|i| i.itype == "fallback_message"));

    let exec_totals = match &u.iterations {
        Some(iters) if !iters.is_empty() && !served_by_fallback => {
            let exec: Vec<&AnthropicUsageIteration> = iters
                .iter()
                .filter(|i| i.itype == "compaction" || i.itype == "message")
                .collect();
            (!exec.is_empty()).then(|| {
                (
                    exec.iter()
                        .map(|i| i.input_tokens)
                        .try_fold(0u64, |acc, v| v.map(|n| acc.saturating_add(n))),
                    exec.iter()
                        .map(|i| i.output_tokens)
                        .try_fold(0u64, |acc, v| v.map(|n| acc.saturating_add(n))),
                )
            })
        }
        _ => None,
    };

    let input_tokens = exec_totals.and_then(|(input, _)| input).or(u.input_tokens);
    let output_tokens = exec_totals
        .and_then(|(_, output)| output)
        .or(u.output_tokens);

    let total_input =
        input_tokens.map(|n| n.saturating_add(cache_creation).saturating_add(cache_read));
    let text = match (output_tokens, reasoning) {
        (Some(out), Some(r)) => Some(out.saturating_sub(r)),
        _ => None,
    };

    let raw = raw_usage.cloned().unwrap_or_else(|| usage.clone());

    AnthropicUsageResult {
        input_tokens: AnthropicInputTokens {
            total: total_input,
            no_cache: input_tokens,
            cache_read,
            cache_write: cache_creation,
        },
        output_tokens: AnthropicOutputTokens {
            total: output_tokens,
            text,
            reasoning,
        },
        raw,
    }
}

/// Convert a typed `AnthropicUsage` (response/`message_start`) into the
/// unified core `Usage`, filling cache fields and the raw payload.
///
/// Semantics (RFC-0015 P0-2): `input_tokens.total` = input + cache_read +
/// cache_creation (Anthropic's own `input_tokens` excludes cache). This is a
/// deliberate correction for consumers.
#[must_use]
pub fn usage_from_anthropic(usage: &AnthropicUsage) -> Usage {
    match serde_json::to_value(usage) {
        Ok(v) => {
            let r = convert_anthropic_usage(&v, None);
            Usage {
                input_tokens: InputTokenUsage {
                    total: r.input_tokens.total,
                    no_cache: r.input_tokens.no_cache,
                    cache_read: Some(r.input_tokens.cache_read),
                    cache_write: Some(r.input_tokens.cache_write),
                },
                output_tokens: OutputTokenUsage {
                    total: r.output_tokens.total,
                    text: r.output_tokens.text,
                    reasoning: r.output_tokens.reasoning,
                },
                raw: r.raw.as_object().cloned(),
            }
        }
        Err(_) => Usage::default(),
    }
}
