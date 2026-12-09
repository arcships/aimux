use serde_json::Value;

use super::super::usage::{LanguageModelUsage, add_language_model_usage, as_language_model_usage};
use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

fn provider_usage() -> Usage {
    Usage {
        input_tokens: InputTokenUsage {
            total: Some(10),
            no_cache: Some(6),
            cache_read: Some(4),
            cache_write: None,
        },
        output_tokens: OutputTokenUsage {
            total: Some(5),
            text: Some(3),
            reasoning: Some(2),
        },
        raw: Some(serde_json::Map::from_iter([(
            "prompt_tokens".to_string(),
            Value::from(10),
        )])),
    }
}

/// `asLanguageModelUsage` (ai@7.0.127 `types/usage.ts:81-102`) copies the
/// totals and details, adds input and output into `totalTokens` and
/// passes `raw` through.
#[test]
fn provider_usage_converts_as_the_ai_sdk() {
    let usage = as_language_model_usage(&provider_usage());
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.input_token_details.no_cache_tokens, Some(6));
    assert_eq!(usage.input_token_details.cache_read_tokens, Some(4));
    assert_eq!(usage.input_token_details.cache_write_tokens, None);
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.output_token_details.text_tokens, Some(3));
    assert_eq!(usage.output_token_details.reasoning_tokens, Some(2));
    assert_eq!(usage.total_tokens, Some(15));
    assert_eq!(usage.raw, provider_usage().raw);

    // `addTokenCounts(undefined, 5)` is 5: one known side is a total.
    let output_only = as_language_model_usage(&Usage {
        output_tokens: OutputTokenUsage {
            total: Some(5),
            ..OutputTokenUsage::default()
        },
        ..Usage::default()
    });
    assert_eq!(output_only.total_tokens, Some(5));
    assert_eq!(output_only.input_tokens, None);
}

/// `addLanguageModelUsage` (`types/usage.ts`) sums each count,
/// keeps a count unknown only when both sides are (`addTokenCounts`),
/// preserves `raw` when one side is null/empty (single-step total), and
/// drops `raw` when summing two non-null usages. The JSON is the AI SDK's
/// `LanguageModelUsage` through `JSON.stringify`: camelCase counts and
/// detail objects, an unknown (`undefined`) count absent.
#[test]
fn usages_add_as_the_ai_sdk() {
    let step = as_language_model_usage(&provider_usage());
    let total = add_language_model_usage(&LanguageModelUsage::default(), &step);
    assert_eq!(total.input_tokens, Some(10));
    assert_eq!(total.input_token_details.cache_write_tokens, None);
    assert_eq!(total.total_tokens, Some(15));
    assert_eq!(total.raw, step.raw);

    let twice = add_language_model_usage(&total, &step);
    assert_eq!(twice.input_tokens, Some(20));
    assert_eq!(twice.output_token_details.reasoning_tokens, Some(4));
    assert_eq!(twice.total_tokens, Some(30));
    assert_eq!(twice.raw, None);

    assert_eq!(
        serde_json::to_value(&total).unwrap(),
        serde_json::json!({
            "inputTokens": 10,
            "inputTokenDetails": { "noCacheTokens": 6, "cacheReadTokens": 4 },
            "outputTokens": 5,
            "outputTokenDetails": { "textTokens": 3, "reasoningTokens": 2 },
            "totalTokens": 15,
            "raw": { "prompt_tokens": 10 },
        })
    );
    // An unknown usage keeps its detail objects, empty.
    assert_eq!(
        serde_json::to_value(LanguageModelUsage::default()).unwrap(),
        serde_json::json!({ "inputTokenDetails": {}, "outputTokenDetails": {} })
    );
}
