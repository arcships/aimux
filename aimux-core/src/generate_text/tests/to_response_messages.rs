use super::super::to_response_messages::*;
use aimux_provider::result::ReasoningOutput;
use aimux_provider::shared::SharedProviderMetadata;
use serde_json::json;

// The AI SDK's `ReasoningPart` is `{ type, text, providerOptions? }`
// (`@ai-sdk/provider-utils@5.0.53` `types/content-part.ts:107`), and
// `toResponseMessages` replays a reasoning output as
// `{ type: 'reasoning', text, providerOptions: part.providerMetadata }`
// (`ai@7.0.127` `generate-text/to-response-messages.ts:62`). A provider's
// signature stays in its namespace; there is no top-level signature.
#[test]
fn reasoning_signature_is_replayed_only_in_provider_options() {
    let metadata =
        aimux_provider::shared::provider_namespace("anthropic", json!({ "signature": "sig-1" }))
            .unwrap();
    let mut builder = ResponseMessageBuilder::new();
    builder.reasoning(&ReasoningOutput {
        text: "thinking".into(),
        provider_metadata: Some(metadata),
    });
    let messages = builder.finish().messages;
    assert_eq!(
        serde_json::to_value(&messages).unwrap(),
        json!([{
            "role": "assistant",
            "content": [{
                "type": "reasoning",
                "text": "thinking",
                "providerOptions": { "anthropic": { "signature": "sig-1" } }
            }]
        }])
    );
}

// A part's provider metadata is replayed whole into the response
// message's providerOptions (RFC-0042): unknown and empty namespaces and
// nested nulls survive, in order, on the one-shot text path and on the
// streamed reasoning path, where the metadata arrives on the end event.
// Comparing serialized text pins key order, which `Value` equality on an
// order-preserving map does not.
#[test]
fn part_metadata_replays_whole_into_provider_options() {
    let metadata: SharedProviderMetadata = serde_json::from_value(json!({
        "zz-gateway": { "trace": { "id": null, "hops": [1, null, { "x": null }] } },
        "anthropic": { "signature": "sig-1" },
        "acme": {}
    }))
    .unwrap();
    let mut builder = ResponseMessageBuilder::new();
    builder.text("hi", Some(&metadata));
    builder.reasoning_start("r1".into(), None);
    builder.reasoning_delta("r1", "thinking", None);
    builder.reasoning_end("r1", Some(metadata.clone()));
    let messages = builder.finish().messages;

    let expected = serde_json::to_string(&metadata).unwrap();
    let replayed = serde_json::to_string(&messages).unwrap();
    assert_eq!(replayed.matches(expected.as_str()).count(), 2, "{replayed}");
}

mod deep_equal_tests {
    use serde_json::{Value, json};

    use super::super::super::to_response_messages::{ResponseMessageBuilder, is_deep_equal_data};
    use crate::generate_text::ToolApprovalRequestOutput;
    use crate::generate_text::ToolCall;
    use aimux_provider::content::AssistantContentPart;
    use aimux_provider_utils::message::{AssistantContent, ModelMessage};

    /// Each case is `[a, b, isDeepEqualData(JSON.parse(a), JSON.parse(b))]`
    /// for `ai` `util/is-deep-equal-data.ts:8-48`: `===` on numbers (doubles),
    /// `==` null check, constructor check (array vs object), key-set check.
    #[test]
    fn deep_equal_data_matches_javascript() {
        let cases = [
            (r#"{"a":1}"#, r#"{"a":1.0}"#, true),
            ("-0.0", "0", true),
            (r#"{"x":-0.0}"#, r#"{"x":0}"#, true),
            ("9007199254740993", "9007199254740992", true),
            ("[9007199254740993]", "[9007199254740992]", true),
            ("18446744073709551615", "18446744073709551616", true),
            ("1e2", "100", true),
            (r#"{"a":1,"b":2}"#, r#"{"b":2,"a":1}"#, true),
            ("[]", "{}", false),
            ("null", "{}", false),
            (r#""1""#, "1", false),
            (r#"{"a":null}"#, "{}", false),
            (r#"{"a":[1,{"b":2}]}"#, r#"{"a":[1,{"b":3}]}"#, false),
        ];
        for (a, b, js) in cases {
            let (x, y): (Value, Value) = (
                serde_json::from_str(a).unwrap(),
                serde_json::from_str(b).unwrap(),
            );
            assert_eq!(is_deep_equal_data(&x, &y), js, "{a} vs {b}");
            assert_eq!(is_deep_equal_data(&y, &x), js, "{b} vs {a}");
        }
    }

    fn approval(input: Value, input_schema_input: Option<Value>) -> ToolApprovalRequestOutput {
        ToolApprovalRequestOutput {
            approval_id: "approval-1".to_string(),
            tool_call: ToolCall {
                tool_call_id: "call-1".to_string(),
                tool_name: "weather".to_string(),
                input,
                provider_executed: None,
                dynamic: None,
                provider_metadata: None,
                invalid: None,
                error: None,
            },
            reason: None,
            is_automatic: None,
            signature: None,
            input_schema_input,
        }
    }

    fn replayed_input_schema_input(request: &ToolApprovalRequestOutput) -> Option<Value> {
        let mut builder = ResponseMessageBuilder::new();
        builder.approval(request);
        let messages = builder.finish().messages;
        let ModelMessage::Assistant {
            content: AssistantContent::Parts(parts),
            ..
        } = &messages[0]
        else {
            panic!("an assistant message with parts");
        };
        match &parts[0] {
            AssistantContentPart::ToolApprovalRequest {
                input_schema_input, ..
            } => input_schema_input.clone(),
            other => panic!("unexpected part {other:?}"),
        }
    }

    /// `to-response-messages.ts:133-146`: the approval part carries
    /// `inputSchemaInput` only when it is not deep-equal to the call input.
    #[test]
    fn approval_writes_input_schema_input_only_when_it_differs() {
        let raw = json!({ "city": "Paris", "unit": "c" });
        let request = approval(json!({ "city": "Paris" }), Some(raw.clone()));
        assert_eq!(replayed_input_schema_input(&request), Some(raw));

        let request = approval(json!({ "n": 1 }), Some(json!({ "n": 1.0 })));
        assert_eq!(replayed_input_schema_input(&request), None);

        let request = approval(json!({ "n": 1 }), None);
        assert_eq!(replayed_input_schema_input(&request), None);
    }
}
