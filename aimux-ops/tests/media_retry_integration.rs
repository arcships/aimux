//! Cross-layer integration tests covering `aimux_core::generate_image` and
//! `aimux_core::generate_video` retry, polling, download, and timeout orchestration
//! over ByteDance, MiniMax, and OpenAI-compatible media models (moved from
//! `aimux-providers` in RFC-0051 C6b).

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use aimux_core::generate_image::generate_image;
use aimux_core::generate_video::generate_video;
use aimux_provider::AiMuxError;
use aimux_provider::download::{Download, DownloadRequest, DownloadedFile};
use aimux_provider::image_model::ImageCallOptions;
use aimux_provider::video_model::{VideoCallOptions, VideoData, VideoPollOptions};
use aimux_provider_utils::{Fetch, FetchError, FetchRequest, FetchResponse, Resolvable};
use aimux_providers::openai_compatible::{
    OpenAICompatibleProvider, OpenAICompatibleProviderSettings, create_openai_compatible,
};
use aimux_providers::{
    ByteDanceProvider, ByteDanceProviderSettings, MiniMaxProvider, MiniMaxProviderSettings,
    create_bytedance, create_minimax,
};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const MINIMAX_TASK_ID: &str = "424010985738629";
const VIDEO_BYTES: &[u8] = b"video bytes";

fn bytedance_provider(server: &MockServer) -> ByteDanceProvider {
    create_bytedance(ByteDanceProviderSettings {
        base_url: Some(format!("{}/relay/api/v3/", server.uri())),
        api_key: Some(Resolvable::from("mock-key".to_owned())),
        ..Default::default()
    })
    .unwrap()
}

fn minimax_provider(base_url: &str) -> MiniMaxProvider {
    create_minimax(MiniMaxProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        base_url: Some(base_url.to_string()),
        ..Default::default()
    })
    .unwrap()
}

fn compatible_provider(server: &MockServer) -> OpenAICompatibleProvider {
    create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "gateway".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: Some("fixture-key".into()),
        ..Default::default()
    })
    .unwrap()
}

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

fn fast_video_options(prompt: &str) -> VideoCallOptions {
    let mut options = VideoCallOptions::new(prompt);
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(10_000),
    });
    options
}

fn minimax_succeeded_task(video_url: &str) -> Value {
    json!({
        "task": {
            "id": MINIMAX_TASK_ID,
            "model": "MiniMax-H3",
            "status": "succeeded",
            "content": {"url": video_url},
            "resolution": "768P",
            "duration": 4,
            "ratio": "16:9",
            "usage": {"total_seconds": 4}
        }
    })
}

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

/// The rate-limit flag reaches Core: it replays the create once, while a
/// server error is returned after one attempt.
#[tokio::test]
async fn bytedance_core_retries_a_rate_limited_create_but_not_a_server_error() {
    for (status, posts) in [(429, 2), (500, 1)] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"error":{"message":"busy"}})),
            )
            .mount(&server)
            .await;
        let mut call = ImageCallOptions::new("cat");
        call.max_retries = Some(1);
        assert!(
            generate_image(&bytedance_provider(&server).image("seedream"), call)
                .await
                .is_err()
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            posts,
            "image create {status}"
        );
    }
}

/// When every download attempt fails the error is terminal: the billed
/// generation is never submitted a second time.
#[tokio::test]
async fn bytedance_exhausted_download_failures_do_not_resubmit_the_generation() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/relay/api/v3/images/generations"))
        .and(header("authorization", "Bearer mock-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":[{"url":format!("{}/asset", server.uri())}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/asset"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let mut call = ImageCallOptions::new("cat");
    call.max_retries = Some(2);
    let error = generate_image(&bytedance_provider(&server).image("seedream"), call)
        .await
        .unwrap_err();
    assert!(!error.is_retryable());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/asset")
            .count(),
        3
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/relay/api/v3/images/generations")
            .count(),
        1
    );
}

#[tokio::test]
async fn minimax_video_is_created_queried_and_downloaded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/video_generation"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"task_id": MINIMAX_TASK_ID})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v2/query/video_generation/{MINIMAX_TASK_ID}"
        )))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "task": {"id": MINIMAX_TASK_ID, "status": "running"}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v2/query/video_generation/{MINIMAX_TASK_ID}"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(minimax_succeeded_task("https://cdn.example.com/out.mp4")),
        )
        .mount(&server)
        .await;

    // A chat base URL with `/v1`: the media paths replace it.
    let model = minimax_provider(&format!("{}/v1", server.uri())).video("MiniMax-H3");
    let downloads = Arc::new(Mutex::new(Vec::new()));
    let mut options = fast_video_options("一只猫在弹钢琴");
    options.duration = Some(6);
    options.aspect_ratio = Some("9:16".parse().unwrap());
    options.download = Some(recording_download(downloads.clone()));
    let result = generate_video(&model, options).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    let create = requests
        .iter()
        .find(|r| r.url.path() == "/v2/video_generation")
        .unwrap();
    assert_eq!(
        body_of(create),
        json!({
            "model": "MiniMax-H3",
            "content": [{"type": "text", "text": "一只猫在弹钢琴"}],
            "resolution": "768P",
            "duration": 6,
            "ratio": "9:16",
            "response_format": "task",
        })
    );

    assert_eq!(
        *downloads.lock().unwrap(),
        ["https://cdn.example.com/out.mp4"]
    );
    match &result.videos[0] {
        VideoData::Binary { data, .. } => assert_eq!(data, VIDEO_BYTES),
        other => panic!("expected the downloaded video, got {other:?}"),
    }
    let metadata = &result.provider_metadata.as_ref().unwrap()["minimax"];
    assert_eq!(metadata["taskId"], MINIMAX_TASK_ID);
    assert_eq!(metadata["ratio"], "16:9");
}

#[tokio::test]
async fn minimax_a_failed_create_is_not_sent_again() {
    for status in [500, 502] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v2/video_generation"))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "type": "error",
                "error": {"type": "server_error", "message": "internal error (1000)", "http_code": "500"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let model = minimax_provider(&server.uri()).video("MiniMax-H3");
        let error = generate_video(&model, fast_video_options("x"))
            .await
            .unwrap_err();
        let AiMuxError::ApiCall(detail) = &error else {
            panic!("expected an API call error, got {error:?}");
        };
        assert!(!detail.is_retryable);
        assert_eq!(detail.message, "internal error (1000)");
        assert_eq!(detail.provider_code.as_deref(), Some("server_error"));
    }
}

#[tokio::test]
async fn minimax_a_create_without_task_id_is_not_sent_again() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/video_generation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let model = minimax_provider(&server.uri()).video("MiniMax-H3");
    let error = generate_video(&model, fast_video_options("x"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, AiMuxError::InvalidResponseData { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn minimax_a_rate_limited_create_is_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/video_generation"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after-ms", "0")
                .set_body_json(json!({
                    "type": "error",
                    "error": {"type": "rate_limit_error", "message": "rate limit (1002)"}
                })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/video_generation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"task_id": MINIMAX_TASK_ID})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v2/query/video_generation/{MINIMAX_TASK_ID}"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(minimax_succeeded_task("https://cdn.example.com/out.mp4")),
        )
        .mount(&server)
        .await;
    let model = minimax_provider(&server.uri()).video("MiniMax-H3");
    let mut options = fast_video_options("x");
    options.download = Some(recording_download(Arc::default()));
    generate_video(&model, options).await.unwrap();
    let creates = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v2/video_generation")
        .count();
    assert_eq!(creates, 2);
}

#[tokio::test]
async fn minimax_a_transient_query_failure_is_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/video_generation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"task_id": MINIMAX_TASK_ID})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v2/query/video_generation/{MINIMAX_TASK_ID}"
        )))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after-ms", "0")
                .set_body_json(json!({"type": "error", "error": {"message": "busy"}})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v2/query/video_generation/{MINIMAX_TASK_ID}"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(minimax_succeeded_task("https://cdn.example.com/out.mp4")),
        )
        .mount(&server)
        .await;
    let model = minimax_provider(&server.uri()).video("MiniMax-H3");
    let mut options = fast_video_options("x");
    options.download = Some(recording_download(Arc::default()));
    generate_video(&model, options).await.unwrap();
}

#[tokio::test]
async fn minimax_a_failed_image_generation_is_not_sent_again() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "type": "error", "error": {"type": "server_error", "message": "internal error"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = minimax_provider(&server.uri()).image("MiniMax-H3-Image");
    let error = generate_image(&model, ImageCallOptions::new("x"))
        .await
        .unwrap_err();
    assert!(!error.is_retryable(), "{error:?}");
}

#[tokio::test]
async fn minimax_a_failed_image_download_does_not_generate_again() {
    let server = MockServer::start().await;
    let image_url = format!("{}/files/gone.jpg", server.uri());
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"url": image_url}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/gone.jpg"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let model = minimax_provider(&server.uri()).image("MiniMax-H3-Image");
    let error = generate_image(&model, ImageCallOptions::new("x"))
        .await
        .unwrap_err();
    assert!(!error.is_retryable(), "{error:?}");
}

#[tokio::test]
async fn openai_compatible_core_does_not_resubmit_failed_creation() {
    for response in [
        ResponseTemplate::new(503)
            .set_body_json(json!({"error":{"message":"accepted then failed"}})),
        ResponseTemplate::new(200).set_body_json(json!({"status":"queued"})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"id":"task","status":"failed","error":"no capacity"})),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let error = generate_video(
            &compatible_provider(&server).video("test"),
            VideoCallOptions::new("cat"),
        )
        .await
        .unwrap_err();
        assert!(!error.is_retryable());
    }
}

/// A rate-limited create queued no task, so replaying it is safe and Core
/// does so. Every other create failure stays a single attempt.
#[tokio::test]
async fn openai_compatible_core_replays_only_rate_limited_creations() {
    for (status, posts) in [(429, 2), (500, 1)] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/videos"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"error":{"message":"busy"}})),
            )
            .mount(&server)
            .await;
        let mut options = VideoCallOptions::new("cat");
        options.max_retries = Some(1);
        assert!(
            generate_video(&compatible_provider(&server).video("m"), options)
                .await
                .is_err()
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            posts,
            "HTTP {status}"
        );
    }
}

#[tokio::test]
async fn openai_compatible_query_failures_remain_retryable_without_resubmitting_creation() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/videos"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"task"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/v1/videos/task"))
        .respond_with(
            ResponseTemplate::new(503).set_body_json(json!({"error":{"message":"temporary"}})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let mut options = VideoCallOptions::new("cat");
    options.max_retries = Some(1);
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(5000),
    });
    assert!(
        generate_video(&compatible_provider(&server).video("m"), options)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn openai_compatible_transport_timeout_is_not_replayed() {
    struct TimeoutFetch(AtomicUsize);
    #[async_trait::async_trait]
    impl Fetch for TimeoutFetch {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(FetchError::Timeout)
        }
    }
    let fetch = Arc::new(TimeoutFetch(AtomicUsize::new(0)));
    let provider = create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "gateway".into(),
        base_url: "https://gateway.example/v1".into(),
        fetch: Some(fetch.clone()),
        ..Default::default()
    })
    .unwrap();
    let error = generate_video(&provider.video("m"), VideoCallOptions::new("x"))
        .await
        .unwrap_err();
    assert!(!error.is_retryable());
    assert_eq!(fetch.0.load(Ordering::SeqCst), 1);
}
