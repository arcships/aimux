//! Compatible gateway video protocol and credential-boundary regressions (#530).
use std::collections::HashMap;

use aimux_core::generate_video::generate_video;
use aimux_provider::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider::video_model::{
    VideoCallOptions, VideoData, VideoFile, VideoFileData, VideoFrameImage, VideoFrameType,
    VideoModel, VideoOperationStatus, VideoPollOptions,
};
use aimux_providers::openai_compatible::{
    OpenAICompatibleProvider, OpenAICompatibleProviderSettings, create_openai_compatible,
};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn provider(server: &MockServer) -> OpenAICompatibleProvider {
    create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "gateway".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: Some("fixture-key".into()),
        ..Default::default()
    })
    .unwrap()
}

/// The same gateway behind an `api-version` query parameter, as Azure-style
/// relays and some compatible gateways authenticate.
fn provider_with_api_version(server: &MockServer) -> OpenAICompatibleProvider {
    create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "gateway".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: Some("fixture-key".into()),
        query_params: Some(HashMap::from([(
            "api-version".to_string(),
            "2024-01".to_string(),
        )])),
        ..Default::default()
    })
    .unwrap()
}
fn image(bytes: &[u8]) -> VideoFile {
    VideoFile::File {
        media_type: "image/png".into(),
        data: VideoFileData::Binary(bytes.to_vec()),
    }
}
async fn status(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/v1/videos/task"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn multipart_maps_standard_fields_and_repeated_reference_files() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/videos"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":"task","status":"queued"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let p = provider(&server);
    let model = p.video_model("minimax-h3").unwrap().unwrap();
    assert_eq!(model.provider(), "gateway.video");
    let mut options = VideoCallOptions::new("a moving cat");
    options.duration = Some(4);
    options.resolution = Some("1344x768".parse().unwrap());
    // Deliberately reversed input: the wire is first, then last.
    options.frame_images = Some(vec![
        VideoFrameImage {
            frame_type: VideoFrameType::LastFrame,
            image: image(b"last"),
        },
        VideoFrameImage {
            frame_type: VideoFrameType::FirstFrame,
            image: image(b"first"),
        },
    ]);
    options.provider_options.insert(
        "gateway".into(),
        json!({
            "extra_params": {"task":"fl2va","duration":4,"frame_indices":[0,-1]},
            "width": 1344, "flow_shift": 2.5, "custom": "literal"
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    assert_eq!(
        model.do_start(&options).await.unwrap().operation,
        json!({"id":"task"})
    );
    let requests = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&requests[0].body);
    assert_eq!(body.matches("name=\"input_references\"").count(), 2);
    assert!(!body.contains("name=\"input_reference\""));
    assert!(body.find("first").unwrap() < body.find("last").unwrap());
    for (field, value) in [
        ("model", "minimax-h3"),
        ("prompt", "a moving cat"),
        ("seconds", "4"),
        ("size", "1344x768"),
        ("width", "1344"),
        ("flow_shift", "2.5"),
        ("custom", "literal"),
    ] {
        assert!(
            body.contains(&format!("name=\"{field}\"\r\n\r\n{value}\r\n")),
            "{body}"
        );
    }
    assert!(body.contains("\"frame_indices\":[0,-1]"));
}

#[tokio::test]
async fn single_reference_uses_the_singular_field() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/videos"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":"task","status":"queued"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut options = VideoCallOptions::new("a moving cat");
    options.image = Some(image(b"first"));
    provider(&server)
        .video("m")
        .do_start(&options)
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&requests[0].body);
    // vLLM-Omni reads one file from `input_reference`; a repeated plural part
    // would leave it unset.
    assert_eq!(body.matches("name=\"input_reference\"").count(), 1);
    assert!(!body.contains("name=\"input_references\""));
}

#[tokio::test]
async fn core_does_not_resubmit_failed_creation() {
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
            &provider(&server).video("test"),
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
async fn core_replays_only_rate_limited_creations() {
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
            generate_video(&provider(&server).video("m"), options)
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
async fn pending_status_aliases_and_terminal_errors() {
    for state in [
        "queued",
        "pending",
        "processing",
        "in_progress",
        "running",
        // A gateway alias the model does not know keeps polling instead of
        // failing the task; the poll timeout bounds it.
        "gateway_alias",
    ] {
        let server = MockServer::start().await;
        status(&server, json!({"id":"task","status":state})).await;
        assert!(matches!(
            provider(&server)
                .video("m")
                .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
                .await
                .unwrap(),
            VideoOperationStatus::Pending
        ));
    }
    for state in ["failed", "cancelled", "canceled", "expired", "error"] {
        let server = MockServer::start().await;
        status(
            &server,
            json!({"id":"task","status":state,"error":{"message":"provider detail", "code":"quota"}}),
        )
        .await;
        let error = provider(&server)
            .video("m")
            .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
            .await
            .unwrap_err();
        assert!(!error.is_retryable());
        let AiMuxError::ApiCall(detail) = &error else {
            panic!("{state}")
        };
        assert_eq!(detail.provider_code.as_deref(), Some(state));
        assert!(error.to_string().contains("provider detail"));
        assert!(error.to_string().contains("quota"));
    }
}

#[tokio::test]
async fn foreign_absolute_url_is_returned_without_downloading() {
    let server = MockServer::start().await;
    let asset = MockServer::start().await;
    let url = format!("{}/public.mp4", asset.uri());
    status(&server, json!({"id":"task","status":"completed","url":url})).await;
    let VideoOperationStatus::Completed(result) = provider(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Url { url: actual, .. } if actual == &url));
    assert!(asset.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn same_origin_absolute_url_is_downloaded_with_credentials() {
    let server = MockServer::start().await;
    let url = format!("{}/files/movie.mp4", server.uri());
    status(&server, json!({"id":"task","status":"completed","url":url})).await;
    Mock::given(method("GET"))
        .and(path("/files/movie.mp4"))
        .and(query_param("api-version", "2024-01"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
}

/// A plain query on a same-origin absolute URL does not make it a presigned
/// target: the configured parameter the URL lacks is appended after the query
/// bytes it carries and the configured credential is sent. A query the gateway
/// added for its own reasons must not turn a credentialed asset into an
/// unauthenticated request.
#[tokio::test]
async fn plain_query_absolute_url_is_downloaded_with_credentials() {
    let server = MockServer::start().await;
    let url = format!("{}/files/movie.mp4?v=2", server.uri());
    status(&server, json!({"id":"task","status":"completed","url":url})).await;
    Mock::given(method("GET"))
        .and(path("/files/movie.mp4"))
        .and(query_param("v", "2"))
        .and(query_param("api-version", "2024-01"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
    let requests = server.received_requests().await.unwrap();
    let download = requests
        .iter()
        .find(|request| request.url.path() == "/files/movie.mp4")
        .unwrap();
    assert_eq!(download.url.query(), Some("v=2&api-version=2024-01"));
}

/// Rejects any request whose path and query differ from `target` in any way:
/// an added, replaced, reordered or re-encoded parameter, or a different path,
/// does not match.
struct ExactTarget(String);

impl wiremock::Match for ExactTarget {
    fn matches(&self, request: &wiremock::Request) -> bool {
        let actual = match request.url.query() {
            Some(query) => format!("{}?{query}", request.url.path()),
            None => request.url.path().to_owned(),
        };
        actual == self.0
    }
}

#[tokio::test]
async fn relative_asset_keeps_the_gateway_query_parameters() {
    let server = MockServer::start().await;
    status(
        &server,
        json!({
            "id":"task",
            "status":"succeeded",
            "url":"assets/movie.mp4?Expires=1"
        }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/v1/assets/movie.mp4"))
        // The gateway's configured parameter is added next to the query the
        // response's own URL carried.
        .and(query_param("api-version", "2024-01"))
        .and(query_param("Expires", "1"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
}

/// A relative reference that already carries a configured parameter keeps the
/// value the gateway sent: the configured parameter is neither appended again
/// nor replaced, and the credential is still attached.
#[tokio::test]
async fn relative_asset_keeps_a_received_configured_parameter() {
    let server = MockServer::start().await;
    status(
        &server,
        json!({
            "id":"task",
            "status":"completed",
            "url":"assets/movie.mp4?api-version=2023-01"
        }),
    )
    .await;
    let target = "/v1/assets/movie.mp4?api-version=2023-01";
    Mock::given(method("GET"))
        .and(ExactTarget(target.into()))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
}

/// A result URL that authenticates itself is a presigned target. The fixture
/// only answers the exact path and query it was given, so adding, replacing,
/// reordering or re-encoding a parameter, or attaching a second credential,
/// fails the download instead of being tolerated.
#[tokio::test]
async fn signed_result_target_is_requested_exactly_as_received() {
    let server = MockServer::start().await;
    let target = "/files/movie.mp4?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={{SECRET_7tlqstmj}}&response-content-disposition=attachment%3B%20filename%3D%22movie.mp4%22";
    status(
        &server,
        json!({"id":"task","status":"completed","url": format!("{}{target}", server.uri())}),
    )
    .await;
    Mock::given(method("GET"))
        .and(ExactTarget(target.into()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
    let requests = server.received_requests().await.unwrap();
    let download = requests
        .iter()
        .find(|request| request.url.path() == "/files/movie.mp4")
        .unwrap();
    assert_eq!(
        download.url.query(),
        Some(&target[target.find('?').unwrap() + 1..])
    );
    assert!(!download.headers.contains_key("authorization"));
}

/// An absolute result URL whose query authenticates it is a presigned target:
/// this one uses an Akamai token (`hdnts`), a name the signature list knows, and
/// the fixture answers only the received path and query. Appending
/// `api-version`, re-encoding the pairs or attaching a credential fails the
/// download.
#[tokio::test]
async fn token_authenticated_target_is_requested_exactly_as_received() {
    let server = MockServer::start().await;
    let target = "/files/movie.mp4?hdnts=exp=1700000000~hmac=abc&response-content-type=video%2Fmp4";
    status(
        &server,
        json!({"id":"task","status":"completed","url": format!("{}{target}", server.uri())}),
    )
    .await;
    Mock::given(method("GET"))
        .and(ExactTarget(target.into()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
    let requests = server.received_requests().await.unwrap();
    let download = requests
        .iter()
        .find(|request| request.url.path() == "/files/movie.mp4")
        .unwrap();
    assert_eq!(
        download.url.query(),
        Some(&target[target.find('?').unwrap() + 1..])
    );
    assert!(!download.headers.contains_key("authorization"));
}

/// A relative signed asset is resolved against the base and keeps its own
/// path and query, without the gateway's configured parameters.
#[tokio::test]
async fn relative_signed_target_is_resolved_and_preserved() {
    let server = MockServer::start().await;
    let raw = "assets/movie.mp4?X-Amz-Signature=abc%2Fdef&X-Amz-Expires=900";
    let target = "/v1/assets/movie.mp4?X-Amz-Signature=abc%2Fdef&X-Amz-Expires=900";
    status(
        &server,
        json!({"id":"task","status":"succeeded","url": raw}),
    )
    .await;
    Mock::given(method("GET"))
        .and(ExactTarget(target.into()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider_with_api_version(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
    let requests = server.received_requests().await.unwrap();
    let download = requests
        .iter()
        .find(|request| request.url.path() == "/v1/assets/movie.mp4")
        .unwrap();
    assert_eq!(
        download.url.query(),
        Some(&target[target.find('?').unwrap() + 1..])
    );
    assert!(!download.headers.contains_key("authorization"));
}

#[tokio::test]
async fn relative_and_default_content_are_downloaded_with_credentials() {
    for (url, expected_path) in [
        (None, "/v1/videos/task/content"),
        (Some("assets/movie.mp4"), "/v1/assets/movie.mp4"),
        (Some("/files/movie.mp4"), "/files/movie.mp4"),
    ] {
        let server = MockServer::start().await;
        let mut body = json!({"id":"task","status":"succeeded"});
        if let Some(url) = url {
            body["url"] = json!(url);
        }
        status(&server, body).await;
        Mock::given(method("GET"))
            .and(path(expected_path))
            .and(header("authorization", "Bearer fixture-key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(b"video".to_vec())
                    .insert_header("content-type", "video/webm"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let VideoOperationStatus::Completed(result) = provider(&server)
            .video("m")
            .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
            .await
            .unwrap()
        else {
            panic!()
        };
        assert!(
            matches!(&result.videos[0], VideoData::Binary { data, media_type } if data == b"video" && media_type == "video/webm")
        );
    }
}

#[tokio::test]
async fn invalid_asset_urls_are_not_credentialed_requests() {
    for url in [
        "file:///etc/passwd",
        "data:video/mp4;base64,eA==",
        "ftp://example.com/movie",
        "//example.com/movie",
        "\\\\example.com/movie",
        "http://user:secret@example.com/movie",
        "",
        " http://example.com/movie",
    ] {
        let server = MockServer::start().await;
        status(&server, json!({"id":"task","status":"completed","url":url})).await;
        let error = provider(&server)
            .video("m")
            .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
            .await
            .unwrap_err();
        assert!(!error.is_retryable(), "{url}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn non_string_asset_url_is_rejected() {
    let server = MockServer::start().await;
    status(&server, json!({"id":"task","status":"completed","url":42})).await;
    let error = provider(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap_err();
    assert!(!error.is_retryable());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn credentialed_redirect_cannot_reach_a_private_foreign_origin() {
    let server = MockServer::start().await;
    let foreign = MockServer::start().await;
    status(&server, json!({"id":"task","status":"completed"})).await;
    Mock::given(path("/v1/videos/task/content"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/stolen", foreign.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        provider(&server)
            .video("m")
            .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
            .await
            .is_err()
    );
    assert!(foreign.received_requests().await.unwrap().is_empty());
}

/// A transient content-download failure is retried inside the provider, so a
/// billed task whose result is briefly unavailable still returns its video.
#[tokio::test]
async fn transient_content_download_failures_are_retried() {
    let server = MockServer::start().await;
    status(&server, json!({"id":"task","status":"completed"})).await;
    Mock::given(method("GET"))
        .and(path("/v1/videos/task/content"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/videos/task/content"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let VideoOperationStatus::Completed(result) = provider(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(&result.videos[0], VideoData::Binary { data, .. } if data == b"video"));
}

/// When every attempt fails the download error is terminal: the completed
/// task is not polled again for a result the gateway cannot serve.
#[tokio::test]
async fn exhausted_content_download_failures_are_not_retryable() {
    let server = MockServer::start().await;
    status(&server, json!({"id":"task","status":"completed"})).await;
    Mock::given(method("GET"))
        .and(path("/v1/videos/task/content"))
        .respond_with(ResponseTemplate::new(503))
        .expect(3)
        .mount(&server)
        .await;
    let error = provider(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap_err();
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn query_failures_remain_retryable_without_resubmitting_creation() {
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
        generate_video(&provider(&server).video("m"), options)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn invalid_reference_options_fail_before_submission() {
    let server = MockServer::start().await;
    let mut options = VideoCallOptions::new("cat");
    options.image = Some(image(b"first"));
    options.frame_images = Some(vec![VideoFrameImage {
        frame_type: VideoFrameType::FirstFrame,
        image: image(b"duplicate"),
    }]);
    assert!(
        provider(&server)
            .video("m")
            .do_start(&options)
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn mismatched_task_id_is_rejected() {
    let server = MockServer::start().await;
    status(&server, json!({"id":"other","status":"queued"})).await;
    assert!(
        provider(&server)
            .video("m")
            .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transport_timeout_is_not_replayed() {
    use aimux_provider_utils::{Fetch, FetchError, FetchRequest, FetchResponse};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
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

#[tokio::test]
async fn task_identifiers_cannot_escape_the_task_path() {
    use aimux_providers::test_support::mock_fetch::{Canned, MockFetch};
    for (id, encoded) in [
        ("../other?x=1", "%2E%2E%2Fother%3Fx%3D1"),
        ("..", "%252E%252E"),
    ] {
        let fetch = MockFetch::new(vec![Canned::json(&json!({"id":id,"status":"queued"}))]);
        let provider = create_openai_compatible(OpenAICompatibleProviderSettings {
            name: "gateway".into(),
            base_url: "https://gateway.example/v1".into(),
            fetch: Some(fetch.transport()),
            ..Default::default()
        })
        .unwrap();
        provider
            .video("m")
            .do_status(&json!({"id":id}), &VideoCallOptions::new("x"))
            .await
            .unwrap();
        assert_eq!(
            fetch.seen()[0].url,
            format!("https://gateway.example/v1/videos/{encoded}")
        );
    }
}

#[tokio::test]
async fn same_origin_content_redirect_keeps_credentials() {
    let server = MockServer::start().await;
    status(&server, json!({"id":"task","status":"completed"})).await;
    Mock::given(path("/v1/videos/task/content"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/asset"))
        .mount(&server)
        .await;
    Mock::given(path("/asset"))
        .and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"video".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let result = provider(&server)
        .video("m")
        .do_status(&json!({"id":"task"}), &VideoCallOptions::new("x"))
        .await
        .unwrap();
    assert!(matches!(result, VideoOperationStatus::Completed(_)));
}
