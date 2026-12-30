use std::sync::Arc;
#[cfg(feature = "realtime")]
use std::time::Duration;

#[cfg(feature = "realtime")]
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
#[cfg(feature = "realtime")]
use tokio_tungstenite::tungstenite::{
    Message,
    protocol::{CloseFrame, Role, frame::coding::CloseCode},
};

use aimux_provider::error::AiMuxError;
use aimux_provider::shared::SharedProviderOptions;
#[cfg(feature = "realtime")]
use aimux_provider::transcription_model::{
    AudioChunk, InputAudioFormat, TranscriptionStreamOptions, TranscriptionStreamPart,
};
use aimux_provider::transcription_model::{
    AudioInput, TranscriptionCallOptions, TranscriptionModel,
};
#[cfg(feature = "realtime")]
use aimux_provider_utils::ws::{WebSocketRequest, WsConnection, WsConnector};

use crate::google::{GoogleProviderSettings, GoogleTranscriptionModel, create_google};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

/// The server end of one mocked WebSocket (upstream `MockWebSocket`): the
/// test reads what the model sent and plays the Gemini Live API.
type ServerSocket = WebSocketStream<DuplexStream>;

#[cfg(feature = "realtime")]
/// Upstream `webSocket: MockWebSocket`: every connection is an in-memory
/// pipe whose server end, with the requested URL, goes to the test.
struct MockWebSocket {
    instances: mpsc::UnboundedSender<(String, ServerSocket)>,
}

#[cfg(feature = "realtime")]
#[async_trait::async_trait]
impl WsConnector for MockWebSocket {
    async fn connect(&self, request: &WebSocketRequest) -> Result<WsConnection, AiMuxError> {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let client = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let server = WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;
        self.instances
            .send((request.url.clone(), server))
            .expect("test holds the receiver");
        Ok(WsConnection::from_transport(Box::new(client), request))
    }
}

/// Upstream `createModel`: the default base URL, `x-goog-api-key:
/// test-api-key`, the mock WebSocket and (for the unary cases) a mock fetch.
fn create_model(
    model_id: &str,
    fetch: Option<&Arc<MockFetch>>,
) -> (
    GoogleTranscriptionModel,
    mpsc::UnboundedReceiver<(String, ServerSocket)>,
) {
    let (_connections, receiver) = mpsc::unbounded_channel();
    let model = create_google(GoogleProviderSettings {
        api_key: Some("test-api-key".into()),
        fetch: fetch.map(MockFetch::transport),
        #[cfg(feature = "realtime")]
        web_socket: Some(Arc::new(MockWebSocket {
            instances: _connections,
        })),
        ..Default::default()
    })
    .unwrap()
    .transcription(model_id);
    (model, receiver)
}

fn google_options(value: Value) -> Option<SharedProviderOptions> {
    let Value::Object(map) = value else {
        panic!("options must be an object")
    };
    Some([("google".to_string(), map)].into_iter().collect())
}

/// `providerOptions: {}`.
fn empty_options() -> Option<SharedProviderOptions> {
    Some(SharedProviderOptions::new())
}

fn wav_call(provider_options: Option<SharedProviderOptions>) -> TranscriptionCallOptions {
    let mut call = TranscriptionCallOptions::new(AudioInput::Binary(vec![1, 2, 3, 4]), "audio/wav");
    call.provider_options = provider_options;
    call
}

fn interactions_response() -> Value {
    json!({
        "id": "interactions/test",
        "status": "completed",
        "steps": [{"type": "model_output", "content": [{"type": "text", "text": "Hello world."}]}],
        "usage": {"total_tokens": 10, "total_input_tokens": 10, "total_output_tokens": 0},
    })
}

#[cfg(feature = "realtime")]
/// `convertArrayToReadableStream(chunks)`.
fn audio_stream(
    chunks: Vec<Vec<u8>>,
) -> std::pin::Pin<Box<dyn futures::Stream<Item = AudioChunk> + Send>> {
    Box::pin(futures::stream::iter(
        chunks.into_iter().map(AudioChunk::Binary),
    ))
}

#[cfg(feature = "realtime")]
fn stream_options(
    audio: std::pin::Pin<Box<dyn futures::Stream<Item = AudioChunk> + Send>>,
    rate: u32,
    provider_options: Option<SharedProviderOptions>,
) -> TranscriptionStreamOptions {
    TranscriptionStreamOptions {
        audio,
        input_audio_format: InputAudioFormat {
            format_type: "audio/pcm".into(),
            rate: Some(rate),
        },
        provider_options,
        abort_signal: None,
        headers: None,
        include_raw_chunks: false,
        timeout: None,
    }
}

#[cfg(feature = "realtime")]
type Parts = Vec<Result<TranscriptionStreamPart, AiMuxError>>;

#[cfg(feature = "realtime")]
/// `convertReadableStreamToArray(result.stream)`, running while the test
/// plays the server.
async fn start_stream(
    model: &GoogleTranscriptionModel,
    options: TranscriptionStreamOptions,
) -> tokio::task::JoinHandle<Parts> {
    let result = model
        .do_stream(options)
        .expect("the model streams")
        .await
        .unwrap();
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), result.stream.collect::<Parts>())
            .await
            .expect("the stream ends")
    })
}

#[cfg(feature = "realtime")]
async fn parts_of(handle: tokio::task::JoinHandle<Parts>) -> Parts {
    handle.await.unwrap()
}

#[cfg(feature = "realtime")]
fn json_parts(parts: &Parts) -> Vec<Value> {
    parts
        .iter()
        .map(|part| serde_json::to_value(part.as_ref().unwrap()).unwrap())
        .collect()
}

#[cfg(feature = "realtime")]
/// The next text frame the model sent, parsed (`ws.send.mock.calls[i][0]`).
async fn sent(ws: &mut ServerSocket) -> Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("the model sends a frame")
        {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(_)) => {}
            other => panic!("expected a text frame, got {other:?}"),
        }
    }
}

#[cfg(feature = "realtime")]
/// `ws.message(value)`.
async fn message(ws: &mut ServerSocket, value: Value) {
    ws.send(Message::Text(value.to_string())).await.unwrap();
}

#[cfg(feature = "realtime")]
/// `ws.serverClose(code, reason)`.
async fn server_close(ws: &mut ServerSocket, code: u16, reason: &str) {
    ws.send(Message::Close(Some(CloseFrame {
        code: CloseCode::from(code),
        reason: reason.to_string().into(),
    })))
    .await
    .unwrap();
}

#[cfg(feature = "realtime")]
/// Upstream's `await flush()` after `setupComplete`: the model has sent its
/// audio and `audioStreamEnd`.
async fn flush_audio(ws: &mut ServerSocket) {
    while sent(ws).await["realtimeInput"]["audioStreamEnd"] != true {}
}

mod do_generate {
    use super::*;

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doGenerate › omits generation_config when no transcription options are set
    #[tokio::test]
    async fn omits_generation_config_when_no_transcription_options_are_set() {
        let mock = MockFetch::new(vec![Canned::json(&interactions_response())]);
        let (model, _) = create_model("gemini-3.5-transcribe", Some(&mock));

        model.do_generate(&wav_call(empty_options())).await.unwrap();

        assert!(
            mock.seen()[0]
                .json_body()
                .get("generation_config")
                .is_none()
        );
    }
}

#[cfg(feature = "realtime")]
mod do_stream {
    use super::*;

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › passes the SMART transcription mode into the live setup
    #[tokio::test]
    async fn passes_the_smart_transcription_mode_into_the_live_setup() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let parts = start_stream(
            &model,
            stream_options(
                audio_stream(vec![vec![1, 2]]),
                16000,
                google_options(json!({"mode": "SMART"})),
            ),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();

        assert_eq!(
            sent(&mut ws).await,
            json!({
                "setup": {
                    "model": "models/gemini-3.5-transcribe-live",
                    "inputAudioTranscription": {"mode": "SMART"},
                },
            })
        );

        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;
        message(
            &mut ws,
            json!({"serverContent": {"inputTranscription": {"text": "hi", "finished": true}}}),
        )
        .await;
        message(
            &mut ws,
            json!({"serverContent": {"interactionStatus": "IDLE"}}),
        )
        .await;

        let parts = parts_of(parts).await;
        assert!(parts.iter().all(Result::is_ok), "{parts:?}");
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › accepts the pre-launch REQUIRES_ACTION interaction status as idle
    #[tokio::test]
    async fn accepts_the_pre_launch_requires_action_interaction_status_as_idle() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let parts = start_stream(
            &model,
            stream_options(audio_stream(vec![vec![1, 2]]), 16000, empty_options()),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;

        message(
            &mut ws,
            json!({"serverContent": {"inputTranscription": {"text": "hi", "finished": true}}}),
        )
        .await;
        message(
            &mut ws,
            json!({"serverContent": {"interactionStatus": "REQUIRES_ACTION"}}),
        )
        .await;

        let parts = json_parts(&parts_of(parts).await);
        let last = parts.last().unwrap();
        assert_eq!(last["type"], "finish");
        assert_eq!(last["text"], "hi");
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › falls back to the latest interim partial when no final segment arrives
    #[tokio::test]
    async fn falls_back_to_the_latest_interim_partial_when_no_final_segment_arrives() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let parts = start_stream(
            &model,
            stream_options(audio_stream(vec![vec![1, 2]]), 16000, empty_options()),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;

        message(
            &mut ws,
            json!({"serverContent": {"interimInputTranscription": {"text": "hello wor"}}}),
        )
        .await;
        message(
            &mut ws,
            json!({"serverContent": {"interimInputTranscription": {"text": "hello world."}}}),
        )
        .await;
        message(
            &mut ws,
            json!({"serverContent": {"interactionStatus": "IDLE"}}),
        )
        .await;

        let parts = json_parts(&parts_of(parts).await);
        assert_eq!(
            parts[parts.len() - 2],
            json!({"type": "transcript-final", "id": "google-segment-0", "text": "hello world."})
        );
        let last = &parts[parts.len() - 1];
        assert_eq!(last["type"], "finish");
        assert_eq!(last["text"], "hello world.");
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › finishes with accumulated text when the server closes after audio ended
    #[tokio::test]
    async fn finishes_with_accumulated_text_when_the_server_closes_after_audio_ended() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let parts = start_stream(
            &model,
            stream_options(audio_stream(vec![vec![1, 2]]), 16000, empty_options()),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;

        message(
            &mut ws,
            json!({"serverContent": {"inputTranscription": {"text": "partial words"}}}),
        )
        .await;
        server_close(&mut ws, 1000, "").await;

        let parts = json_parts(&parts_of(parts).await);
        let last = parts.last().unwrap();
        assert_eq!(last["type"], "finish");
        assert_eq!(last["text"], "partial words");
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › errors when the socket closes before the audio ended
    #[tokio::test]
    async fn errors_when_the_socket_closes_before_the_audio_ended() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        // a never-ending audio stream: the reader stays pending
        let parts = start_stream(
            &model,
            stream_options(Box::pin(futures::stream::pending()), 16000, empty_options()),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        server_close(&mut ws, 1011, "internal error").await;

        let parts = parts_of(parts).await;
        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(
            error.to_string().contains(
                "closed unexpectedly before finishing (code 1011, reason: internal error)"
            ),
            "{error}"
        );
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › surfaces server error messages
    #[tokio::test]
    async fn surfaces_server_error_messages() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let parts = start_stream(
            &model,
            stream_options(audio_stream(vec![vec![1]]), 16000, empty_options()),
        )
        .await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;
        message(&mut ws, json!({"error": {"message": "quota exceeded"}})).await;

        let parts = parts_of(parts).await;
        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(error.to_string().contains("quota exceeded"), "{error}");
    }

    /// aimux's own: aborting an established session cancels the stream and
    /// closes the socket before surfacing the cancellation error.
    #[tokio::test]
    async fn aborts_mid_stream_and_closes_the_socket() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);
        let abort = aimux_provider::AbortSignal::new();
        let mut options =
            stream_options(Box::pin(futures::stream::pending()), 16000, empty_options());
        options.abort_signal = Some(abort.clone());
        let parts = start_stream(&model, options).await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        // Let the session settle into its receive loop before aborting.
        tokio::time::sleep(Duration::from_millis(20)).await;

        abort.abort();

        let parts = parts_of(parts).await;
        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(matches!(error, AiMuxError::Aborted(_)), "{error:?}");

        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(frame) = ws.next().await {
                if let Ok(Message::Close(_)) = frame {
                    return true;
                }
            }
            false
        })
        .await
        .expect("the client closes the socket");
        assert!(closed, "expected the client to send a Close frame");
    }

    /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › emits raw chunks when includeRawChunks is set
    #[tokio::test]
    async fn emits_raw_chunks_when_include_raw_chunks_is_set() {
        let (model, mut instances) = create_model("gemini-3.5-transcribe-live", None);

        let mut options = stream_options(audio_stream(vec![vec![1]]), 16000, empty_options());
        options.include_raw_chunks = true;
        let parts = start_stream(&model, options).await;
        let (_, mut ws) = instances.recv().await.unwrap();
        message(&mut ws, json!({"setupComplete": {}})).await;
        flush_audio(&mut ws).await;
        message(
            &mut ws,
            json!({"serverContent": {"inputTranscription": {"text": "ok", "finished": true}}}),
        )
        .await;
        message(
            &mut ws,
            json!({"serverContent": {"interactionStatus": "IDLE"}}),
        )
        .await;

        let parts = json_parts(&parts_of(parts).await);
        assert!(parts.iter().filter(|part| part["type"] == "raw").count() > 0);
    }

    /// An injected transport whose outbound sink is always ready (zero
    /// backpressure) while inbound frames are queued ready for immediate
    /// polling.
    struct AlwaysReadyTransport {
        inbound: std::collections::VecDeque<Result<Message, tokio_tungstenite::tungstenite::Error>>,
        sent: Arc<std::sync::Mutex<Vec<Message>>>,
    }

    impl futures::Stream for AlwaysReadyTransport {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            match self.inbound.pop_front() {
                Some(item) => std::task::Poll::Ready(Some(item)),
                None => std::task::Poll::Pending,
            }
        }
    }

    impl futures::Sink<Message> for AlwaysReadyTransport {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.sent.lock().unwrap().push(item);
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    struct ReadyTransportConnector {
        inbound: std::sync::Mutex<Vec<Result<Message, tokio_tungstenite::tungstenite::Error>>>,
        sent: Arc<std::sync::Mutex<Vec<Message>>>,
    }

    #[async_trait::async_trait]
    impl WsConnector for ReadyTransportConnector {
        async fn connect(&self, request: &WebSocketRequest) -> Result<WsConnection, AiMuxError> {
            let inbound = std::mem::take(&mut *self.inbound.lock().unwrap())
                .into_iter()
                .collect();
            Ok(WsConnection::from_transport(
                Box::new(AlwaysReadyTransport {
                    inbound,
                    sent: Arc::clone(&self.sent),
                }),
                request,
            ))
        }
    }

    /// aimux's own: fair full-duplex polling delivers ready inbound transcript
    /// and peer-close frames even when the audio input stream is continuously
    /// ready (never yields `Pending` or reaches EOF) and the outbound transport
    /// has zero send backpressure.
    #[tokio::test]
    async fn processes_ready_inbound_transcript_and_peer_close_while_audio_stays_ready() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let connector = Arc::new(ReadyTransportConnector {
            inbound: std::sync::Mutex::new(vec![
                Ok(Message::Text(json!({"setupComplete": {}}).to_string())),
                Ok(Message::Text(
                    json!({
                        "serverContent": {
                            "inputTranscription": {
                                "text": "live while sending",
                                "finished": true
                            }
                        }
                    })
                    .to_string(),
                )),
                Ok(Message::Close(Some(CloseFrame {
                    code: CloseCode::Error,
                    reason: "peer stop".into(),
                }))),
            ]),
            sent: Arc::clone(&sent),
        });
        let model = create_google(GoogleProviderSettings {
            api_key: Some("test-api-key".into()),
            web_socket: Some(connector),
            ..Default::default()
        })
        .unwrap()
        .transcription("gemini-3.5-transcribe-live");

        // Infinite, always-ready audio stream: never yields Pending and never reaches EOF.
        let infinite_audio = Box::pin(futures::stream::repeat(AudioChunk::Binary(vec![
            1, 2, 3, 4,
        ])));
        let result = model
            .do_stream(stream_options(infinite_audio, 16000, empty_options()))
            .expect("the model streams")
            .await
            .unwrap();
        let parts: Parts = tokio::time::timeout(Duration::from_secs(2), result.stream.collect())
            .await
            .expect(
                "inbound transcript and peer close are processed without waiting for audio EOF",
            );

        let saw_final = parts.iter().any(|part| {
            matches!(
                part,
                Ok(TranscriptionStreamPart::TranscriptFinal { text, .. }) if text == "live while sending"
            )
        });
        assert!(
            saw_final,
            "expected TranscriptFinal before peer close, got {parts:?}"
        );

        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("closed unexpectedly before finishing (code 1011, reason: peer stop)"),
            "expected peer close error before input EOF, got {error}"
        );

        let sent_frames = sent.lock().unwrap();
        let sent_eof = sent_frames
            .iter()
            .any(|msg| matches!(msg, Message::Text(t) if t.contains("\"audioStreamEnd\":true")));
        assert!(
            !sent_eof,
            "audio stream never ended, so audioStreamEnd must not have been sent"
        );
    }
}

// ── Older ports (previously `tests/google_transcription_test.rs`) ──
//
// Rust translation of the Google transcription model tests.
//
// Source: `reference/aisdk-pinned/google/src/transcription/google-transcription-model.test.ts`.
// The live (`doStream`) cases run against a local WebSocket server that plays
// the Gemini Live API; the upstream `_internal.finishGraceMs` and
// `_internal.currentDate` hooks have no Rust counterpart.

mod older_transcription {
    use std::sync::Arc;
    #[cfg(feature = "realtime")]
    use std::sync::Mutex;

    #[cfg(feature = "realtime")]
    use futures::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    #[cfg(feature = "realtime")]
    use tokio::net::TcpListener;
    #[cfg(feature = "realtime")]
    use tokio_tungstenite::tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::{CloseFrame, frame::coding::CloseCode},
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::google::{GoogleProviderSettings, create_google};
    #[cfg(feature = "realtime")]
    use aimux_provider::error::AiMuxError;
    use aimux_provider::provider::Provider;
    use aimux_provider::shared::SharedProviderOptions;
    #[cfg(feature = "realtime")]
    use aimux_provider::transcription_model::{
        AudioChunk, InputAudioFormat, TranscriptionStreamOptions, TranscriptionStreamPart,
    };
    use aimux_provider::transcription_model::{
        AudioInput, TranscriptionCallOptions, TranscriptionModel,
    };

    fn model(base_url: &str, model_id: &str) -> Arc<dyn TranscriptionModel> {
        create_google(GoogleProviderSettings {
            api_key: Some("test-api-key".to_string()),
            base_url: Some(base_url.to_string()),
            ..Default::default()
        })
        .unwrap()
        .transcription_model(model_id)
        .unwrap()
        .unwrap()
    }

    fn google_options(value: Value) -> Option<SharedProviderOptions> {
        let Value::Object(map) = value else {
            panic!("options must be an object")
        };
        Some([("google".to_string(), map)].into_iter().collect())
    }

    // ── doGenerate ──────────────────────────────────────────────────────────────

    async fn interactions_server(body: Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/interactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        server
    }

    fn hello_world() -> Value {
        json!({
            "id": "interactions/test",
            "status": "completed",
            "steps": [{"type": "model_output", "content": [{"type": "text", "text": "Hello world."}]}],
            "usage": {"total_tokens": 10, "total_input_tokens": 10, "total_output_tokens": 0},
        })
    }

    fn wav_call(provider_options: Option<SharedProviderOptions>) -> TranscriptionCallOptions {
        let mut call =
            TranscriptionCallOptions::new(AudioInput::Binary(vec![1, 2, 3, 4]), "audio/wav");
        call.provider_options = provider_options;
        call
    }

    /// partial: `transcribes audio via the Interactions API with transcription_config`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn transcribes_audio_via_the_interactions_api_with_transcription_config() {
        let server = interactions_server(hello_world()).await;
        let result = model(&server.uri(), "gemini-3.5-transcribe")
            .do_generate(&wav_call(google_options(json!({
                "customVocabulary": ["Gemini", "Kubernetes"],
                "languageCodes": ["es-ES"],
                "mode": "SMART",
            }))))
            .await
            .unwrap();
        assert_eq!(result.text, "Hello world.");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests[0].body_json::<Value>().unwrap(),
            json!({
                "model": "gemini-3.5-transcribe",
                "input": [{"type": "audio", "data": "AQIDBA==", "mime_type": "audio/wav"}],
                "generation_config": {"transcription_config": {
                    "language_codes": ["es-ES"],
                    "custom_vocabulary": ["Gemini", "Kubernetes"],
                    "mode": {"type": "smart"},
                }},
            })
        );
        assert_eq!(
            requests[0].headers.get("x-goog-api-key").unwrap(),
            "test-api-key"
        );
        assert_eq!(
            serde_json::to_value(result.provider_metadata.unwrap()).unwrap(),
            json!({"google": {"usage": {"total_tokens": 10, "total_input_tokens": 10, "total_output_tokens": 0}}})
        );
    }

    mod do_generate {
        use super::*;

        /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doGenerate › maps diarization and word timestamps into the mode object
        #[tokio::test]
        async fn maps_diarization_and_word_timestamps_into_the_mode_object() {
            let server = interactions_server(hello_world()).await;
            model(&server.uri(), "gemini-3.5-transcribe")
                .do_generate(&wav_call(google_options(
                    json!({"diarization": true, "wordTimestamp": true}),
                )))
                .await
                .unwrap();
            let body: Value = server.received_requests().await.unwrap()[0]
                .body_json()
                .unwrap();
            assert_eq!(
                body["generation_config"]["transcription_config"],
                json!({"mode": {
                    "type": "verbatim",
                    "diarization_mode": "speaker",
                    "timestamp_granularities": ["word"],
                }})
            );
        }

        /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doGenerate › extracts word segments from word_info annotations
        #[tokio::test]
        async fn extracts_word_segments_from_word_info_annotations() {
            let word = |text: &str, start: &str, end: &str| json!({"type": "word_info", "text": text, "speaker": "spk:0", "start_offset": start, "end_offset": end});
            let server = interactions_server(json!({
                "id": "interactions/test",
                "status": "completed",
                "steps": [{"type": "model_output", "content": [{
                    "type": "text",
                    "text": "The quick brown fox.",
                    "annotations": [
                        word("The", "0.100s", "0.100s"),
                        word("quick", "0.100s", "0.400s"),
                        word("brown", "0.400s", "0.700s"),
                        word("fox.", "0.700s", "1s"),
                    ],
                }]}],
                "usage": {"total_input_tokens": 64},
            }))
            .await;
            let result = model(&server.uri(), "gemini-3.5-transcribe")
                .do_generate(&wav_call(google_options(json!({}))))
                .await
                .unwrap();
            assert_eq!(result.text, "The quick brown fox.");
            let segments: Vec<(String, f64, f64)> = result
                .segments
                .into_iter()
                .map(|s| (s.text, s.start_second, s.end_second))
                .collect();
            assert_eq!(
                segments,
                [
                    ("The".to_string(), 0.1, 0.1),
                    ("quick".to_string(), 0.1, 0.4),
                    ("brown".to_string(), 0.4, 0.7),
                    ("fox.".to_string(), 0.7, 1.0),
                ]
            );
        }

        /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doGenerate › rejects unary transcription on live model ids
        #[tokio::test]
        async fn rejects_unary_transcription_on_live_model_ids() {
            let error = model("http://127.0.0.1:1", "gemini-3.5-transcribe-live")
                .do_generate(&wav_call(google_options(json!({}))))
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("only supports streaming transcription")
            );
        }
    }

    /// partial: `omits generation_config when no transcription options are set`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn omits_generation_config_when_no_transcription_options_are_set() {
        let server = interactions_server(hello_world()).await;
        model(&server.uri(), "gemini-3.5-transcribe")
            .do_generate(&wav_call(google_options(json!({}))))
            .await
            .unwrap();
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert!(body.get("generation_config").is_none());
    }

    // ── doStream ────────────────────────────────────────────────────────────────

    #[cfg(feature = "realtime")]
    #[derive(Default)]
    struct Captured {
        uri: String,
        received: Vec<Value>,
    }

    #[cfg(feature = "realtime")]
    /// What the local Live API server does once the setup message arrived.
    struct Script {
        /// Messages sent after the audio (and `audioStreamEnd`) was received.
        messages: Vec<Value>,
        /// Wait for the audio chunk and `audioStreamEnd` before sending `messages`.
        expect_audio: bool,
        /// Close with this code (and reason) after `messages`.
        close: Option<(u16, &'static str)>,
    }

    #[cfg(feature = "realtime")]
    async fn live_server(script: Script) -> (String, Arc<Mutex<Captured>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1beta", listener.local_addr().unwrap());
        let captured = Arc::new(Mutex::new(Captured::default()));
        let shared = Arc::clone(&captured);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let uri = Arc::clone(&shared);
            let handshake = move |request: &Request, response: Response| {
                uri.lock().unwrap().uri = request.uri().to_string();
                Ok(response)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(stream, handshake)
                .await
                .unwrap();
            let read = |ws_message: Message| {
                if let Message::Text(text) = ws_message {
                    shared
                        .lock()
                        .unwrap()
                        .received
                        .push(serde_json::from_str(&text).unwrap());
                    return Some(serde_json::from_str::<Value>(&text).unwrap());
                }
                None
            };
            // Setup first; audio is gated on the `setupComplete` acknowledgement.
            read(ws.next().await.unwrap().unwrap());
            ws.send(Message::Text(json!({"setupComplete": {}}).to_string()))
                .await
                .unwrap();
            if script.expect_audio {
                loop {
                    let Some(message) = read(ws.next().await.unwrap().unwrap()) else {
                        continue;
                    };
                    if message["realtimeInput"]["audioStreamEnd"] == true {
                        break;
                    }
                }
            }
            for message in script.messages {
                ws.send(Message::Text(message.to_string())).await.unwrap();
            }
            if let Some((code, reason)) = script.close {
                let _ = ws
                    .send(Message::Close(Some(CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.into(),
                    })))
                    .await;
            }
            while let Some(Ok(_)) = ws.next().await {}
        });
        (base_url, captured)
    }

    #[cfg(feature = "realtime")]
    fn stream_options(
        audio: futures::stream::BoxStream<'static, AudioChunk>,
        rate: Option<u32>,
        provider_options: Option<SharedProviderOptions>,
        include_raw_chunks: bool,
    ) -> TranscriptionStreamOptions {
        TranscriptionStreamOptions {
            audio,
            input_audio_format: InputAudioFormat {
                format_type: "audio/pcm".into(),
                rate,
            },
            provider_options,
            abort_signal: None,
            headers: None,
            include_raw_chunks,
            timeout: None,
        }
    }

    #[cfg(feature = "realtime")]
    fn one_chunk() -> futures::stream::BoxStream<'static, AudioChunk> {
        futures::stream::iter(vec![AudioChunk::Binary(vec![1, 2, 3])]).boxed()
    }

    #[cfg(feature = "realtime")]
    async fn run(
        base_url: &str,
        model_id: &str,
        options: TranscriptionStreamOptions,
    ) -> Vec<Result<TranscriptionStreamPart, AiMuxError>> {
        let result = model(base_url, model_id)
            .do_stream(options)
            .expect("the model has do_stream")
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), result.stream.collect())
            .await
            .expect("stream finished")
    }

    #[cfg(feature = "realtime")]
    fn describe(part: &TranscriptionStreamPart) -> String {
        match part {
            TranscriptionStreamPart::StreamStart { warnings } => {
                format!("start:{}", warnings.len())
            }
            TranscriptionStreamPart::TranscriptPartial { id, text, .. } => {
                format!("partial:{}:{text}", id.as_deref().unwrap())
            }
            TranscriptionStreamPart::TranscriptDelta { id, delta, .. } => {
                format!("delta:{}:{delta}", id.as_deref().unwrap())
            }
            TranscriptionStreamPart::TranscriptFinal { id, text, .. } => {
                format!("final:{}:{text}", id.as_deref().unwrap())
            }
            TranscriptionStreamPart::Finish { text, language, .. } => {
                format!("finish:{text}:{}", language.as_deref().unwrap_or("-"))
            }
            TranscriptionStreamPart::Raw { .. } => "raw".into(),
            other => format!("{other:?}"),
        }
    }

    #[cfg(feature = "realtime")]
    fn described(parts: &[Result<TranscriptionStreamPart, AiMuxError>]) -> Vec<String> {
        parts
            .iter()
            .map(|part| describe(part.as_ref().unwrap()))
            .collect()
    }

    #[cfg(feature = "realtime")]
    fn idle() -> Value {
        json!({"serverContent": {"interactionStatus": "IDLE"}})
    }

    #[cfg(feature = "realtime")]
    fn finished(text: &str) -> Value {
        json!({"serverContent": {"inputTranscription": {"text": text, "finished": true}}})
    }

    #[cfg(feature = "realtime")]
    /// partial: `streams transcription over the Gemini Live API WebSocket`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn streams_transcription_over_the_gemini_live_api_websocket() {
        let (base_url, captured) = live_server(Script {
        messages: vec![
            json!({"serverContent": {"interimInputTranscription": {"text": "hel"}}}),
            json!({"serverContent": {"inputTranscription": {"text": "hello ", "languageCode": "en-US"}}}),
            json!({"serverContent": {"inputTranscription": {"text": "world.", "finished": true}}}),
            json!({"usageMetadata": {"promptTokenCount": 7}, "serverContent": {"turnComplete": true, "interactionStatus": "IDLE"}}),
        ],
        expect_audio: true,
        close: None,
    })
    .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(
                one_chunk(),
                Some(16000),
                google_options(json!({"customVocabulary": ["Gemini"], "languageCodes": ["en-US"]})),
                false,
            ),
        )
        .await;
        assert_eq!(
            described(&parts),
            [
                "start:0",
                "partial:google-segment-0:hel",
                "delta:google-segment-0:hello ",
                "delta:google-segment-0:world.",
                "final:google-segment-0:hello world.",
                "finish:hello world.:en-US",
            ]
        );
        let Some(Ok(TranscriptionStreamPart::Finish {
            segments,
            provider_metadata,
            ..
        })) = parts.last()
        else {
            panic!("expected finish")
        };
        assert!(segments.is_empty());
        assert_eq!(
            serde_json::to_value(provider_metadata.as_ref().unwrap()).unwrap(),
            json!({"google": {"usageMetadata": {"promptTokenCount": 7}}})
        );
        let captured = captured.lock().unwrap();
        assert!(captured.uri.starts_with(
        "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=test-api-key"
    ));
        // setup, then (after setupComplete) the audio chunk and audioStreamEnd
        assert_eq!(
            captured.received,
            [
                json!({"setup": {
                    "model": "models/gemini-3.5-transcribe-live",
                    "inputAudioTranscription": {"languageCodes": ["en-US"], "customVocabulary": ["Gemini"]},
                }}),
                json!({"realtimeInput": {"audio": {"data": "AQID", "mimeType": "audio/pcm;rate=16000"}}}),
                json!({"realtimeInput": {"audioStreamEnd": true}}),
            ]
        );
    }

    #[cfg(feature = "realtime")]
    /// partial: `passes the SMART transcription mode into the live setup`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn passes_the_smart_transcription_mode_into_the_live_setup() {
        let (base_url, captured) = live_server(Script {
            messages: vec![finished("hi"), idle()],
            expect_audio: true,
            close: None,
        })
        .await;
        run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(
                one_chunk(),
                Some(16000),
                google_options(json!({"mode": "SMART"})),
                false,
            ),
        )
        .await;
        assert_eq!(
            captured.lock().unwrap().received[0],
            json!({"setup": {
                "model": "models/gemini-3.5-transcribe-live",
                "inputAudioTranscription": {"mode": "SMART"},
            }})
        );
    }

    #[cfg(feature = "realtime")]
    /// partial: `accepts the pre-launch REQUIRES_ACTION interaction status as idle`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn accepts_the_pre_launch_requires_action_interaction_status_as_idle() {
        let (base_url, _) = live_server(Script {
            messages: vec![
                finished("hi"),
                json!({"serverContent": {"interactionStatus": "REQUIRES_ACTION"}}),
            ],
            expect_audio: true,
            close: None,
        })
        .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(one_chunk(), Some(16000), None, false),
        )
        .await;
        assert_eq!(described(&parts).last().unwrap(), "finish:hi:-");
    }

    #[cfg(feature = "realtime")]
    /// partial: `falls back to the latest interim partial when no final segment arrives`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn falls_back_to_the_latest_interim_partial_when_no_final_segment_arrives() {
        let (base_url, _) = live_server(Script {
            messages: vec![
                json!({"serverContent": {"interimInputTranscription": {"text": "hello wor"}}}),
                json!({"serverContent": {"interimInputTranscription": {"text": "hello world."}}}),
                idle(),
            ],
            expect_audio: true,
            close: None,
        })
        .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(one_chunk(), Some(16000), None, false),
        )
        .await;
        let described = described(&parts);
        assert_eq!(
            described[described.len() - 2],
            "final:google-segment-0:hello world."
        );
        assert_eq!(described[described.len() - 1], "finish:hello world.:-");
    }

    #[cfg(feature = "realtime")]
    /// partial: `finishes with accumulated text when the server closes after audio ended`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn finishes_with_accumulated_text_when_the_server_closes_after_audio_ended() {
        let (base_url, _) = live_server(Script {
            messages: vec![
                json!({"serverContent": {"inputTranscription": {"text": "partial words"}}}),
            ],
            expect_audio: true,
            close: Some((1000, "")),
        })
        .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(one_chunk(), Some(16000), None, false),
        )
        .await;
        assert_eq!(described(&parts).last().unwrap(), "finish:partial words:-");
    }

    #[cfg(feature = "realtime")]
    /// partial: `errors when the socket closes before the audio ended`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn errors_when_the_socket_closes_before_the_audio_ended() {
        let (base_url, _) = live_server(Script {
            messages: vec![],
            expect_audio: false,
            close: Some((1011, "internal error")),
        })
        .await;
        // a never-ending audio stream
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(futures::stream::pending().boxed(), Some(16000), None, false),
        )
        .await;
        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(
            error.to_string().contains(
                "closed unexpectedly before finishing (code 1011, reason: internal error)"
            ),
            "{error}"
        );
    }

    #[cfg(feature = "realtime")]
    /// partial: `surfaces server error messages`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn surfaces_server_error_messages() {
        let (base_url, _) = live_server(Script {
            messages: vec![json!({"error": {"message": "quota exceeded"}})],
            expect_audio: true,
            close: None,
        })
        .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(one_chunk(), Some(16000), None, false),
        )
        .await;
        let error = parts.last().unwrap().as_ref().unwrap_err();
        assert!(error.to_string().contains("quota exceeded"));
    }

    #[cfg(feature = "realtime")]
    mod do_stream {
        use super::*;

        /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › rejects streaming on unary model ids
        #[tokio::test]
        async fn rejects_streaming_on_unary_model_ids() {
            let error = model("http://127.0.0.1:1", "gemini-3.5-transcribe")
                .do_stream(stream_options(one_chunk(), Some(16000), None, false))
                .expect("the model has do_stream")
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("does not support streaming transcription")
            );
        }

        /// upstream: @ai-sdk/google src/transcription/google-transcription-model.test.ts › doStream › rejects non-16kHz PCM input audio
        #[tokio::test]
        async fn rejects_non_16khz_pcm_input_audio() {
            let error = model("http://127.0.0.1:1", "gemini-3.5-transcribe-live")
                .do_stream(stream_options(one_chunk(), Some(24000), None, false))
                .expect("the model has do_stream")
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("only supports 16kHz 16-bit PCM input audio")
            );
        }
    }

    #[cfg(feature = "realtime")]
    /// partial: `emits raw chunks when includeRawChunks is set`; full port in src/google/tests/transcription/transcription_model.rs.
    #[tokio::test]
    async fn emits_raw_chunks_when_include_raw_chunks_is_set() {
        let (base_url, _) = live_server(Script {
            messages: vec![finished("ok"), idle()],
            expect_audio: true,
            close: None,
        })
        .await;
        let parts = run(
            &base_url,
            "gemini-3.5-transcribe-live",
            stream_options(one_chunk(), Some(16000), None, true),
        )
        .await;
        assert!(described(&parts).iter().any(|part| part == "raw"));
    }

    /// Only `transcribe` downloads an audio URL (layer 5's `AudioInput::Url`);
    /// the model itself refuses one before any request, as every transcription
    /// model does.
    #[tokio::test]
    async fn url_audio_is_refused_before_any_request() {
        let server = MockServer::start().await;
        let mut options = wav_call(None);
        options.audio = AudioInput::Url("https://cdn.test/a.wav".into());
        let error = model(&server.uri(), "gemini-3.5-transcribe")
            .do_generate(&options)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), AudioInput::url_error().to_string());
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

/// aimux's own: an option of the wrong type fails as `parseProviderOptions`
/// fails, with the schema error as the cause.
#[tokio::test]
async fn wrong_typed_options_fail_with_the_parse_provider_options_message() {
    let mock = MockFetch::new(vec![]);
    let (model, _instances) = create_model("gemini-3.5-transcribe", Some(&mock));
    let error = model
        .do_generate(&wav_call(google_options(json!({ "languageCodes": "en" }))))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, cause: Some(_) }
            if message == "Invalid argument for parameter providerOptions: invalid google provider options"),
        "{error:?}"
    );
    assert!(mock.seen().is_empty());
}
