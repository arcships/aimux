//! Tests ported from `@ai-sdk/anthropic` 4.0.127
//! `map-anthropic-usage-iteration.test.ts`.

use serde_json::{Value, json};

use crate::anthropic::map_anthropic_usage_iteration::map_anthropic_usage_iteration;
use crate::anthropic::message_metadata::result_provider_metadata;

fn map_iteration(iteration: Value) -> Value {
    map_anthropic_usage_iteration(&iteration)
}

fn advisor() -> Value {
    json!({
        "type": "advisor_message",
        "model": "claude-opus-4-8",
        "input_tokens": 100,
        "output_tokens": 10,
        "cache_creation_input_tokens": 20,
    })
}

mod map_anthropic_usage_iteration {
    use super::*;

    /// upstream: @ai-sdk/anthropic src/map-anthropic-usage-iteration.test.ts › mapAnthropicUsageIteration › maps a $fiveMinutes/$oneHour cache-write split
    #[test]
    fn should_map_a_13_7_cache_write_split() {
        for (five_minutes, one_hour) in [(13, 7), (0, 20)] {
            let mut iteration = advisor();
            iteration["cache_creation"] = json!({
                "ephemeral_5m_input_tokens": five_minutes,
                "ephemeral_1h_input_tokens": one_hour,
            });

            let mapped = map_iteration(iteration);

            assert_eq!(
                mapped,
                json!({
                    "type": "advisor_message",
                    "model": "claude-opus-4-8",
                    "inputTokens": 100,
                    "outputTokens": 10,
                    "cacheCreationInputTokens": 20,
                    "cacheCreation": {
                        "ephemeral5mInputTokens": five_minutes,
                        "ephemeral1hInputTokens": one_hour,
                    },
                })
            );
        }
    }

    /// upstream: @ai-sdk/anthropic src/map-anthropic-usage-iteration.test.ts › mapAnthropicUsageIteration › omits a $label breakdown
    #[test]
    fn should_omit_invalid_or_zero_cache_creation() {
        let missing = advisor();
        let null = {
            let mut iteration = advisor();
            iteration["cache_creation"] = Value::Null;
            iteration
        };
        let all_zero = {
            let mut iteration = advisor();
            iteration["cache_creation"] = json!({
                "ephemeral_5m_input_tokens": 0,
                "ephemeral_1h_input_tokens": 0,
            });
            iteration
        };
        let malformed = {
            let mut iteration = advisor();
            iteration["cache_creation"] = json!({ "ephemeral_1h_input_tokens": "20" });
            iteration
        };
        let negative = {
            let mut iteration = advisor();
            iteration["cache_creation"] = json!({ "ephemeral_1h_input_tokens": -1 });
            iteration
        };

        for iteration in [missing, null, all_zero, malformed, negative] {
            let mapped = map_iteration(iteration);
            assert_eq!(mapped["cacheCreationInputTokens"], json!(20));
            assert!(mapped.get("cacheCreation").is_none(), "{mapped}");
        }
    }

    // Upstream (@ai-sdk/anthropic): the source uses Number.isSafeInteger, so
    // integral JSON floats count as tokens. Local boundary test for that rule
    // across the cache-write fields.
    #[test]
    fn should_accept_integral_json_floats_as_safe_integers() {
        let mut iteration = advisor();
        iteration["cache_creation_input_tokens"] = json!(20.0);
        iteration["cache_read_input_tokens"] = json!(0.0);
        iteration["cache_creation"] = json!({
            "ephemeral_5m_input_tokens": 10.0,
            "ephemeral_1h_input_tokens": 0.0,
        });

        let mapped = map_iteration(iteration);

        assert_eq!(mapped["cacheCreationInputTokens"], json!(20));
        assert!(mapped.get("cacheReadInputTokens").is_none(), "{mapped}");
        assert_eq!(
            mapped["cacheCreation"],
            json!({ "ephemeral5mInputTokens": 10, "ephemeral1hInputTokens": 0 })
        );
    }

    /// `providerMetadata.anthropic.iterations` maps every iteration, preserving
    /// malformed entries instead of dropping them.
    #[test]
    fn should_preserve_each_iteration_in_provider_metadata() {
        let usage = json!({
            "input_tokens": 900,
            "output_tokens": 50,
            "iterations": [
                {
                    "type": "compaction",
                    "input_tokens": 600,
                    "output_tokens": 120,
                    "cache_creation_input_tokens": 400,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 400,
                        "ephemeral_1h_input_tokens": 0,
                    },
                },
                {
                    "type": "message",
                    "model": "claude-sonnet-5",
                    "input_tokens": 200,
                    "output_tokens": 80,
                    "cache_creation_input_tokens": 150,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 0,
                        "ephemeral_1h_input_tokens": 150,
                    },
                },
                {
                    "type": "message",
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "cache_creation_input_tokens": 0,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 0,
                        "ephemeral_1h_input_tokens": 0,
                    },
                },
            ],
        });

        let metadata = result_provider_metadata("anthropic", &usage, None, None, None, None, false);
        let metadata = serde_json::to_value(metadata).expect("metadata serializes");

        assert_eq!(
            metadata["anthropic"]["iterations"],
            json!([
                {
                    "type": "compaction",
                    "inputTokens": 600,
                    "outputTokens": 120,
                    "cacheCreationInputTokens": 400,
                    "cacheCreation": {
                        "ephemeral5mInputTokens": 400,
                        "ephemeral1hInputTokens": 0,
                    },
                },
                {
                    "type": "message",
                    "model": "claude-sonnet-5",
                    "inputTokens": 200,
                    "outputTokens": 80,
                    "cacheCreationInputTokens": 150,
                    "cacheCreation": {
                        "ephemeral5mInputTokens": 0,
                        "ephemeral1hInputTokens": 150,
                    },
                },
                {
                    "type": "message",
                    "inputTokens": 100,
                    "outputTokens": 40,
                },
            ])
        );
    }

    #[test]
    fn should_keep_malformed_iterations_in_provider_metadata() {
        let usage = json!({
            "iterations": [
                { "type": "message", "input_tokens": 1 },
                { "type": "message", "input_tokens": 1, "output_tokens": "bad" },
                { "input_tokens": 2, "output_tokens": 3 },
            ],
        });

        let metadata = result_provider_metadata("anthropic", &usage, None, None, None, None, false);
        let metadata = serde_json::to_value(metadata).expect("metadata serializes");

        assert_eq!(
            metadata["anthropic"]["iterations"],
            json!([
                { "type": "message", "inputTokens": 1, "outputTokens": null },
                { "type": "message", "inputTokens": 1, "outputTokens": "bad" },
                { "type": null, "inputTokens": 2, "outputTokens": 3 },
            ])
        );
    }
}
