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
            reqwest::Method::POST,
            format!("{}/v1/stream", server.uri()).parse().unwrap(),
        )),
    )
    .await
    .unwrap();
    let mut body = response.bytes_stream();
    let first = body.next().await.expect("first chunk").unwrap();
    assert!(!first.is_empty());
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
                    reqwest::Method::GET,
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
