//! Checks `generate_text` / `stream_text` make around the model call,
//! against the AI SDK (`ai@7.0.127`): the prompt standardization
//! (`prompt/standardize-prompt.ts`) and the enforced tool choice
//! (`generate-text/generate-text.ts:1155-1176`,
//! `generate-text/stream-language-model-call.ts:644-687`).

use aimux_core::generate::{GenerateTextOptions, generate_text, stream_text};
use aimux_core::generate_text::TextStreamPart;
use aimux_core::prompt::ToolChoice;
use aimux_core::test_support::ScriptedModel;
use aimux_provider::error::{AiMuxError, ToolChoiceViolationError};
use aimux_provider::result::{GenerateContent, ReasoningOutput};
use aimux_provider::tool::{FunctionTool, LanguageModelV4ToolChoice, RawToolCall, Tool};
use aimux_provider::types::{FinishReason, FinishReasonUnified};
use aimux_provider_utils::message::{ModelMessage, ModelPrompt};
use futures::StreamExt;
use serde_json::json;

fn scripted(content: Vec<GenerateContent>) -> ScriptedModel {
    ScriptedModel::from_content(
        content,
        FinishReason {
            unified: FinishReasonUnified::Stop,
            raw: Some("end_turn".into()),
        },
    )
}

fn text(text: &str) -> GenerateContent {
    GenerateContent::Text {
        text: text.into(),
        provider_metadata: None,
    }
}

fn call(tool_name: &str) -> GenerateContent {
    GenerateContent::ToolCall(RawToolCall {
        tool_call_id: "call-1".into(),
        tool_name: tool_name.into(),
        input: r#"{"city":"Paris"}"#.into(),
        provider_executed: None,
        dynamic: None,
        provider_metadata: None,
    })
}

fn options(tool_choice: ToolChoice) -> GenerateTextOptions {
    let tool = |name: &str| -> Tool { FunctionTool::new(name, json!({ "type": "object" })).into() };
    GenerateTextOptions {
        tools: Some(vec![tool("weather"), tool("search")].into()),
        tool_choice: Some(tool_choice),
        ..Default::default()
    }
}

fn violation(error: &AiMuxError) -> &ToolChoiceViolationError {
    match error {
        AiMuxError::ToolChoiceViolation(violation) => violation,
        other => panic!("not a tool choice violation: {other:?}"),
    }
}

fn weather() -> ToolChoice {
    ToolChoice::Tool {
        tool_name: "weather".into(),
    }
}

// `standardize-prompt.ts:78-83`.
#[tokio::test]
async fn empty_messages_are_an_invalid_prompt() {
    let model = scripted(vec![text("hi")]);
    let error = generate_text(
        &model,
        ModelPrompt::Messages(vec![]),
        GenerateTextOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidPrompt { message, .. } if message == "messages must not be empty"),
        "{error:?}"
    );
    let error = stream_text(
        &model,
        ModelPrompt::Messages(vec![]),
        GenerateTextOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, AiMuxError::InvalidPrompt { .. }),
        "{error:?}"
    );
}

// `generate-text.ts:1155-1176`: a `required` choice needs some tool call, a
// `tool` choice a call to that tool; the error carries the choice, the
// unified finish reason, the model and the provider content.
#[tokio::test]
async fn generate_text_rejects_a_response_that_breaks_the_tool_choice() {
    let prompt = || ModelPrompt::Messages(vec![ModelMessage::user("weather?")]);

    let model = scripted(vec![text("It is sunny.")]);
    let error = generate_text(&model, prompt(), options(ToolChoice::Required))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Model response did not contain a tool call even though tool choice was required."
    );
    let details = violation(&error);
    assert_eq!(details.tool_choice, LanguageModelV4ToolChoice::Required);
    assert_eq!(details.finish_reason, FinishReasonUnified::Stop);
    assert_eq!(details.provider, "scripted.chat");
    assert_eq!(details.model_id, "scripted-1");
    assert_eq!(details.content, vec![text("It is sunny.")]);

    let model = scripted(vec![call("search")]);
    let error = generate_text(&model, prompt(), options(weather()))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Model response did not contain a call to the required tool 'weather'."
    );
    assert_eq!(violation(&error).content, vec![call("search")]);

    // A call that satisfies the choice, or a choice that enforces nothing.
    let model = scripted(vec![call("weather")]);
    generate_text(&model, prompt(), options(weather()))
        .await
        .unwrap();
    generate_text(&model, prompt(), options(ToolChoice::Required))
        .await
        .unwrap();
    let model = scripted(vec![text("no tools")]);
    generate_text(&model, prompt(), options(ToolChoice::Auto))
        .await
        .unwrap();
}

// `stream-language-model-call.ts:644-687` and `stream-text.ts:2984-2989`:
// the stream ends with the violation as an error part and an `error` finish
// reason, the raw reason kept; the error carries the streamed provider
// content (text blocks joined by id, `:892-953`).
#[tokio::test]
async fn stream_text_ends_with_the_violation() {
    let model = scripted(vec![
        GenerateContent::Reasoning(ReasoningOutput {
            text: "think".into(),
            provider_metadata: None,
        }),
        text("It is sunny."),
    ]);
    let result = stream_text(
        &model,
        ModelPrompt::Messages(vec![ModelMessage::user("weather?")]),
        options(weather()),
    )
    .await
    .unwrap();
    let parts: Vec<_> = result.stream.collect().await;
    let parts: Vec<_> = parts.into_iter().map(Result::unwrap).collect();
    let [
        ..,
        TextStreamPart::Error { error },
        TextStreamPart::FinishStep {
            finish_reason: step_finish_reason,
            raw_finish_reason: step_raw_finish_reason,
            ..
        },
        TextStreamPart::Finish {
            finish_reason,
            raw_finish_reason,
            ..
        },
    ] = &parts[..]
    else {
        panic!("{parts:#?}")
    };
    assert_eq!(*step_finish_reason, FinishReasonUnified::Error);
    assert_eq!(step_raw_finish_reason.as_deref(), Some("end_turn"));
    assert_eq!(*finish_reason, FinishReasonUnified::Error);
    assert_eq!(raw_finish_reason.as_deref(), Some("end_turn"));
    let details = violation(error);
    assert_eq!(
        details.tool_choice,
        LanguageModelV4ToolChoice::Tool {
            tool_name: "weather".into()
        }
    );
    assert_eq!(details.finish_reason, FinishReasonUnified::Stop);
    assert_eq!(
        details.content,
        vec![
            GenerateContent::Reasoning(ReasoningOutput {
                text: "think".into(),
                provider_metadata: None,
            }),
            text("It is sunny."),
        ]
    );

    // A satisfied choice finishes normally.
    let model = scripted(vec![call("weather")]);
    let result = stream_text(
        &model,
        ModelPrompt::Messages(vec![ModelMessage::user("weather?")]),
        options(weather()),
    )
    .await
    .unwrap();
    let parts: Vec<_> = result.stream.collect().await;
    assert!(
        parts
            .iter()
            .all(|part| !matches!(part, Ok(TextStreamPart::Error { .. }))),
        "{parts:#?}"
    );
    let Some(Ok(TextStreamPart::Finish { finish_reason, .. })) = parts.last() else {
        panic!("{parts:#?}")
    };
    assert_eq!(*finish_reason, FinishReasonUnified::Stop);
}

/// `10026d15b3`: an `interrupted` finish reason keeps partial output and does
/// not raise the required-tool error on either path.
#[tokio::test]
async fn an_interrupted_finish_reason_is_not_a_tool_choice_violation() {
    let reason = || FinishReason {
        unified: FinishReasonUnified::Interrupted,
        raw: Some("interrupted".into()),
    };
    let prompt = || ModelPrompt::Messages(vec![ModelMessage::user("weather?")]);

    let model = ScriptedModel::from_content(vec![text("partial")], reason());
    generate_text(&model, prompt(), options(ToolChoice::Required))
        .await
        .expect("an interrupted response is not a tool-choice violation");

    let model = ScriptedModel::from_content(vec![text("partial")], reason());
    let result = stream_text(&model, prompt(), options(ToolChoice::Required))
        .await
        .unwrap();
    let parts: Vec<_> = result.stream.collect().await;
    let parts: Vec<_> = parts.into_iter().map(Result::unwrap).collect();
    assert!(
        !parts
            .iter()
            .any(|part| matches!(part, TextStreamPart::Error { .. })),
        "{parts:#?}"
    );
    assert!(matches!(
        parts.last(),
        Some(TextStreamPart::Finish {
            finish_reason: FinishReasonUnified::Interrupted,
            ..
        })
    ));
}
