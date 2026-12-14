//! Public recording entry point for hosts that call `LanguageModel` directly
//! (RFC-0051): builds observers from outside the crate with
//! `RecorderFetchObserver::new` and `RecorderFetchObserver::for_call`, mounts
//! them in a `DiagnosticScope`, and checks the recorded exchanges.
//!
//! The test lives in aimux-ops so it compiles the way an external host does:
//! aimux-core's own integration tests unify `test-support` on through its
//! self dev-dependency, so gating the constructors behind that feature has to
//! fail here.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aimux_devtools::recording::{
    Captured, CompletionReason, ExchangeTerminal, JsonlRecorder, OutcomeRecord, OutcomeStatus,
    Recorder, RecorderFetchObserver, Recording,
};
use aimux_provider::LanguageModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified};
use aimux_provider_utils::{
    DiagnosticScope, FetchObserver, HttpRequest, ProviderErrorParts,
    create_event_source_response_handler, create_json_error_response_handler,
    create_json_response_handler, post_json_to_api,
};
use base64::Engine;
use futures::stream::{BoxStream, StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Deserialize)]
struct Reply {
    #[allow(dead_code)]
    ok: bool,
}

fn failed() -> aimux_provider_utils::ResponseHandler<AiMuxError> {
    create_json_error_response_handler(|_| ProviderErrorParts {
        message: "request failed".into(),
        provider_code: None,
    })
}

fn recorder(tag: &str) -> (Arc<dyn Recorder>, PathBuf) {
    let directory = std::env::temp_dir().join(format!(
        "aimux-recorder-observer-public-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    (Arc::new(JsonlRecorder::new(&directory)), directory)
}

fn request(url: String, call_id: &str) -> HttpRequest {
    HttpRequest {
        url,
        call_id: Some(call_id.into()),
        ..Default::default()
    }
}

fn finish_call(recorder: &dyn Recorder, call_id: &str) {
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
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
    );
    recorder.record_transport_closed(call_id);
    recorder.flush();
}

fn read_recordings(directory: &Path, expected: usize) -> Vec<Recording> {
    let path = directory.join("recordings.jsonl");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let recordings: Vec<Recording> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        if recordings.len() >= expected {
            return recordings;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected} recordings, found {}",
            recordings.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The SSE body the streaming endpoint serves: one text delta, a `stop`
/// finish reason and OpenAI's completion marker.
const STREAM_BODY: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// A loopback HTTP server that answers every request with `200` and a fixed
/// body, recording the path it served.
struct MockEndpoint {
    uri: String,
    served: Arc<Mutex<Vec<String>>>,
}

impl MockEndpoint {
    async fn start() -> Self {
        Self::start_with("application/json", r#"{"ok":true}"#).await
    }

    async fn start_stream() -> Self {
        Self::start_with("text/event-stream", STREAM_BODY).await
    }

    async fn start_with(content_type: &'static str, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&served);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, Arc::clone(&recorder), content_type, body));
            }
        });
        Self {
            uri: format!("http://{address}"),
            served,
        }
    }

    fn served_paths(&self) -> Vec<String> {
        let mut paths = self.served.lock().unwrap().clone();
        paths.sort();
        paths
    }
}

async fn answer(
    mut stream: TcpStream,
    served: Arc<Mutex<Vec<String>>>,
    content_type: &'static str,
    body: &'static str,
) {
    let mut buffer = vec![0_u8; 4096];
    let read = stream.read(&mut buffer).await.unwrap_or(0);
    let request = String::from_utf8_lossy(&buffer[..read]);
    if let Some(path) = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
    {
        served.lock().unwrap().push(path.to_owned());
    }
    let length = body.len();
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The smallest host model: a direct `LanguageModel` implementation whose one
/// HTTP exchange must be recorded through the scope's observer.
struct MockModel {
    base_url: String,
}

// Spell out the trait's boxed future to avoid an async-trait dependency here.
impl LanguageModel for MockModel {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "mock-model"
    }

    fn do_generate<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<GenerateResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        let url = format!("{}/direct", self.base_url);
        Box::pin(async move {
            let _ = post_json_to_api(
                request(url, "call-direct"),
                json!({"prompt": "hi"}),
                create_json_response_handler::<Reply>(),
                failed(),
            )
            .await?;
            Ok(GenerateResult {
                content: Vec::new(),
                structured_output_text: None,
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Default::default(),
                warnings: Vec::new(),
                provider_metadata: None,
                request: None,
                response: None,
            })
        })
    }

    fn do_stream<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StreamResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Err(AiMuxError::invalid_argument(
                "streaming is not used in this test",
            ))
        })
    }
}

#[tokio::test]
async fn new_records_a_direct_model_exchange() {
    let server = MockEndpoint::start().await;

    let (recorder, directory) = recorder("new");
    let observer: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder.clone()));
    let scope = DiagnosticScope::new("call-direct", vec![observer]);
    let model = MockModel {
        base_url: server.uri.clone(),
    };
    let options = CallOptions::new(vec![LanguageModelMessage::user_text("hi")]);

    DiagnosticScope::scope(Some(scope), model.do_generate(&options))
        .await
        .unwrap();

    finish_call(recorder.as_ref(), "call-direct");

    let recordings = read_recordings(&directory, 1);
    assert_eq!(recordings[0].call_id, "call-direct");
    assert!(recordings[0].complete);
    assert_eq!(recordings[0].exchanges.len(), 1);
    let exchange = &recordings[0].exchanges[0];
    assert_eq!(
        exchange.terminal,
        Some(ExchangeTerminal::Completed {
            by: CompletionReason::Eof
        })
    );
    assert!(exchange.request.url.ends_with("/direct"));
    assert_eq!(exchange.response.as_ref().unwrap().status, 200);
    assert_eq!(server.served_paths(), ["/direct".to_owned()]);

    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn for_call_records_only_its_call_id() {
    let server = MockEndpoint::start().await;

    let (recorder, directory) = recorder("for-call");

    // The scope is call-b, but this observer only accepts call-a: the request
    // must not be recorded under call-b (or anywhere else).
    let wrong: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::for_call("call-a", recorder.clone()));
    DiagnosticScope::scope(
        Some(DiagnosticScope::new("call-b", vec![wrong])),
        post_json_to_api(
            request(format!("{}/ignored", server.uri), "call-b"),
            json!({"prompt": "hi"}),
            create_json_response_handler::<Reply>(),
            failed(),
        ),
    )
    .await
    .unwrap();

    for call_id in ["call-a", "call-b"] {
        let observer: Arc<dyn FetchObserver> =
            Arc::new(RecorderFetchObserver::for_call(call_id, recorder.clone()));
        DiagnosticScope::scope(
            Some(DiagnosticScope::new(call_id, vec![observer])),
            post_json_to_api(
                request(format!("{}/{call_id}", server.uri), call_id),
                json!({"prompt": "hi"}),
                create_json_response_handler::<Reply>(),
                failed(),
            ),
        )
        .await
        .unwrap();
    }

    finish_call(recorder.as_ref(), "call-a");
    finish_call(recorder.as_ref(), "call-b");

    let mut recordings = read_recordings(&directory, 2);
    recordings.sort_by(|a, b| a.call_id.cmp(&b.call_id));
    assert_eq!(
        recordings
            .iter()
            .map(|recording| recording.call_id.as_str())
            .collect::<Vec<_>>(),
        ["call-a", "call-b"]
    );
    for recording in &recordings {
        assert!(recording.complete);
        assert_eq!(recording.exchanges.len(), 1);
        assert!(
            recording.exchanges[0]
                .request
                .url
                .ends_with(&format!("/{}", recording.call_id)),
            "{} recorded a foreign exchange: {}",
            recording.call_id,
            recording.exchanges[0].request.url
        );
    }
    assert_eq!(
        server.served_paths(),
        [
            "/call-a".to_owned(),
            "/call-b".to_owned(),
            "/ignored".to_owned(),
        ]
    );

    let _ = std::fs::remove_dir_all(directory);
}

fn success_outcome() -> OutcomeRecord {
    OutcomeRecord {
        status: OutcomeStatus::Success,
        finish_reason: Some("stop".into()),
        ..OutcomeRecord::default()
    }
}

type EventStream = BoxStream<'static, Result<serde_json::Value, AiMuxError>>;
type PartStream = Pin<Box<dyn futures::Stream<Item = Result<StreamPart, AiMuxError>> + Send>>;

/// Turns the SSE events of the mock endpoint into `StreamPart`s: a text delta
/// for each `choices[0].delta.content`, then a `Finish` carrying the recorded
/// `finish_reason`.
fn parts_from_events(events: EventStream) -> PartStream {
    enum Phase {
        Start,
        Events,
        TextEnd,
        Finish,
        Done,
    }

    struct State {
        phase: Phase,
        events: EventStream,
        pending: Option<String>,
        text_started: bool,
        finish: FinishReason,
    }

    let initial = State {
        phase: Phase::Start,
        events,
        pending: None,
        text_started: false,
        finish: FinishReason {
            unified: FinishReasonUnified::Stop,
            raw: None,
        },
    };

    Box::pin(futures::stream::unfold(initial, |mut state| async move {
        loop {
            match state.phase {
                Phase::Start => {
                    state.phase = Phase::Events;
                    return Some((
                        Ok(StreamPart::StreamStart {
                            warnings: Vec::new(),
                        }),
                        state,
                    ));
                }
                Phase::Events => {
                    if let Some(delta) = state.pending.take() {
                        if state.text_started {
                            return Some((
                                Ok(StreamPart::TextDelta {
                                    id: "0".into(),
                                    delta,
                                    provider_metadata: None,
                                }),
                                state,
                            ));
                        }
                        state.text_started = true;
                        state.pending = Some(delta);
                        return Some((
                            Ok(StreamPart::TextStart {
                                id: "0".into(),
                                provider_metadata: None,
                            }),
                            state,
                        ));
                    }
                    match state.events.next().await {
                        Some(Ok(value)) => {
                            if let Some(delta) = value
                                .pointer("/choices/0/delta/content")
                                .and_then(serde_json::Value::as_str)
                                && !delta.is_empty()
                            {
                                state.pending = Some(delta.to_owned());
                            }
                            if let Some(reason) = value
                                .pointer("/choices/0/finish_reason")
                                .and_then(serde_json::Value::as_str)
                            {
                                state.finish = FinishReason {
                                    unified: FinishReasonUnified::Stop,
                                    raw: Some(reason.to_owned()),
                                };
                            }
                        }
                        Some(Err(error)) => {
                            state.phase = Phase::Done;
                            return Some((Err(error), state));
                        }
                        None => {
                            state.phase = if state.text_started {
                                Phase::TextEnd
                            } else {
                                Phase::Finish
                            };
                        }
                    }
                }
                Phase::TextEnd => {
                    state.phase = Phase::Finish;
                    return Some((
                        Ok(StreamPart::TextEnd {
                            id: "0".into(),
                            provider_metadata: None,
                        }),
                        state,
                    ));
                }
                Phase::Finish => {
                    state.phase = Phase::Done;
                    return Some((
                        Ok(StreamPart::Finish {
                            finish_reason: state.finish.clone(),
                            usage: Default::default(),
                            provider_metadata: None,
                        }),
                        state,
                    ));
                }
                Phase::Done => return None,
            }
        }
    }))
}

/// A streaming model that starts its exchange while `do_stream` is awaited,
/// the way most providers do; the returned response body is polled after the
/// scope has ended.
struct MockStreamModel {
    base_url: String,
}

impl LanguageModel for MockStreamModel {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "mock-model"
    }

    fn do_generate<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<GenerateResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async { unreachable!("generation is not used in this test") })
    }

    fn do_stream<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StreamResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            let output = post_json_to_api(
                request(format!("{}/stream", self.base_url), "call-stream"),
                json!({"stream": true}),
                create_event_source_response_handler::<serde_json::Value>(),
                failed(),
            )
            .await?;
            Ok(StreamResult {
                stream: parts_from_events(output.value),
                request: None,
                response: None,
            })
        })
    }
}

/// A streaming model that opens its HTTP request only while the returned
/// stream is polled (the shape that needs `scope_stream` to be observed).
struct MockPollingModel {
    base_url: String,
}

impl LanguageModel for MockPollingModel {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "mock-model"
    }

    fn do_generate<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<GenerateResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async { unreachable!("generation is not used in this test") })
    }

    fn do_stream<'a, 'b, 'f>(
        &'a self,
        _: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StreamResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            let url = format!("{}/poll", self.base_url);
            let events = futures::stream::once(async move {
                post_json_to_api(
                    request(url, "call-poll"),
                    json!({"stream": true}),
                    create_event_source_response_handler::<serde_json::Value>(),
                    failed(),
                )
                .await
            })
            .map_ok(|output| output.value)
            .try_flatten();
            Ok(StreamResult {
                stream: parts_from_events(Box::pin(events)),
                request: None,
                response: None,
            })
        })
    }
}

#[tokio::test]
async fn scope_over_do_stream_records_one_complete_streaming_call() {
    let server = MockEndpoint::start_stream().await;
    let (recorder, directory) = recorder("stream");

    let call_id = "call-stream";
    let observer: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::for_call(call_id, recorder.clone()));
    let scope = DiagnosticScope::new(call_id, vec![observer]);
    let model = MockStreamModel {
        base_url: server.uri.clone(),
    };
    let options = CallOptions::new(vec![LanguageModelMessage::user_text("hi")]);

    recorder.record_input(call_id, &options, model.provider(), model.model_id());

    // The scope wraps the future that starts the exchange; the response body
    // is consumed afterwards, outside the scope.
    let mut stream = DiagnosticScope::scope(Some(scope), model.do_stream(&options))
        .await
        .unwrap()
        .stream;

    let mut text = String::new();
    let mut finish = None;
    while let Some(part) = stream.next().await {
        match part.unwrap() {
            StreamPart::TextDelta { delta, .. } => text.push_str(&delta),
            StreamPart::Finish { finish_reason, .. } => finish = Some(finish_reason),
            _ => {}
        }
    }

    recorder.record_outcome(call_id, &success_outcome());
    recorder.flush();

    assert_eq!(text, "hi");
    assert_eq!(finish.unwrap().unified, FinishReasonUnified::Stop);

    let recordings = read_recordings(&directory, 1);
    let recorded = &recordings[0];
    assert_eq!(recorded.call_id, call_id);
    assert!(recorded.complete);
    assert!(recorded.transport_closed);
    assert_eq!(recorded.input.as_captured().unwrap().prompt.len(), 1);
    assert_eq!(recorded.outcome.status, OutcomeStatus::Success);
    assert_eq!(recorded.outcome.finish_reason.as_deref(), Some("stop"));
    assert_eq!(recorded.exchanges.len(), 1);

    let exchange = &recorded.exchanges[0];
    assert!(matches!(
        exchange.terminal,
        Some(ExchangeTerminal::Completed {
            by: CompletionReason::Eof | CompletionReason::ProtocolMarker
        })
    ));
    assert!(exchange.request.url.ends_with("/stream"));
    let response = exchange.response.as_ref().unwrap();
    assert_eq!(response.status, 200);
    let Captured::Captured { value: chunks } = &exchange.chunks else {
        panic!("expected captured stream chunks");
    };
    assert!(!chunks.is_empty());
    let raw: Vec<u8> = chunks
        .iter()
        .flat_map(|chunk| {
            base64::engine::general_purpose::STANDARD
                .decode(&chunk.data)
                .unwrap()
        })
        .collect();
    assert!(String::from_utf8(raw).unwrap().contains("data: [DONE]"));
    assert_eq!(server.served_paths(), ["/stream".to_owned()]);

    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn scope_stream_records_a_request_started_while_the_stream_is_polled() {
    let server = MockEndpoint::start_stream().await;
    let (recorder, directory) = recorder("scope-stream");
    let options = CallOptions::new(vec![LanguageModelMessage::user_text("hi")]);
    let model = MockPollingModel {
        base_url: server.uri.clone(),
    };

    // Without scope_stream the request starts during a poll, outside the
    // scope: the observer is not active, so the exchange is not recorded.
    let unwrapped = "call-poll-unwrapped";
    let observer: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::for_call(unwrapped, recorder.clone()));
    recorder.record_input(unwrapped, &options, model.provider(), model.model_id());
    let mut stream = DiagnosticScope::scope(
        Some(DiagnosticScope::new(unwrapped, vec![observer])),
        model.do_stream(&options),
    )
    .await
    .unwrap()
    .stream;
    while let Some(part) = stream.next().await {
        part.unwrap();
    }
    recorder.record_outcome(unwrapped, &success_outcome());
    recorder.record_transport_closed(unwrapped);
    recorder.flush();

    // With scope_stream every poll runs under the scope, so the request and
    // the whole response body are observed.
    let wrapped = "call-poll-wrapped";
    let observer: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::for_call(wrapped, recorder.clone()));
    let scope = DiagnosticScope::new(wrapped, vec![observer]);
    recorder.record_input(wrapped, &options, model.provider(), model.model_id());
    let stream = DiagnosticScope::scope(Some(scope.clone()), model.do_stream(&options))
        .await
        .unwrap()
        .stream;
    let mut stream = DiagnosticScope::scope_stream(Some(scope), stream);
    while let Some(part) = stream.next().await {
        part.unwrap();
    }
    recorder.record_outcome(wrapped, &success_outcome());
    recorder.flush();

    let mut recordings = read_recordings(&directory, 2);
    recordings.sort_by(|a, b| a.call_id.cmp(&b.call_id));

    assert_eq!(recordings[0].call_id, unwrapped);
    assert!(
        recordings[0].exchanges.is_empty(),
        "an unobserved poll-time request must not fabricate an exchange"
    );

    let recorded = &recordings[1];
    assert_eq!(recorded.call_id, wrapped);
    assert!(recorded.complete);
    assert!(recorded.transport_closed);
    assert_eq!(recorded.outcome.status, OutcomeStatus::Success);
    assert_eq!(recorded.exchanges.len(), 1);
    assert!(matches!(
        recorded.exchanges[0].terminal,
        Some(ExchangeTerminal::Completed {
            by: CompletionReason::Eof | CompletionReason::ProtocolMarker
        })
    ));
    assert_eq!(recorded.exchanges[0].response.as_ref().unwrap().status, 200);

    assert_eq!(
        server.served_paths(),
        ["/poll".to_owned(), "/poll".to_owned()]
    );

    let _ = std::fs::remove_dir_all(directory);
}
