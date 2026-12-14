//! Contract and E2E tests for `aimux_devtools::devtools` (RFC-0051 C5b M1 & M2).

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use http::{Method, StatusCode};
use indexmap::IndexMap;

use aimux_core::decide::{DecideOptions, decide};
use aimux_core::embed::embed;
use aimux_core::generate_text::{GenerateTextOptions, TextStreamPart, generate_text, stream_text};
use aimux_core::observation::{CallObserver, CallScope};
use aimux_devtools::devtools::{Devtools, RecorderObserver, SessionTracker};
use aimux_devtools::recording::{
    Captured, ForbiddenReason, OutcomeStatus, RecordingOperation, RingRecorder,
};
use aimux_devtools::session::{SessionSource, SessionStore};
use aimux_provider::AbortSignal;
use aimux_provider::content::FilePartData;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionInput, DecisionModel, DecisionQuestion,
    DecisionQuestionType, DecisionResult,
};
use aimux_provider::download::DownloadFunction;
use aimux_provider::embedding_model::{
    EmbeddingCallOptions, EmbeddingModel, EmbeddingResponse, EmbeddingResult,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::shared::{FileData, ResponseInfo};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{
    FinishReason, FinishReasonUnified, InputTokenUsage, OutputTokenUsage, Usage,
};
use aimux_provider_utils::message::{ModelMessage, ModelPrompt, UserContent};
use aimux_provider_utils::{
    DiagnosticScope, Fetch, FetchError, FetchRequest, FetchResponse, observe_fetch,
};

fn usage_totals(input: u32, output: u32) -> Usage {
    Usage {
        input_tokens: InputTokenUsage {
            total: Some(input),
            no_cache: Some(input),
            cache_read: None,
            cache_write: None,
        },
        output_tokens: OutputTokenUsage {
            total: Some(output),
            text: Some(output),
            reasoning: None,
        },
        raw: None,
    }
}

struct MockHttpFetch {
    status: StatusCode,
    body: Bytes,
}

#[async_trait]
impl Fetch for MockHttpFetch {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, FetchError> {
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        Ok(FetchResponse::from_bytes(
            self.status,
            headers,
            req.url,
            self.body.clone(),
        ))
    }
}

async fn run_mock_http(label: &str) {
    let fetch = observe_fetch(Arc::new(MockHttpFetch {
        status: StatusCode::OK,
        body: Bytes::from(format!(r#"{{"ok":true,"label":"{label}"}}"#)),
    }));
    let req = FetchRequest::new(
        Method::POST,
        "https://api.example.test/v1/chat".parse().unwrap(),
    );
    let resp = fetch.fetch(req).await.unwrap();
    let mut body = resp.bytes_stream();
    while body.next().await.is_some() {}
}

enum StreamBehavior {
    Normal,
    ProviderErrorThenFinish { usage: Usage },
    ProviderErrorThenHang,
    RecoverableErrorThenFinish { usage: Usage },
    UnrecoverableTransportError,
}

struct MockLanguageModel {
    provider: &'static str,
    model_id: &'static str,
    do_http: bool,
    panic_on_generate: bool,
    stream_behavior: Mutex<Option<StreamBehavior>>,
}

impl MockLanguageModel {
    fn simple(provider: &'static str, model_id: &'static str) -> Self {
        Self {
            provider,
            model_id,
            do_http: true,
            panic_on_generate: false,
            stream_behavior: Mutex::new(None),
        }
    }

    fn with_stream(behavior: StreamBehavior) -> Self {
        Self {
            provider: "mock.lm",
            model_id: "m-stream",
            do_http: false,
            panic_on_generate: false,
            stream_behavior: Mutex::new(Some(behavior)),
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
        if self.do_http {
            run_mock_http(self.model_id).await;
        }
        if self.panic_on_generate {
            panic!("intentional provider panic");
        }
        Ok(GenerateResult {
            content: vec![GenerateContent::Text {
                text: format!("reply:{}", self.model_id),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("stop".to_owned()),
            },
            usage: usage_totals(10, 5),
            provider_metadata: None,
            request: None,
            response: None,
            warnings: Vec::new(),
            structured_output_text: None,
        })
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        if self.do_http {
            run_mock_http(self.model_id).await;
        }
        let behavior = self
            .stream_behavior
            .lock()
            .unwrap()
            .take()
            .unwrap_or(StreamBehavior::Normal);

        let parts: Pin<Box<dyn futures::Stream<Item = Result<StreamPart, AiMuxError>> + Send>> =
            match behavior {
                StreamBehavior::Normal => Box::pin(stream::iter(vec![
                    Ok(StreamPart::TextStart {
                        id: "t1".to_owned(),
                        provider_metadata: None,
                    }),
                    Ok(StreamPart::TextDelta {
                        id: "t1".to_owned(),
                        delta: "hello".to_owned(),
                        provider_metadata: None,
                    }),
                    Ok(StreamPart::TextEnd {
                        id: "t1".to_owned(),
                        provider_metadata: None,
                    }),
                    Ok(StreamPart::Finish {
                        finish_reason: FinishReason {
                            unified: FinishReasonUnified::Stop,
                            raw: None,
                        },
                        usage: usage_totals(12, 4),
                        provider_metadata: None,
                    }),
                ])),
                StreamBehavior::ProviderErrorThenFinish { usage } => Box::pin(stream::iter(vec![
                    Ok(StreamPart::Error {
                        error: AiMuxError::other("upstream error frame"),
                    }),
                    Ok(StreamPart::Finish {
                        finish_reason: FinishReason {
                            unified: FinishReasonUnified::Error,
                            raw: None,
                        },
                        usage,
                        provider_metadata: None,
                    }),
                ])),
                StreamBehavior::ProviderErrorThenHang => {
                    let first = stream::iter(vec![Ok(StreamPart::Error {
                        error: AiMuxError::other("first provider error"),
                    })]);
                    Box::pin(first.chain(stream::pending()))
                }
                StreamBehavior::RecoverableErrorThenFinish { usage } => {
                    Box::pin(stream::iter(vec![
                        Err(AiMuxError::json_parse("{bad")),
                        Ok(StreamPart::Finish {
                            finish_reason: FinishReason {
                                unified: FinishReasonUnified::Stop,
                                raw: None,
                            },
                            usage,
                            provider_metadata: None,
                        }),
                    ]))
                }
                StreamBehavior::UnrecoverableTransportError => Box::pin(stream::iter(vec![
                    Ok(StreamPart::TextDelta {
                        id: "t1".to_owned(),
                        delta: "partial".to_owned(),
                        provider_metadata: None,
                    }),
                    Err(AiMuxError::other("connection reset")),
                ])),
            };

        Ok(StreamResult {
            stream: parts,
            request: None,
            response: None,
        })
    }
}

struct MockDecisionModel;

#[async_trait]
impl DecisionModel for MockDecisionModel {
    fn provider(&self) -> &str {
        "mock.decision"
    }

    fn model_id(&self) -> &str {
        "d-1"
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        &[DecisionQuestionType::Boolean]
    }

    async fn do_decide(
        &self,
        _options: &DecisionCallOptions,
    ) -> Result<DecisionResult, AiMuxError> {
        run_mock_http("decision").await;
        let mut answers = IndexMap::new();
        answers.insert(
            "approve".to_owned(),
            DecisionAnswer::Boolean { probability: 0.95 },
        );
        Ok(DecisionResult {
            answers,
            usage: Some(aimux_provider::decision_model::DecisionUsage {
                input_tokens: Some(8),
                output_tokens: Some(2),
            }),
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

    async fn do_embed(
        &self,
        _options: &EmbeddingCallOptions,
    ) -> Result<EmbeddingResult, AiMuxError> {
        run_mock_http("embed").await;
        Ok(EmbeddingResult {
            embeddings: vec![vec![0.1, 0.2]],
            usage: None,
            provider_metadata: None,
            response: Some(EmbeddingResponse::default()),
            warnings: Vec::new(),
        })
    }
}

struct CloseWaiter {
    closed: Arc<tokio::sync::Notify>,
    count: Arc<AtomicUsize>,
}

impl CallObserver for CloseWaiter {
    fn on_transport_closed(&self, _call_id: &str) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.closed.notify_waiters();
    }
}

async fn wait_closed(notify: &tokio::sync::Notify, count: &AtomicUsize, target: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while count.load(Ordering::SeqCst) < target {
            notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for on_transport_closed");
}

#[tokio::test]
async fn concurrent_devtools_scopes_are_isolated_and_clean_active_sessions() {
    let ring_a = Arc::new(RingRecorder::new());
    let store_a = Arc::new(SessionStore::new());
    let devtools_a = Devtools::builder()
        .recorder(ring_a.clone())
        .session_store(store_a.clone(), false)
        .build();

    let ring_b = Arc::new(RingRecorder::new());
    let store_b = Arc::new(SessionStore::new());
    let devtools_b = Devtools::builder()
        .recorder(ring_b.clone())
        .session_store(store_b.clone(), true)
        .build();

    let model_a = MockLanguageModel::simple("mock.a", "m-a");
    let model_b = MockLanguageModel::simple("mock.b", "m-b");

    let fut_a = devtools_a.scope(async {
        let opts = GenerateTextOptions {
            session_id: Some("explicit-a".to_owned()),
            ..Default::default()
        };
        generate_text(&model_a, "hello from A", opts).await.unwrap();
    });

    let fut_b = devtools_b.scope(async {
        let first_prompt = ModelPrompt::Messages(vec![ModelMessage::user("turn 1")]);
        generate_text(&model_b, first_prompt, GenerateTextOptions::default())
            .await
            .unwrap();
        let second_prompt = ModelPrompt::Messages(vec![
            ModelMessage::user("turn 1"),
            ModelMessage::assistant("reply:m-b"),
            ModelMessage::user("turn 2"),
        ]);
        generate_text(&model_b, second_prompt, GenerateTextOptions::default())
            .await
            .unwrap();
    });

    tokio::join!(fut_a, fut_b);

    let recs_a = ring_a.completed();
    assert_eq!(recs_a.len(), 1);
    assert_eq!(recs_a[0].target.model.model_id, "m-a");
    assert_eq!(recs_a[0].session_id.as_deref(), Some("explicit-a"));
    assert_eq!(recs_a[0].session_step, Some(0));
    assert_eq!(
        recs_a[0].input.as_captured().unwrap().options["sessionId"],
        "explicit-a"
    );
    assert_eq!(recs_a[0].exchanges.len(), 1);

    let recs_b = ring_b.completed();
    assert_eq!(recs_b.len(), 2);
    assert_eq!(recs_b[0].target.model.model_id, "m-b");
    let auto_sid = recs_b[0]
        .session_id
        .as_deref()
        .expect("inferred session id");
    assert!(auto_sid.starts_with("auto-"), "got {auto_sid}");
    assert_eq!(recs_b[1].session_id.as_deref(), Some(auto_sid));
    assert_eq!(recs_b[0].session_step, Some(0));
    assert_eq!(recs_b[1].session_step, Some(1));
    assert!(
        recs_b[0]
            .input
            .as_captured()
            .unwrap()
            .options
            .get("sessionId")
            .is_none(),
        "inferred session id must not pollute InputRecord.options.sessionId"
    );

    assert_eq!(store_a.session_calls("explicit-a").len(), 1);
    assert_eq!(store_b.list_sessions().len(), 1);
    assert_eq!(store_b.list_sessions()[0].source, SessionSource::Inferred);
    assert_eq!(store_b.session_calls(auto_sid).len(), 2);

    assert!(devtools_a.active_sessions().is_empty());
    assert!(devtools_b.active_sessions().is_empty());
    assert_eq!(ring_a.pending_count(), 0);
    assert_eq!(ring_b.pending_count(), 0);
}

#[tokio::test]
async fn stream_error_outcomes_and_usage_preservation_via_recorder_observer() {
    // 1. Provider StreamPart::Error followed by trailing Finish preserves usage.
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let model = MockLanguageModel::with_stream(StreamBehavior::ProviderErrorThenFinish {
            usage: usage_totals(40, 15),
        });
        let mut res = devtools
            .scope(stream_text(&model, "hi", GenerateTextOptions::default()))
            .await
            .unwrap();
        while res.stream.next().await.is_some() {}
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Error);
        assert_eq!(
            recs[0].outcome.error.as_ref().map(|e| e.name.as_str()),
            Some("AI_Error")
        );
        assert_eq!(
            recs[0].outcome.error_detail,
            Captured::Forbidden {
                reason: ForbiddenReason::UnverifiedText
            }
        );
        assert_eq!(recs[0].outcome.usage.as_ref().unwrap()["inputTokens"], 40);
        assert_eq!(recs[0].outcome.usage.as_ref().unwrap()["outputTokens"], 15);
    }

    // 2. Provider StreamPart::Error followed by early consumer drop flushes Error (not Cancelled).
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let closed = Arc::new(tokio::sync::Notify::new());
        let count = Arc::new(AtomicUsize::new(0));
        let waiter = Arc::new(CloseWaiter {
            closed: closed.clone(),
            count: count.clone(),
        });
        let model = MockLanguageModel::with_stream(StreamBehavior::ProviderErrorThenHang);
        let scope = CallScope::new(vec![devtools.observer(), waiter]);
        let mut res = scope
            .scope(stream_text(&model, "hi", GenerateTextOptions::default()))
            .await
            .unwrap();
        let mut saw_err = false;
        while let Some(part) = res.stream.next().await {
            if matches!(part, Ok(TextStreamPart::Error { .. })) {
                saw_err = true;
                break;
            }
        }
        assert!(saw_err);
        drop(res);
        wait_closed(&closed, &count, 1).await;
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Error);
        assert_eq!(
            recs[0].outcome.error.as_ref().map(|e| e.name.as_str()),
            Some("AI_Error")
        );
        assert_eq!(
            recs[0].outcome.error_detail,
            Captured::Forbidden {
                reason: ForbiddenReason::UnverifiedText
            }
        );
    }

    // 3. Recoverable JsonParse stream error followed by Finish preserves usage.
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let model = MockLanguageModel::with_stream(StreamBehavior::RecoverableErrorThenFinish {
            usage: usage_totals(21, 9),
        });
        let mut res = devtools
            .scope(stream_text(&model, "hi", GenerateTextOptions::default()))
            .await
            .unwrap();
        while res.stream.next().await.is_some() {}
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Error);
        assert_eq!(recs[0].outcome.usage.as_ref().unwrap()["inputTokens"], 21);
    }

    // 4. Unrecoverable transport Err records Error.
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let model = MockLanguageModel::with_stream(StreamBehavior::UnrecoverableTransportError);
        let mut res = devtools
            .scope(stream_text(&model, "hi", GenerateTextOptions::default()))
            .await
            .unwrap();
        while res.stream.next().await.is_some() {}
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Error);
    }

    // 5. Abort signal yields TextStreamPart::Abort -> Cancelled.
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let closed = Arc::new(tokio::sync::Notify::new());
        let count = Arc::new(AtomicUsize::new(0));
        let waiter = Arc::new(CloseWaiter {
            closed: closed.clone(),
            count: count.clone(),
        });
        let model = MockLanguageModel::with_stream(StreamBehavior::ProviderErrorThenHang);
        let signal = AbortSignal::new();
        let opts = GenerateTextOptions {
            abort_signal: Some(signal.clone()),
            ..Default::default()
        };
        let scope = CallScope::new(vec![devtools.observer(), waiter]);
        let mut res = scope.scope(stream_text(&model, "hi", opts)).await.unwrap();
        // Pull Start first, then abort before provider error finishes.
        let first = res.stream.next().await.unwrap().unwrap();
        assert!(matches!(first, TextStreamPart::Start {}));
        signal.abort();
        while res.stream.next().await.is_some() {}
        drop(res);
        wait_closed(&closed, &count, 1).await;
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Cancelled);
    }

    // 6. Early consumer drop mid-stream yields Cancelled once pump releases DiagnosticScope.
    {
        let ring = Arc::new(RingRecorder::new());
        let devtools = Devtools::builder().recorder(ring.clone()).build();
        let closed = Arc::new(tokio::sync::Notify::new());
        let count = Arc::new(AtomicUsize::new(0));
        let waiter = Arc::new(CloseWaiter {
            closed: closed.clone(),
            count: count.clone(),
        });
        let model = MockLanguageModel::with_stream(StreamBehavior::Normal);
        let scope = CallScope::new(vec![devtools.observer(), waiter]);
        let mut res = scope
            .scope(stream_text(&model, "hi", GenerateTextOptions::default()))
            .await
            .unwrap();
        let _ = res.stream.next().await;
        drop(res);
        wait_closed(&closed, &count, 1).await;
        let recs = ring.completed();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].outcome.status, OutcomeStatus::Cancelled);
    }
}

#[tokio::test]
async fn prepare_prompt_failure_leaves_no_orphan_pending_entry() {
    let ring = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(ring.clone()).build();
    let model = MockLanguageModel::simple("mock.lm", "m-prep");

    let failing_download =
        DownloadFunction::new(|_req| async { Err(AiMuxError::other("download denied")) });
    let prompt = ModelPrompt::Messages(vec![ModelMessage::User {
        content: UserContent::Parts(vec![aimux_provider::content::UserContentPart::File {
            data: FilePartData::Tagged(FileData::Url {
                url: "https://files.example.test/secret.pdf".to_owned(),
                original_url: None,
            }),
            media_type: "application/pdf".to_owned(),
            filename: None,
            provider_options: None,
        }]),
        provider_options: None,
    }]);
    let opts = GenerateTextOptions {
        download: Some(failing_download),
        ..Default::default()
    };

    let err = devtools
        .scope(generate_text(&model, prompt, opts))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("download denied"));
    assert_eq!(ring.pending_count(), 0);
    assert_eq!(ring.completed().len(), 0);
}

#[tokio::test]
async fn panic_unwind_cleans_active_sessions_and_never_marks_complete() {
    let ring = Arc::new(RingRecorder::new());
    let store = Arc::new(SessionStore::new());
    let devtools = Devtools::builder()
        .recorder(ring.clone())
        .session_store(store, true)
        .build();

    let mut model = MockLanguageModel::simple("mock.lm", "m-panic");
    model.do_http = false;
    model.panic_on_generate = true;

    let devtools_clone = devtools.clone();
    let handle = tokio::spawn(async move {
        let _ = devtools_clone
            .scope(generate_text(
                &model,
                "boom",
                GenerateTextOptions::default(),
            ))
            .await;
    });
    let join_err = handle.await.unwrap_err();
    assert!(join_err.is_panic());

    assert!(
        devtools.active_sessions().is_empty(),
        "panic unwind must clear active_sessions via on_transport_closed"
    );
    assert!(
        ring.completed().is_empty(),
        "panic unwind must never fabricate OutcomeStatus::Incomplete / complete=true"
    );

    // Also test consumer panic unwind while holding an active StreamTextResult.
    let model_stream = MockLanguageModel::with_stream(StreamBehavior::ProviderErrorThenHang);
    let closed = Arc::new(tokio::sync::Notify::new());
    let count = Arc::new(AtomicUsize::new(0));
    let waiter = Arc::new(CloseWaiter {
        closed: closed.clone(),
        count: count.clone(),
    });
    let devtools_stream = devtools.clone();
    let stream_handle = tokio::spawn(async move {
        let scope = CallScope::new(vec![devtools_stream.observer(), waiter]);
        let mut res = scope
            .scope(stream_text(
                &model_stream,
                "boom stream",
                GenerateTextOptions::default(),
            ))
            .await
            .unwrap();
        let _ = res.stream.next().await;
        panic!("intentional consumer panic while holding stream");
    });
    assert!(stream_handle.await.unwrap_err().is_panic());
    wait_closed(&closed, &count, 1).await;
    assert!(devtools.active_sessions().is_empty());
    assert!(ring.completed().is_empty());
}

#[tokio::test]
async fn non_recorded_modality_under_devtools_leaves_recorder_clean() {
    let ring = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(ring.clone()).build();

    let embed_model = MockEmbeddingModel;
    devtools
        .scope(embed(&embed_model, EmbeddingCallOptions::new("embed me")))
        .await
        .unwrap();
    assert_eq!(ring.completed().len(), 0);
    assert_eq!(ring.pending_count(), 0);

    let decision_model = MockDecisionModel;
    let mut questions = IndexMap::new();
    questions.insert(
        "approve".to_owned(),
        DecisionQuestion::Boolean {
            instructions: Some(DecisionInput::Text("Approve?".to_owned())),
            criteria: None,
        },
    );
    devtools
        .scope(decide(
            &decision_model,
            DecideOptions::new("state", questions),
        ))
        .await
        .unwrap();
    let recs = ring.completed();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].operation, RecordingOperation::Decision);
    assert_eq!(recs[0].exchanges.len(), 1);
    assert_eq!(recs[0].outcome.status, OutcomeStatus::Success);
}

#[tokio::test]
async fn nested_same_devtools_scope_deduplicates_fetch_observer() {
    let ring = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(ring.clone()).build();
    let model = MockLanguageModel::simple("mock.lm", "m-dedup");

    devtools
        .scope(devtools.scope(generate_text(&model, "hi", GenerateTextOptions::default())))
        .await
        .unwrap();

    let recs = ring.completed();
    assert_eq!(recs.len(), 1);
    assert_eq!(
        recs[0].exchanges.len(),
        1,
        "shared RecorderFetchObserver Arc must deduplicate to a single recorded exchange"
    );
    assert!(recs[0].complete);
}

#[tokio::test]
async fn standalone_recorder_observer_and_session_tracker_compose_via_call_scope() {
    let ring = Arc::new(RingRecorder::new());
    let store = Arc::new(SessionStore::new());
    let rec_obs = Arc::new(RecorderObserver::new(ring.clone()));
    let sess_obs = Arc::new(SessionTracker::new(store.clone(), true));
    let model = MockLanguageModel::simple("mock.lm", "m-standalone");

    CallScope::new(vec![
        rec_obs as Arc<dyn CallObserver>,
        sess_obs.clone() as Arc<dyn CallObserver>,
    ])
    .scope(generate_text(
        &model,
        "standalone",
        GenerateTextOptions::default(),
    ))
    .await
    .unwrap();

    assert_eq!(ring.completed().len(), 1);
    assert_eq!(store.list_sessions().len(), 1);
    assert!(sess_obs.active_sessions().is_empty());
}

struct BarrierLanguageModel {
    provider: &'static str,
    model_id: &'static str,
    barrier: Arc<tokio::sync::Barrier>,
}

#[async_trait]
impl LanguageModel for BarrierLanguageModel {
    fn specification_version(&self) -> &'static str {
        "v4"
    }
    fn provider(&self) -> &str {
        self.provider
    }
    fn model_id(&self) -> &str {
        self.model_id
    }
    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.barrier.wait().await;
        run_mock_http(self.model_id).await;
        Ok(GenerateResult {
            content: vec![GenerateContent::Text {
                text: self.model_id.to_owned(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("stop".to_owned()),
            },
            usage: usage_totals(3, 4),
            provider_metadata: None,
            request: None,
            response: None,
            warnings: vec![],
            structured_output_text: None,
        })
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        Err(AiMuxError::UnsupportedFunctionality("not used".into()))
    }
}

#[tokio::test]
async fn concurrent_calls_under_single_raw_diagnostic_scope_get_distinct_call_ids() {
    let ring = Arc::new(RingRecorder::new());
    let store = Arc::new(SessionStore::new());
    let devtools = Devtools::builder()
        .recorder(ring.clone())
        .session_store(store.clone(), true)
        .build();
    let raw_outer = DiagnosticScope::without_observers("shared-raw-id");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let model_a = BarrierLanguageModel {
        provider: "mock.concurrent",
        model_id: "m-a",
        barrier: barrier.clone(),
    };
    let model_b = BarrierLanguageModel {
        provider: "mock.concurrent",
        model_id: "m-b",
        barrier,
    };

    let (res_a, res_b) = DiagnosticScope::scope(
        Some(raw_outer.clone()),
        devtools.scope(async {
            tokio::join!(
                generate_text(&model_a, "first", GenerateTextOptions::default()),
                generate_text(&model_b, "second", GenerateTextOptions::default()),
            )
        }),
    )
    .await;
    let id_a = res_a.unwrap().final_step().call_id.clone();
    let id_b = res_b.unwrap().final_step().call_id.clone();

    assert_ne!(
        id_a, id_b,
        "concurrent operations under one raw DiagnosticScope must not share a call_id"
    );
    assert!(
        id_a == "shared-raw-id" || id_b == "shared-raw-id",
        "the first operation to claim the raw DiagnosticScope keeps its call_id"
    );
    assert_eq!(ring.pending_count(), 0);
    assert!(
        ring.inconsistent_call_ids().is_empty(),
        "concurrent recordings must not corrupt each other: {:?}",
        ring.inconsistent_call_ids()
    );
    let recs = ring.completed();
    assert_eq!(recs.len(), 2);
    assert!(recs.iter().all(|r| r.complete && r.exchanges.len() == 1));
    assert!(devtools.active_sessions().is_empty());

    // After both concurrent calls close, a subsequent serial call can reclaim the outer call_id.
    let serial_model = MockLanguageModel::simple("mock.serial", "m-serial");
    let serial_res = DiagnosticScope::scope(
        Some(raw_outer),
        devtools.scope(generate_text(
            &serial_model,
            "serial-after-concurrent",
            GenerateTextOptions::default(),
        )),
    )
    .await
    .unwrap();
    assert_eq!(serial_res.final_step().call_id, "shared-raw-id");
    assert!(ring.inconsistent_call_ids().is_empty());
    assert!(devtools.active_sessions().is_empty());
}
