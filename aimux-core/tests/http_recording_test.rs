//! Recording coverage for the single-exchange HTTP transport via
//! `DiagnosticScope` and `RecorderFetchObserver` (moved from
//! `aimux-provider-utils/tests/http_recording_test.rs` under RFC-0044 C3).

use std::sync::Arc;
use std::time::Duration;

use aimux_core::recording::{
    self, JsonlRecorder, OutcomeRecord, OutcomeStatus, Recorder, RecorderFetchObserver, Recording,
};
use aimux_provider_utils::{
    DiagnosticScope, FetchObserver, HttpRequest, ProviderErrorParts,
    create_json_error_response_handler, create_json_response_handler, post_json_to_api,
};
use serde::Deserialize;
use serde_json::json;
use serial_test::serial;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Deserialize)]
struct Reply {
    #[allow(dead_code)]
    ok: bool,
}

fn failed() -> aimux_provider_utils::ResponseHandler<aimux_provider::AiMuxError> {
    create_json_error_response_handler(|_| ProviderErrorParts {
        message: "request failed".into(),
        provider_code: None,
    })
}

fn recorder(tag: &str) -> (Arc<dyn Recorder>, std::path::PathBuf) {
    let directory =
        std::env::temp_dir().join(format!("aimux-rfc44-c3-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    (Arc::new(JsonlRecorder::new(&directory)), directory)
}

fn scope_for(call_id: &str, recorder: Arc<dyn Recorder>) -> DiagnosticScope {
    let observer: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder));
    DiagnosticScope::new(call_id, vec![observer])
}

fn request_with_signal(
    url: String,
    call_id: &str,
    abort_signal: Option<aimux_provider::AbortSignal>,
) -> HttpRequest {
    HttpRequest {
        url,
        headers: vec![
            ("authorization".into(), "Bearer secret".into()),
            ("x-custom".into(), "visible".into()),
        ],
        abort_signal,
        call_id: Some(call_id.into()),
        ..Default::default()
    }
}

fn request(url: String, call_id: &str) -> HttpRequest {
    request_with_signal(url, call_id, None)
}

fn finish_call(recorder: &dyn Recorder, call_id: &str) {
    use aimux_provider::language_model_message::LanguageModelMessage;
    use aimux_provider::options::CallOptions;

    recorder.record_input(
        call_id,
        &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
        "openai",
        "gpt-test",
    );
    recorder.record_outcome(
        call_id,
        &OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            error: None,
            error_value: None,
            decision_result: None,
            usage: None,
        },
    );
    recorder.record_transport_closed(call_id);
    recorder.flush();
}

fn read_recording(directory: &std::path::Path) -> Recording {
    let path = directory.join("recordings.jsonl");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Some(line) = text.lines().next()
            && let Ok(recording) = serde_json::from_str(line)
        {
            return recording;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "recording was not flushed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
#[serial]
async fn records_layered_headers_with_transport_precedence_and_redaction() {
    use aimux_provider_utils::{HttpBody, post_to_api_with_header_layers};
    use wiremock::matchers::{header, header_exists};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/layered"))
        .and(header("x-test", "latest"))
        .and(header("authorization", "Bearer sentinel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(header_exists("x-deleted"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let (recorder, directory) = recorder("layered");
    let request = HttpRequest {
        headers: Vec::new(),
        ..request(format!("{}/layered", server.uri()), "call-layered")
    };
    let provider = [
        ("X-Test".into(), Some("older".into())),
        ("X-Deleted".into(), Some("older".into())),
        ("Authorization".into(), Some("Bearer sentinel".into())),
    ]
    .into_iter()
    .collect();
    let call = [
        ("X-Test".into(), Some("overridden".into())),
        ("x-test".into(), Some("latest".into())),
        ("x-deleted".into(), None),
    ]
    .into_iter()
    .collect();
    DiagnosticScope::scope(
        Some(scope_for("call-layered", recorder.clone())),
        post_to_api_with_header_layers(
            request,
            Some(Arc::from([provider, call])),
            HttpBody::Json(json!({"prompt":"hi"})),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-layered");

    let recording = read_recording(&directory);
    let headers = &recording.exchanges[0].request.headers;
    assert_eq!(
        headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str()),
        Some("[REDACTED]")
    );
    assert_eq!(
        headers
            .iter()
            .find(|(k, _)| k == "x-test")
            .map(|(_, v)| v.as_str()),
        Some("latest")
    );
    assert!(headers.iter().all(|(k, _)| k != "x-deleted"));
    assert_eq!(
        headers
            .iter()
            .find(|(k, _)| k == "content-type")
            .map(|(_, v)| v.as_str()),
        Some("application/json")
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "user-agent" && v.contains("ai-sdk-provider-utils/"))
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
#[serial]
async fn one_helper_call_records_one_finalized_exchange() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/call"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "session=secret")
                .set_body_json(json!({"ok": true})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (recorder, directory) = recorder("success");
    recording::init_recording(Some(recorder.clone()));

    DiagnosticScope::scope(
        Some(scope_for("call-1", recorder.clone())),
        post_json_to_api(
            request(format!("{}/call", server.uri()), "call-1"),
            json!({"api_key": "secret", "prompt": "hi"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-1");

    let recording = read_recording(&directory);
    assert_eq!(recording.exchanges.len(), 1);
    let exchange = &recording.exchanges[0];
    assert!(exchange.finalized);
    assert_eq!(exchange.attempt, 1);
    assert_eq!(
        exchange
            .request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .1,
        "[REDACTED]"
    );
    let response = exchange.response.as_ref().unwrap();
    assert_eq!(response.status, 200);
    assert!(response.body.as_deref().unwrap().contains("true"));
    assert_eq!(
        response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
            .unwrap()
            .1,
        "[REDACTED]"
    );

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
#[serial]
async fn provider_auth_headers_are_recorded_redacted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/call"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;
    let (recorder, directory) = recorder("provider-auth-headers");
    recording::init_recording(Some(recorder.clone()));

    let mut request = request(format!("{}/call", server.uri()), "call-auth");
    request
        .headers
        .push(("X-Prodia-Key".into(), "prodia-secret".into()));
    request
        .headers
        .push(("Ocp-Apim-Subscription-Key".into(), "azure-secret".into()));
    DiagnosticScope::scope(
        Some(scope_for("call-auth", recorder.clone())),
        post_json_to_api(
            request,
            json!({"prompt": "hi"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-auth");

    let recording = read_recording(&directory);
    let headers = &recording.exchanges[0].request.headers;
    for name in ["X-Prodia-Key", "Ocp-Apim-Subscription-Key"] {
        let (_, value) = headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} missing from the recording"));
        assert_eq!(value, "[REDACTED]", "{name}");
    }
    let stored = std::fs::read_to_string(directory.join("recordings.jsonl")).unwrap();
    assert!(!stored.contains("prodia-secret"), "{stored}");
    assert!(!stored.contains("azure-secret"), "{stored}");

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
#[serial]
async fn cancelled_exchange_is_recorded_as_finalized_failure() {
    let server = MockServer::start().await;
    let signal = aimux_provider::AbortSignal::new();
    let abort_on_hit = signal.clone();
    Mock::given(method("POST"))
        .and(path("/call"))
        .respond_with(move |_: &wiremock::Request| {
            abort_on_hit.abort();
            ResponseTemplate::new(200)
                .set_body_json(json!({"ok": true}))
                .set_delay(Duration::from_millis(200))
        })
        .mount(&server)
        .await;

    let (recorder, directory) = recorder("cancelled");
    recording::init_recording(Some(recorder.clone()));

    let request = request_with_signal(
        format!("{}/call", server.uri()),
        "call-cancelled",
        Some(signal),
    );
    let result = DiagnosticScope::scope(
        Some(scope_for("call-cancelled", recorder.clone())),
        post_json_to_api(
            request,
            json!({"prompt": "hi"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await;
    assert!(matches!(
        result,
        Err(aimux_provider::AiMuxError::Aborted(_))
    ));

    finish_call(recorder.as_ref(), "call-cancelled");
    let recording = read_recording(&directory);
    assert_eq!(recording.exchanges.len(), 1);
    let exchange = &recording.exchanges[0];
    assert!(exchange.finalized);
    assert_eq!(exchange.attempt, 1);
    assert_eq!(exchange.exchange_index, 1);
    assert!(exchange.response.is_none());
    assert!(exchange.error.is_some());

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
#[serial]
async fn failed_http_response_is_still_one_observed_exchange() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "error": {"message": "unavailable"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (recorder, directory) = recorder("failure");
    recording::init_recording(Some(recorder.clone()));

    let result = DiagnosticScope::scope(
        Some(scope_for("call-2", recorder.clone())),
        post_json_to_api(
            request(server.uri(), "call-2"),
            json!({}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await;
    assert!(result.is_err());
    finish_call(recorder.as_ref(), "call-2");

    let recording = read_recording(&directory);
    assert_eq!(recording.exchanges.len(), 1);
    assert_eq!(
        recording.exchanges[0].response.as_ref().unwrap().status,
        503
    );
    assert!(recording.exchanges[0].finalized);

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
#[serial]
async fn redirect_chain_records_each_hop_with_incrementing_exchange_index() {
    // RFC-0044 §4.2 & RFC-0048 §4.1: each redirect hop is observed as an
    // independent leaf exchange with incrementing `exchange_index`.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/call"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/moved"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/moved"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;
    let (recorder, directory) = recorder("redirect");
    recording::init_recording(Some(recorder.clone()));

    DiagnosticScope::scope(
        Some(scope_for("call-3", recorder.clone())),
        post_json_to_api(
            request(format!("{}/call", server.uri()), "call-3"),
            json!({"prompt": "hi"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-3");

    let recording = read_recording(&directory);
    assert_eq!(recording.exchanges.len(), 2);
    assert!(recording.exchanges[0].finalized);
    assert_eq!(recording.exchanges[0].error, None);
    assert_eq!(recording.exchanges[0].attempt, 1);
    assert_eq!(recording.exchanges[0].exchange_index, 1);
    assert_eq!(
        recording.exchanges[0].response.as_ref().unwrap().status,
        302
    );
    assert!(recording.exchanges[1].finalized);
    assert_eq!(recording.exchanges[1].error, None);
    assert_eq!(recording.exchanges[1].attempt, 1);
    assert_eq!(recording.exchanges[1].exchange_index, 2);
    assert_eq!(
        recording.exchanges[1].response.as_ref().unwrap().status,
        200
    );

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn an_exchange_takes_the_call_id_from_the_diagnostic_scope() {
    use aimux_provider::language_model_message::LanguageModelMessage;
    use aimux_provider::options::CallOptions;

    let options = CallOptions::new(vec![LanguageModelMessage::user_text("hi")]);
    let unrecorded = HttpRequest::new("https://example.test", Vec::new(), &options);
    assert_eq!(unrecorded.call_id, None);

    let scope = DiagnosticScope::without_observers("call-from-scope");
    let recorded = DiagnosticScope::scope(Some(scope), async {
        HttpRequest::new("https://example.test", Vec::new(), &options)
    })
    .await;
    assert_eq!(recorded.call_id.as_deref(), Some("call-from-scope"));
}

#[tokio::test]
#[serial]
async fn nested_operation_links_parent_call_id_and_avoids_duplicate_recording() {
    use aimux_core::generate::{GenerateTextOptions, generate_text};
    use aimux_core::recording::RingRecorder;
    use aimux_provider::error::AiMuxError;
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::options::CallOptions;
    use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
    use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
    use aimux_provider_utils::{FetchExchangeTerminal, FetchObserver, ObservedRequest};
    use std::sync::Mutex;

    #[derive(Clone)]
    struct CapturedCall {
        call_id: String,
        parent_call_id: Option<String>,
    }

    struct MetaCapture(Mutex<Vec<CapturedCall>>);

    impl FetchObserver for MetaCapture {
        fn on_request_started(
            &self,
            meta: &aimux_provider_utils::ExchangeMeta,
            _: ObservedRequest<'_>,
        ) {
            self.0.lock().unwrap().push(CapturedCall {
                call_id: meta.call_id.to_string(),
                parent_call_id: meta.parent_call_id.as_deref().map(str::to_owned),
            });
        }
        fn on_exchange_finished(
            &self,
            _: &aimux_provider_utils::ExchangeMeta,
            _: std::time::Duration,
            _: &FetchExchangeTerminal,
        ) {
        }
    }

    struct HttpModel {
        url: String,
        nested: Option<Arc<HttpModel>>,
    }

    #[async_trait::async_trait]
    impl LanguageModel for HttpModel {
        fn provider(&self) -> &str {
            "mock"
        }
        fn model_id(&self) -> &str {
            "http-model"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            let _ = aimux_provider_utils::post_json_to_api(
                HttpRequest {
                    url: self.url.clone(),
                    ..Default::default()
                },
                serde_json::json!({"ok": true}),
                aimux_provider_utils::create_json_response_handler::<serde_json::Value>(),
                aimux_provider_utils::create_status_code_error_response_handler(),
            )
            .await?;
            if let Some(child) = &self.nested {
                let _ =
                    generate_text(child.as_ref(), "inner", GenerateTextOptions::default()).await?;
            }
            Ok(GenerateResult {
                structured_output_text: None,
                content: vec![GenerateContent::Text {
                    text: "done".into(),
                    provider_metadata: None,
                }],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Usage::default(),
                warnings: Vec::new(),
                provider_metadata: None,
                response: None,
                request: None,
            })
        }
        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            unreachable!()
        }
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .mount(&server)
        .await;

    let ring = Arc::new(RingRecorder::new());
    recording::init_recording(Some(ring.clone()));
    let capture = Arc::new(MetaCapture(Mutex::new(Vec::new())));
    let inner = Arc::new(HttpModel {
        url: format!("{}/v1/chat", server.uri()),
        nested: None,
    });
    let outer = HttpModel {
        url: format!("{}/v1/chat", server.uri()),
        nested: Some(inner),
    };

    let observer: Arc<dyn FetchObserver> = capture.clone();
    let res = DiagnosticScope::scope(
        Some(DiagnosticScope::new("outer-call", vec![observer])),
        generate_text(&outer, "outer", GenerateTextOptions::default()),
    )
    .await;
    recording::init_recording(None);
    res.unwrap();

    let seen = capture.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].call_id, "outer-call");
    assert_eq!(seen[0].parent_call_id, None);
    assert_ne!(seen[1].call_id, "outer-call");
    assert_eq!(seen[1].parent_call_id.as_deref(), Some("outer-call"));

    let outer_rec = ring.get("outer-call").expect("outer recorded");
    assert_eq!(outer_rec.exchanges.len(), 1);
    let inner_rec = ring.get(&seen[1].call_id).expect("inner recorded");
    assert_eq!(inner_rec.exchanges.len(), 1);
}

#[tokio::test]
#[serial]
async fn dropped_stream_after_head_is_recorded_error_free_and_mock_replayable() {
    use aimux_core::recording::RingRecorder;
    use aimux_core::replay::MockReplayModel;
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::options::CallOptions;
    use aimux_provider_utils::{FetchRequest, default_fetch};
    use futures::StreamExt;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .expect(1)
        .mount(&server)
        .await;

    let ring = Arc::new(RingRecorder::new());
    let scope = scope_for("call-stream-early-drop", ring.clone());
    let response = DiagnosticScope::scope(
        Some(scope),
        default_fetch().fetch(FetchRequest::new(
            http::Method::POST,
            format!("{}/v1/stream", server.uri()).parse().unwrap(),
        )),
    )
    .await
    .unwrap();
    let mut body = response.bytes_stream();
    let mut received = Vec::new();
    while !received.windows(14).any(|w| w == b"data: [DONE]\n\n") {
        let chunk = body.next().await.expect("SSE chunk before [DONE]").unwrap();
        received.extend_from_slice(&chunk);
    }
    // Simulate SSE decoder stopping at `[DONE]` / pump breaking at `Finish`
    // without polling the transport stream to `None`.
    drop(body);

    finish_call(ring.as_ref(), "call-stream-early-drop");
    let recorded = ring
        .get("call-stream-early-drop")
        .expect("stream call recorded");
    assert!(recorded.complete);
    assert_eq!(recorded.exchanges.len(), 1);
    assert!(recorded.exchanges[0].finalized);
    assert_eq!(recorded.exchanges[0].error, None);

    // Mock replay requires an error-free finalized 2xx exchange.
    let mock = MockReplayModel::new("openai", "gpt-test", vec![recorded]);
    let replayed = mock
        .do_stream(&CallOptions::new(vec![
            aimux_provider::language_model_message::LanguageModelMessage::user_text("hi"),
        ]))
        .await;
    if let Err(err) = replayed {
        panic!("dropped-after-head stream must remain mock-replayable: {err}");
    }
}

#[tokio::test]
#[serial]
async fn long_json_request_body_is_not_truncated_to_error_context_placeholder() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/long"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;

    let (recorder, directory) = recorder("long-body");
    let long_prompt = "a".repeat(6_000);
    DiagnosticScope::scope(
        Some(scope_for("call-long", recorder.clone())),
        post_json_to_api(
            request(format!("{}/v1/long", server.uri()), "call-long"),
            json!({"prompt": long_prompt, "api_key": "secret-value"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-long");

    let recorded = read_recording(&directory);
    let body = recorded.exchanges[0]
        .request
        .body
        .as_deref()
        .expect("request body recorded");
    assert!(!body.contains("[STRING "), "{body}");
    assert!(!body.contains("secret-value"), "{body}");
    assert!(body.contains(&"a".repeat(6_000)));

    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn prepare_prompt_download_runs_under_prepare_phase_of_operation_scope() {
    use aimux_core::generate::{GenerateTextOptions, generate_text};
    use aimux_provider::content::UserContentPart;
    use aimux_provider::download::{DownloadFunction, DownloadedFile, PlannedDownload};
    use aimux_provider::error::AiMuxError;
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::options::CallOptions;
    use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
    use aimux_provider::shared::FileData;
    use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
    use aimux_provider_utils::message::{ModelMessage, UserContent};
    use aimux_provider_utils::{
        ExchangePhase, FetchExchangeTerminal, FetchRequest, ObservedRequest, default_fetch,
    };
    use futures::TryStreamExt;
    use std::sync::Mutex;

    struct PhaseCapture(Mutex<Vec<(String, ExchangePhase)>>);

    impl FetchObserver for PhaseCapture {
        fn on_request_started(
            &self,
            meta: &aimux_provider_utils::ExchangeMeta,
            _: ObservedRequest<'_>,
        ) {
            self.0
                .lock()
                .unwrap()
                .push((meta.call_id.to_string(), meta.phase));
        }
        fn on_exchange_finished(
            &self,
            _: &aimux_provider_utils::ExchangeMeta,
            _: Duration,
            _: &FetchExchangeTerminal,
        ) {
        }
    }

    struct DummyModel;
    #[async_trait::async_trait]
    impl LanguageModel for DummyModel {
        fn provider(&self) -> &str {
            "mock"
        }
        fn model_id(&self) -> &str {
            "dummy"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            Ok(GenerateResult {
                structured_output_text: None,
                content: vec![GenerateContent::Text {
                    text: "ok".into(),
                    provider_metadata: None,
                }],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Usage::default(),
                warnings: Vec::new(),
                provider_metadata: None,
                response: None,
                request: None,
            })
        }
        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            unreachable!()
        }
    }

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/asset.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(b"PNGDATA".to_vec()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let capture = Arc::new(PhaseCapture(Mutex::new(Vec::new())));
    let observer: Arc<dyn FetchObserver> = capture.clone();
    let download = DownloadFunction::new(|planned: Vec<PlannedDownload>| async move {
        let mut out = Vec::with_capacity(planned.len());
        for item in planned {
            let resp = default_fetch()
                .fetch(FetchRequest::new(
                    http::Method::GET,
                    item.url.parse().unwrap(),
                ))
                .await
                .map_err(|e| AiMuxError::other(e.to_string()))?;
            let data = resp
                .bytes_stream()
                .try_fold(Vec::new(), |mut acc, chunk| async move {
                    acc.extend_from_slice(&chunk);
                    Ok(acc)
                })
                .await
                .map_err(|e| AiMuxError::other(e.to_string()))?;
            out.push(Some(DownloadedFile {
                data,
                media_type: Some("image/png".into()),
            }));
        }
        Ok(out)
    });

    let messages = vec![ModelMessage::User {
        content: UserContent::Parts(vec![UserContentPart::File {
            data: aimux_provider::content::FilePartData::Tagged(FileData::Url {
                url: format!("{}/asset.png", server.uri()),
                original_url: None,
            }),
            media_type: "image/png".into(),
            filename: None,
            provider_options: None,
        }]),
        provider_options: None,
    }];
    DiagnosticScope::scope(
        Some(DiagnosticScope::new("prep-call", vec![observer])),
        generate_text(
            &DummyModel,
            messages,
            GenerateTextOptions {
                download: Some(download),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();

    let events = capture.0.lock().unwrap().clone();
    assert_eq!(events, vec![("prep-call".into(), ExchangePhase::Prepare)]);
}

#[tokio::test]
#[serial]
async fn completed_sse_stream_dropped_after_done_marker_is_mock_replayable() {
    use aimux_core::generate::{GenerateTextOptions, stream_text};
    use aimux_core::generate_text::TextStreamPart;
    use aimux_core::recording::RingRecorder;
    use aimux_core::replay::MockReplayModel;
    use aimux_provider::error::AiMuxError;
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::language_model_message::LanguageModelMessage;
    use aimux_provider::options::CallOptions;
    use aimux_provider::result::{GenerateResult, StreamResult};
    use aimux_provider::stream_part::StreamPart;
    use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
    use aimux_provider_utils::{
        Fetch, FetchError, FetchRequest, FetchResponse, create_event_source_response_handler,
    };
    use bytes::Bytes;
    use futures::StreamExt;

    struct OpenAiDoneThenKeepOpenFetch;
    #[async_trait::async_trait]
    impl Fetch for OpenAiDoneThenKeepOpenFetch {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/event-stream"),
            );
            let chunks = vec![
                Ok(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
                )),
                Ok(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                )),
                Ok(Bytes::from_static(b"data: [DONE]\n\n")),
            ];
            let body = futures::stream::iter(chunks)
                .chain(futures::stream::pending())
                .boxed();
            Ok(FetchResponse {
                status: http::StatusCode::OK,
                headers,
                url: request.url,
                body,
            })
        }
    }

    struct SseOpenAiModel {
        fetch: Arc<dyn Fetch>,
    }
    #[async_trait::async_trait]
    impl LanguageModel for SseOpenAiModel {
        fn provider(&self) -> &str {
            "openai"
        }
        fn model_id(&self) -> &str {
            "gpt-test"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            unreachable!()
        }
        async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
            let output = post_json_to_api(
                HttpRequest {
                    url: "https://api.example.test/v1/chat/completions".into(),
                    fetch: Some(self.fetch.clone()),
                    abort_signal: options.abort_signal.clone(),
                    ..Default::default()
                },
                json!({"stream": true}),
                create_event_source_response_handler::<serde_json::Value>(),
                failed(),
            )
            .await?;
            let mut events = output.value;
            let stream = async_stream::stream! {
                yield Ok(StreamPart::StreamStart { warnings: Vec::new() });
                let mut text_started = false;
                let mut finish = None;
                while let Some(item) = events.next().await {
                    let value = match item {
                        Ok(value) => value,
                        Err(err) => {
                            yield Err(err);
                            return;
                        }
                    };
                    if let Some(choice) = value.get("choices").and_then(|c| c.get(0)) {
                        if let Some(delta) = choice
                            .get("delta")
                            .and_then(|d| d.get("content"))
                            .and_then(serde_json::Value::as_str)
                            && !delta.is_empty()
                        {
                            if !text_started {
                                text_started = true;
                                yield Ok(StreamPart::TextStart {
                                    id: "0".into(),
                                    provider_metadata: None,
                                });
                            }
                            yield Ok(StreamPart::TextDelta {
                                id: "0".into(),
                                delta: delta.to_owned(),
                                provider_metadata: None,
                            });
                        }
                        if choice
                            .get("finish_reason")
                            .and_then(serde_json::Value::as_str)
                            == Some("stop")
                        {
                            finish = Some(FinishReason {
                                unified: FinishReasonUnified::Stop,
                                raw: Some("stop".into()),
                            });
                        }
                    }
                }
                if text_started {
                    yield Ok(StreamPart::TextEnd {
                        id: "0".into(),
                        provider_metadata: None,
                    });
                }
                yield Ok(StreamPart::Finish {
                    finish_reason: finish.unwrap_or(FinishReason {
                        unified: FinishReasonUnified::Stop,
                        raw: None,
                    }),
                    usage: Usage::default(),
                    provider_metadata: None,
                });
            };
            Ok(StreamResult {
                stream: Box::pin(stream),
                request: None,
                response: None,
            })
        }
    }

    let ring = Arc::new(RingRecorder::new());
    recording::init_recording(Some(ring.clone()));
    let model = SseOpenAiModel {
        fetch: Arc::new(OpenAiDoneThenKeepOpenFetch),
    };
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .expect("stream_text setup succeeds");
    let mut text = String::new();
    let mut finish_reason = None;
    let mut stream = result.stream;
    while let Some(part) = stream.next().await {
        match part.expect("no stream error") {
            TextStreamPart::TextDelta { text: delta, .. } => text.push_str(&delta),
            TextStreamPart::Finish {
                finish_reason: reason,
                ..
            } => finish_reason = Some(reason),
            _ => {}
        }
    }
    drop(stream);
    recording::init_recording(None);

    assert_eq!(text, "hi");
    assert_eq!(finish_reason, Some(FinishReasonUnified::Stop));

    let completed = ring.completed();
    assert_eq!(completed.len(), 1);
    let recorded = completed.into_iter().next().expect("stream call recorded");
    assert!(recorded.complete);
    assert_eq!(recorded.exchanges.len(), 1);
    assert!(recorded.exchanges[0].finalized);
    assert_eq!(recorded.exchanges[0].error, None);

    let mock = MockReplayModel::new("openai", "gpt-test", vec![recorded]);
    let replayed = mock
        .do_stream(&CallOptions::new(vec![LanguageModelMessage::user_text(
            "hi",
        )]))
        .await
        .expect("completed SSE stream must remain mock-replayable");
    let parts: Vec<StreamPart> = replayed
        .stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|item| item.expect("replayed part ok"))
        .collect();
    assert!(parts.iter().any(|part| matches!(
        part,
        StreamPart::TextDelta { delta, .. } if delta == "hi"
    )));
    assert!(parts.iter().any(|part| matches!(
        part,
        StreamPart::Finish { finish_reason, .. }
            if finish_reason.unified == FinishReasonUnified::Stop
    )));
}

#[tokio::test]
#[serial]
async fn stalled_sse_stream_dropped_on_core_chunk_timeout_is_not_mock_replayable() {
    use aimux_core::generate::{GenerateTextOptions, stream_text};
    use aimux_core::generate_text::TextStreamPart;
    use aimux_core::recording::RingRecorder;
    use aimux_core::replay::MockReplayModel;
    use aimux_provider::error::AiMuxError;
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::language_model_message::LanguageModelMessage;
    use aimux_provider::options::{CallOptions, TimeoutConfiguration};
    use aimux_provider::result::{GenerateResult, StreamResult};
    use aimux_provider::stream_part::StreamPart;
    use aimux_provider_utils::{
        Fetch, FetchError, FetchRequest, FetchResponse, create_event_source_response_handler,
    };
    use bytes::Bytes;
    use futures::StreamExt;

    struct OneDeltaThenStallFetch;
    #[async_trait::async_trait]
    impl Fetch for OneDeltaThenStallFetch {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/event-stream"),
            );
            let first = futures::stream::iter(vec![Ok(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            ))]);
            let body = first.chain(futures::stream::pending()).boxed();
            Ok(FetchResponse {
                status: http::StatusCode::OK,
                headers,
                url: request.url,
                body,
            })
        }
    }

    struct StallingSseOpenAiModel {
        fetch: Arc<dyn Fetch>,
    }
    #[async_trait::async_trait]
    impl LanguageModel for StallingSseOpenAiModel {
        fn provider(&self) -> &str {
            "openai"
        }
        fn model_id(&self) -> &str {
            "gpt-test"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            unreachable!()
        }
        async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
            let output = post_json_to_api(
                HttpRequest {
                    url: "https://api.example.test/v1/chat/completions".into(),
                    fetch: Some(self.fetch.clone()),
                    abort_signal: options.abort_signal.clone(),
                    ..Default::default()
                },
                json!({"stream": true}),
                create_event_source_response_handler::<serde_json::Value>(),
                failed(),
            )
            .await?;
            let mut events = output.value;
            let stream = async_stream::stream! {
                yield Ok(StreamPart::StreamStart { warnings: Vec::new() });
                let mut text_started = false;
                while let Some(item) = events.next().await {
                    let value = match item {
                        Ok(value) => value,
                        Err(err) => {
                            yield Err(err);
                            return;
                        }
                    };
                    if let Some(delta) = value
                        .get("choices")
                        .and_then(|c| c.get(0))
                        .and_then(|c| c.get("delta"))
                        .and_then(|d| d.get("content"))
                        .and_then(serde_json::Value::as_str)
                        && !delta.is_empty()
                    {
                        if !text_started {
                            text_started = true;
                            yield Ok(StreamPart::TextStart {
                                id: "0".into(),
                                provider_metadata: None,
                            });
                        }
                        yield Ok(StreamPart::TextDelta {
                            id: "0".into(),
                            delta: delta.to_owned(),
                            provider_metadata: None,
                        });
                    }
                }
            };
            Ok(StreamResult {
                stream: Box::pin(stream),
                request: None,
                response: None,
            })
        }
    }

    struct FinishNotify(Arc<tokio::sync::Notify>);
    impl FetchObserver for FinishNotify {
        fn on_exchange_finished(
            &self,
            _: &aimux_provider_utils::ExchangeMeta,
            _: Duration,
            _: &aimux_provider_utils::FetchExchangeTerminal,
        ) {
            self.0.notify_one();
        }
    }

    let finished = Arc::new(tokio::sync::Notify::new());
    let notify_observer: Arc<dyn FetchObserver> = Arc::new(FinishNotify(finished.clone()));

    let ring = Arc::new(RingRecorder::new());
    recording::init_recording(Some(ring.clone()));
    let model = StallingSseOpenAiModel {
        fetch: Arc::new(OneDeltaThenStallFetch),
    };
    let result = DiagnosticScope::scope(
        Some(DiagnosticScope::new(
            "stalled-parent",
            vec![notify_observer],
        )),
        stream_text(
            &model,
            "hi",
            GenerateTextOptions {
                timeout: Some(TimeoutConfiguration {
                    chunk_ms: Some(50),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ),
    )
    .await
    .expect("stream_text setup succeeds");
    let mut seen_delta = String::new();
    let mut stream_err = None;
    let mut stream = result.stream;
    while let Some(part) = stream.next().await {
        match part {
            Ok(TextStreamPart::TextDelta { text: delta, .. }) => seen_delta.push_str(&delta),
            Err(err) => {
                stream_err = Some(err);
                break;
            }
            _ => {}
        }
    }
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), finished.notified())
        .await
        .expect("observed body must finish on chunk timeout drop");
    recording::init_recording(None);

    assert_eq!(seen_delta, "partial");
    assert!(
        matches!(stream_err, Some(AiMuxError::Timeout(_))),
        "expected core chunk timeout, got {stream_err:?}"
    );

    let completed = ring.completed();
    assert_eq!(completed.len(), 1);
    let recorded = completed
        .into_iter()
        .next()
        .expect("stalled stream call recorded");
    assert_eq!(recorded.exchanges.len(), 1);
    assert!(recorded.exchanges[0].finalized);
    assert!(
        recorded.exchanges[0].error.is_some(),
        "stalled incomplete stream dropped on chunk timeout must record an exchange error"
    );

    let mock = MockReplayModel::new("openai", "gpt-test", vec![recorded]);
    let replay_result = mock
        .do_stream(&CallOptions::new(vec![LanguageModelMessage::user_text(
            "hi",
        )]))
        .await;
    assert!(
        replay_result.is_err(),
        "stalled stream recording must not replay as a successful Stop"
    );
}

#[tokio::test]
#[serial]
async fn sse_completion_detection_handles_protocol_markers_and_rejects_incomplete_drops() {
    use aimux_core::recording::RingRecorder;
    use aimux_provider_utils::{Fetch, FetchError, FetchRequest, FetchResponse, observe_fetch};
    use bytes::Bytes;
    use futures::StreamExt;

    struct ChunkedSseFetch {
        chunks: Vec<Bytes>,
    }
    #[async_trait::async_trait]
    impl Fetch for ChunkedSseFetch {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/event-stream; charset=utf-8"),
            );
            let body = futures::stream::iter(self.chunks.clone().into_iter().map(Ok))
                .chain(futures::stream::pending())
                .boxed();
            Ok(FetchResponse {
                status: http::StatusCode::OK,
                headers,
                url: request.url,
                body,
            })
        }
    }

    async fn run_abandoned_sse(call_id: &str, chunks: Vec<Bytes>) -> Option<String> {
        let ring = Arc::new(RingRecorder::new());
        let fetch = observe_fetch(Arc::new(ChunkedSseFetch {
            chunks: chunks.clone(),
        }));
        let response = DiagnosticScope::scope(
            Some(scope_for(call_id, ring.clone())),
            fetch.fetch(FetchRequest::new(
                http::Method::POST,
                "https://api.example.test/v1/stream".parse().unwrap(),
            )),
        )
        .await
        .unwrap();
        let mut body = response.bytes_stream();
        for _ in 0..chunks.len() {
            body.next().await.expect("chunk").expect("chunk ok");
        }
        drop(body);
        finish_call(ring.as_ref(), call_id);
        ring.get(call_id).expect("recorded").exchanges[0]
            .error
            .clone()
    }

    // Confirmed protocol completion markers stay error-free on post-head drop:
    assert_eq!(
        run_abandoned_sse(
            "sse-split-done-bom-crlf",
            vec![
                Bytes::from_static(b"\xef\xbb\xbfdata: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\n\r\ndata: [DO"),
                Bytes::from_static(b"NE]\r"),
                Bytes::from_static(b"\n\r\n"),
            ],
        )
        .await,
        None,
        "split-chunk BOM+CRLF [DONE] must be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-oversized-then-done",
            vec![
                Bytes::from(format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}\n\n",
                    "x".repeat(260_000)
                )),
                Bytes::from_static(b"data:[DONE]\n\n"),
            ],
        )
        .await,
        None,
        "oversized delta followed by [DONE] must still be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-anthropic-message-stop",
            vec![Bytes::from_static(
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            )],
        )
        .await,
        None,
        "Anthropic message_stop must be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-responses-completed",
            vec![Bytes::from_static(
                b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
            )],
        )
        .await,
        None,
        "Responses response.completed must be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-responses-incomplete",
            vec![Bytes::from_static(
                b"data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\"}}\n\n",
            )],
        )
        .await,
        None,
        "Responses response.incomplete must be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-cohere-message-end",
            vec![Bytes::from_static(
                b"data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\"}}\n\n",
            )],
        )
        .await,
        None,
        "Cohere message-end must be recognized as complete"
    );
    assert_eq!(
        run_abandoned_sse(
            "sse-google-finish-and-usage",
            vec![
                Bytes::from_static(
                    b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n",
                ),
                Bytes::from_static(
                    b"data: {\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":2}}\n\n",
                ),
            ],
        )
        .await,
        None,
        "Google finishReason + usageMetadata must be recognized as complete"
    );

    // Incomplete / non-terminal drops must record an exchange error:
    assert!(
        run_abandoned_sse(
            "sse-literal-done-inside-content",
            vec![Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"data: [DONE]\\n\\n{\\\"type\\\":\\\"message_stop\\\"}\"},\"finish_reason\":null}]}\n\n",
            )],
        )
        .await
        .is_some(),
        "literal [DONE] / message_stop inside text delta must not spoof completion"
    );
    assert!(
        run_abandoned_sse(
            "sse-unterminated-done-frame",
            vec![Bytes::from_static(b"data: [DONE]")],
        )
        .await
        .is_some(),
        "unterminated [DONE] frame without blank line must not count as complete"
    );
    assert!(
        run_abandoned_sse(
            "sse-responses-failed",
            vec![Bytes::from_static(
                b"data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\"}}\n\n",
            )],
        )
        .await
        .is_some(),
        "response.failed dropped before EOF must not count as successful completion"
    );
    assert!(
        run_abandoned_sse(
            "sse-google-finish-without-usage",
            vec![Bytes::from_static(
                b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n",
            )],
        )
        .await
        .is_some(),
        "Google finishReason without usageMetadata must not count as complete before EOF"
    );
    assert!(
        run_abandoned_sse(
            "sse-google-candidate-1-only-and-blocked-unspecified",
            vec![Bytes::from_static(
                b"data: {\"candidates\":[{},{\"finishReason\":\"STOP\"}],\"promptFeedback\":{\"blockReason\":\"BLOCKED_REASON_UNSPECIFIED\"},\"usageMetadata\":{\"promptTokenCount\":1}}\n\n",
            )],
        )
        .await
        .is_some(),
        "Google non-primary candidate finishReason and BLOCKED_REASON_UNSPECIFIED must not mark turn complete"
    );
}

#[tokio::test]
async fn signed_redirect_location_is_sanitized_in_recorded_and_exported_jsonl() {
    use aimux_core::recording::RingRecorder;
    use aimux_provider_utils::{
        create_binary_response_handler, create_status_code_error_response_handler, get_from_api,
    };
    use wiremock::matchers::query_param;

    let server = MockServer::start().await;
    let abs_signed = format!(
        "{}/hop2.bin?X-Amz-Signature=TOPSECRET_ABS&token=TOK1#frag=FRAG1",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", abs_signed.as_str()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/hop2.bin"))
        .and(query_param("X-Amz-Signature", "TOPSECRET_ABS"))
        .and(query_param("token", "TOK1"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            "/final.bin?X-Amz-Signature=TOPSECRET_REL#frag=FRAG2",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/final.bin"))
        .and(query_param("X-Amz-Signature", "TOPSECRET_REL"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"DOWNLOADED_BYTES".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let ring = Arc::new(RingRecorder::new());
    let (jsonl_rec, dir) = recorder("signed-redirect-location");
    let observer_ring: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(ring.clone()));
    let observer_jsonl: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::new(jsonl_rec.clone()));
    let scope = DiagnosticScope::new("call-signed-redirect", vec![observer_ring, observer_jsonl]);

    let output = DiagnosticScope::scope(
        Some(scope),
        get_from_api(
            HttpRequest {
                url: format!("{}/start?initial=INIT_SECRET", server.uri()),
                validate_url: true,
                trusted_origin: Some(server.uri()),
                ..Default::default()
            },
            create_binary_response_handler(),
            create_status_code_error_response_handler(),
        ),
    )
    .await
    .expect("signed redirect download must succeed with intact wire Location");
    assert_eq!(output.value.as_ref(), b"DOWNLOADED_BYTES");

    finish_call(ring.as_ref(), "call-signed-redirect");
    finish_call(jsonl_rec.as_ref(), "call-signed-redirect");

    let recorded = ring.get("call-signed-redirect").expect("recorded call");
    assert_eq!(recorded.exchanges.len(), 3);

    let mut exported = Vec::new();
    ring.export_jsonl(&mut exported).unwrap();
    let exported_text = String::from_utf8(exported).unwrap();

    let mut disk_text = String::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|ext| ext == "jsonl") {
            disk_text.push_str(&std::fs::read_to_string(entry.path()).unwrap());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);

    for (label, serialized) in [
        ("RingRecorder::export_jsonl", exported_text),
        ("JsonlRecorder", disk_text),
    ] {
        assert!(!serialized.is_empty(), "{label} must not be empty");
        for secret in [
            "INIT_SECRET",
            "TOPSECRET_ABS",
            "TOK1",
            "FRAG1",
            "TOPSECRET_REL",
            "FRAG2",
            "X-Amz-Signature",
        ] {
            assert!(
                !serialized.contains(secret),
                "{label} leaked `{secret}`: {serialized}"
            );
        }
        assert!(
            serialized.contains(&format!("{}/hop2.bin", server.uri())),
            "{label} should retain sanitized absolute Location path"
        );
        assert!(
            serialized.contains("\"/final.bin\""),
            "{label} should retain sanitized relative Location path"
        );
    }
}
