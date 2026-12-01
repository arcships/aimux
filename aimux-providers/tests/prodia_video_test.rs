//! Rust translation of the Prodia video model tests.
//! Source: `reference/ai/packages/prodia/src/prodia-video-model.test.ts`

use aimux_core::generate_video::generate_video;
use aimux_provider::download::{Download, DownloadRequest, DownloadedFile};
use aimux_provider::video_model::VideoCallOptions;
use aimux_provider_utils::Resolvable;
use aimux_providers::{ProdiaProviderSettings, create_prodia};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fast_poll() -> Option<aimux_provider::video_model::VideoPollOptions> {
    Some(aimux_provider::video_model::VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(10_000),
    })
}

fn options(p: &str) -> VideoCallOptions {
    let mut o = VideoCallOptions::new(p);
    o.poll = fast_poll();
    o.download = Some(recording_download(Arc::default()));
    o
}

/// The bytes the test download returns for every video URL.
const VIDEO_BYTES: &[u8] = b"video bytes";

/// A download that fetches nothing: it records each URL `generate_video`
/// asks for and returns [`VIDEO_BYTES`].
fn recording_download(requests: Arc<Mutex<Vec<String>>>) -> Download {
    Download::new(move |request: DownloadRequest| {
        requests.lock().unwrap().push(request.url);
        async {
            Ok(DownloadedFile {
                data: VIDEO_BYTES.to_vec(),
                media_type: None,
            })
        }
    })
}

async fn mock_job_and_result(server: &MockServer, result: &Value) {
    Mock::given(method("POST"))
        .and(path("/job"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"job": "test-job-id"})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/test-job-id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(result.clone()))
        .mount(server)
        .await;
}

#[tokio::test]
async fn should_generate_video() {
    let server = MockServer::start().await;
    mock_job_and_result(
        &server,
        &json!({"status": "done", "videoUrl": "https://cdn.prodia.com/video.mp4"}),
    )
    .await;
    let config = ProdiaProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_prodia(config).unwrap();
    let model = provider.video("svd-xt");
    let r = generate_video(&model, options("A cat")).await.unwrap();
    assert_eq!(r.videos.len(), 1);
}

#[tokio::test]
async fn should_pass_model_type_and_prompt() {
    let server = MockServer::start().await;
    mock_job_and_result(
        &server,
        &json!({"status": "done", "videoUrl": "https://cdn.prodia.com/video.mp4"}),
    )
    .await;
    let config = ProdiaProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_prodia(config).unwrap();
    let model = provider.video("svd-xt");
    generate_video(&model, options("A cat")).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["type"], "svd-xt");
    assert_eq!(body["config"]["prompt"], "A cat");
}

#[tokio::test]
async fn should_pass_headers() {
    let server = MockServer::start().await;
    mock_job_and_result(
        &server,
        &json!({"status": "done", "videoUrl": "https://cdn.prodia.com/video.mp4"}),
    )
    .await;
    let mut ph = HashMap::new();
    ph.insert("Custom-Header".to_string(), "val".to_string());
    let config = ProdiaProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        headers: Some((ph).into_iter().map(|(k, v)| (k, Some(v))).collect()),
        ..Default::default()
    };
    let provider = create_prodia(config).unwrap();
    let model = provider.video("svd-xt");
    let mut opts = options("test");
    let mut rh = HashMap::new();
    rh.insert("Custom-Request-Header".to_string(), "req-val".to_string());
    opts.headers = Some(rh);
    generate_video(&model, opts).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let h = &requests[0].headers;
    assert_eq!(h.get("x-prodia-key").unwrap(), "test-api-key");
    assert_eq!(h.get("custom-header").unwrap(), "val");
}

#[tokio::test]
async fn should_include_response_data() {
    let server = MockServer::start().await;
    mock_job_and_result(
        &server,
        &json!({"status": "done", "videoUrl": "https://cdn.prodia.com/video.mp4"}),
    )
    .await;
    let config = ProdiaProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_prodia(config).unwrap();
    let model = provider.video("svd-xt");
    let r = generate_video(&model, options("test")).await.unwrap();
    assert!(r.response.timestamp.is_some());
    assert_eq!(r.response.model_id, Some("svd-xt".to_string()));
}
