//! Contract and E2E tests for `aimux_core::observation` (RFC-0051 C5a).

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use http::{HeaderMap, Method, StatusCode};
use indexmap::IndexMap;
use serial_test::{parallel, serial};

use aimux_core::decide::{DecideOptions, decide};
use aimux_core::embed::embed;
use aimux_core::generate_image::generate_image;
#[allow(deprecated)]
use aimux_core::generate_object::generate_object;
use aimux_core::generate_speech::generate_speech;
use aimux_core::generate_text::{
    GenerateTextOptions, Output, TextStreamPart, generate_text, generate_text_as_openai,
    stream_text, stream_text_as_openai,
};
use aimux_core::generate_video::generate_video;
use aimux_core::moa::{MoaConfig, MoaFailMode, MoaModel};
use aimux_core::observation::{
    CallFinishEvent, CallInput, CallInputEvent, CallObserver, CallOutcome, CallScope,
    CallStartEvent, CallTargetRef, ModelCallEvent, OperationKind,
};
use aimux_core::openai_output::OpenAiStreamOptions;
use aimux_core::parse_tool_call::ToolCallRepair;
use aimux_core::recording::{RingRecorder, init_recording};
use aimux_core::rerank::rerank;
use aimux_core::router::{FallbackPolicy, RouterConfig, RouterModel, RuleRouter};
use aimux_core::search::search;
use aimux_core::transcribe::{stream_transcribe, transcribe};
use aimux_provider::content::FilePartData;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionQuestion, DecisionQuestionType,
    DecisionResult,
};
use aimux_provider::download::{Download, DownloadFunction, DownloadRequest, DownloadedFile};
use aimux_provider::embedding_model::{
    EmbeddingCallOptions, EmbeddingModel, EmbeddingResponse, EmbeddingResult,
};
use aimux_provider::error::{AiMuxError, ApiCallError};
use aimux_provider::image_model::{ImageCallOptions, ImageModel, ImageOutputs, ImageResult};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::reranking_model::{
    RerankingCallOptions, RerankingDocuments, RerankingModel, RerankingRank, RerankingResult,
};
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::search_model::{SearchCallOptions, SearchModel, SearchResult};
use aimux_provider::shared::{FileData, ResponseInfo};
use aimux_provider::speech_model::{
    AudioData, SpeechCallOptions, SpeechModel, SpeechResponse, SpeechResult,
};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::tool::{FunctionTool, RawToolCall, Tool};
use aimux_provider::transcription_model::{
    AudioInput, InputAudioFormat, TranscriptionCallOptions, TranscriptionModel,
    TranscriptionResponse, TranscriptionResult, TranscriptionStreamOptions,
    TranscriptionStreamPart, TranscriptionStreamResult,
};
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use aimux_provider::video_model::{
    VideoCallOptions, VideoData, VideoModel, VideoOperationStart, VideoOperationStatus,
    VideoPollOptions, VideoResult,
};
use aimux_provider::{AbortSignal, content::UserContentPart};
use aimux_provider_utils::message::{ModelMessage, ModelPrompt, UserContent};
use aimux_provider_utils::{
    DiagnosticModel, DiagnosticScope, ExchangeMeta, ExchangePhase, Fetch, FetchError,
    FetchExchangeTerminal, FetchObserver, FetchRequest, FetchResponse, ModelCallAttempt,
    ObservedRequest, observe_fetch,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObsEvent {
    CallStarted {
        call_id: String,
        parent_call_id: Option<String>,
        operation: OperationKind,
        provider: String,
        model_id: String,
        target_ref: Option<CallTargetRef>,
    },
    CallInput {
        call_id: String,
        kind: &'static str,
        detail: String,
    },
    ModelCall {
        call_id: String,
        model_call: ModelCallAttempt,
        parent: Option<ModelCallAttempt>,
        step_label: Option<String>,
        model: Option<DiagnosticModel>,
    },
    ExchangeStarted {
        call_id: String,
        exchange_id: String,
        phase: ExchangePhase,
        step_label: Option<String>,
    },
    ExchangeFinished {
        call_id: String,
        exchange_id: String,
        terminal: FetchExchangeTerminal,
    },
    CallFinished {
        call_id: String,
        outcome: &'static str,
        has_usage: bool,
    },
    TransportClosed {
        call_id: String,
    },
}

#[derive(Default)]
struct RecordingFetch {
    events: Arc<Mutex<Vec<ObsEvent>>>,
}

impl FetchObserver for RecordingFetch {
    fn on_request_started(&self, meta: &ExchangeMeta, _request: ObservedRequest<'_>) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::ExchangeStarted {
                call_id: meta.call_id.to_string(),
                exchange_id: meta.exchange_id(),
                phase: meta.phase,
                step_label: meta.step_label.as_deref().map(str::to_owned),
            });
    }

    fn on_exchange_finished(
        &self,
        meta: &ExchangeMeta,
        _offset: Duration,
        terminal: &FetchExchangeTerminal,
    ) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::ExchangeFinished {
                call_id: meta.call_id.to_string(),
                exchange_id: meta.exchange_id(),
                terminal: terminal.clone(),
            });
    }
}

struct RecordingCallObserver {
    events: Arc<Mutex<Vec<ObsEvent>>>,
    fetch: Option<Arc<dyn FetchObserver>>,
}

impl RecordingCallObserver {
    fn new() -> Arc<Self> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let fetch: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
            events: events.clone(),
        });
        Arc::new(Self {
            events,
            fetch: Some(fetch),
        })
    }

    fn with_shared_fetch(fetch: Option<Arc<dyn FetchObserver>>) -> Arc<Self> {
        Arc::new(Self {
            events: Arc::new(Mutex::new(Vec::new())),
            fetch,
        })
    }

    fn events(&self) -> Vec<ObsEvent> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl CallObserver for RecordingCallObserver {
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> {
        self.fetch.clone()
    }

    fn on_call_started(&self, event: &CallStartEvent<'_>) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::CallStarted {
                call_id: event.call_id.to_owned(),
                parent_call_id: event.parent_call_id.map(str::to_owned),
                operation: event.operation,
                provider: event.model.provider.to_string(),
                model_id: event.model.model_id.to_string(),
                target_ref: event.target_ref.cloned(),
            });
    }

    fn on_call_input(&self, event: &CallInputEvent<'_>) {
        let (kind, detail) = match &event.input {
            CallInput::LanguageModel { .. } => ("language-model", String::new()),
            CallInput::Decision { .. } => ("decision", String::new()),
            CallInput::Embedding { .. } => ("embedding", String::new()),
            CallInput::Image { .. } => ("image", String::new()),
            CallInput::Speech { .. } => ("speech", String::new()),
            CallInput::Transcription { options } => {
                let tag = match &options.audio {
                    AudioInput::Binary(b) => format!("binary:{}:{}", b.len(), options.media_type),
                    AudioInput::Base64(_) => format!("base64:{}", options.media_type),
                    AudioInput::Url(u) => format!("url:{u}"),
                };
                ("transcription", tag)
            }
            CallInput::TranscriptionStream { options } => (
                "transcription-stream",
                options.input_audio_format.format_type.clone(),
            ),
            CallInput::Video { options } => ("video", format!("n={}", options.n)),
            CallInput::Rerank { .. } => ("rerank", String::new()),
            CallInput::Search { .. } => ("search", String::new()),
            _ => ("other", String::new()),
        };
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::CallInput {
                call_id: event.call_id.to_owned(),
                kind,
                detail,
            });
    }

    fn on_model_call(&self, event: &ModelCallEvent<'_>) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::ModelCall {
                call_id: event.call_id.to_owned(),
                model_call: event.model_call,
                parent: event.parent,
                step_label: event.step_label.map(str::to_owned),
                model: event.model.cloned(),
            });
    }

    fn on_call_finished(&self, event: &CallFinishEvent<'_>) {
        let (outcome, has_usage) = match &event.outcome {
            CallOutcome::LanguageModel { .. } => ("language-model", true),
            CallOutcome::Decision { .. } => ("decision", false),
            CallOutcome::Embedding { .. } => ("embedding", false),
            CallOutcome::Image { .. } => ("image", false),
            CallOutcome::Speech { .. } => ("speech", false),
            CallOutcome::Transcription { .. } => ("transcription", false),
            CallOutcome::TranscriptionStream { .. } => ("transcription-stream", false),
            CallOutcome::Video { .. } => ("video", false),
            CallOutcome::Rerank { .. } => ("rerank", false),
            CallOutcome::Search { .. } => ("search", false),
            CallOutcome::Error { usage, .. } => ("error", usage.is_some()),
            CallOutcome::Cancelled => ("cancelled", false),
            CallOutcome::Incomplete => ("incomplete", false),
            _ => ("other", false),
        };
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::CallFinished {
                call_id: event.call_id.to_owned(),
                outcome,
                has_usage,
            });
    }

    fn on_transport_closed(&self, call_id: &str) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObsEvent::TransportClosed {
                call_id: call_id.to_owned(),
            });
    }
}

struct StaticLeaf {
    body: Bytes,
}

#[async_trait]
impl Fetch for StaticLeaf {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        Ok(FetchResponse::from_bytes(
            StatusCode::OK,
            HeaderMap::new(),
            request.url,
            self.body.clone(),
        ))
    }
}

async fn run_observed_fetch(url: &str, body: Bytes) -> Bytes {
    let leaf = observe_fetch(Arc::new(StaticLeaf { body }));
    let response = leaf
        .fetch(FetchRequest::new(Method::POST, url.parse().unwrap()))
        .await
        .unwrap();
    let chunks: Vec<Bytes> = response.bytes_stream().map(Result::unwrap).collect().await;
    chunks.into_iter().next().unwrap_or_default()
}

fn retryable_error(msg: &str) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        is_retryable: true,
        ..ApiCallError::new(msg, "https://api.example.test", serde_json::json!({}))
    }))
}

fn ok_generate(text: &str) -> GenerateResult {
    GenerateResult {
        content: vec![GenerateContent::Text {
            text: text.to_owned(),
            provider_metadata: None,
        }],
        finish_reason: FinishReason {
            unified: FinishReasonUnified::Stop,
            raw: Some("stop".into()),
        },
        usage: Usage::default(),
        warnings: Vec::new(),
        request: None,
        response: None,
        provider_metadata: None,
        structured_output_text: None,
    }
}

struct MockLanguageModel {
    provider: &'static str,
    model_id: &'static str,
    do_http: bool,
    fail_times: AtomicUsize,
    panic_on_generate: bool,
    hang_on_generate: bool,
    emit_invalid_tool_call: bool,
}

impl MockLanguageModel {
    fn simple(provider: &'static str, model_id: &'static str) -> Self {
        Self {
            provider,
            model_id,
            do_http: false,
            fail_times: AtomicUsize::new(0),
            panic_on_generate: false,
            hang_on_generate: false,
            emit_invalid_tool_call: false,
        }
    }
}

#[async_trait]
impl LanguageModel for MockLanguageModel {
    fn provider(&self) -> &str {
        self.provider
    }
    fn model_id(&self) -> &str {
        self.model_id
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        if self.panic_on_generate {
            panic!("simulated provider panic in do_generate");
        }
        if self.hang_on_generate {
            struct HangLeaf;
            #[async_trait]
            impl Fetch for HangLeaf {
                async fn fetch(&self, _req: FetchRequest) -> Result<FetchResponse, FetchError> {
                    std::future::pending::<()>().await;
                    unreachable!()
                }
            }
            let leaf = observe_fetch(Arc::new(HangLeaf));
            let _ = leaf
                .fetch(FetchRequest::new(
                    Method::POST,
                    "https://api.example.test/hang".parse().unwrap(),
                ))
                .await;
            unreachable!()
        }
        if self.do_http {
            let _ = run_observed_fetch(
                "https://api.example.test/v1/chat",
                Bytes::from_static(b"{}"),
            )
            .await;
        }
        let prev = self.fail_times.load(Ordering::SeqCst);
        if prev > 0 && self.fail_times.fetch_sub(1, Ordering::SeqCst) > 0 {
            return Err(retryable_error("transient"));
        }
        if self.emit_invalid_tool_call {
            return Ok(GenerateResult {
                content: vec![GenerateContent::ToolCall(RawToolCall {
                    tool_call_id: "tc-1".into(),
                    tool_name: "lookup".into(),
                    input: "{invalid".into(),
                    provider_executed: None,
                    dynamic: None,
                    provider_metadata: None,
                })],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::ToolCalls,
                    raw: None,
                },
                usage: Usage::default(),
                warnings: Vec::new(),
                request: None,
                response: None,
                provider_metadata: None,
                structured_output_text: None,
            });
        }
        Ok(ok_generate(r#"{"ok":true}"#))
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let mut parts: Vec<Result<StreamPart, AiMuxError>> = vec![Ok(StreamPart::StreamStart {
            warnings: Vec::new(),
        })];
        if self.emit_invalid_tool_call {
            parts.push(Ok(StreamPart::ToolCall(RawToolCall {
                tool_call_id: "tc-1".into(),
                tool_name: "lookup".into(),
                input: "{invalid".into(),
                provider_executed: None,
                dynamic: None,
                provider_metadata: None,
            })));
        } else {
            parts.push(Ok(StreamPart::TextStart {
                id: "t1".into(),
                provider_metadata: None,
            }));
            parts.push(Ok(StreamPart::TextDelta {
                id: "t1".into(),
                delta: "hi".into(),
                provider_metadata: None,
            }));
            parts.push(Ok(StreamPart::TextEnd {
                id: "t1".into(),
                provider_metadata: None,
            }));
        }
        parts.push(Ok(StreamPart::Finish {
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("stop".into()),
            },
            usage: Usage::default(),
            provider_metadata: None,
        }));
        let body_stream = if self.do_http {
            let leaf = observe_fetch(Arc::new(StaticLeaf {
                body: Bytes::from_static(b"data: [DONE]\n\n"),
            }));
            let resp = leaf
                .fetch(FetchRequest::new(
                    Method::POST,
                    "https://api.example.test/v1/stream".parse().unwrap(),
                ))
                .await
                .unwrap();
            let mut bytes = resp.bytes_stream();
            Box::pin(async_stream::stream! {
                while bytes.next().await.is_some() {}
                for item in parts {
                    yield item;
                }
            }) as futures::stream::BoxStream<'static, Result<StreamPart, AiMuxError>>
        } else {
            stream::iter(parts).boxed()
        };
        Ok(StreamResult {
            stream: body_stream,
            request: None,
            response: None,
        })
    }
}

struct MockDecisionModel;
#[async_trait]
impl DecisionModel for MockDecisionModel {
    fn provider(&self) -> &str {
        "mock.decide"
    }
    fn model_id(&self) -> &str {
        "d-1"
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        &[DecisionQuestionType::Boolean]
    }
    async fn do_decide(&self, _opts: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let mut answers = IndexMap::new();
        answers.insert("q1".into(), DecisionAnswer::Boolean { probability: 0.9 });
        Ok(DecisionResult {
            answers,
            usage: None,
            warnings: Vec::new(),
            rounding: None,
            provider_metadata: None,
            response: Some(ResponseInfo::default()),
        })
    }
}

struct MockEmbeddingModel;
#[async_trait]
impl EmbeddingModel for MockEmbeddingModel {
    fn provider(&self) -> &str {
        "mock.embed"
    }
    fn model_id(&self) -> &str {
        "e-1"
    }
    fn max_embeddings_per_call(&self) -> Option<u32> {
        None
    }
    fn supports_parallel_calls(&self) -> bool {
        true
    }
    async fn do_embed(&self, _opts: &EmbeddingCallOptions) -> Result<EmbeddingResult, AiMuxError> {
        Ok(EmbeddingResult {
            embeddings: vec![vec![0.1, 0.2]],
            usage: None,
            warnings: Vec::new(),
            provider_metadata: None,
            response: Some(EmbeddingResponse::default()),
        })
    }
}

struct MockImageModel;
#[async_trait]
impl ImageModel for MockImageModel {
    fn provider(&self) -> &str {
        "mock.image"
    }
    fn model_id(&self) -> &str {
        "i-1"
    }
    fn max_images_per_call(&self) -> Option<u32> {
        None
    }
    async fn do_generate(&self, _opts: &ImageCallOptions) -> Result<ImageResult, AiMuxError> {
        Ok(ImageResult {
            images: ImageOutputs::Binary(vec![vec![1, 2, 3]]),
            warnings: Vec::new(),
            provider_metadata: None,
            response: Default::default(),
            usage: None,
        })
    }
}

struct MockSpeechModel;
#[async_trait]
impl SpeechModel for MockSpeechModel {
    fn provider(&self) -> &str {
        "mock.speech"
    }
    fn model_id(&self) -> &str {
        "s-1"
    }
    async fn do_generate(&self, _opts: &SpeechCallOptions) -> Result<SpeechResult, AiMuxError> {
        Ok(SpeechResult {
            audio: AudioData::Binary(vec![9, 8]),
            warnings: Vec::new(),
            usage: None,
            request: None,
            response: SpeechResponse::default(),
            provider_metadata: None,
        })
    }
}

struct MockRerankModel;
#[async_trait]
impl RerankingModel for MockRerankModel {
    fn provider(&self) -> &str {
        "mock.rerank"
    }
    fn model_id(&self) -> &str {
        "r-1"
    }
    async fn do_rerank(&self, _opts: &RerankingCallOptions) -> Result<RerankingResult, AiMuxError> {
        Ok(RerankingResult {
            ranking: vec![RerankingRank {
                index: 0,
                relevance_score: 0.9,
            }],
            warnings: None,
            provider_metadata: None,
            response: None,
        })
    }
}

struct MockSearchModel;
#[async_trait]
impl SearchModel for MockSearchModel {
    fn provider(&self) -> &str {
        "mock.search"
    }
    fn model_id(&self) -> &str {
        "q-1"
    }
    async fn do_search(&self, _opts: &SearchCallOptions) -> Result<SearchResult, AiMuxError> {
        Ok(SearchResult {
            results: Vec::new(),
            answer: None,
            warnings: Vec::new(),
            provider_metadata: None,
            response: Default::default(),
        })
    }
}

struct MockTranscriptionModel {
    fail_once: AtomicUsize,
    do_http: bool,
    stream_parts: Mutex<Option<Vec<Result<TranscriptionStreamPart, AiMuxError>>>>,
    supports_stream: bool,
}

impl MockTranscriptionModel {
    fn batch_only() -> Self {
        Self {
            fail_once: AtomicUsize::new(0),
            do_http: false,
            stream_parts: Mutex::new(None),
            supports_stream: false,
        }
    }

    fn streaming(parts: Vec<Result<TranscriptionStreamPart, AiMuxError>>) -> Self {
        Self {
            fail_once: AtomicUsize::new(0),
            do_http: false,
            stream_parts: Mutex::new(Some(parts)),
            supports_stream: true,
        }
    }
}

#[async_trait]
impl TranscriptionModel for MockTranscriptionModel {
    fn provider(&self) -> &str {
        "mock.stt"
    }
    fn model_id(&self) -> &str {
        "t-1"
    }

    async fn do_generate(
        &self,
        _opts: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError> {
        if self.do_http {
            let _ =
                run_observed_fetch("https://api.example.test/v1/stt", Bytes::from_static(b"{}"))
                    .await;
        }
        let prev = self.fail_once.load(Ordering::SeqCst);
        if prev > 0 && self.fail_once.fetch_sub(1, Ordering::SeqCst) > 0 {
            return Err(retryable_error("stt transient"));
        }
        Ok(TranscriptionResult {
            text: "transcribed".into(),
            segments: Vec::new(),
            words: None,
            language: Some("en".into()),
            duration_in_seconds: Some(1.5),
            warnings: Vec::new(),
            request: None,
            response: TranscriptionResponse::default(),
            provider_metadata: None,
        })
    }

    fn do_stream(
        &self,
        _options: TranscriptionStreamOptions,
    ) -> Option<BoxFuture<'_, Result<TranscriptionStreamResult, AiMuxError>>> {
        if !self.supports_stream {
            return None;
        }
        let parts = self.stream_parts.lock().unwrap().take().unwrap_or_default();
        Some(Box::pin(async move {
            Ok(TranscriptionStreamResult {
                stream: stream::iter(parts).boxed(),
                request: None,
                response: None,
            })
        }))
    }
}

struct MockVideoModel {
    max_per_call: Option<u32>,
    polls_before_done: usize,
    fail_first_start: AtomicUsize,
    fail_first_poll: AtomicUsize,
    fail_second_batch: bool,
    poll_counts: Mutex<std::collections::HashMap<String, usize>>,
    video_url: Option<String>,
}

#[async_trait]
impl VideoModel for MockVideoModel {
    fn provider(&self) -> &str {
        "mock.video"
    }
    fn model_id(&self) -> &str {
        "v-1"
    }
    fn max_videos_per_call(&self) -> Option<u32> {
        self.max_per_call
    }

    async fn do_start(
        &self,
        _options: &VideoCallOptions,
    ) -> Result<VideoOperationStart, AiMuxError> {
        let _ = run_observed_fetch(
            "https://api.example.test/v1/video/start",
            Bytes::from_static(b"{}"),
        )
        .await;
        let prev = self.fail_first_start.load(Ordering::SeqCst);
        if prev > 0 && self.fail_first_start.fetch_sub(1, Ordering::SeqCst) > 0 {
            return Err(retryable_error("video start transient"));
        }
        let id = format!("op-{}", rand::random::<u32>());
        if self.fail_second_batch {
            let mut counts = self.poll_counts.lock().unwrap();
            let idx = counts.len();
            counts.insert(id.clone(), 0);
            if idx == 1 {
                return Err(AiMuxError::other("batch 1 hard failure"));
            }
        }
        Ok(VideoOperationStart {
            operation: serde_json::json!({ "id": id }),
            warnings: Vec::new(),
            provider_metadata: None,
            response: Default::default(),
        })
    }

    async fn do_status(
        &self,
        operation: &serde_json::Value,
        _options: &VideoCallOptions,
    ) -> Result<VideoOperationStatus, AiMuxError> {
        let _ = run_observed_fetch(
            "https://api.example.test/v1/video/status",
            Bytes::from_static(b"{}"),
        )
        .await;
        let prev = self.fail_first_poll.load(Ordering::SeqCst);
        if prev > 0 && self.fail_first_poll.fetch_sub(1, Ordering::SeqCst) > 0 {
            return Err(retryable_error("video poll transient"));
        }
        let op_id = operation["id"].as_str().unwrap_or("op").to_owned();
        let mut counts = self.poll_counts.lock().unwrap();
        let seen = counts.entry(op_id).or_insert(0);
        *seen += 1;
        if *seen < self.polls_before_done {
            return Ok(VideoOperationStatus::Pending);
        }
        let video = match &self.video_url {
            Some(url) => VideoData::Url {
                url: url.clone(),
                media_type: "video/mp4".into(),
            },
            None => VideoData::Binary {
                data: vec![1, 2, 3],
                media_type: "video/mp4".into(),
            },
        };
        Ok(VideoOperationStatus::Completed(VideoResult {
            videos: vec![video],
            warnings: Vec::new(),
            provider_metadata: None,
            response: Default::default(),
        }))
    }
}

fn stt_stream_options() -> TranscriptionStreamOptions {
    TranscriptionStreamOptions {
        audio: Box::pin(stream::empty()),
        input_audio_format: InputAudioFormat {
            format_type: "audio/pcm".into(),
            rate: Some(16_000),
        },
        provider_options: None,
        abort_signal: None,
        headers: None,
        include_raw_chunks: false,
        timeout: None,
    }
}

fn assert_single_call_lifecycle(
    events: &[ObsEvent],
    expected_op: OperationKind,
    expected_outcome: &str,
) {
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ObsEvent::CallStarted {
                call_id, operation, ..
            } => Some((call_id.as_str(), *operation)),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "expected 1 CallStarted, got {events:?}");
    assert_eq!(started[0].1, expected_op);
    let call_id = started[0].0;

    let pos_start = events
        .iter()
        .position(|e| matches!(e, ObsEvent::CallStarted { call_id: c, .. } if c == call_id))
        .unwrap();
    let pos_root_mc = events.iter().position(|e| matches!(e, ObsEvent::ModelCall { call_id: c, model_call: ModelCallAttempt { seq: 0, attempt: 1 }, parent: None, .. } if c == call_id)).unwrap();
    let pos_input = events
        .iter()
        .position(|e| matches!(e, ObsEvent::CallInput { call_id: c, .. } if c == call_id))
        .unwrap();
    let pos_fin = events.iter().position(|e| matches!(e, ObsEvent::CallFinished { call_id: c, outcome, .. } if c == call_id && *outcome == expected_outcome)).unwrap();
    let pos_closed = events
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { call_id: c } if c == call_id))
        .unwrap();

    assert!(pos_start < pos_root_mc, "root model_call after start");
    assert!(pos_root_mc < pos_input, "input after root model_call");
    assert!(pos_input < pos_fin, "finished after input");
    assert!(pos_fin < pos_closed, "H2: finished before transport_closed");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { call_id: c } if c == call_id))
            .count(),
        1
    );
}

#[tokio::test]
#[parallel]
async fn all_11_entrypoints_and_forwarding_wrappers_emit_expected_events() {
    let lm = MockLanguageModel::simple("mock.lm", "m-1");

    // 1. generate_text
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_text(&lm, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::LanguageModel,
        "language-model",
    );

    // Forwarding wrappers: generate_object, generate_text_as_openai, stream_text_as_openai must NOT double-emit.
    let obs = RecordingCallObserver::new();
    #[allow(deprecated)]
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_object(&lm, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::LanguageModel,
        "language-model",
    );

    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_text_as_openai(
            &lm,
            "hi",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::LanguageModel,
        "language-model",
    );

    // 2. stream_text & stream_text_as_openai
    let obs = RecordingCallObserver::new();
    let res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&lm, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    res.consume().await.unwrap();
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::LanguageModel,
        "language-model",
    );

    let obs = RecordingCallObserver::new();
    let mut oai_stream = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text_as_openai(
            &lm,
            "hi",
            GenerateTextOptions::default(),
            OpenAiStreamOptions::default(),
        ))
        .await
        .unwrap();
    while oai_stream.stream.next().await.is_some() {}
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::LanguageModel,
        "language-model",
    );

    // 3. decide
    let obs = RecordingCallObserver::new();
    let mut questions = IndexMap::new();
    questions.insert(
        "q1".into(),
        DecisionQuestion::Boolean {
            instructions: Some("is it valid?".into()),
            criteria: None,
        },
    );
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(decide(
            &MockDecisionModel,
            DecideOptions::new("state", questions),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Decision, "decision");

    // 4. embed
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(embed(&MockEmbeddingModel, EmbeddingCallOptions::new("hi")))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Embedding, "embedding");

    // 5. generate_image
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_image(
            &MockImageModel,
            ImageCallOptions::new("a cat"),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Image, "image");

    // 6. generate_speech
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_speech(
            &MockSpeechModel,
            SpeechCallOptions::new("hello"),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Speech, "speech");

    // 7. generate_video
    let obs = RecordingCallObserver::new();
    let video_model = MockVideoModel {
        max_per_call: None,
        polls_before_done: 1,
        fail_first_start: AtomicUsize::new(0),
        fail_first_poll: AtomicUsize::new(0),
        fail_second_batch: false,
        poll_counts: Mutex::new(Default::default()),
        video_url: None,
    };
    let mut vopts = VideoCallOptions::new("a sunset");
    vopts.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(5_000),
    });
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_video(&video_model, vopts))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Video, "video");

    // 8. transcribe
    let obs = RecordingCallObserver::new();
    let stt = MockTranscriptionModel::batch_only();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(transcribe(
            &stt,
            TranscriptionCallOptions::new(AudioInput::Binary(vec![1]), "audio/wav"),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Transcription, "transcription");

    // 9. stream_transcribe
    let obs = RecordingCallObserver::new();
    let stt_stream = MockTranscriptionModel::streaming(vec![Ok(TranscriptionStreamPart::Finish {
        text: "live".into(),
        segments: Vec::new(),
        language: None,
        duration_in_seconds: Some(2.0),
        provider_metadata: None,
    })]);
    let mut st = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&stt_stream, stt_stream_options()))
        .await
        .unwrap();
    while st.stream.next().await.is_some() {}
    assert_single_call_lifecycle(
        &obs.events(),
        OperationKind::TranscriptionStream,
        "transcription-stream",
    );

    // 10. rerank
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(rerank(
            &MockRerankModel,
            RerankingCallOptions::new(
                "q",
                RerankingDocuments::Text {
                    values: vec!["doc".into()],
                },
            ),
        ))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Rerank, "rerank");

    // 11. search
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(search(&MockSearchModel, SearchCallOptions::new("rust")))
        .await
        .unwrap();
    assert_single_call_lifecycle(&obs.events(), OperationKind::Search, "search");
}

#[tokio::test]
#[parallel]
async fn non_streaming_prepare_error_validation_error_select_cancel_and_panic_obey_h1_h2_h3() {
    let lm = MockLanguageModel::simple("mock.lm", "m-1");

    // 1. prepare_prompt download `?` failure -> Error (NOT Cancelled), no on_call_input, root (0,1) present.
    let obs = RecordingCallObserver::new();
    let prompt = ModelPrompt::Messages(vec![ModelMessage::User {
        content: UserContent::Parts(vec![UserContentPart::File {
            data: FilePartData::Tagged(FileData::Url {
                url: "https://cdn.example.test/missing.png".into(),
                original_url: None,
            }),
            filename: None,
            media_type: "image/png".into(),
            provider_options: None,
        }]),
        provider_options: None,
    }]);
    let opts = GenerateTextOptions {
        download: Some(DownloadFunction::new(|_| async {
            let _ = run_observed_fetch("https://cdn.example.test/missing.png", Bytes::new()).await;
            Err(AiMuxError::other("download failed"))
        })),
        ..Default::default()
    };
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(generate_text(&lm, prompt, opts))
            .await
            .is_err()
    );
    let evs = obs.events();
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::ModelCall {
            model_call: ModelCallAttempt { seq: 0, attempt: 1 },
            ..
        }
    )));
    assert!(!evs.iter().any(|e| matches!(e, ObsEvent::CallInput { .. })));
    assert!(evs.iter().any(|e| matches!(e, ObsEvent::ExchangeStarted { exchange_id, phase: ExchangePhase::Prepare, .. } if exchange_id == "0.1.1")));
    let pos_fin = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "error",
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(pos_fin < pos_close);

    // 2. Validation failure (generate_video n=0 & output.validate).
    let obs = RecordingCallObserver::new();
    let video_model = MockVideoModel {
        max_per_call: None,
        polls_before_done: 1,
        fail_first_start: AtomicUsize::new(0),
        fail_first_poll: AtomicUsize::new(0),
        fail_second_batch: false,
        poll_counts: Mutex::new(Default::default()),
        video_url: None,
    };
    let mut bad_vopts = VideoCallOptions::new("p");
    bad_vopts.n = 0;
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(generate_video(&video_model, bad_vopts))
            .await
            .is_err()
    );
    let evs = obs.events();
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::ModelCall {
            model_call: ModelCallAttempt { seq: 0, attempt: 1 },
            ..
        }
    )));
    assert!(!evs.iter().any(|e| matches!(e, ObsEvent::CallInput { .. })));
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            ..
        }
    )));
    assert!(
        evs.iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
    );

    let obs = RecordingCallObserver::new();
    let bad_output = GenerateTextOptions {
        output: Some(Output::Choice {
            options: Vec::new(),
            name: None,
            description: None,
        }),
        ..Default::default()
    };
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(generate_text(&lm, "hi", bad_output))
            .await
            .is_err()
    );
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            ..
        }
    )));
    assert!(
        obs.events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
    );

    // 3. select! cancellation -> Abandoned & Cancelled both precede TransportClosed.
    let obs = RecordingCallObserver::new();
    let mut hanging = MockLanguageModel::simple("mock.lm", "m-hang");
    hanging.hang_on_generate = true;
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(async {
            let fut = generate_text(&hanging, "hi", GenerateTextOptions::default());
            tokio::select! {
                _ = fut => panic!("must hang"),
                () = async {
                    tokio::task::yield_now().await;
                    tokio::task::yield_now().await;
                } => {}
            }
        })
        .await;
    let evs = obs.events();
    let pos_ex = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::ExchangeFinished {
                    terminal: FetchExchangeTerminal::Abandoned,
                    ..
                }
            )
        })
        .unwrap();
    let pos_fin = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "cancelled",
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(pos_ex < pos_close, "H1 failed on select! cancel: {evs:?}");
    assert!(pos_fin < pos_close, "H2 failed on select! cancel: {evs:?}");

    // 4. Panic unwind in do_generate -> TransportClosed exactly once, no CallFinished.
    let obs = RecordingCallObserver::new();
    let obs_clone = obs.clone();
    let join = tokio::spawn(async move {
        let mut panicking = MockLanguageModel::simple("mock.lm", "m-panic");
        panicking.panic_on_generate = true;
        let _ = CallScope::new(vec![obs_clone as Arc<dyn CallObserver>])
            .scope(generate_text(
                &panicking,
                "hi",
                GenerateTextOptions::default(),
            ))
            .await;
    })
    .await;
    assert!(join.is_err());
    let evs = obs.events();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ObsEvent::CallFinished { .. }))
    );
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );
}

#[tokio::test]
#[parallel]
async fn stream_text_break_on_finish_without_drop_abort_error_usage_eof_and_panic() {
    // 1. Break immediately on Finish WITHOUT dropping stream -> TransportClosed fires immediately!
    let obs = RecordingCallObserver::new();
    let mut lm = MockLanguageModel::simple("mock.lm", "m-stream");
    lm.do_http = true;
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&lm, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    while let Some(item) = res.stream.next().await {
        if matches!(item.unwrap(), TextStreamPart::Finish { .. }) {
            break;
        }
    }
    // `res` is STILL alive here!
    let evs_before_drop = obs.events();
    assert!(
        evs_before_drop
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. })),
        "on_transport_closed must fire immediately on Finish without waiting for stream drop: {evs_before_drop:?}"
    );
    let pos_ex = evs_before_drop
        .iter()
        .position(|e| matches!(e, ObsEvent::ExchangeFinished { .. }))
        .unwrap();
    let pos_fin = evs_before_drop
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "language-model",
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs_before_drop
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(pos_ex < pos_close && pos_fin < pos_close);
    drop(res);
    assert_eq!(
        obs.events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );

    // 2. Early consumer drop -> Cancelled + Abandoned precede TransportClosed.
    struct SlowStreamModel;
    #[async_trait]
    impl LanguageModel for SlowStreamModel {
        fn provider(&self) -> &str {
            "mock.slow"
        }
        fn model_id(&self) -> &str {
            "slow-1"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            unreachable!()
        }
        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            struct HangBodyLeaf;
            #[async_trait]
            impl Fetch for HangBodyLeaf {
                async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, FetchError> {
                    Ok(FetchResponse {
                        status: StatusCode::OK,
                        headers: HeaderMap::new(),
                        url: req.url,
                        body: stream::once(async { Ok(Bytes::from_static(b"chunk1")) })
                            .chain(stream::pending())
                            .boxed(),
                    })
                }
            }
            let leaf = observe_fetch(Arc::new(HangBodyLeaf));
            let resp = leaf
                .fetch(FetchRequest::new(
                    Method::POST,
                    "https://api.example.test/slow".parse().unwrap(),
                ))
                .await
                .unwrap();
            let mut bytes = resp.bytes_stream();
            Ok(StreamResult {
                stream: Box::pin(async_stream::stream! {
                    if bytes.next().await.is_some() {
                        yield Ok(StreamPart::TextStart { id: "t".into(), provider_metadata: None });
                        yield Ok(StreamPart::TextDelta { id: "t".into(), delta: "a".into(), provider_metadata: None });
                    }
                    while bytes.next().await.is_some() {}
                }),
                request: None,
                response: None,
            })
        }
    }

    let obs = RecordingCallObserver::new();
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(
            &SlowStreamModel,
            "hi",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    let _ = res.stream.next().await; // Start
    let _ = res.stream.next().await; // StartStep
    let _ = res.stream.next().await; // TextStart
    drop(res);
    // Allow aborted pump task to unwind and release ObservedBodyStream.
    for _ in 0..10 {
        if obs
            .events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let evs = obs.events();
    let pos_fin = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "cancelled",
                    ..
                }
            )
        })
        .unwrap();
    let pos_ex = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::ExchangeFinished {
                    terminal: FetchExchangeTerminal::Abandoned,
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(
        pos_fin < pos_close && pos_ex < pos_close,
        "H1/H2 violated on early drop: {evs:?}"
    );

    // 3. TextStreamPart::Abort -> Cancelled (NOT Incomplete).
    let obs = RecordingCallObserver::new();
    let signal = AbortSignal::new();
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(
            &SlowStreamModel,
            "hi",
            GenerateTextOptions {
                abort_signal: Some(signal.clone()),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    let _ = res.stream.next().await;
    signal.abort();
    let mut saw_abort = false;
    while let Some(item) = res.stream.next().await {
        if matches!(item, Ok(TextStreamPart::Abort { .. })) {
            saw_abort = true;
            break;
        }
    }
    assert!(saw_abort);
    drop(res);
    for _ in 0..10 {
        if obs
            .events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "cancelled",
            ..
        }
    )));

    // 4. Provider Error + trailing Finish -> Error { usage: Some(..) }; Recoverable Err + Finish -> Error { usage: Some(..) }; EOF without Finish -> Incomplete.
    struct CustomStreamModel {
        parts: Mutex<Option<Vec<Result<StreamPart, AiMuxError>>>>,
        panic_mid_stream: bool,
    }
    #[async_trait]
    impl LanguageModel for CustomStreamModel {
        fn provider(&self) -> &str {
            "mock.custom"
        }
        fn model_id(&self) -> &str {
            "c-1"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            unreachable!()
        }
        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            let parts = self.parts.lock().unwrap().take().unwrap_or_default();
            let should_panic = self.panic_mid_stream;
            Ok(StreamResult {
                stream: Box::pin(async_stream::stream! {
                    for part in parts {
                        yield part;
                    }
                    if should_panic {
                        panic!("simulated pump panic");
                    }
                }),
                request: None,
                response: None,
            })
        }
    }

    let obs = RecordingCallObserver::new();
    let m = CustomStreamModel {
        parts: Mutex::new(Some(vec![
            Ok(StreamPart::Error {
                error: AiMuxError::other("provider boom"),
            }),
            Ok(StreamPart::Finish {
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Error,
                    raw: None,
                },
                usage: Usage::default(),
                provider_metadata: None,
            }),
        ])),
        panic_mid_stream: false,
    };
    let res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&m, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    let _ = res.consume().await;
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            has_usage: true,
            ..
        }
    )));

    let obs = RecordingCallObserver::new();
    let m = CustomStreamModel {
        parts: Mutex::new(Some(vec![
            Err(AiMuxError::json_parse("bad frame")),
            Ok(StreamPart::Finish {
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Usage::default(),
                provider_metadata: None,
            }),
        ])),
        panic_mid_stream: false,
    };
    let res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&m, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    let _ = res.consume().await;
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            has_usage: true,
            ..
        }
    )));

    // Partial output then pump panic -> TransportClosed still fires exactly once.
    let obs = RecordingCallObserver::new();
    let m = CustomStreamModel {
        parts: Mutex::new(Some(vec![
            Ok(StreamPart::TextStart {
                id: "t".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::TextDelta {
                id: "t".into(),
                delta: "partial".into(),
                provider_metadata: None,
            }),
        ])),
        panic_mid_stream: true,
    };
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&m, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    while res.stream.next().await.is_some() {}
    drop(res);
    assert_eq!(
        obs.events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );

    // 5. TextStreamPart::Error followed by early consumer drop -> Error (usage: None), NOT Cancelled.
    let obs = RecordingCallObserver::new();
    let m = CustomStreamModel {
        parts: Mutex::new(Some(vec![
            Ok(StreamPart::Error {
                error: AiMuxError::other("mid-stream boom"),
            }),
            Ok(StreamPart::TextStart {
                id: "t".into(),
                provider_metadata: None,
            }),
        ])),
        panic_mid_stream: false,
    };
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_text(&m, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    while let Some(item) = res.stream.next().await {
        if matches!(item, Ok(TextStreamPart::Error { .. })) {
            break;
        }
    }
    drop(res);
    let evs = obs.events();
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            has_usage: false,
            ..
        }
    )));
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );

    // 6. Consumer panic unwind while holding stream -> TransportClosed once, NO CallFinished.
    let obs = RecordingCallObserver::new();
    let obs_clone = obs.clone();
    let join = tokio::spawn(async move {
        let mut res = CallScope::new(vec![obs_clone as Arc<dyn CallObserver>])
            .scope(stream_text(
                &SlowStreamModel,
                "hi",
                GenerateTextOptions::default(),
            ))
            .await
            .unwrap();
        let _ = res.stream.next().await;
        panic!("consumer panic while holding stream");
    })
    .await;
    assert!(join.is_err());
    for _ in 0..10 {
        if obs
            .events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let evs = obs.events();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ObsEvent::CallFinished { .. }))
    );
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );
}

#[tokio::test]
#[parallel]
async fn stream_transcribe_lifecycle_break_on_finish_open_body_and_raw_scope() {
    // 1. BatchOnly -> UnsupportedFunctionality -> Error -> TransportClosed.
    let obs = RecordingCallObserver::new();
    let batch = MockTranscriptionModel::batch_only();
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(stream_transcribe(&batch, stt_stream_options()))
            .await
            .is_err()
    );
    let evs = obs.events();
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::CallInput {
            kind: "transcription-stream",
            ..
        }
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            ..
        }
    )));
    assert!(
        evs.iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. }))
    );

    // 2. Finish + immediate break without drop -> immediate TransportClosed.
    let obs = RecordingCallObserver::new();
    let stt = MockTranscriptionModel::streaming(vec![Ok(TranscriptionStreamPart::Finish {
        text: "done".into(),
        segments: Vec::new(),
        language: None,
        duration_in_seconds: Some(1.0),
        provider_metadata: None,
    })]);
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&stt, stt_stream_options()))
        .await
        .unwrap();
    while let Some(item) = res.stream.next().await {
        if matches!(item.unwrap(), TranscriptionStreamPart::Finish { .. }) {
            break;
        }
    }
    assert!(
        obs.events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. })),
        "stream_transcribe must close immediately on Finish when no HTTP body is open"
    );
    drop(res);

    // 3. Finish arrives while underlying ObservedBodyStream is still open -> H1 waits until body drops!
    struct OpenBodySttModel;
    #[async_trait]
    impl TranscriptionModel for OpenBodySttModel {
        fn provider(&self) -> &str {
            "mock.stt"
        }
        fn model_id(&self) -> &str {
            "open-body"
        }
        async fn do_generate(
            &self,
            _: &TranscriptionCallOptions,
        ) -> Result<TranscriptionResult, AiMuxError> {
            unreachable!()
        }
        fn do_stream(
            &self,
            _: TranscriptionStreamOptions,
        ) -> Option<BoxFuture<'_, Result<TranscriptionStreamResult, AiMuxError>>> {
            Some(Box::pin(async move {
                struct TwoChunkLeaf;
                #[async_trait]
                impl Fetch for TwoChunkLeaf {
                    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, FetchError> {
                        Ok(FetchResponse {
                            status: StatusCode::OK,
                            headers: HeaderMap::new(),
                            url: req.url,
                            body: stream::iter(vec![
                                Ok(Bytes::from_static(b"1")),
                                Ok(Bytes::from_static(b"2")),
                            ])
                            .boxed(),
                        })
                    }
                }
                let leaf = observe_fetch(Arc::new(TwoChunkLeaf));
                let resp = leaf
                    .fetch(FetchRequest::new(
                        Method::POST,
                        "https://api.example.test/stt-live".parse().unwrap(),
                    ))
                    .await
                    .unwrap();
                let mut body = resp.bytes_stream();
                Ok(TranscriptionStreamResult {
                    stream: Box::pin(async_stream::stream! {
                        let _ = body.next().await;
                        yield Ok(TranscriptionStreamPart::Finish {
                            text: "early finish".into(),
                            segments: Vec::new(),
                            language: None,
                            duration_in_seconds: None,
                            provider_metadata: None,
                        });
                        // Keep `body` alive until next poll or drop.
                        while body.next().await.is_some() {}
                    }),
                    request: None,
                    response: None,
                })
            }))
        }
    }

    let obs = RecordingCallObserver::new();
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&OpenBodySttModel, stt_stream_options()))
        .await
        .unwrap();
    while let Some(item) = res.stream.next().await {
        if matches!(item.unwrap(), TranscriptionStreamPart::Finish { .. }) {
            break;
        }
    }
    assert!(
        !obs.events()
            .iter()
            .any(|e| matches!(e, ObsEvent::TransportClosed { .. })),
        "H1: open ObservedBodyStream must delay TransportClosed until body finishes"
    );
    drop(res);
    let evs = obs.events();
    let pos_ex = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::ExchangeFinished { .. }))
        .unwrap();
    let pos_fin = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "transcription-stream",
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(
        pos_ex < pos_close && pos_fin < pos_close,
        "H1/H2 violated: {evs:?}"
    );

    // 4. EOF without Finish -> Incomplete; Error part -> Error; early drop -> Cancelled.
    let obs = RecordingCallObserver::new();
    let stt_eof =
        MockTranscriptionModel::streaming(vec![Ok(TranscriptionStreamPart::TranscriptDelta {
            id: None,
            delta: "partial".into(),
            provider_metadata: None,
        })]);
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&stt_eof, stt_stream_options()))
        .await
        .unwrap();
    while res.stream.next().await.is_some() {}
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "incomplete",
            ..
        }
    )));

    let obs = RecordingCallObserver::new();
    let stt_err = MockTranscriptionModel::streaming(vec![Ok(TranscriptionStreamPart::Error {
        error: serde_json::json!("bad audio"),
    })]);
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&stt_err, stt_stream_options()))
        .await
        .unwrap();
    while res.stream.next().await.is_some() {}
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "error",
            ..
        }
    )));

    let obs = RecordingCallObserver::new();
    let stt_drop =
        MockTranscriptionModel::streaming(vec![Ok(TranscriptionStreamPart::TranscriptDelta {
            id: None,
            delta: "a".into(),
            provider_metadata: None,
        })]);
    let res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(stream_transcribe(&stt_drop, stt_stream_options()))
        .await
        .unwrap();
    drop(res);
    assert!(obs.events().iter().any(|e| matches!(
        e,
        ObsEvent::CallFinished {
            outcome: "cancelled",
            ..
        }
    )));

    // 5. Four-quadrant: CallScope::new([]) inside outer DiagnosticScope([raw]) still wraps scope_stream!
    let raw_events = Arc::new(Mutex::new(Vec::new()));
    let raw_fetch: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: raw_events.clone(),
    });
    let mut res = DiagnosticScope::scope(
        Some(DiagnosticScope::new("stt-raw-id", vec![raw_fetch])),
        CallScope::new(Vec::<Arc<dyn CallObserver>>::new())
            .scope(stream_transcribe(&OpenBodySttModel, stt_stream_options())),
    )
    .await
    .unwrap();
    while res.stream.next().await.is_some() {}
    assert!(raw_events.lock().unwrap().iter().any(
        |e| matches!(e, ObsEvent::ExchangeFinished { call_id, .. } if call_id == "stt-raw-id")
    ));

    // 6. Nested Core call invoked during stream_transcribe polling outside original CallScope inherits CallObserver with parent_call_id and target_ref = None.
    struct NestedCallingSttModel {
        inner_lm: Arc<MockLanguageModel>,
    }
    #[async_trait]
    impl TranscriptionModel for NestedCallingSttModel {
        fn provider(&self) -> &str {
            "mock.stt"
        }
        fn model_id(&self) -> &str {
            "stt-nested"
        }
        async fn do_generate(
            &self,
            _: &TranscriptionCallOptions,
        ) -> Result<TranscriptionResult, AiMuxError> {
            unreachable!()
        }
        fn do_stream(
            &self,
            _: TranscriptionStreamOptions,
        ) -> Option<BoxFuture<'_, Result<TranscriptionStreamResult, AiMuxError>>> {
            let lm = self.inner_lm.clone();
            Some(Box::pin(async move {
                Ok(TranscriptionStreamResult {
                    stream: Box::pin(async_stream::stream! {
                        let _ = generate_text(lm.as_ref(), "postprocess", GenerateTextOptions::default()).await;
                        yield Ok(TranscriptionStreamPart::Finish {
                            text: "nested".into(),
                            segments: Vec::new(),
                            language: None,
                            duration_in_seconds: None,
                            provider_metadata: None,
                        });
                    }),
                    request: None,
                    response: None,
                })
            }))
        }
    }
    let obs = RecordingCallObserver::new();
    let stt_nested = NestedCallingSttModel {
        inner_lm: Arc::new(MockLanguageModel::simple("mock.lm", "m-post")),
    };
    let mut res = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .with_target_ref(CallTargetRef {
            namespace: "deepgram".into(),
            key: "default".into(),
            method: "stt".into(),
            model_id: "nova".into(),
        })
        .scope(stream_transcribe(&stt_nested, stt_stream_options()))
        .await
        .unwrap();
    // Poll outside CallScope to verify ObservedStream carries inner_call_scope.
    while res.stream.next().await.is_some() {}
    let starts: Vec<_> = obs
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ObsEvent::CallStarted {
                call_id,
                parent_call_id,
                target_ref,
                ..
            } => Some((call_id, parent_call_id, target_ref)),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts.len(),
        2,
        "nested call during stream_transcribe poll must be observed"
    );
    assert!(starts[0].2.is_some());
    assert_eq!(starts[1].1.as_deref(), Some(starts[0].0.as_str()));
    assert_eq!(starts[1].2, None);
}

#[tokio::test]
#[parallel]
async fn six_scenario_dual_task_local_matrix_and_four_quadrant_decoupling() {
    // Row 1: Bare Rust call -> zero-copy passthrough (pointer-equal Bytes) and no observers.
    let payload = Bytes::from_static(b"zero-copy-bytes");
    let got = run_observed_fetch("https://api.example.test/bare", payload.clone()).await;
    assert_eq!(got.as_ptr(), payload.as_ptr());

    // Row 2 & Row 4: Outer DiagnosticScope([raw]) + CallScope([A], target_ref), serial calls close independently.
    let raw_events = Arc::new(Mutex::new(Vec::new()));
    let raw_fetch: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: raw_events.clone(),
    });
    let outer_diag = DiagnosticScope::new("host-fixed-id", vec![raw_fetch.clone()]);
    let obs_a = RecordingCallObserver::new();
    let target_ref = CallTargetRef {
        namespace: "openai".into(),
        key: "default".into(),
        method: "chat".into(),
        model_id: "gpt-4o".into(),
    };
    let mut lm = MockLanguageModel::simple("mock.lm", "m-http");
    lm.do_http = true;

    DiagnosticScope::scope(
        Some(outer_diag.clone()),
        CallScope::new(vec![obs_a.clone() as Arc<dyn CallObserver>])
            .with_target_ref(target_ref.clone())
            .scope(async {
                generate_text(&lm, "first", GenerateTextOptions::default())
                    .await
                    .unwrap();
                assert_eq!(
                    obs_a
                        .events()
                        .iter()
                        .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
                        .count(),
                    1,
                    "first serial call under outer DiagnosticScope must close independently"
                );
                generate_text(&lm, "second", GenerateTextOptions::default())
                    .await
                    .unwrap();
            }),
    )
    .await;
    assert_eq!(
        outer_diag.observers().len(),
        1,
        "outer DiagnosticScope must stay immutable"
    );
    assert_eq!(
        obs_a
            .events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        2
    );
    assert!(raw_events.lock().unwrap().iter().any(
        |e| matches!(e, ObsEvent::ExchangeStarted { call_id, .. } if call_id == "host-fixed-id")
    ));
    let serial_model_calls: Vec<ModelCallAttempt> = obs_a
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ObsEvent::ModelCall { model_call, .. } => Some(model_call),
            _ => None,
        })
        .collect();
    assert_eq!(
        serial_model_calls,
        vec![
            ModelCallAttempt { seq: 0, attempt: 1 },
            ModelCallAttempt { seq: 0, attempt: 1 },
        ],
        "serial operations sharing an outer DiagnosticScope must rebase counters and not emit phantom (0, 2)"
    );
    let serial_ex_ids: Vec<String> = raw_events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            ObsEvent::ExchangeStarted { exchange_id, .. } => Some(exchange_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(serial_ex_ids, vec!["0.1.1".to_owned(), "0.1.1".to_owned()]);

    // Four-quadrant: CallScope::new([]) (empty, NOT Silenced) inside DiagnosticScope([raw]) keeps [raw] working
    // across op == None, op == Some (nested), and stream_text!
    let raw_events_q = Arc::new(Mutex::new(Vec::new()));
    let raw_fetch_q: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: raw_events_q.clone(),
    });
    let outer_q = DiagnosticScope::new("quad-id", vec![raw_fetch_q.clone()]);
    DiagnosticScope::scope(
        Some(outer_q),
        CallScope::new(Vec::<Arc<dyn CallObserver>>::new()).scope(async {
            generate_text(&lm, "quad", GenerateTextOptions::default())
                .await
                .unwrap();
            let s = stream_text(&lm, "quad-stream", GenerateTextOptions::default())
                .await
                .unwrap();
            s.consume().await.unwrap();
        }),
    )
    .await;
    assert_eq!(
        raw_events_q
            .lock()
            .unwrap()
            .iter()
            .filter(
                |e| matches!(e, ObsEvent::ExchangeStarted { call_id, .. } if call_id == "quad-id")
            )
            .count(),
        2
    );

    let nested_raw_events = Arc::new(Mutex::new(Vec::new()));
    let nested_raw_fetch: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: nested_raw_events.clone(),
    });
    let outer_op_diag =
        DiagnosticScope::new("outer-op-id", vec![nested_raw_fetch]).with_operation("outer-op");
    DiagnosticScope::scope(
        Some(outer_op_diag),
        CallScope::new(Vec::<Arc<dyn CallObserver>>::new()).scope(async {
            generate_text(&lm, "nested-quad", GenerateTextOptions::default())
                .await
                .unwrap();
        }),
    )
    .await;
    assert!(
        nested_raw_events.lock().unwrap().iter().any(
            |e| matches!(e, ObsEvent::ExchangeStarted { call_id, .. } if call_id != "outer-op-id")
        ),
        "op == Some outer DiagnosticScope under CallScope::new([]) must nest with new call_id and keep [raw]"
    );

    // Row 5a: Nested repair_tool_call in BOTH generate_text AND stream_text -> parent_call_id = Some(C1), target_ref = None, FetchObserver not duplicated.
    let mut tool_lm = MockLanguageModel::simple("mock.outer", "m-outer");
    tool_lm.do_http = true;
    tool_lm.emit_invalid_tool_call = true;
    let inner_lm = Arc::new(MockLanguageModel {
        do_http: true,
        ..MockLanguageModel::simple("mock.repair", "m-repair")
    });
    let tools: Arc<[Tool]> = Arc::from([Tool::Function(FunctionTool {
        name: "lookup".into(),
        description: None,
        input_schema: serde_json::json!({"type": "object"}),
        strict: None,
        input_examples: None,
        provider_options: None,
    })]);

    for is_stream in [false, true] {
        let obs = RecordingCallObserver::new();
        let repair_model = inner_lm.clone();
        let repair = ToolCallRepair::new(move |ctx| {
            let m = repair_model.clone();
            async move {
                let _ = generate_text(m.as_ref(), "repair", GenerateTextOptions::default()).await;
                Ok(Some(RawToolCall {
                    input: r#"{"ok":true}"#.into(),
                    ..ctx.tool_call
                }))
            }
        });
        let opts = GenerateTextOptions {
            tools: Some(tools.clone()),
            repair_tool_call: Some(repair),
            ..Default::default()
        };
        let scope = CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .with_target_ref(target_ref.clone());
        if is_stream {
            // Poll stream OUTSIDE CallScope to verify stream captures inner_call_scope!
            let res = scope
                .scope(stream_text(&tool_lm, "run", opts))
                .await
                .unwrap();
            let _ = res.consume().await.unwrap();
        } else {
            scope
                .scope(generate_text(&tool_lm, "run", opts))
                .await
                .unwrap();
        }
        let evs = obs.events();
        let starts: Vec<_> = evs
            .iter()
            .filter_map(|e| match e {
                ObsEvent::CallStarted {
                    call_id,
                    parent_call_id,
                    target_ref,
                    ..
                } => Some((call_id.clone(), parent_call_id.clone(), target_ref.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            starts.len(),
            2,
            "expected outer + nested repair call (is_stream={is_stream}): {evs:?}"
        );
        assert_eq!(starts[0].1, None);
        assert_eq!(starts[0].2, Some(target_ref.clone()));
        assert_eq!(starts[1].1.as_deref(), Some(starts[0].0.as_str()));
        assert_eq!(
            starts[1].2, None,
            "nested call must not inherit outer target_ref"
        );
        let inner_ex_starts = evs
            .iter()
            .filter(|e| matches!(e, ObsEvent::ExchangeStarted { call_id, .. } if call_id == &starts[1].0))
            .count();
        assert_eq!(
            inner_ex_starts, 1,
            "nested FetchObserver must fire once, not twice"
        );
    }

    // Row 5b: Inner replaced CallScope([B]) does NOT leak orphan exchanges to A.
    let obs_outer = RecordingCallObserver::new();
    let obs_inner = RecordingCallObserver::new();
    let inner_obs_clone = obs_inner.clone();
    let repair_model = inner_lm.clone();
    let repair = ToolCallRepair::new(move |ctx| {
        let m = repair_model.clone();
        let b = inner_obs_clone.clone();
        async move {
            let _ = CallScope::new(vec![b as Arc<dyn CallObserver>])
                .scope(generate_text(
                    m.as_ref(),
                    "repair",
                    GenerateTextOptions::default(),
                ))
                .await;
            Ok(Some(RawToolCall {
                input: r#"{"ok":true}"#.into(),
                ..ctx.tool_call
            }))
        }
    });
    CallScope::new(vec![obs_outer.clone() as Arc<dyn CallObserver>])
        .scope(generate_text(
            &tool_lm,
            "run",
            GenerateTextOptions {
                tools: Some(tools.clone()),
                repair_tool_call: Some(repair),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        obs_outer
            .events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::ExchangeStarted { .. }))
            .count(),
        1,
        "outer observer must not receive inner CallScope([B]) exchanges"
    );
    assert_eq!(
        obs_inner
            .events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::ExchangeStarted { .. }))
            .count(),
        1
    );

    // Row 5c: Duplicate CallObserver dedup + shared FetchObserver across two distinct CallObservers dedup.
    let shared_fetch_events = Arc::new(Mutex::new(Vec::new()));
    let shared_fetch: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: shared_fetch_events.clone(),
    });
    let obs1 = RecordingCallObserver::with_shared_fetch(Some(shared_fetch.clone()));
    let obs2 = RecordingCallObserver::with_shared_fetch(Some(shared_fetch));
    CallScope::new(vec![
        obs1.clone() as Arc<dyn CallObserver>,
        obs1.clone() as Arc<dyn CallObserver>,
    ])
    .with_additional_observer(obs1.clone())
    .with_additional_observer(obs2.clone())
    .scope(generate_text(&lm, "dedup", GenerateTextOptions::default()))
    .await
    .unwrap();
    assert_eq!(
        obs1.events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::CallStarted { .. }))
            .count(),
        1
    );
    assert_eq!(
        obs2.events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::CallStarted { .. }))
            .count(),
        1
    );
    assert_eq!(
        shared_fetch_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ObsEvent::ExchangeStarted { .. }))
            .count(),
        1,
        "shared FetchObserver must fire once per exchange"
    );

    // Row 6: CallScope::none() silences both outer DiagnosticScope([raw]) and CallScope([A]),
    // and inner CallScope::new([B]) inside none() re-activates B.
    let silent_raw_events = Arc::new(Mutex::new(Vec::new()));
    let silent_raw: Arc<dyn FetchObserver> = Arc::new(RecordingFetch {
        events: silent_raw_events.clone(),
    });
    let outer_obs = RecordingCallObserver::new();
    let reactivated_obs = RecordingCallObserver::new();
    DiagnosticScope::scope(
        Some(DiagnosticScope::new("outer-id", vec![silent_raw])),
        CallScope::new(vec![outer_obs.clone() as Arc<dyn CallObserver>]).scope(async {
            CallScope::none()
                .scope(async {
                    let _ =
                        run_observed_fetch("https://api.example.test/direct", Bytes::new()).await;
                    generate_text(&lm, "silenced", GenerateTextOptions::default())
                        .await
                        .unwrap();
                    CallScope::new(vec![reactivated_obs.clone() as Arc<dyn CallObserver>])
                        .scope(generate_text(
                            &lm,
                            "reactivated",
                            GenerateTextOptions::default(),
                        ))
                        .await
                        .unwrap();
                })
                .await;
        }),
    )
    .await;
    assert!(silent_raw_events.lock().unwrap().is_empty());
    assert!(outer_obs.events().is_empty());
    assert_eq!(
        reactivated_obs
            .events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::CallStarted { .. }))
            .count(),
        1
    );
}

#[tokio::test]
#[parallel]
async fn concurrent_tokio_join_calls_are_isolated() {
    let obs = RecordingCallObserver::new();
    let mut lm = MockLanguageModel::simple("mock.lm", "m-join");
    lm.do_http = true;
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(async {
            let (r1, r2, r3) = tokio::join!(
                generate_text(&lm, "a", GenerateTextOptions::default()),
                async {
                    let s = stream_text(&lm, "b", GenerateTextOptions::default())
                        .await
                        .unwrap();
                    s.consume().await
                },
                embed(&MockEmbeddingModel, EmbeddingCallOptions::new("c")),
            );
            r1.unwrap();
            r2.unwrap();
            r3.unwrap();
        })
        .await;
    let evs = obs.events();
    let ids: HashSet<String> = evs
        .iter()
        .filter_map(|e| match e {
            ObsEvent::CallStarted { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ids.len(),
        3,
        "concurrent join calls must have distinct call_ids"
    );
    for id in &ids {
        assert_eq!(
            evs.iter()
                .filter(|e| matches!(e, ObsEvent::TransportClosed { call_id } if call_id == id))
                .count(),
            1
        );
    }
}

#[tokio::test]
#[parallel]
async fn prepare_retry_auxiliary_composite_preabort_and_generate_video_exchange_ids_are_collision_free()
 {
    // 1. generate_text: Prepare (2 hops) + Attempt 1 (retryable fail) + Attempt 2 (ok) -> 0.1.1, 0.1.2, 0.1.3, 0.2.1.
    let obs = RecordingCallObserver::new();
    let lm = MockLanguageModel {
        provider: "mock.lm",
        model_id: "m-retry",
        do_http: true,
        fail_times: AtomicUsize::new(1),
        panic_on_generate: false,
        hang_on_generate: false,
        emit_invalid_tool_call: false,
    };
    let prompt = ModelPrompt::Messages(vec![ModelMessage::User {
        content: UserContent::Parts(vec![UserContentPart::File {
            data: FilePartData::Tagged(FileData::Url {
                url: "https://cdn.example.test/a.png".into(),
                original_url: None,
            }),
            filename: None,
            media_type: "image/png".into(),
            provider_options: None,
        }]),
        provider_options: None,
    }]);
    let opts = GenerateTextOptions {
        max_retries: Some(2),
        download: Some(DownloadFunction::new(|_| async {
            let _ = run_observed_fetch("https://cdn.example.test/a.png", Bytes::from_static(b"1"))
                .await;
            let _ = run_observed_fetch("https://cdn.example.test/b.png", Bytes::from_static(b"2"))
                .await;
            Ok(vec![Some(DownloadedFile {
                data: vec![1, 2],
                media_type: Some("image/png".into()),
            })])
        })),
        ..Default::default()
    };
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_text(&lm, prompt, opts))
        .await
        .unwrap();
    let ex_ids: Vec<(String, ExchangePhase)> = obs
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ObsEvent::ExchangeStarted {
                exchange_id, phase, ..
            } => Some((exchange_id, phase)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ex_ids,
        vec![
            ("0.1.1".into(), ExchangePhase::Prepare),
            ("0.1.2".into(), ExchangePhase::Prepare),
            ("0.1.3".into(), ExchangePhase::Model),
            ("0.2.1".into(), ExchangePhase::Model),
        ]
    );
    let model_calls: Vec<ModelCallAttempt> = obs
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ObsEvent::ModelCall { model_call, .. } => Some(model_call),
            _ => None,
        })
        .collect();
    assert_eq!(
        model_calls,
        vec![
            ModelCallAttempt { seq: 0, attempt: 1 },
            ModelCallAttempt { seq: 0, attempt: 2 },
        ]
    );

    // 2. transcribe with Prepare URL download + retry -> on_call_input sees Binary + updated media_type; 0.1.1 (Prepare), 0.1.2 (Model), 0.2.1 (Model).
    let obs = RecordingCallObserver::new();
    let stt = MockTranscriptionModel {
        fail_once: AtomicUsize::new(1),
        do_http: true,
        stream_parts: Mutex::new(None),
        supports_stream: false,
    };
    let mut topts = TranscriptionCallOptions::new(
        AudioInput::Url("https://cdn.example.test/a.mp3".into()),
        "audio/wav",
    );
    topts.max_retries = Some(2);
    topts.download = Some(Download::new(|_req: DownloadRequest| async {
        let _ =
            run_observed_fetch("https://cdn.example.test/a.mp3", Bytes::from_static(b"mp3")).await;
        Ok(DownloadedFile {
            data: vec![7, 8, 9],
            media_type: Some("audio/mpeg".into()),
        })
    }));
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(transcribe(&stt, topts))
        .await
        .unwrap();
    let evs = obs.events();
    assert!(evs.iter().any(|e| matches!(e, ObsEvent::CallInput { kind: "transcription", detail, .. } if detail == "binary:3:audio/mpeg")));
    let stt_ex: Vec<(String, ExchangePhase)> = evs
        .iter()
        .filter_map(|e| match e {
            ObsEvent::ExchangeStarted {
                exchange_id, phase, ..
            } => Some((exchange_id.clone(), *phase)),
            _ => None,
        })
        .collect();
    assert_eq!(
        stt_ex,
        vec![
            ("0.1.1".into(), ExchangePhase::Prepare),
            ("0.1.2".into(), ExchangePhase::Model),
            ("0.2.1".into(), ExchangePhase::Model),
        ]
    );

    // 3. Nested RouterModel(MoaModel) -> every child parent is already declared; pre-aborted emits no phantom child ModelCall.
    let obs = RecordingCallObserver::new();
    let ref_a = Arc::new(MockLanguageModel::simple("mock.a", "a"));
    let ref_b = Arc::new(MockLanguageModel::simple("mock.b", "b"));
    let agg = Arc::new(MockLanguageModel::simple("mock.agg", "agg"));
    let moa = Arc::new(MoaModel::new(
        vec![ref_a, ref_b],
        agg,
        MoaConfig {
            fail_mode: MoaFailMode::FailFast,
            ..Default::default()
        },
    ));
    let router = RouterModel::new(
        vec![moa],
        Box::new(RuleRouter),
        FallbackPolicy::None,
        RouterConfig::default(),
    );
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_text(&router, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();
    let mut seen_calls = HashSet::new();
    for ev in obs.events() {
        if let ObsEvent::ModelCall {
            model_call, parent, ..
        } = ev
        {
            if let Some(p) = parent {
                assert!(
                    seen_calls.contains(&p),
                    "dangling parent {p:?} before {model_call:?}"
                );
            }
            seen_calls.insert(model_call);
        }
    }
    assert!(
        seen_calls.len() >= 5,
        "root + router + 2 refs + aggregator: {seen_calls:?}"
    );

    let obs = RecordingCallObserver::new();
    let pre_aborted = AbortSignal::new();
    pre_aborted.abort();
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(generate_text(
                &router,
                "hi",
                GenerateTextOptions {
                    abort_signal: Some(pre_aborted),
                    ..Default::default()
                },
            ))
            .await
            .is_err()
    );
    let mcs: Vec<_> = obs
        .events()
        .into_iter()
        .filter(|e| matches!(e, ObsEvent::ModelCall { .. }))
        .collect();
    assert_eq!(
        mcs.len(),
        1,
        "pre-aborted call must emit only root (0,1), no phantom retry/child ModelCall: {mcs:?}"
    );

    // 4. generate_video: 2 concurrent batches (n=4, max=2) + start retry + 2 polls (poll retry) + Auxiliary URL download.
    let obs = RecordingCallObserver::new();
    let video_model = MockVideoModel {
        max_per_call: Some(2),
        polls_before_done: 2,
        fail_first_start: AtomicUsize::new(1),
        fail_first_poll: AtomicUsize::new(1),
        fail_second_batch: false,
        poll_counts: Mutex::new(Default::default()),
        video_url: Some("https://cdn.example.test/v.mp4".into()),
    };
    let mut vopts = VideoCallOptions::new("ocean");
    vopts.n = 4;
    vopts.max_retries = Some(2);
    vopts.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(5_000),
    });
    vopts.download = Some(Download::new(|_req: DownloadRequest| async {
        let _ =
            run_observed_fetch("https://cdn.example.test/v.mp4", Bytes::from_static(b"mp4")).await;
        Ok(DownloadedFile {
            data: vec![1, 2],
            media_type: Some("video/mp4".into()),
        })
    }));
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_video(&video_model, vopts))
        .await
        .unwrap();
    let evs = obs.events();
    let mut unique_ex_ids = HashSet::new();
    let mut saw_aux_download = false;
    for ev in &evs {
        if let ObsEvent::ExchangeStarted {
            exchange_id, phase, ..
        } = ev
        {
            assert!(
                unique_ex_ids.insert(exchange_id.clone()),
                "duplicate exchangeId {exchange_id} in {evs:?}"
            );
            if *phase == ExchangePhase::Auxiliary {
                assert!(
                    exchange_id.starts_with("0.1."),
                    "Auxiliary download must run on root (0,1): {exchange_id}"
                );
                saw_aux_download = true;
            }
        }
        if let ObsEvent::ModelCall {
            model_call,
            parent,
            step_label,
            ..
        } = ev
            && model_call.seq > 0
        {
            assert_eq!(*parent, Some(ModelCallAttempt { seq: 0, attempt: 1 }));
            let label = step_label.as_deref().unwrap_or("");
            assert!(
                label.starts_with("video.batch[")
                    && (label.contains(".start") || label.contains(".poll[")),
                "unexpected video step_label: {label}"
            );
        }
    }
    assert!(
        saw_aux_download,
        "VideoData::Url download must run under ExchangePhase::Auxiliary"
    );

    // 5. generate_video fail-fast batch error still obeys H1 & H2.
    let obs = RecordingCallObserver::new();
    let fail_video = MockVideoModel {
        max_per_call: Some(2),
        polls_before_done: 1,
        fail_first_start: AtomicUsize::new(0),
        fail_first_poll: AtomicUsize::new(0),
        fail_second_batch: true,
        poll_counts: Mutex::new(Default::default()),
        video_url: None,
    };
    let mut fvopts = VideoCallOptions::new("fail");
    fvopts.n = 4;
    fvopts.max_retries = Some(0);
    fvopts.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(5_000),
    });
    assert!(
        CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
            .scope(generate_video(&fail_video, fvopts))
            .await
            .is_err()
    );
    let evs = obs.events();
    let pos_fin = evs
        .iter()
        .position(|e| {
            matches!(
                e,
                ObsEvent::CallFinished {
                    outcome: "error",
                    ..
                }
            )
        })
        .unwrap();
    let pos_close = evs
        .iter()
        .position(|e| matches!(e, ObsEvent::TransportClosed { .. }))
        .unwrap();
    assert!(pos_fin < pos_close);
    for (idx, ev) in evs.iter().enumerate() {
        if matches!(ev, ObsEvent::ExchangeFinished { .. }) {
            assert!(idx < pos_close, "H1 violated on fail-fast video batch");
        }
    }
}

#[tokio::test]
#[serial]
async fn legacy_init_recording_coexists_with_call_scope_and_is_silenced_by_call_scope_none() {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            init_recording(None);
        }
    }
    let _reset = ResetGuard;

    let ring = Arc::new(RingRecorder::new());
    init_recording(Some(ring.clone()));

    let mut lm = MockLanguageModel::simple("mock.lm", "m-legacy");
    lm.do_http = true;
    let obs = RecordingCallObserver::new();
    CallScope::new(vec![obs.clone() as Arc<dyn CallObserver>])
        .scope(generate_text(&lm, "both", GenerateTextOptions::default()))
        .await
        .unwrap();
    assert_eq!(ring.completed().len(), 1);
    assert_eq!(
        obs.events()
            .iter()
            .filter(|e| matches!(e, ObsEvent::TransportClosed { .. }))
            .count(),
        1
    );

    CallScope::none()
        .scope(generate_text(
            &lm,
            "silenced",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    assert_eq!(
        ring.completed().len(),
        1,
        "CallScope::none() must silence legacy recorder in C5a"
    );
}
