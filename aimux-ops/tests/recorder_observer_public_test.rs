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

use aimux_core::recording::{
    JsonlRecorder, OutcomeRecord, OutcomeStatus, Recorder, RecorderFetchObserver, Recording,
};
use aimux_provider::LanguageModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::types::{FinishReason, FinishReasonUnified};
use aimux_provider_utils::{
    DiagnosticScope, FetchObserver, HttpRequest, ProviderErrorParts,
    create_json_error_response_handler, create_json_response_handler, post_json_to_api,
};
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
            error: None,
            error_value: None,
            decision_result: None,
            usage: None,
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

/// A loopback HTTP server that answers every request with `200` and a JSON
/// body, recording the path it served.
struct MockEndpoint {
    uri: String,
    served: Arc<Mutex<Vec<String>>>,
}

impl MockEndpoint {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&served);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, Arc::clone(&recorder)));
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

async fn answer(mut stream: TcpStream, served: Arc<Mutex<Vec<String>>>) {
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
    let body = r#"{"ok":true}"#;
    let length = body.len();
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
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
    assert!(exchange.finalized);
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
