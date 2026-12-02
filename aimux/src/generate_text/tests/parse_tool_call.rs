use super::super::parse_tool_call::*;
use super::super::repair_tool_call::*;
use crate::generate::GenerateTextResult;
use crate::generate_text::ContentPart;
use crate::generate_text::ToolApprovalRequestOutput;
use crate::generate_text::ToolCall;
use crate::response_messages::ResponseMessageBuilder;
use crate::step_result::{StepModel, StepResponse, StepResult};
use aimux_provider::content::AssistantContentPart;
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::tool::FunctionTool;
use aimux_provider::tool::{RawToolCall, Tool};
use aimux_provider::types::FinishReasonUnified;
use aimux_provider_utils::message::{AssistantContent, ModelMessage};
use serde_json::Value;

fn weather_tools() -> Vec<Tool> {
    vec![Tool::Function(FunctionTool::new(
        "weather",
        serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
        }),
    ))]
}

fn raw_call(id: &str, input: &str) -> RawToolCall {
    RawToolCall {
        tool_call_id: id.to_string(),
        tool_name: "weather".to_string(),
        input: input.to_string(),
        provider_executed: None,
        dynamic: None,
        provider_metadata: None,
    }
}

/// A result document as `stream_text().consume()` assembles it, holding
/// one call the model got wrong (`city` is a number).
async fn result_with_invalid_call(with_approval: bool) -> Value {
    result_with_invalid_call_and_error(with_approval, false).await
}

/// The same document, optionally with the tool error `generate_text`
/// adds after the content for the invalid call.
async fn result_with_invalid_call_and_error(with_approval: bool, with_error: bool) -> Value {
    let tools = weather_tools();
    let call = parse_tool_call(
        raw_call("call-1", r#"{"city":7}"#),
        Some(&tools),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(call.invalid, Some(true));
    let mut builder = ResponseMessageBuilder::default();
    builder.tool_call(&call);
    if with_approval {
        builder.approval(&ToolApprovalRequestOutput {
            approval_id: "approval-1".to_string(),
            tool_call: call.clone(),
            reason: None,
            is_automatic: None,
            signature: None,
            input_schema_input: None,
        });
    }
    if with_error {
        builder.tool_error(crate::generate::invalid_tool_call_error(&call).unwrap());
    }
    let assembled = builder.finish();
    let step = StepResult {
        call_id: "call".to_string(),
        step_number: 0,
        model: StepModel {
            provider: "test".to_string(),
            model_id: "model".to_string(),
        },
        content: assembled.content,
        finish_reason: FinishReasonUnified::ToolCalls,
        raw_finish_reason: None,
        usage: crate::generate_text::LanguageModelUsage::default(),
        performance: crate::step_result::StepResultPerformance::default(),
        warnings: Vec::new(),
        request: aimux_provider::shared::RequestInfo::default(),
        response: StepResponse {
            id: "response".to_string(),
            timestamp: aimux_provider::timestamp::Timestamp::now(),
            model_id: "model".to_string(),
            headers: None,
            body: None,
            messages: assembled.messages,
        },
        provider_metadata: None,
    };
    serde_json::to_value(GenerateTextResult::from_steps(
        vec![step],
        crate::generate_text::OutputState::NotParsed,
    ))
    .unwrap()
}

fn repair(result: &Value, tool_call_id: &str) -> GenerateTextResult {
    let patched = apply_tool_call_repair_to_result(
        result,
        Some(&weather_tools()),
        "call-1",
        ToolCallRepairReply::Repaired {
            tool_call: raw_call(tool_call_id, r#"{"city":"Tokyo"}"#),
        },
    )
    .unwrap();
    serde_json::from_value(patched).unwrap()
}

fn content_calls(result: &GenerateTextResult) -> Vec<&ToolCall> {
    result
        .content()
        .into_iter()
        .filter_map(|content| match content {
            ContentPart::ToolCall(call) => Some(call),
            ContentPart::ToolApprovalRequest(approval) => Some(&approval.tool_call),
            _ => None,
        })
        .collect()
}

/// `parse-tool-call.ts:259-262`: unparseable input has the
/// `JSONParseError` (with the parser's error) as its cause.
#[tokio::test]
async fn unparseable_input_is_caused_by_the_json_parse_error() {
    let tools = weather_tools();
    let call = parse_tool_call(raw_call("call-1", "{"), Some(&tools), None, &[], None).await;
    let Some(AiMuxError::InvalidToolInput { cause, .. }) = &call.error else {
        panic!("{:?}", call.error);
    };
    let ErrorCause::AiMux(parse_error) = cause else {
        panic!("{cause:?}");
    };
    let AiMuxError::JsonParse {
        message,
        cause: Some(ErrorCause::Source(parser_error)),
    } = parse_error.as_ref()
    else {
        panic!("{parse_error:?}");
    };
    assert!(
        message.starts_with("JSON parsing failed: Text: {."),
        "{message}"
    );
    assert!(message.ends_with(&parser_error.message), "{message}");
    assert_eq!(
        serde_json::to_value(cause).unwrap()["name"],
        "AI_JSONParseError"
    );
}

/// `validate-types.ts:79`: input of the wrong shape has the
/// `TypeValidationError`, with the value and the validator's error, as
/// its cause.
#[tokio::test]
async fn mismatched_input_is_caused_by_the_type_validation_error() {
    let tools = weather_tools();
    let call = parse_tool_call(
        raw_call("call-1", r#"{"town":"SG"}"#),
        Some(&tools),
        None,
        &[],
        None,
    )
    .await;
    let Some(AiMuxError::InvalidToolInput { cause, .. }) = &call.error else {
        panic!("{:?}", call.error);
    };
    let ErrorCause::AiMux(validation) = cause else {
        panic!("{cause:?}");
    };
    let AiMuxError::TypeValidation {
        message,
        value,
        cause: Some(ErrorCause::Source(validator_error)),
    } = validation.as_ref()
    else {
        panic!("{validation:?}");
    };
    assert_eq!(**value, serde_json::json!({"town": "SG"}));
    assert_eq!(
        message,
        &format!(
            "Type validation failed: Value: {{\"town\":\"SG\"}}.\nError message: {}",
            validator_error.message
        )
    );
    assert!(
        validator_error.message.contains("city"),
        "{validator_error:?}"
    );
    let json = serde_json::to_value(cause).unwrap();
    assert_eq!(json["name"], "AI_TypeValidationError");
    assert_eq!(json["value"], serde_json::json!({"town": "SG"}));
}

/// The AI SDK parses tool input with `JSON.parse` (`ai`
/// `generate-text/parse-tool-call.ts:116`, `:256`; `provider-utils`
/// `parse-json.ts:97`, `secure-json-parse.ts:31`), so an integral number
/// written with a fraction or exponent is a plain integer in its JSON:
/// `JSON.stringify(JSON.parse('{"a":1e2}'))` is `{"a":100}`.
#[tokio::test]
async fn integral_input_numbers_are_written_as_javascript_writes_them() {
    let tools = weather_tools();
    let text = r#"{"city":"SG","n":[1e2,100.0,-2.0E1,1.5,0.0,-0.0,9007199254740993.0,1e300,7]}"#;
    let call = parse_tool_call(raw_call("call-1", text), Some(&tools), None, &[], None).await;
    assert_eq!(call.invalid, None);
    // `JSON.stringify(JSON.parse(text))` in Node.
    assert_eq!(
        serde_json::to_string(&call.input).unwrap(),
        r#"{"city":"SG","n":[100,100,-20,1.5,0,0,9007199254740992,1e+300,7]}"#
    );

    // An invalid call keeps the parsed value, normalized the same way.
    let invalid = parse_tool_call(
        raw_call("call-2", r#"{"town":1e1}"#),
        Some(&tools),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(invalid.invalid, Some(true));
    assert_eq!(
        serde_json::to_string(&invalid.input).unwrap(),
        r#"{"town":10}"#
    );

    // Shortest round-trip digits then zeros, as `Number::toString` (2 ** 60).
    let number = |text: &str| js_integer(&serde_json::from_str(text).unwrap());
    assert_eq!(
        number("1152921504606846976.0"),
        Some(1_152_921_504_606_847_000_u64.into())
    );
    assert_eq!(
        number("-1e18"),
        Some((-1_000_000_000_000_000_000_i64).into())
    );
    // Past `u64` serde_json has no integer; the float is kept.
    assert_eq!(number("1e20"), None);
    assert_eq!(number("12"), None);
}

#[tokio::test]
async fn a_repair_also_updates_the_content_call() {
    let repaired = repair(&result_with_invalid_call(false).await, "call-1");

    let expected = serde_json::to_value(repaired.tool_calls()[0]).unwrap();
    assert_eq!(expected["input"], serde_json::json!({ "city": "Tokyo" }));
    let calls = content_calls(&repaired);
    assert_eq!(calls.len(), 1);
    assert_eq!(serde_json::to_value(calls[0]).unwrap(), expected);
}

#[tokio::test]
async fn a_renaming_repair_updates_approval_requests() {
    let repaired = repair(&result_with_invalid_call(true).await, "call-2");

    let expected = serde_json::to_value(repaired.tool_calls()[0]).unwrap();
    let calls = content_calls(&repaired);
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(serde_json::to_value(call).unwrap(), expected);
    }
    let ModelMessage::Assistant {
        content: AssistantContent::Parts(parts),
        ..
    } = &repaired.response_messages()[0]
    else {
        panic!("expected content parts");
    };
    let ids: Vec<_> = parts
        .iter()
        .map(|part| match part {
            AssistantContentPart::ToolCall { tool_call_id, .. }
            | AssistantContentPart::ToolApprovalRequest { tool_call_id, .. } => {
                tool_call_id.as_str()
            }
            other => panic!("unexpected part {other:?}"),
        })
        .collect();
    assert_eq!(ids, ["call-2", "call-2"]);
}

/// A repaired call no longer carries the tool error text generation
/// added for it (`generate-text.ts:1303-1323`): the content's tool error
/// and the tool message holding its error result are removed.
#[tokio::test]
async fn a_repair_removes_the_tool_error_of_the_invalid_call() {
    let document = result_with_invalid_call_and_error(false, true).await;
    let before: GenerateTextResult = serde_json::from_value(document.clone()).unwrap();
    assert!(matches!(
        before.content().last(),
        Some(ContentPart::ToolError(_))
    ));
    assert!(matches!(
        before.response_messages().last(),
        Some(ModelMessage::Tool { .. })
    ));

    let repaired = repair(&document, "call-1");
    assert!(
        !repaired
            .content()
            .iter()
            .any(|part| matches!(part, ContentPart::ToolError(_)))
    );
    assert_eq!(repaired.response_messages().len(), 1);
    assert!(matches!(
        repaired.response_messages()[0],
        ModelMessage::Assistant { .. }
    ));
}

/// A repair the tool still rejects leaves the call invalid; its tool
/// error is then the one the repaired call gets.
#[tokio::test]
async fn a_rejected_repair_rewrites_the_tool_error() {
    let document = result_with_invalid_call_and_error(false, true).await;
    let patched = apply_tool_call_repair_to_result(
        &document,
        Some(&weather_tools()),
        "call-1",
        ToolCallRepairReply::Repaired {
            tool_call: raw_call("call-1", r#"{"city":8}"#),
        },
    )
    .unwrap();
    let repaired: GenerateTextResult = serde_json::from_value(patched).unwrap();
    let call = repaired.tool_calls()[0];
    assert_eq!(call.invalid, Some(true));
    let errors: Vec<_> = repaired
        .content()
        .into_iter()
        .filter_map(|part| match part {
            ContentPart::ToolError(error) => Some(error),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(
        Some(errors[0]),
        crate::generate::invalid_tool_call_error(call).as_ref()
    );
    let Some(ModelMessage::Tool { content, .. }) = repaired.response_messages().last() else {
        panic!("expected a tool message");
    };
    assert_eq!(content.len(), 1);
}
