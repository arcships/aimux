//! Rust translation of the Replicate video model tests.
//! Source: `reference/ai/packages/replicate/src/replicate-video-model.test.ts`

use aimux_media::replicate::{ReplicateProviderSettings, create_replicate};
use aimux_provider::video_model::{
    VideoCallOptions, VideoData, VideoModel, VideoOperationStatus, VideoResult,
};
use aimux_provider_utils::Resolvable;
use serde_json::{Value, json};
use std::collections::HashMap;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn start_and_poll(model: &dyn VideoModel, opts: &VideoCallOptions) -> VideoResult {
    let started = model.do_start(opts).await.unwrap();
    let VideoOperationStatus::Completed(result) =
        model.do_status(&started.operation, opts).await.unwrap()
    else {
        panic!("expected completed video operation");
    };
    result
}

async fn mock_predict_and_result(server: &MockServer, output: &Value) {
    Mock::given(method("POST"))
        .and(path("/predictions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "test-id"})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/predictions/test-id"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "succeeded", "output": output.clone()})),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn should_generate_video() {
    let server = MockServer::start().await;
    mock_predict_and_result(&server, &json!("https://cdn.replicate.com/video.mp4")).await;
    let config = ReplicateProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_replicate(config).unwrap();
    let model = provider.video("wan-lab/wan-2.1-t2v-14b");
    let r = start_and_poll(&model, &VideoCallOptions::new("A cat")).await;
    assert_eq!(r.videos.len(), 1);
    match &r.videos[0] {
        VideoData::Url { url, .. } => assert_eq!(url, "https://cdn.replicate.com/video.mp4"),
        other => panic!("expected completed video URL, got {other:?}"),
    }
}

#[tokio::test]
async fn should_pass_model_and_prompt() {
    let server = MockServer::start().await;
    mock_predict_and_result(&server, &json!("https://cdn.replicate.com/video.mp4")).await;
    let config = ReplicateProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_replicate(config).unwrap();
    let model = provider.video("wan-lab/wan-2.1-t2v-14b");
    start_and_poll(&model, &VideoCallOptions::new("A cat")).await;
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["model"], "wan-lab/wan-2.1-t2v-14b");
    assert_eq!(body["input"]["prompt"], "A cat");
}

#[tokio::test]
async fn should_pass_headers() {
    let server = MockServer::start().await;
    mock_predict_and_result(&server, &json!("https://cdn.replicate.com/video.mp4")).await;
    let mut ph = HashMap::new();
    ph.insert("Custom-Header".to_string(), "val".to_string());
    let config = ReplicateProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        headers: Some((ph).into_iter().map(|(k, v)| (k, Some(v))).collect()),
        ..Default::default()
    };
    let provider = create_replicate(config).unwrap();
    let model = provider.video("test-model");
    let mut opts = VideoCallOptions::new("test");
    let mut rh = HashMap::new();
    rh.insert("Custom-Request-Header".to_string(), "req-val".to_string());
    opts.headers = Some(rh);
    start_and_poll(&model, &opts).await;
    let requests = server.received_requests().await.unwrap();
    let h = &requests[0].headers;
    assert_eq!(h.get("authorization").unwrap(), "Token test-api-key");
    assert_eq!(h.get("custom-header").unwrap(), "val");
}

#[tokio::test]
async fn should_include_response_data() {
    let server = MockServer::start().await;
    mock_predict_and_result(&server, &json!("https://cdn.replicate.com/video.mp4")).await;
    let config = ReplicateProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_replicate(config).unwrap();
    let model = provider.video("test-model");
    let r = start_and_poll(&model, &VideoCallOptions::new("test")).await;
    assert!(r.response.timestamp.is_some());
    assert_eq!(r.response.model_id, Some("test-model".to_string()));
}
