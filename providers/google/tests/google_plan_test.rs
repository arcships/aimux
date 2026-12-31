use std::collections::HashMap;

use aimux_google::{GoogleProviderSettings, create_google};
use aimux_provider::{
    language_model::LanguageModel, language_model_message::LanguageModelMessage,
    options::CallOptions, stream_part::StreamPart, types::FinishReasonUnified,
};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};
use futures::StreamExt;
use serde_json::{Value, json};

fn sse(body: String) -> Canned {
    Canned {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: body.into_bytes(),
    }
}

fn options() -> CallOptions {
    let mut options = CallOptions::new(vec![LanguageModelMessage::user_text("Hello")]);
    options.headers = Some(HashMap::from([
        ("Authorization".into(), "Bearer fixture-plan-token".into()),
        ("x-goog-user-project".into(), "ignored".into()),
        ("x-goog-api-key".into(), "ignored".into()),
    ]));
    options
}

#[tokio::test]
async fn plan_stream_replays_interactions_and_only_sends_plan_credentials() {
    let recording: Value = serde_json::from_str(include_str!(
        "../../../aimux-providers/tests/cassettes/gemini/streaming_interaction.json"
    ))
    .unwrap();
    let body = recording["response"]["body"].as_str().unwrap();
    let fetch = MockFetch::new(vec![
        sse(body.into()),
        sse(body
            .split("event: interaction.completed")
            .next()
            .unwrap()
            .into()),
        Canned {
            status: 403,
            ..Canned::json(
                &json!({"error":{"code":403,"message":"plan access denied","status":"PERMISSION_DENIED"}}),
            )
        },
    ]);
    let provider = create_google(GoogleProviderSettings {
        api_key: Some("billing-key".into()),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.per_user_quota("gemini-fixture", "fixture-client/1");
    assert!(model.do_stream(&CallOptions::new(vec![])).await.is_err());
    assert!(fetch.seen().is_empty());
    let opts = options();
    let mut stream = model.do_stream(&opts).await.unwrap().stream;
    let mut text = String::new();
    let mut signature = None;
    let mut finished = false;
    while let Some(part) = stream.next().await {
        match part.unwrap() {
            StreamPart::TextDelta { delta, .. } => text.push_str(&delta),
            StreamPart::ReasoningEnd {
                provider_metadata, ..
            } => signature = provider_metadata,
            StreamPart::Finish {
                finish_reason,
                usage,
                ..
            } => {
                assert_eq!(finish_reason.unified, FinishReasonUnified::Stop);
                assert_eq!(usage.input_tokens.total, Some(13));
                finished = true;
            }
            _ => {}
        }
    }
    assert!(finished && text.contains("iron bridge"));
    assert_eq!(
        signature.unwrap()["google"]["thoughtSignature"],
        "signature_REDACTED_1"
    );
    let mut truncated = model.do_stream(&opts).await.unwrap().stream;
    let mut failed = false;
    while let Some(part) = truncated.next().await {
        match part {
            Ok(StreamPart::Finish { .. } | StreamPart::ToolCall(_)) => {
                panic!("unfinished interaction produced a terminal part")
            }
            Err(_) => failed = true,
            _ => {}
        }
    }
    assert!(failed);
    assert!(model.do_stream(&opts).await.is_err());
    let requests = fetch.seen();
    assert_eq!(requests.len(), 3);
    for r in requests {
        assert_eq!(
            r.url,
            "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota"
        );
        assert_eq!(r.headers["authorization"], "Bearer fixture-plan-token");
        assert!(r.headers["user-agent"].contains("fixture-client/1"));
        assert!(!r.headers.contains_key("x-goog-user-project"));
        assert!(!r.headers.contains_key("x-goog-api-key"));
        assert_eq!(r.json_body()["store"], false);
        assert_eq!(r.json_body()["input"][0]["type"], "user_input");
    }
}

#[tokio::test]
async fn replay_a_signed_function_call_and_its_result() {
    let events = [
        json!({"event_type":"step.start","index":0,"step":{"type":"function_call","id":"call-1","name":"lookup"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"arguments_delta","arguments":"{\"key\":1}"}}),
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"interaction.completed","interaction":{"status":"requires_action"}}),
    ];
    let body = events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
    let fetch = MockFetch::new(vec![sse(body.clone()), sse(body)]);
    let model = create_google(GoogleProviderSettings {
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap()
    .per_user_quota("gemini-fixture", "test-app/1");
    let mut opts = options();
    let mut stream = model.do_stream(&opts).await.unwrap().stream;
    let mut call = None;
    while let Some(part) = stream.next().await {
        if let StreamPart::ToolCall(raw) = part.unwrap() {
            call = Some(raw);
        }
    }
    let call = call.unwrap();
    let args: Value = serde_json::from_str(&call.input).unwrap();
    assert_eq!(args, json!({"key":1}));
    opts.prompt.extend(serde_json::from_value::<Vec<LanguageModelMessage>>(json!([
        {"role":"assistant","content":[{"type":"reasoning","text":"","providerOptions":{"google":{"thoughtSignature":"signature-fixture"}}},{"type":"tool-call","toolCallId":call.tool_call_id,"toolName":call.tool_name,"input":args}]},
        {"role":"tool","content":[{"type":"tool-result","toolCallId":call.tool_call_id,"toolName":call.tool_name,"output":{"type":"text","value":"result"}}]}
    ])).unwrap());
    let _result = model.do_stream(&opts).await.unwrap();
    let steps = fetch.seen()[1].json_body()["input"].clone();
    assert_eq!(steps[1]["signature"], "signature-fixture");
    assert_eq!(steps[2]["arguments"], args);
    assert_eq!(steps[3]["call_id"], steps[2]["id"]);
    assert_eq!(steps[3]["result"], "result");
}
