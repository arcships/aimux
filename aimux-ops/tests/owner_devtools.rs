//! Per-Owner devtools isolation & CallTargetRef tests for `aimux-ops` (RFC-0051 C5b M4).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::{StreamExt, stream};
use serde_json::{Value, json};

use aimux_core::observation::{CallObserver, CallScope, CallStartEvent, CallTargetRef};
use aimux_devtools::recording::{OutcomeStatus, Recording, RecordingOperation};
use aimux_devtools::trace::{RingTraceStore, TraceRecord};
use aimux_ops::dispatch::{self, Ctx};
use aimux_ops::handle::{Entry, HandleId, HandleKind, HandleRegistry, Owner};
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModel, DecisionQuestionType, DecisionResult,
};
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::provider::Provider;
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::shared::{RequestInfo, ResponseInfo, StreamResponseInfo};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{
    FinishReason, FinishReasonUnified, InputTokenUsage, OutputTokenUsage, Usage,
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

fn exported_traces(store: &RingTraceStore) -> Vec<TraceRecord> {
    let mut buf = Vec::new();
    store.export_jsonl(&mut buf).unwrap();
    String::from_utf8(buf)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

struct TestOwner(Owner);

impl TestOwner {
    fn new() -> Self {
        Self(Owner::new_node().unwrap())
    }

    fn id(&self) -> Owner {
        self.0
    }

    fn ctx(&self) -> Ctx {
        Ctx {
            owner: self.0,
            abort: None,
        }
    }
}

impl Drop for TestOwner {
    fn drop(&mut self) {
        HandleRegistry::global().release_owner(self.0);
    }
}

struct MockLanguage {
    provider: &'static str,
    model_id: &'static str,
}

impl LanguageModel for MockLanguage {
    fn provider(&self) -> &str {
        self.provider
    }

    fn model_id(&self) -> &str {
        self.model_id
    }

    fn do_generate<'a, 'b, 'f>(
        &'a self,
        _options: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<GenerateResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        let model_id = self.model_id;
        Box::pin(async move {
            Ok(GenerateResult {
                content: vec![GenerateContent::Text {
                    text: format!("ok:{model_id}"),
                    provider_metadata: None,
                }],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: Some("stop".to_owned()),
                },
                usage: usage_totals(10, 4),
                provider_metadata: None,
                request: Some(RequestInfo {
                    body: Some(json!({"messages":[{"role":"user","content":"hello"}]})),
                }),
                response: Some(ResponseInfo::default()),
                warnings: Vec::new(),
                structured_output_text: None,
            })
        })
    }

    fn do_stream<'a, 'b, 'f>(
        &'a self,
        _options: &'b CallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StreamResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Ok(StreamResult {
                stream: Box::pin(stream::iter(vec![
                    Ok(StreamPart::TextStart {
                        id: "t1".to_owned(),
                        provider_metadata: None,
                    }),
                    Ok(StreamPart::TextDelta {
                        id: "t1".to_owned(),
                        delta: "hi".to_owned(),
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
                        usage: usage_totals(10, 4),
                        provider_metadata: None,
                    }),
                ])),
                request: Some(RequestInfo {
                    body: Some(json!({"messages":[{"role":"user","content":"hello"}]})),
                }),
                response: Some(StreamResponseInfo::default()),
            })
        })
    }
}

struct MockDecision;

impl DecisionModel for MockDecision {
    fn provider(&self) -> &str {
        "mock.decision"
    }

    fn model_id(&self) -> &str {
        "d-ops"
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        &[DecisionQuestionType::Boolean]
    }

    fn do_decide<'a, 'b, 'f>(
        &'a self,
        _options: &'b DecisionCallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<DecisionResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Ok(serde_json::from_value(json!({
                "answers": {"ok": {"type": "boolean", "probability": 0.9}},
                "warnings": [],
                "response": {}
            }))
            .unwrap())
        })
    }
}

struct MockProvider;

impl Provider for MockProvider {
    fn language_model(&self, model_id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(Arc::new(MockLanguage {
            provider: "mock.provider",
            model_id: Box::leak(model_id.to_owned().into_boxed_str()),
        }))
    }

    fn embedding_model(&self, _id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Err(AiMuxError::other("embedding unsupported"))
    }

    fn image_model(&self, _id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Err(AiMuxError::other("image unsupported"))
    }
}

async fn call_ok(owner: &TestOwner, handle: HandleId, op: &str, params: Value) -> Value {
    dispatch::call(owner.ctx(), handle, op, params)
        .await
        .unwrap_or_else(|e| panic!("{op} failed: {e:?}"))
}

async fn create_and_attach_ring(owner: &TestOwner) -> HandleId {
    let rec = call_ok(
        owner,
        HandleId(0),
        "recorder.create",
        json!({"backend": {"type": "ring", "capacity": 16}, "capturePolicy": "payload"}),
    )
    .await;
    let handle: HandleId = serde_json::from_value(rec["handle"].clone()).unwrap();
    call_ok(owner, handle, "recorder.attach", json!({})).await;
    handle
}

fn export_recordings(exported: Value) -> Vec<Recording> {
    exported["jsonl"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn two_owners_have_completely_isolated_recorders_and_sessions() {
    let owner_a = TestOwner::new();
    let owner_b = TestOwner::new();

    let rec_a = create_and_attach_ring(&owner_a).await;
    let rec_b = create_and_attach_ring(&owner_b).await;

    let sess_a: HandleId = serde_json::from_value(
        call_ok(
            &owner_a,
            HandleId(0),
            "sessionStore.create",
            json!({"infer": false}),
        )
        .await["handle"]
            .clone(),
    )
    .unwrap();
    call_ok(&owner_a, sess_a, "sessionStore.attach", json!({})).await;

    let sess_b: HandleId = serde_json::from_value(
        call_ok(
            &owner_b,
            HandleId(0),
            "sessionStore.create",
            json!({"infer": true}),
        )
        .await["handle"]
            .clone(),
    )
    .unwrap();
    call_ok(&owner_b, sess_b, "sessionStore.attach", json!({})).await;

    // Creating an unattached infer=true store on owner_a must NOT enable inference on owner_a.
    let _unattached_infer: HandleId = serde_json::from_value(
        call_ok(
            &owner_a,
            HandleId(0),
            "sessionStore.create",
            json!({"infer": true}),
        )
        .await["handle"]
            .clone(),
    )
    .unwrap();

    let model_a = HandleRegistry::global()
        .insert(
            owner_a.id(),
            Entry::Language(Arc::new(MockLanguage {
                provider: "mock.a",
                model_id: "m-a",
            })),
        )
        .unwrap();
    let model_b = HandleRegistry::global()
        .insert(
            owner_b.id(),
            Entry::Language(Arc::new(MockLanguage {
                provider: "mock.b",
                model_id: "m-b",
            })),
        )
        .unwrap();
    let decision_a = HandleRegistry::global()
        .insert(owner_a.id(), Entry::Decision(Arc::new(MockDecision)))
        .unwrap();

    // Run text.generate, text.stream, decision.decide concurrently across both owners.
    let gen_a = call_ok(
        &owner_a,
        model_a,
        "text.generate",
        json!({"prompt": "from-a", "options": {}}),
    );
    let gen_b = call_ok(
        &owner_b,
        model_b,
        "text.generate",
        json!({"prompt": "from-b", "options": {}}),
    );
    let dec_a = call_ok(
        &owner_a,
        decision_a,
        "decision.decide",
        json!({
            "options": {
                "state": "s",
                "questions": {"ok": {"type": "boolean", "instructions": "ok?"}}
            }
        }),
    );
    let stream_b = async {
        let mut s = dispatch::stream(
            owner_b.ctx(),
            model_b,
            "text.stream",
            json!({"prompt": "from-b-stream", "options": {}}),
        )
        .unwrap();
        while s.next().await.is_some() {}
    };

    tokio::join!(gen_a, gen_b, dec_a, stream_b);

    let recs_a = export_recordings(call_ok(&owner_a, rec_a, "recorder.export", json!({})).await);
    let recs_b = export_recordings(call_ok(&owner_b, rec_b, "recorder.export", json!({})).await);

    assert_eq!(recs_a.len(), 2);
    assert!(recs_a.iter().any(|r| r.target.model.model_id == "m-a"));
    assert!(
        recs_a
            .iter()
            .any(|r| r.operation == RecordingOperation::Decision)
    );
    assert!(
        recs_a
            .iter()
            .find(|r| r.target.model.model_id == "m-a")
            .unwrap()
            .session_id
            .is_none(),
        "owner_a has infer=false and unattached infer=true store must not alter it"
    );

    assert_eq!(recs_b.len(), 2);
    assert!(recs_b.iter().all(|r| r.target.model.model_id == "m-b"));
    assert!(
        recs_b.iter().all(|r| r
            .session_id
            .as_deref()
            .is_some_and(|s| s.starts_with("auto-"))),
        "owner_b has infer=true; both generate and stream must have inferred session ids"
    );

    let sessions_a = call_ok(&owner_a, sess_a, "sessionStore.list", json!({})).await;
    assert_eq!(sessions_a, json!([]));
    let sessions_b = call_ok(&owner_b, sess_b, "sessionStore.list", json!({})).await;
    assert_eq!(sessions_b.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn middleware_created_before_session_attach_still_records_inferred_session() {
    let owner = TestOwner::new();
    let trace_handle: HandleId = serde_json::from_value(
        call_ok(
            &owner,
            HandleId(0),
            "trace.create",
            json!({"auditMode": "strict"}),
        )
        .await,
    )
    .unwrap();
    let mw_handle: HandleId = serde_json::from_value(
        call_ok(
            &owner,
            HandleId(0),
            "middleware.create",
            json!({"kind": "trace", "traceStore": trace_handle, "auditMode": "strict"}),
        )
        .await["handle"]
            .clone(),
    )
    .unwrap();

    // Attach sessionStore with infer=true AFTER middleware.create.
    let sess: HandleId = serde_json::from_value(
        call_ok(
            &owner,
            HandleId(0),
            "sessionStore.create",
            json!({"infer": true}),
        )
        .await["handle"]
            .clone(),
    )
    .unwrap();
    call_ok(&owner, sess, "sessionStore.attach", json!({})).await;

    let raw_model = HandleRegistry::global()
        .insert(
            owner.id(),
            Entry::Language(Arc::new(MockLanguage {
                provider: "openai.chat",
                model_id: "gpt-5.6",
            })),
        )
        .unwrap();
    let wrapped_resp = call_ok(
        &owner,
        raw_model,
        "model.wrap",
        json!({"middleware": [mw_handle]}),
    )
    .await;
    let wrapped_model: HandleId = serde_json::from_value(wrapped_resp["handle"].clone()).unwrap();

    call_ok(
        &owner,
        wrapped_model,
        "text.generate",
        json!({"prompt": "traced-infer", "options": {}}),
    )
    .await;

    let Entry::TraceStore(store) = HandleRegistry::global()
        .get(owner.id(), trace_handle, &[HandleKind::TraceStore])
        .unwrap()
    else {
        panic!("expected TraceStore");
    };
    let recs = exported_traces(&store);
    assert_eq!(recs.len(), 1);
    assert!(
        recs[0]
            .session_id
            .as_deref()
            .is_some_and(|s| s.starts_with("auto-")),
        "expected inferred auto-* session_id on TraceRecord, got {:?}",
        recs[0].session_id
    );
}

#[tokio::test]
async fn single_resolved_model_injects_call_target_ref_while_router_omits_it() {
    struct TargetRefCapture(Arc<Mutex<Vec<Option<CallTargetRef>>>>);
    impl CallObserver for TargetRefCapture {
        fn on_call_started(&self, event: &CallStartEvent<'_>) {
            self.0.lock().unwrap().push(event.target_ref.cloned());
        }
    }

    let owner = TestOwner::new();
    let provider_handle = HandleRegistry::global()
        .insert(owner.id(), Entry::Provider(Arc::new(MockProvider)))
        .unwrap();
    let reg_resp = call_ok(
        &owner,
        HandleId(0),
        "registry.create",
        json!({
            "namespace": "app",
            "entries": [{"key": "demo", "provider": provider_handle}]
        }),
    )
    .await;
    let reg: HandleId = serde_json::from_value(reg_resp["handle"].clone()).unwrap();

    let resolved_resp = call_ok(
        &owner,
        reg,
        "model.resolve",
        json!({"modelRef": {"namespace": "app", "key": "demo", "method": "languageModel", "modelId": "alpha"}}),
    )
    .await;
    let resolved: HandleId = serde_json::from_value(resolved_resp["handle"].clone()).unwrap();

    let captured = Arc::new(Mutex::new(Vec::new()));
    let observer: Arc<dyn CallObserver> = Arc::new(TargetRefCapture(captured.clone()));

    CallScope::new(vec![observer.clone()])
        .scope(call_ok(
            &owner,
            resolved,
            "text.generate",
            json!({"prompt": "hi", "options": {}}),
        ))
        .await;

    let first = captured.lock().unwrap().remove(0);
    let target_ref = first.expect("resolved model must inject CallTargetRef");
    assert_eq!(target_ref.namespace.as_ref(), "app");
    assert_eq!(target_ref.key.as_ref(), "demo");
    assert_eq!(target_ref.method.as_ref(), "languageModel");
    assert_eq!(target_ref.model_id.as_ref(), "alpha");

    // Router over two resolved models must omit CallTargetRef (multi-source composite).
    let resolved_b_resp = call_ok(
        &owner,
        reg,
        "model.resolve",
        json!({"modelRef": {"namespace": "app", "key": "demo", "method": "languageModel", "modelId": "beta"}}),
    )
    .await;
    let resolved_b: HandleId = serde_json::from_value(resolved_b_resp["handle"].clone()).unwrap();
    let router: HandleId = serde_json::from_value(
        call_ok(
            &owner,
            HandleId(0),
            "composite.router",
            json!({
                "children": [resolved, resolved_b],
                "strategy": {"type": "weighted", "weights": [1.0, 0.0]}
            }),
        )
        .await,
    )
    .unwrap();

    CallScope::new(vec![observer])
        .scope(call_ok(
            &owner,
            router,
            "text.generate",
            json!({"prompt": "via router", "options": {}}),
        ))
        .await;

    let router_target_ref = captured.lock().unwrap().remove(0);
    assert!(
        router_target_ref.is_none(),
        "composite router handle must omit CallTargetRef"
    );
}

#[tokio::test]
async fn replay_live_records_under_owners_attached_recorder_only() {
    let owner_a = TestOwner::new();
    let owner_b = TestOwner::new();

    let rec_a = create_and_attach_ring(&owner_a).await;
    let rec_b = create_and_attach_ring(&owner_b).await;

    let model_a = HandleRegistry::global()
        .insert(
            owner_a.id(),
            Entry::Language(Arc::new(MockLanguage {
                provider: "mock.live",
                model_id: "m-live",
            })),
        )
        .unwrap();

    // First record one call on owner_a to get a valid JSONL recording.
    call_ok(
        &owner_a,
        model_a,
        "text.generate",
        json!({"prompt": "seed", "options": {}}),
    )
    .await;
    let exported = call_ok(&owner_a, rec_a, "recorder.export", json!({})).await;
    let jsonl = exported["jsonl"].as_str().unwrap().to_owned();
    let first_call_id = export_recordings(exported)[0].call_id.clone();

    let replay_resp = call_ok(
        &owner_a,
        HandleId(0),
        "replay.create",
        json!({"recordingsJsonl": jsonl}),
    )
    .await;
    let replay_handle: HandleId = serde_json::from_value(replay_resp["handle"].clone()).unwrap();

    call_ok(
        &owner_a,
        replay_handle,
        "replay.live",
        json!({"callId": first_call_id, "target": {"kind": "model", "handle": model_a}}),
    )
    .await;

    let recs_a = export_recordings(call_ok(&owner_a, rec_a, "recorder.export", json!({})).await);
    let recs_b = export_recordings(call_ok(&owner_b, rec_b, "recorder.export", json!({})).await);
    assert_eq!(recs_a.len(), 2, "replay.live must record into owner_a");
    assert_eq!(recs_a[1].outcome.status, OutcomeStatus::Success);
    assert_eq!(recs_b.len(), 0, "owner_b must receive zero recordings");
}

#[tokio::test]
async fn release_owner_unbinds_devtools_and_flushes_jsonl_recorder_deterministically() {
    let dir = std::env::temp_dir().join(format!(
        "aimux-ops-owner-devtools-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    struct DirCleanup(std::path::PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = DirCleanup(dir.clone());
    let owner = Owner::new_node().unwrap();
    let ctx = Ctx { owner, abort: None };

    let rec_resp = dispatch::call(
        ctx.clone(),
        HandleId(0),
        "recorder.create",
        json!({
            "backend": {"type": "jsonl", "directory": dir.to_str().unwrap()},
            "capturePolicy": "payload"
        }),
    )
    .await
    .unwrap();
    let rec_handle: HandleId = serde_json::from_value(rec_resp["handle"].clone()).unwrap();
    dispatch::call(ctx.clone(), rec_handle, "recorder.attach", json!({}))
        .await
        .unwrap();

    let model = HandleRegistry::global()
        .insert(
            owner,
            Entry::Language(Arc::new(MockLanguage {
                provider: "mock.jsonl",
                model_id: "m-jsonl",
            })),
        )
        .unwrap();

    dispatch::call(
        ctx,
        model,
        "text.generate",
        json!({"prompt": "flush on release", "options": {}}),
    )
    .await
    .unwrap();

    // Release owner synchronously on a blocking thread — must drop the final JsonlRecorder
    // Arc and join its writer thread so recordings.jsonl is already flushed on disk.
    tokio::task::spawn_blocking(move || HandleRegistry::global().release_owner(owner))
        .await
        .unwrap();

    let jsonl_path = dir.join("recordings.jsonl");
    let contents = std::fs::read_to_string(&jsonl_path)
        .expect("recordings.jsonl must exist and be flushed after release_owner");
    let lines: Vec<Recording> = contents
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].complete);
    assert_eq!(lines[0].target.model.model_id, "m-jsonl");
    let _ = Arc::new(RingTraceStore::new());
}

#[tokio::test(flavor = "current_thread")]
async fn in_flight_call_dropping_final_jsonl_recorder_offloads_off_current_thread_worker() {
    let dir = std::env::temp_dir().join(format!(
        "aimux-ops-inflight-jsonl-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    struct DirCleanup(std::path::PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = DirCleanup(dir.clone());
    let owner = Owner::new_node().unwrap();
    let ctx = Ctx { owner, abort: None };

    let rec_resp = dispatch::call(
        ctx.clone(),
        HandleId(0),
        "recorder.create",
        json!({
            "backend": {"type": "jsonl", "directory": dir.to_str().unwrap()},
            "capturePolicy": "payload"
        }),
    )
    .await
    .unwrap();
    let rec_handle: HandleId = serde_json::from_value(rec_resp["handle"].clone()).unwrap();
    dispatch::call(ctx.clone(), rec_handle, "recorder.attach", json!({}))
        .await
        .unwrap();

    struct GatedLanguage {
        entered: Arc<tokio::sync::Notify>,
        proceed: Arc<tokio::sync::Notify>,
    }
    impl LanguageModel for GatedLanguage {
        fn provider(&self) -> &str {
            "mock.gated"
        }
        fn model_id(&self) -> &str {
            "m-gated"
        }
        fn do_generate<'a, 'b, 'f>(
            &'a self,
            _options: &'b CallOptions,
        ) -> Pin<Box<dyn Future<Output = Result<GenerateResult, AiMuxError>> + Send + 'f>>
        where
            'a: 'f,
            'b: 'f,
            Self: 'f,
        {
            Box::pin(async move {
                self.entered.notify_one();
                self.proceed.notified().await;
                Ok(GenerateResult {
                    content: vec![GenerateContent::Text {
                        text: "gated-ok".to_owned(),
                        provider_metadata: None,
                    }],
                    finish_reason: FinishReason {
                        unified: FinishReasonUnified::Stop,
                        raw: Some("stop".to_owned()),
                    },
                    usage: Usage::default(),
                    provider_metadata: None,
                    request: None,
                    response: None,
                    warnings: vec![],
                    structured_output_text: None,
                })
            })
        }
        fn do_stream<'a, 'b, 'f>(
            &'a self,
            _options: &'b CallOptions,
        ) -> Pin<Box<dyn Future<Output = Result<StreamResult, AiMuxError>> + Send + 'f>>
        where
            'a: 'f,
            'b: 'f,
            Self: 'f,
        {
            Box::pin(async { Err(AiMuxError::UnsupportedFunctionality("not used".into())) })
        }
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let proceed = Arc::new(tokio::sync::Notify::new());
    let model = HandleRegistry::global()
        .insert(
            owner,
            Entry::Language(Arc::new(GatedLanguage {
                entered: entered.clone(),
                proceed: proceed.clone(),
            })),
        )
        .unwrap();

    let call_task = tokio::spawn(dispatch::call(
        ctx,
        model,
        "text.generate",
        json!({"prompt": "in-flight teardown", "options": {}}),
    ));
    entered.notified().await;

    // Release owner while the call is still in flight; the in-flight CallGuard now holds
    // the final strong Arc<RecorderHandle> and drops it on this current_thread Tokio worker.
    tokio::task::spawn_blocking(move || HandleRegistry::global().release_owner(owner))
        .await
        .unwrap();
    proceed.notify_one();
    call_task.await.unwrap().unwrap();

    // Wait briefly for the offloaded JsonlRecorder::drop blocking task to drain and join.
    let jsonl_path = dir.join("recordings.jsonl");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut lines = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(&jsonl_path) {
            lines = contents
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str::<Recording>(l).ok())
                .collect();
            if !lines.is_empty() {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(lines.len(), 1);
    assert!(lines[0].complete);
    assert_eq!(lines[0].target.model.model_id, "m-gated");
}
