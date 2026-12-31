use serde_json::{Value, json};

use crate::openai_compatible::chat::usage_from_raw;

/// `convertOpenAICompatibleChatUsage`: the Rust form takes the raw `usage`
/// value (absent for `undefined`); the result is compared in its JSON form,
/// where an absent count is an `undefined` key.
fn convert_open_ai_compatible_chat_usage(usage: Option<&Value>) -> Value {
    serde_json::to_value(usage_from_raw(usage)).expect("usage serializes")
}

mod convert_open_ai_compatible_chat_usage {
    use super::*;

    /// upstream: @ai-sdk/openai-compatible src/chat/convert-openai-compatible-chat-usage.test.ts › convertOpenAICompatibleChatUsage › returns null usage when usage is missing
    #[test]
    fn returns_null_usage_when_usage_is_missing() {
        assert_eq!(
            convert_open_ai_compatible_chat_usage(None),
            json!({ "inputTokens": {}, "outputTokens": {} })
        );
    }

    /// upstream: @ai-sdk/openai-compatible src/chat/convert-openai-compatible-chat-usage.test.ts › convertOpenAICompatibleChatUsage › splits completion tokens into text and reasoning
    #[test]
    fn splits_completion_tokens_into_text_and_reasoning() {
        let usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 20,
            "completion_tokens_details": { "reasoning_tokens": 5 },
        });
        assert_eq!(
            convert_open_ai_compatible_chat_usage(Some(&usage)),
            // An omitted cache count remains unknown where the AI SDK uses zero (#478).
            json!({
                "inputTokens": { "total": 10, "noCache": 10 },
                "outputTokens": { "total": 20, "text": 15, "reasoning": 5 },
                "raw": {
                    "prompt_tokens": 10,
                    "completion_tokens": 20,
                    "completion_tokens_details": { "reasoning_tokens": 5 },
                },
            })
        );
    }

    /// upstream: @ai-sdk/openai-compatible src/chat/convert-openai-compatible-chat-usage.test.ts › convertOpenAICompatibleChatUsage › maps cache_write_tokens and subtracts them from noCache
    #[test]
    fn maps_cache_write_tokens_to_cache_write() {
        let usage = json!({
            "prompt_tokens": 2985,
            "completion_tokens": 20,
            "prompt_tokens_details": {
                "cached_tokens": 0,
                "cache_write_tokens": 2982,
            },
        });
        assert_eq!(
            convert_open_ai_compatible_chat_usage(Some(&usage)),
            json!({
                "inputTokens": {
                    "total": 2985,
                    "noCache": 3,
                    "cacheRead": 0,
                    "cacheWrite": 2982,
                },
                "outputTokens": { "total": 20, "text": 20 },
                "raw": usage,
            })
        );
    }

    /// upstream: @ai-sdk/openai-compatible src/chat/convert-openai-compatible-chat-usage.test.ts › convertOpenAICompatibleChatUsage › clamps text tokens at 0 when reasoning exceeds completion
    #[test]
    fn clamps_text_tokens_at_0_when_reasoning_exceeds_completion() {
        // Baseten Kimi-K3 can report reasoning_tokens > completion_tokens at the length limit.
        let usage = json!({
            "prompt_tokens": 951,
            "completion_tokens": 6000,
            "total_tokens": 6952,
            "prompt_tokens_details": { "cached_tokens": 60 },
            "completion_tokens_details": { "reasoning_tokens": 6001 },
        });
        assert_eq!(
            convert_open_ai_compatible_chat_usage(Some(&usage)),
            json!({
                "inputTokens": {
                    "total": 951,
                    "noCache": 891,
                    "cacheRead": 60,
                },
                "outputTokens": { "total": 6000, "text": 0, "reasoning": 6001 },
                "raw": usage,
            })
        );
    }

    #[test]
    fn keeps_unreported_counts_unknown() {
        // Missing and null counts remain unknown. An explicit zero stays zero (#478).
        for (usage, mut expected) in [
            (json!({}), json!({ "inputTokens": {}, "outputTokens": {} })),
            (
                json!({ "prompt_tokens": 2, "completion_tokens": null }),
                json!({ "inputTokens": { "total": 2, "noCache": 2 }, "outputTokens": {} }),
            ),
            (
                json!({ "completion_tokens": 0 }),
                json!({ "inputTokens": {}, "outputTokens": { "total": 0, "text": 0 } }),
            ),
        ] {
            expected["raw"] = usage.clone();
            assert_eq!(
                convert_open_ai_compatible_chat_usage(Some(&usage)),
                expected,
                "{usage}"
            );
        }
    }
}
