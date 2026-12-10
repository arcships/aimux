//! Cross-layer integration tests covering `aimux_core::generate_image` no-replay
//! guarantees over Codex image models on the ChatGPT subscription channel
//! (#526; moved from `aimux-providers/tests/codex_image_test.rs` in RFC-0051 C6b).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_core::generate_image::generate_image;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageCallOptions;
use aimux_provider::provider::Provider;
use aimux_provider_utils::{Fetch, FetchError, FetchRequest, FetchResponse, Resolvable};
use aimux_providers::{CodexMode, CodexProvider, CodexProviderSettings, create_codex};

const PNG_B64: &str = "iVBORw0KGgo=";

/// A base64 image payload that must never reach a diagnostic.
const LEAK_CANARY: &str = "aW1hZ2UtcGF5bG9hZC1ieXRlcy1tdXN0LW5vdC1sZWFr";

fn subscription(base_url: impl Into<String>) -> CodexProvider {
    create_codex(CodexProviderSettings {
        mode: CodexMode::ChatGptAccount {
            token: Resolvable::Value("account-token".to_string()),
            account_id: Some("acct_123".to_string()),
        },
        base_url: Some(base_url.into()),
        originator: Some("aimux-test".to_string()),
        ..Default::default()
    })
    .expect("valid settings")
}

async fn requests(server: &MockServer) -> Vec<wiremock::Request> {
    server.received_requests().await.expect("requests recorded")
}

fn sse(events: &[Value]) -> String {
    let mut body = String::new();
    for event in events {
        body.push_str(&format!("data: {event}\n\n"));
    }
    body
}

async fn mount_sse(server: &MockServer, events: &[Value]) {
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse(events)),
        )
        .mount(server)
        .await;
}

fn image_call_done(result: &str) -> Value {
    json!({
        "type": "response.output_item.done",
        "output_index": 0,
        "item": {
            "id": "ig_1",
            "type": "image_generation_call",
            "status": "completed",
            "output_format": "png",
            "size": "1024x1536",
            "revised_prompt": "a red fox",
            "result": result
        }
    })
}

fn completed(output: Value) -> Value {
    json!({
        "type": "response.completed",
        "response": {
            "id": "resp_img_1",
            "created_at": 1_763_600_001,
            "status": "completed",
            "model": "gpt-5.6-luna",
            "output": output,
        }
    })
}

#[tokio::test]
async fn gpt_image_2_server_error_is_not_replayed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/images/generations"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({ "error": { "message": "upstream failure" } })),
        )
        .mount(&server)
        .await;

    let model = subscription(server.uri())
        .image_model("gpt-image-2")
        .unwrap();
    // `generate_image` retries retryable errors twice by default.
    let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
        .await
        .expect_err("500");
    let AiMuxError::ApiCall(detail) = &error else {
        panic!("expected ApiCall, got {error:?}");
    };
    assert_eq!(detail.status_code, Some(500));
    assert!(!detail.is_retryable);
    assert_eq!(
        requests(&server).await.len(),
        1,
        "a 500 must not be replayed"
    );
}

/// A transport whose every request fails with a reset connection.
struct ResetFetch(AtomicUsize);

#[async_trait]
impl Fetch for ResetFetch {
    async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let reset = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset");
        Err(FetchError::Io(aimux_provider::SourceError::new(&reset)))
    }
}

#[tokio::test]
async fn gpt_image_2_connection_reset_is_not_replayed() {
    let fetch = Arc::new(ResetFetch(AtomicUsize::new(0)));
    let provider = create_codex(CodexProviderSettings {
        mode: CodexMode::ChatGptAccount {
            token: Resolvable::Value("t".to_string()),
            account_id: None,
        },
        fetch: Some(fetch.clone()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.image_model("gpt-image-2").unwrap();
    let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
        .await
        .expect_err("reset");
    assert!(!error.is_retryable(), "{error:?}");
    assert_eq!(fetch.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn gpt_image_2_5_rejects_an_item_that_never_completed() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        &[
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "ig_1",
                    "type": "image_generation_call",
                    "status": "in_progress",
                    "result": PNG_B64
                }
            }),
            completed(json!([])),
        ],
    )
    .await;

    let model = subscription(server.uri())
        .image_model("gpt-image-2.5-flare")
        .unwrap();
    let error = generate_image(model.as_ref(), ImageCallOptions::new("a red fox"))
        .await
        .expect_err("incomplete item");
    assert!(
        matches!(error, AiMuxError::InvalidResponseData { .. }),
        "{error:?}"
    );
    assert!(!error.is_retryable());
    assert_eq!(requests(&server).await.len(), 1, "not replayed");
}

#[tokio::test]
async fn gpt_image_2_5_failure_events_are_errors_and_not_replayed() {
    for (name, events) in [
        (
            "error",
            vec![
                json!({ "type": "error", "error": { "code": "server_error", "message": "boom" } }),
            ],
        ),
        (
            "response.failed",
            vec![json!({
                "type": "response.failed",
                "response": { "status": "failed", "error": { "code": "server_error", "message": "boom" } }
            })],
        ),
        (
            "response.incomplete",
            vec![json!({
                "type": "response.incomplete",
                "response": { "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" } }
            })],
        ),
        (
            "completed without completed status",
            vec![json!({
                "type": "response.completed",
                "response": { "status": "in_progress", "output": [] }
            })],
        ),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, &events).await;
        let model = subscription(server.uri())
            .image_model("gpt-image-2.5-flare")
            .unwrap();
        let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
            .await
            .expect_err(name);
        assert!(matches!(error, AiMuxError::ApiCall(_)), "{name}: {error:?}");
        assert!(!error.is_retryable(), "{name}");
        assert_eq!(requests(&server).await.len(), 1, "{name}: not replayed");
    }
}

// A terminal failure event can carry output items with image payloads. The
// diagnostic keeps the allowlisted summary only: neither the raw body nor the
// parsed data may retain the bytes.
#[tokio::test]
async fn gpt_image_2_5_failure_event_keeps_image_payload_out_of_the_error() {
    // Shaped like a base64 image result; distinct from `PNG_B64`.
    let payload = LEAK_CANARY;
    let image_item = || {
        json!({
            "id": "ig_1",
            "type": "image_generation_call",
            "status": "incomplete",
            "output_format": "png",
            "result": payload
        })
    };
    for (name, event, expected) in [
        (
            "response.incomplete",
            json!({
                "type": "response.incomplete",
                "response": {
                    "status": "incomplete",
                    "incomplete_details": { "reason": "max_output_tokens" },
                    "output": [image_item()]
                }
            }),
            json!({
                "type": "response.incomplete",
                "status": "incomplete",
                "incomplete_reason": "max_output_tokens"
            }),
        ),
        (
            "response.failed",
            json!({
                "type": "response.failed",
                "response": {
                    "status": "failed",
                    "error": { "code": "server_error", "message": "boom" },
                    "output": [image_item()]
                }
            }),
            json!({
                "type": "response.failed",
                "status": "failed",
                "code": "server_error"
            }),
        ),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, &[event]).await;
        let model = subscription(server.uri())
            .image_model("gpt-image-2.5-flare")
            .unwrap();
        let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
            .await
            .expect_err(name);
        let AiMuxError::ApiCall(detail) = &error else {
            panic!("{name}: expected ApiCall, got {error:?}");
        };
        assert!(!detail.is_retryable, "{name}: not replayed");
        let body = detail.response_body.as_deref().expect("response body");
        assert!(
            !body.contains(payload),
            "{name}: payload in the response body"
        );
        assert!(
            !detail.message.contains(payload),
            "{name}: payload in message"
        );
        assert_eq!(
            detail.data.as_ref(),
            Some(&expected),
            "{name}: structured data"
        );
        assert_eq!(
            serde_json::from_str::<Value>(body).expect("summary is JSON"),
            expected,
            "{name}: response body"
        );
        assert_eq!(requests(&server).await.len(), 1, "{name}: not replayed");
    }
}

#[tokio::test]
async fn malformed_image_payloads_are_rejected_without_replay() {
    for model_id in ["gpt-image-2", "gpt-image-2.5-flare"] {
        for payload in ["", " \n", "not!base64"] {
            let server = MockServer::start().await;
            if model_id == "gpt-image-2" {
                Mock::given(method("POST"))
                    .and(path("/images/generations"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "data": [{ "b64_json": payload }]
                    })))
                    .mount(&server)
                    .await;
            } else {
                mount_sse(
                    &server,
                    &[
                        image_call_done(payload),
                        completed(json!([{
                            "type": "image_generation_call",
                            "result": payload
                        }])),
                    ],
                )
                .await;
            }
            let model = subscription(server.uri()).image_model(model_id).unwrap();
            let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
                .await
                .expect_err("invalid image must not be returned as success");
            assert!(matches!(error, AiMuxError::InvalidResponseData { .. }));
            assert!(!error.is_retryable());
            assert_eq!(requests(&server).await.len(), 1, "{model_id}: not replayed");
        }
    }
}

#[tokio::test]
async fn malformed_sse_frame_is_not_hidden_by_completed_or_replayed() {
    let server = MockServer::start().await;
    // A truncated frame can be an item carrying image bytes.
    let body = format!(
        "data: {{\"type\":\"response.output_item.done\",\"item\":{{\"result\":\"{LEAK_CANARY}\"\n\n{}",
        sse(&[image_call_done(PNG_B64), completed(json!([]))])
    );
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    let model = subscription(server.uri())
        .image_model("gpt-image-2.5-flare")
        .unwrap();
    let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
        .await
        .expect_err("malformed SSE frame");
    assert!(!error.is_retryable());
    assert!(!error.to_string().contains(LEAK_CANARY), "{error}");
    assert_eq!(requests(&server).await.len(), 1);
}

#[tokio::test]
async fn gpt_image_2_5_stream_without_completed_is_an_error() {
    let server = MockServer::start().await;
    mount_sse(&server, &[image_call_done(PNG_B64)]).await;
    let model = subscription(server.uri())
        .image_model("gpt-image-2.5-flare")
        .unwrap();
    let error = generate_image(model.as_ref(), ImageCallOptions::new("x"))
        .await
        .expect_err("truncated");
    assert!(!error.is_retryable());
    assert_eq!(requests(&server).await.len(), 1);
}
