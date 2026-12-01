//! Recording coverage for the single-exchange HTTP throat.

use std::sync::Arc;
use std::time::Duration;

use aimux_core::recording::{
    self, JsonlRecorder, OutcomeRecord, OutcomeStatus, Recorder, Recording,
};
use aimux_provider_utils::{
    HttpRequest, ProviderErrorParts, create_json_error_response_handler,
    create_json_response_handler, post_json_to_api,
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
    let directory = std::env::temp_dir().join(format!("aimux-rfc31-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    (Arc::new(JsonlRecorder::new(&directory)), directory)
}

fn request_with_signal(
    url: String,
    call_id: &str,
    recorder: Arc<dyn Recorder>,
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
        recording_context: Some(aimux_core::recording::RecordingContext::new(
            call_id, recorder,
        )),

        ..Default::default()
    }
}

fn request(url: String, call_id: &str, recorder: Arc<dyn Recorder>) -> HttpRequest {
    request_with_signal(url, call_id, recorder, None)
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
        ..request(
            format!("{}/layered", server.uri()),
            "call-layered",
            recorder.clone(),
        )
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
    post_to_api_with_header_layers(
        request,
        Some(Arc::from([provider, call])),
        HttpBody::Json(json!({"prompt":"hi"})),
        create_json_response_handler::<Reply>(),
        failed(),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-layered");

    let recording = read_recording(&directory);
    assert_eq!(
        recording.exchanges[0].request.headers,
        [
            ("authorization".into(), "[REDACTED]".into()),
            ("x-test".into(), "latest".into()),
        ]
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

    post_json_to_api(
        request(format!("{}/call", server.uri()), "call-1", recorder.clone()),
        json!({"api_key": "secret", "prompt": "hi"}),
        create_json_response_handler::<Reply>(),
        failed(),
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

/// Provider auth headers whose names carry no `token` / `api-key` (Prodia,
/// Azure Speech) are stored as `[REDACTED]`, like `authorization`.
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

    let mut request = request(
        format!("{}/call", server.uri()),
        "call-auth",
        recorder.clone(),
    );
    request
        .headers
        .push(("X-Prodia-Key".into(), "prodia-secret".into()));
    request
        .headers
        .push(("Ocp-Apim-Subscription-Key".into(), "azure-secret".into()));
    post_json_to_api(
        request,
        json!({"prompt": "hi"}),
        create_json_response_handler::<Reply>(),
        failed(),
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
    let signal = aimux_provider::AbortSignal::new();
    let (recorder, directory) = recorder("cancelled");
    recording::init_recording(Some(recorder.clone()));

    let request = request_with_signal(
        "http://127.0.0.1:9/call".into(),
        "call-cancelled",
        recorder.clone(),
        Some(signal.clone()),
    );
    signal.abort();
    let result = post_json_to_api(
        request,
        json!({"prompt": "hi"}),
        create_json_response_handler::<Reply>(),
        failed(),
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

    let result = post_json_to_api(
        request(server.uri(), "call-2", recorder.clone()),
        json!({}),
        create_json_response_handler::<Reply>(),
        failed(),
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
async fn redirect_chain_is_recorded_as_one_logical_exchange() {
    // RFC-0031 §13-9: hops of an automatic redirect chain are transport
    // detail; recording sees a single exchange carrying the final response.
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

    post_json_to_api(
        request(format!("{}/call", server.uri()), "call-3", recorder.clone()),
        json!({"prompt": "hi"}),
        create_json_response_handler::<Reply>(),
        failed(),
    )
    .await
    .unwrap();
    finish_call(recorder.as_ref(), "call-3");

    let recording = read_recording(&directory);
    assert_eq!(recording.exchanges.len(), 1);
    let exchange = &recording.exchanges[0];
    assert!(exchange.finalized);
    assert_eq!(exchange.attempt, 1);
    assert_eq!(exchange.exchange_index, 1);
    assert_eq!(exchange.response.as_ref().unwrap().status, 200);

    recording::init_recording(None);
    let _ = std::fs::remove_dir_all(directory);
}

/// `LanguageModelV4CallOptions` has no call id (`@ai-sdk/provider@4.0.21`
/// `src/language-model/v4/language-model-v4-call-options.ts:8-138`), so the
/// recording correlation id lives only in the recording context, and an
/// exchange takes it from the recording scope the call runs in.
#[tokio::test]
async fn an_exchange_takes_the_call_id_from_the_recording_context() {
    use aimux_core::recording::{RecordingContext, RingRecorder};
    use aimux_provider::language_model_message::LanguageModelMessage;
    use aimux_provider::options::CallOptions;

    let options = CallOptions::new(vec![LanguageModelMessage::user_text("hi")]);
    let unrecorded = HttpRequest::new("https://example.test", Vec::new(), &options);
    assert_eq!(unrecorded.call_id, None);
    assert!(unrecorded.recording_context.is_none());

    let context = RecordingContext::new("call-from-context", Arc::new(RingRecorder::new()));
    let recorded = RecordingContext::scope(Some(context), async {
        HttpRequest::new("https://example.test", Vec::new(), &options)
    })
    .await;
    assert_eq!(recorded.call_id.as_deref(), Some("call-from-context"));
    assert_eq!(
        recorded.recording_context.map(|context| context.call_id),
        Some("call-from-context".to_string())
    );
}
