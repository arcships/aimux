//! Conversion from one Anthropic usage iteration to the camelCase
//! `providerMetadata` iteration shape.
//!
//! Faithful Rust port of `mapAnthropicUsageIteration` in
//! `packages/anthropic/src/map-anthropic-usage-iteration.ts`.

use serde_json::{Value, json};

/// Map one wire iteration to the camelCase `providerMetadata` shape.
///
/// Operates on the raw wire value so missing or malformed fields are carried
/// through (or omitted) instead of dropping the iteration.
#[must_use]
pub(crate) fn map_anthropic_usage_iteration(iteration: &Value) -> Value {
    let field = |key: &str| iteration.get(key).cloned().unwrap_or(Value::Null);
    let mut mapped = json!({
        "type": field("type"),
        "inputTokens": field("input_tokens"),
        "outputTokens": field("output_tokens"),
    });
    if let Some(model) = iteration.get("model").filter(|value| !value.is_null()) {
        mapped["model"] = model.clone();
    }
    for (wire, key) in [
        ("cache_creation_input_tokens", "cacheCreationInputTokens"),
        ("cache_read_input_tokens", "cacheReadInputTokens"),
    ] {
        if let Some(tokens) = iteration
            .get(wire)
            .and_then(safe_token_count)
            .filter(|&tokens| tokens != 0)
        {
            mapped[key] = json!(tokens);
        }
    }
    if let Some(cache_creation) = iteration.get("cache_creation").and_then(map_cache_creation) {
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
        Some(value) => safe_token_count(value).map(Some),
    }
}

/// Match JS `Number.isSafeInteger(value) && value >= 0`, including JSON
/// numbers written with a zero fraction (e.g. `10.0`).
fn safe_token_count(value: &Value) -> Option<u64> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let number = value.as_number()?;
    if let Some(tokens) = number.as_u64() {
        return (tokens <= MAX_SAFE_INTEGER).then_some(tokens);
    }
    let tokens = number.as_f64()?;
    (tokens.is_finite()
        && tokens.fract() == 0.0
        && tokens >= 0.0
        && tokens <= MAX_SAFE_INTEGER as f64)
        .then_some(tokens as u64)
}
