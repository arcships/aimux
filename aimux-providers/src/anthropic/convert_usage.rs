//! Conversion from Anthropic usage objects to the unified `LanguageModelV4Usage`
//! shape.
//!
//! Faithful Rust port of the TypeScript `convertAnthropicUsage` in
//! `packages/anthropic/src/convert-anthropic-usage.ts`.

#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use serde::Deserialize;
use serde_json::{Value, json};

use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

use crate::anthropic::api::AnthropicUsage;

/// A single iteration entry inside an `AnthropicUsage` object.
#[derive(Debug, Deserialize)]
pub struct AnthropicUsageIteration {
    #[serde(rename = "type")]
    pub itype: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    /// Provider cache-write breakdown (`cache_creation`), kept verbatim so a
    /// malformed optional breakdown does not reject the response.
    #[serde(default)]
    pub cache_creation: Option<Value>,
}

/// Map one wire iteration to the camelCase `providerMetadata` shape, mirroring
/// `mapAnthropicUsageIteration` in `map-anthropic-usage-iteration.ts`.
#[must_use]
pub(crate) fn map_anthropic_usage_iteration(iteration: &AnthropicUsageIteration) -> Value {
    let mut mapped = json!({
        "type": iteration.itype.as_str(),
        "inputTokens": iteration.input_tokens,
        "outputTokens": iteration.output_tokens,
    });
    if let Some(model) = iteration.model.as_deref() {
        mapped["model"] = json!(model);
    }
    for (tokens, key) in [
        (
            iteration.cache_creation_input_tokens,
            "cacheCreationInputTokens",
        ),
        (iteration.cache_read_input_tokens, "cacheReadInputTokens"),
    ] {
        if let Some(tokens) = tokens.filter(|tokens| *tokens != 0) {
            mapped[key] = json!(tokens);
        }
    }
    if let Some(cache_creation) = iteration
        .cache_creation
        .as_ref()
        .and_then(map_cache_creation)
    {
        mapped["cacheCreation"] = cache_creation;
    }
    mapped
}

fn map_cache_creation(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let tokens_5m = optional_token_count(object.get("ephemeral_5m_input_tokens"))?;
    let tokens_1h = optional_token_count(object.get("ephemeral_1h_input_tokens"))?;
    if tokens_5m.unwrap_or(0) == 0 && tokens_1h.unwrap_or(0) == 0 {
        return None;
    }
    let mut mapped = serde_json::Map::new();
    if let Some(tokens) = tokens_5m {
        mapped.insert("ephemeral5mInputTokens".to_string(), json!(tokens));
    }
    if let Some(tokens) = tokens_1h {
        mapped.insert("ephemeral1hInputTokens".to_string(), json!(tokens));
    }
    Some(Value::Object(mapped))
}

/// `null`/absent -> `Some(None)`; a safe integer >= 0 -> `Some(Some(n))`;
/// anything else (negative, fractional, wrong type) -> `None`.
fn optional_token_count(value: Option<&Value>) -> Option<Option<u64>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(value) => value
            .as_u64()
            .filter(|tokens| *tokens <= (1u64 << 53) - 1)
            .map(Some),
    }
}

#[derive(Debug, Deserialize)]
pub struct AnthropicOutputTokensDetails {
    #[serde(default)]
    pub thinking_tokens: Option<u64>,
}

/// Typed view over the Anthropic usage JSON. Every field is optional or
/// defaulted because the API may omit or null-out any of them.
#[derive(Debug, Default, Deserialize)]
pub struct AnthropicUsageInput {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub output_tokens_details: Option<AnthropicOutputTokensDetails>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    pub iterations: Option<Vec<AnthropicUsageIteration>>,
}

/// Input-side token breakdown (mirrors `inputTokens` of `LanguageModelV4Usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicInputTokens {
    pub total: u64,
    pub no_cache: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Output-side token breakdown (mirrors `outputTokens` of `LanguageModelV4Usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicOutputTokens {
    pub total: u64,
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
    let u: AnthropicUsageInput = serde_json::from_value(usage.clone()).unwrap_or_default();

    let cache_creation = u.cache_creation_input_tokens.unwrap_or(0);
    let cache_read = u.cache_read_input_tokens.unwrap_or(0);
    let reasoning = u
        .output_tokens_details
        .as_ref()
        .and_then(|d| d.thinking_tokens);

    // When iterations is present (compaction or advisor), sum across executor
    // iterations to get the true executor totals. Advisor (`advisor_message`)
    // iterations are filtered out. A turn served by a server-side fallback is
    // the exception: the top-level totals already reflect the fallback answer.
    let served_by_fallback = u
        .iterations
        .as_ref()
        .map(|iters| iters.iter().any(|i| i.itype == "fallback_message"))
        .unwrap_or(false);

    let (input_tokens, output_tokens) = match &u.iterations {
        Some(iters) if !iters.is_empty() && !served_by_fallback => {
            let exec: Vec<&AnthropicUsageIteration> = iters
                .iter()
                .filter(|i| i.itype == "compaction" || i.itype == "message")
                .collect();
            if !exec.is_empty() {
                (
                    exec.iter()
                        .map(|i| i.input_tokens)
                        .fold(0u64, u64::saturating_add),
                    exec.iter()
                        .map(|i| i.output_tokens)
                        .fold(0u64, u64::saturating_add),
                )
            } else {
                (u.input_tokens, u.output_tokens)
            }
        }
        _ => (u.input_tokens, u.output_tokens),
    };

    let total_input = input_tokens
        .saturating_add(cache_creation)
        .saturating_add(cache_read);
    let text = reasoning.map(|r| output_tokens.saturating_sub(r));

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
                input_tokens: InputTokenUsage::from_parts(
                    Some(r.input_tokens.no_cache),
                    Some(r.input_tokens.cache_read),
                    Some(r.input_tokens.cache_write),
                ),
                output_tokens: OutputTokenUsage {
                    total: Some(r.output_tokens.total),
                    text: r.output_tokens.text,
                    reasoning: r.output_tokens.reasoning,
                },
                raw: r.raw.as_object().cloned(),
            }
        }
        Err(_) => Usage::default(),
    }
}
