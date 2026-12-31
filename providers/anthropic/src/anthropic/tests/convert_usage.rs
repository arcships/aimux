use serde_json::{Value, json};

use crate::anthropic::convert_usage::{
    AnthropicInputTokens, AnthropicOutputTokens, AnthropicUsageResult, convert_anthropic_usage,
};

/// `convertAnthropicUsage({ usage, rawUsage })`.
fn convert(usage: &Value, raw_usage: Option<&Value>) -> AnthropicUsageResult {
    convert_anthropic_usage(usage, raw_usage)
}

mod convert_anthropic_usage {
    use super::*;

    /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › should use usage as raw when rawUsage is not provided
    #[test]
    fn should_use_usage_as_raw_when_raw_usage_is_not_provided() {
        let usage = json!({
            "input_tokens": 10,
            "output_tokens": 20,
        });

        let result = convert(&usage, None);

        assert_eq!(result.raw, usage);
    }

    /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › should use rawUsage as raw when provided
    #[test]
    fn should_use_raw_usage_as_raw_when_provided() {
        let usage = json!({
            "input_tokens": 10,
            "output_tokens": 20,
        });
        let raw_usage = json!({
            "input_tokens": 10,
            "output_tokens": 20,
            "service_tier": "standard",
            "inference_geo": "not_available",
            "cache_creation": {
                "ephemeral_5m_input_tokens": 0,
                "ephemeral_1h_input_tokens": 0,
            },
        });

        let result = convert(&usage, Some(&raw_usage));

        assert_eq!(result.raw, raw_usage);
    }

    /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › should compute token totals correctly with cache tokens
    #[test]
    fn should_compute_token_totals_correctly_with_cache_tokens() {
        let result = convert(
            &json!({
                "input_tokens": 10,
                "output_tokens": 20,
                "cache_creation_input_tokens": 5,
                "cache_read_input_tokens": 3,
            }),
            None,
        );

        assert_eq!(
            result.input_tokens,
            AnthropicInputTokens {
                total: Some(18),
                no_cache: Some(10),
                cache_read: 3,
                cache_write: 5,
            }
        );
        assert_eq!(
            result.output_tokens,
            AnthropicOutputTokens {
                total: Some(20),
                text: None,
                reasoning: None,
            }
        );
    }

    /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › should handle null cache tokens
    #[test]
    fn should_handle_null_cache_tokens() {
        let usage = json!({
            "input_tokens": 100,
            "output_tokens": 50,
            "cache_creation_input_tokens": null,
            "cache_read_input_tokens": null,
        });

        let result = convert(&usage, None);

        assert_eq!(result.input_tokens.total, Some(100));
        assert_eq!(result.input_tokens.cache_read, 0);
        assert_eq!(result.input_tokens.cache_write, 0);
    }

    mod compaction_usage_with_iterations {
        use super::*;

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › compaction usage with iterations › should sum across all iterations when iterations array is present
        #[test]
        fn should_sum_across_all_iterations_when_iterations_array_is_present() {
            let usage = json!({
                "input_tokens": 45000,
                "output_tokens": 1234,
                "iterations": [
                    { "type": "compaction", "input_tokens": 180000, "output_tokens": 3500 },
                    { "type": "message", "input_tokens": 23000, "output_tokens": 1000 },
                ],
            });

            let result = convert(&usage, None);

            // Total should be sum of iterations, not top-level values
            assert_eq!(result.input_tokens.total, Some(203000)); // 180000 + 23000
            assert_eq!(result.input_tokens.no_cache, Some(203000));
            assert_eq!(result.output_tokens.total, Some(4500)); // 3500 + 1000
            assert_eq!(result.raw, usage);
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › compaction usage with iterations › should handle single iteration (message only, no compaction triggered)
        #[test]
        fn should_handle_single_iteration_message_only_no_compaction_triggered() {
            let usage = json!({
                "input_tokens": 5000,
                "output_tokens": 500,
                "iterations": [
                    { "type": "message", "input_tokens": 5000, "output_tokens": 500 },
                ],
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.total, Some(5000));
            assert_eq!(result.output_tokens.total, Some(500));
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › compaction usage with iterations › should handle multiple compaction iterations (long-running task)
        #[test]
        fn should_handle_multiple_compaction_iterations_long_running_task() {
            let usage = json!({
                "input_tokens": 10000,
                "output_tokens": 500,
                "iterations": [
                    { "type": "compaction", "input_tokens": 200000, "output_tokens": 4000 },
                    { "type": "message", "input_tokens": 50000, "output_tokens": 2000 },
                    { "type": "compaction", "input_tokens": 180000, "output_tokens": 3500 },
                    { "type": "message", "input_tokens": 30000, "output_tokens": 1500 },
                ],
            });

            let result = convert(&usage, None);

            // Total = 200000 + 50000 + 180000 + 30000 = 460000 input
            // Total = 4000 + 2000 + 3500 + 1500 = 11000 output
            assert_eq!(result.input_tokens.total, Some(460000));
            assert_eq!(result.output_tokens.total, Some(11000));
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › compaction usage with iterations › should combine iterations with cache tokens
        #[test]
        fn should_combine_iterations_with_cache_tokens() {
            let usage = json!({
                "input_tokens": 45000,
                "output_tokens": 1234,
                "cache_creation_input_tokens": 1000,
                "cache_read_input_tokens": 500,
                "iterations": [
                    { "type": "compaction", "input_tokens": 180000, "output_tokens": 3500 },
                    { "type": "message", "input_tokens": 23000, "output_tokens": 1000 },
                ],
            });

            let result = convert(&usage, None);

            // Total input = sum of iterations + cache tokens
            // noCache = sum of iterations only
            assert_eq!(result.input_tokens.no_cache, Some(203000)); // 180000 + 23000
            assert_eq!(result.input_tokens.cache_write, 1000);
            assert_eq!(result.input_tokens.cache_read, 500);
            assert_eq!(result.input_tokens.total, Some(204500)); // 203000 + 1000 + 500
            assert_eq!(result.output_tokens.total, Some(4500)); // 3500 + 1000
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › compaction usage with iterations › should use rawUsage as raw even when iterations are present
        #[test]
        fn should_use_raw_usage_as_raw_even_when_iterations_are_present() {
            let usage = json!({
                "input_tokens": 45000,
                "output_tokens": 1234,
                "iterations": [
                    { "type": "compaction", "input_tokens": 180000, "output_tokens": 3500 },
                    { "type": "message", "input_tokens": 23000, "output_tokens": 1000 },
                ],
            });
            let raw_usage = json!({
                "input_tokens": 45000,
                "output_tokens": 1234,
                "service_tier": "standard",
            });

            let result = convert(&usage, Some(&raw_usage));

            assert_eq!(result.raw, raw_usage);
            assert_eq!(result.input_tokens.total, Some(203000));
        }
    }

    mod edge_cases {
        use super::*;

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › edge cases › should use top-level values when iterations is null
        #[test]
        fn should_use_top_level_values_when_iterations_is_null() {
            let usage = json!({
                "input_tokens": 100,
                "output_tokens": 50,
                "iterations": null,
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.total, Some(100));
            assert_eq!(result.output_tokens.total, Some(50));
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › edge cases › should use top-level values when iterations is undefined
        #[test]
        fn should_use_top_level_values_when_iterations_is_undefined() {
            let usage = json!({
                "input_tokens": 100,
                "output_tokens": 50,
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.total, Some(100));
            assert_eq!(result.output_tokens.total, Some(50));
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › edge cases › should use top-level values when iterations array is empty
        #[test]
        fn should_use_top_level_values_when_iterations_array_is_empty() {
            let usage = json!({
                "input_tokens": 100,
                "output_tokens": 50,
                "iterations": [],
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.total, Some(100));
            assert_eq!(result.output_tokens.total, Some(50));
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › edge cases › should handle zero tokens in iterations
        #[test]
        fn should_handle_zero_tokens_in_iterations() {
            let usage = json!({
                "input_tokens": 100,
                "output_tokens": 50,
                "iterations": [
                    { "type": "compaction", "input_tokens": 0, "output_tokens": 0 },
                    { "type": "message", "input_tokens": 0, "output_tokens": 0 },
                ],
            });

            let result = convert(&usage, None);

            // Genuine 0 in executor iterations stays Some(0), distinct from missing/malformed.
            assert_eq!(result.input_tokens.total, Some(0));
            assert_eq!(result.input_tokens.no_cache, Some(0));
            assert_eq!(result.output_tokens.total, Some(0));
        }

        /// Malformed iterations must not discard the top-level usage totals.
        #[test]
        fn should_keep_top_level_usage_when_iterations_are_malformed() {
            let usage = json!({
                "input_tokens": 100,
                "output_tokens": 50,
                "cache_creation_input_tokens": 20,
                "cache_read_input_tokens": 10,
                "iterations": [
                    { "type": 123, "input_tokens": null, "output_tokens": "bad" },
                ],
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.no_cache, Some(100));
            assert_eq!(result.input_tokens.cache_write, 20);
            assert_eq!(result.input_tokens.cache_read, 10);
            assert_eq!(result.input_tokens.total, Some(130));
            assert_eq!(result.output_tokens.total, Some(50));
        }

        /// Integral JSON floats are valid counts; null, negative and non-numeric
        /// token fields represent unknown (`None`) instead of synthesizing a false zero.
        #[test]
        fn should_tolerate_null_and_malformed_top_level_token_fields() {
            let usage = json!({
                "input_tokens": null,
                "output_tokens": 50.0,
                "cache_creation_input_tokens": 5.0,
                "cache_read_input_tokens": "bad",
                "output_tokens_details": { "thinking_tokens": 10.0 },
            });

            let result = convert(&usage, None);

            assert_eq!(result.input_tokens.no_cache, None);
            assert_eq!(result.input_tokens.cache_write, 5);
            assert_eq!(result.input_tokens.cache_read, 0);
            assert_eq!(result.input_tokens.total, None);
            assert_eq!(result.output_tokens.total, Some(50));
            assert_eq!(result.output_tokens.reasoning, Some(10));
            assert_eq!(result.output_tokens.text, Some(40));
        }

        /// Field-local fault tolerance: use executor totals for a field only when
        /// every executor iteration has a valid count for that field; otherwise
        /// preserve the valid top-level value (or `None` if top-level is also invalid).
        #[test]
        fn should_tolerate_malformed_fields_inside_iterations_per_field() {
            // Case 1: valid executor input counts (600 + 300 = 900), invalid executor output
            // counts -> uses executor input sum (900) and preserves valid top-level output (50).
            let valid_input_invalid_output = json!({
                "input_tokens": 300,
                "output_tokens": 50,
                "iterations": [
                    {
                        "type": "compaction",
                        "input_tokens": 600.0,
                        "output_tokens": null,
                        "cache_creation_input_tokens": 400,
                    },
                    {
                        "type": "message",
                        "model": 123,
                        "input_tokens": 300,
                        "output_tokens": "bad",
                        "cache_read_input_tokens": 5,
                    },
                ],
            });
            let r1 = convert(&valid_input_invalid_output, None);
            assert_eq!(r1.input_tokens.no_cache, Some(900));
            assert_eq!(r1.input_tokens.total, Some(900));
            assert_eq!(r1.output_tokens.total, Some(50));

            // Case 2: invalid executor input count (-1), valid executor output counts (35 + 50 = 85)
            // -> preserves valid top-level input (900) and uses executor output sum (85).
            let invalid_input_valid_output = json!({
                "input_tokens": 900,
                "output_tokens": 50,
                "iterations": [
                    {
                        "type": "compaction",
                        "input_tokens": 600.0,
                        "output_tokens": 35,
                    },
                    {
                        "type": "message",
                        "input_tokens": -1,
                        "output_tokens": 50.0,
                    },
                ],
            });
            let r2 = convert(&invalid_input_valid_output, None);
            assert_eq!(r2.input_tokens.no_cache, Some(900));
            assert_eq!(r2.input_tokens.total, Some(900));
            assert_eq!(r2.output_tokens.total, Some(85));

            // Case 3: both executor and top-level invalid -> None (unknown), never false zero.
            let both_invalid = json!({
                "input_tokens": "bad",
                "output_tokens": null,
                "iterations": [
                    { "type": "message", "input_tokens": null, "output_tokens": -5 },
                ],
            });
            let r3 = convert(&both_invalid, None);
            assert_eq!(r3.input_tokens.no_cache, None);
            assert_eq!(r3.input_tokens.total, None);
            assert_eq!(r3.output_tokens.total, None);
        }
    }

    mod real_world_scenarios_from_documentation {
        use super::*;

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › real-world scenarios from documentation › should match documentation example exactly
        #[test]
        fn should_match_documentation_example_exactly() {
            let usage = json!({
                "input_tokens": 45000,
                "output_tokens": 1234,
                "iterations": [
                    { "type": "compaction", "input_tokens": 180000, "output_tokens": 3500 },
                    { "type": "message", "input_tokens": 23000, "output_tokens": 1000 },
                ],
            });

            let result = convert(&usage, None);

            let expected_total_input = 180000 + 23000; // 203000
            let expected_total_output = 3500 + 1000; // 4500

            assert_eq!(result.input_tokens.total, Some(expected_total_input));
            assert_eq!(result.output_tokens.total, Some(expected_total_output));

            // The top-level values (45000, 1234) are NOT the billed amounts
            // when iterations is present
            assert_ne!(result.input_tokens.total, usage["input_tokens"].as_u64());
            assert_ne!(result.output_tokens.total, usage["output_tokens"].as_u64());
        }

        /// upstream: @ai-sdk/anthropic src/convert-anthropic-usage.test.ts › convertAnthropicUsage › real-world scenarios from documentation › should handle re-applying previous compaction block (no new compaction)
        #[test]
        fn should_handle_re_applying_previous_compaction_block_no_new_compaction() {
            // No iterations - previous compaction block was re-applied
            let usage = json!({
                "input_tokens": 15000,
                "output_tokens": 800,
            });

            let result = convert(&usage, None);

            // Top-level values are accurate when no new compaction triggered
            assert_eq!(result.input_tokens.total, Some(15000));
            assert_eq!(result.output_tokens.total, Some(800));
        }
    }
}
