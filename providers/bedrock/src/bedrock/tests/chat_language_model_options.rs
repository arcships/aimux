//! `amazonBedrockLanguageModelChatOptions` is a zod schema upstream. aimux
//! validates the same options where the request body is built
//! (`build_request_body_checked`), so `safeParse(options)` is that call with
//! `{ amazonBedrock: options }` as the provider options: `Ok` is
//! `success: true`, an `Err` is `success: false`.

use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::options::CallOptions;

use crate::bedrock::chat_language_model::build_request_body_checked;

/// `amazonBedrockLanguageModelChatOptions.safeParse(options)`: the request
/// body built with `options`, or the validation error.
fn safe_parse(options: Value) -> Result<Value, AiMuxError> {
    let call: CallOptions = serde_json::from_value(json!({
        "prompt": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
        "providerOptions": { "amazonBedrock": options },
    }))
    .expect("valid call options");
    build_request_body_checked("anthropic.claude-3-haiku-20240307-v1:0", &call, None)
        .map(|(body, ..)| body)
}

mod amazon_bedrock_language_model_chat_options {
    use super::*;

    mod structured_output_mode {
        use super::*;

        /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-options.test.ts › amazonBedrockLanguageModelChatOptions › structuredOutputMode › accepts %s
        ///
        /// The parsed value (`result.data`) has no Rust form: the mode only
        /// steers how the body is built, so only acceptance is asserted.
        #[test]
        fn accepts() {
            for structured_output_mode in ["outputFormat", "jsonTool", "auto"] {
                let result = safe_parse(json!({ "structuredOutputMode": structured_output_mode }));

                assert!(result.is_ok(), "{structured_output_mode}: {result:?}");
            }
        }

        /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-options.test.ts › amazonBedrockLanguageModelChatOptions › structuredOutputMode › rejects invalid values
        #[test]
        fn rejects_invalid_values() {
            let result = safe_parse(json!({ "structuredOutputMode": "native" }));

            assert!(result.is_err(), "{result:?}");
        }
    }

    mod service_tier {
        use super::*;

        /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-options.test.ts › amazonBedrockLanguageModelChatOptions › serviceTier › accepts valid service tier values
        #[test]
        fn accepts_valid_service_tier_values() {
            let valid_values = ["reserved", "priority", "default", "flex"];

            for value in valid_values {
                let result = safe_parse(json!({ "serviceTier": value }));

                let body = result.unwrap_or_else(|error| panic!("{value}: {error}"));
                // `result.data.serviceTier` is what the body carries.
                assert_eq!(body["serviceTier"]["type"], json!(value));
            }
        }

        /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-options.test.ts › amazonBedrockLanguageModelChatOptions › serviceTier › rejects invalid service tier values
        #[test]
        fn rejects_invalid_service_tier_values() {
            let invalid_values = ["on-demand", "auto", "standard", "", "PRIORITY"];

            for value in invalid_values {
                let result = safe_parse(json!({ "serviceTier": value }));

                assert!(result.is_err(), "{value:?}: {result:?}");
            }
        }
    }
}

/// aimux's own: a value outside the schema fails with the message
/// `parseProviderOptions` gives, naming the namespace it read (`amazonBedrock`,
/// else the legacy `bedrock`), with the serde error as its cause.
mod parse_provider_options_message {
    use super::*;

    fn invalid(namespace: &str, options: Value) -> (String, bool) {
        let call: CallOptions = serde_json::from_value(json!({
            "prompt": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
            "providerOptions": { namespace: options },
        }))
        .expect("valid call options");
        match build_request_body_checked("anthropic.claude-3-haiku-20240307-v1:0", &call, None) {
            Err(AiMuxError::InvalidArgument { message, cause }) => (message, cause.is_some()),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("expected {options} under {namespace} to fail"),
        }
    }

    #[test]
    fn names_the_namespace_it_read() {
        for options in [
            json!({ "structuredOutputMode": "strict" }),
            json!({ "reasoningConfig": { "type": "on" } }),
            json!({ "reasoningConfig": { "budgetTokens": "1024" } }),
            json!({ "anthropicBeta": "a" }),
            json!({ "serviceTier": null }),
        ] {
            assert_eq!(
                invalid("amazonBedrock", options.clone()),
                (
                    "Invalid argument for parameter providerOptions: invalid amazonBedrock provider options"
                        .to_owned(),
                    true
                ),
                "{options}"
            );
            assert_eq!(
                invalid("bedrock", options.clone()),
                (
                    "Invalid argument for parameter providerOptions: invalid bedrock provider options"
                        .to_owned(),
                    true
                ),
                "{options}"
            );
        }
    }
}

/// aimux's own: the schema only checks the namespace; the body is built from
/// the same namespace as given. Valid options under `amazonBedrock` or the
/// legacy `bedrock` key give the same body, and each checked key reaches it.
mod checked_namespace_body {
    use super::*;

    fn build(namespace: &str) -> Value {
        let call: CallOptions = serde_json::from_value(json!({
            "prompt": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
            "providerOptions": {
                namespace: {
                    "additionalModelRequestFields": { "custom_field": "value" },
                    "reasoningConfig": { "type": "enabled", "budgetTokens": 1024 },
                    "anthropicBeta": ["context-1m-2025-08-07"],
                    "serviceTier": "priority",
                },
            },
        }))
        .expect("valid call options");
        build_request_body_checked("anthropic.claude-3-haiku-20240307-v1:0", &call, None)
            .expect("valid options build a body")
            .0
    }

    #[test]
    fn the_body_reads_the_namespace_the_schema_checked() {
        let body = build("amazonBedrock");
        assert_eq!(body, build("bedrock"));
        let fields = &body["additionalModelRequestFields"];
        assert_eq!(fields["custom_field"], json!("value"));
        assert_eq!(
            fields["thinking"],
            json!({ "type": "enabled", "budget_tokens": 1024 })
        );
        assert_eq!(fields["anthropic_beta"], json!(["context-1m-2025-08-07"]));
        assert_eq!(body["serviceTier"], json!({ "type": "priority" }));
    }
}
