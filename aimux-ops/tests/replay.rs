//! Replay through the real dispatcher, registry, manifest, and Schema 3 `ReplaySet` paths.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use aimux_core::custom_provider::{CustomProviderOptions, custom_provider};
use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest,
    ExchangeResponse, ExchangeTerminal, ExchangeTiming, ForbiddenReason, InputRecord,
    ModelCallRecord, ModelCallRef, OutcomeRecord, OutcomeStatus, RECORDING_SCHEMA,
    RecordedExchangePhase, RecordedHeader, RecordedModel, RecordedModelRef, RecordedOutcomeError,
    Recording, RecordingOperation, RecordingTarget, Replayability, ResponseChunk,
};
use aimux_ops::dispatch::{self, Ctx};
use aimux_ops::envelope::OpsError;
use aimux_ops::handle::{Entry, HandleId, HandleRegistry, Owner};
use aimux_ops::op::{Cancellation, Scope};
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModel, DecisionQuestionType, DecisionResult,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use aimux_provider_utils::baseline_exchange_policy;
use base64::Engine;
use serde_json::{Value, json};

struct Harness(Owner);
impl Harness {
    fn new() -> Self {
        Self(Owner::new_node().unwrap())
    }
    fn ctx(&self) -> Ctx {
        Ctx {
            owner: self.0,
            abort: None,
        }
    }
    fn insert(&self, entry: Entry) -> HandleId {
        HandleRegistry::global().insert(self.0, entry).unwrap()
    }
    async fn call(&self, id: HandleId, op: &str, params: Value) -> Result<Value, OpsError> {
        dispatch::call(self.ctx(), id, op, params).await
    }
    async fn create(&self, recordings: &[Recording]) -> HandleId {
        let jsonl = recordings
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let result = self
            .call(
                HandleId(0),
                "replay.create",
                json!({"recordingsJsonl": jsonl}),
            )
            .await
            .unwrap();
        serde_json::from_value(result["handle"].clone()).unwrap()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        HandleRegistry::global().release_owner(self.0);
    }
}

struct StubLanguageModel;
impl LanguageModel for StubLanguageModel {
    fn provider(&self) -> &str {
        "openai.chat"
    }
    fn model_id(&self) -> &str {
        "gpt-4o"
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
        Box::pin(async {
            Ok(GenerateResult {
                content: vec![GenerateContent::Text {
                    text: "Hello! How can I assist you today?".into(),
                    provider_metadata: None,
                }],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: Some("stop".into()),
                },
                usage: Usage::default(),
                warnings: Vec::new(),
                provider_metadata: None,
                request: None,
                response: None,
                structured_output_text: None,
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
        Box::pin(async { Err(AiMuxError::UnsupportedFunctionality("unused".into())) })
    }
}

struct StubDecisionModel;
impl DecisionModel for StubDecisionModel {
    fn provider(&self) -> &str {
        "jev"
    }
    fn model_id(&self) -> &str {
        "jev-model"
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        &[DecisionQuestionType::Boolean]
    }
    fn do_decide<'a, 'b, 'f>(
        &'a self,
        _: &'b DecisionCallOptions,
    ) -> Pin<Box<dyn Future<Output = Result<DecisionResult, AiMuxError>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Ok(serde_json::from_value(json!({
                "answers": {"approve": {"type": "boolean", "probability": 0.75}},
                "usage": {"inputTokens": 1, "outputTokens": 2, "totalTokens": 3},
                "warnings": [],
                "response": {"id": "recorded-decision", "timestamp": "2026-10-15T00:00:00Z", "modelId": "jev-model"}
            }))
            .unwrap())
        })
    }
}

fn fixture(model_ref: Option<RecordedModelRef>) -> Recording {
    let cassette: Value = serde_json::from_str(include_str!(
        "../../aimux-providers/tests/cassettes/openai/completions_api_agent_prompt.json"
    ))
    .unwrap();
    let options: CallOptions = serde_json::from_value(json!({
        "prompt": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}]
    }))
    .unwrap();
    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: "replay-test".into(),
        recorded_at: "2026-12-14T00:00:00.000Z".into(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o".into(),
            },
        },
        session_id: None,
        session_step: None,
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord::from_call_options(&options),
        },
        model_calls: vec![ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o".into(),
            },
        }],
        exchanges: vec![Exchange {
            exchange_id: "0.1.1".into(),
            phase: RecordedExchangePhase::Model,
            model_call: ModelCallRef { seq: 0, attempt: 1 },
            exchange_index: 1,
            boundary: ExchangeBoundary::TransportLeaf,
            request: ExchangeRequest {
                method: "POST".into(),
                url: "https://api.openai.com/v1/chat/completions".into(),
                headers: vec![
                    RecordedHeader {
                        name: "authorization".into(),
                        value: None,
                    },
                    RecordedHeader {
                        name: "content-type".into(),
                        value: Some("application/json".into()),
                    },
                ],
                body: Captured::Captured {
                    value: base64::engine::general_purpose::STANDARD
                        .encode(serde_json::to_vec(&cassette["request"]["body"]).unwrap()),
                },
            },
            response: Some(ExchangeResponse {
                status: 200,
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some("application/json".into()),
                }],
            }),
            chunks: Captured::Captured {
                value: vec![ResponseChunk {
                    offset_us: 1000,
                    data: base64::engine::general_purpose::STANDARD
                        .encode(cassette["response"]["body"].as_str().unwrap().as_bytes()),
                }],
            },
            timing: ExchangeTiming {
                response_head_offset_us: Some(1000),
                terminal_offset_us: Some(2000),
            },
            terminal: Some(ExchangeTerminal::Completed {
                by: CompletionReason::Eof,
            }),
            truncated: None,
        }],
        outcome: OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            ..Default::default()
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);
    rec
}

fn decision_fixture(model_ref: Option<RecordedModelRef>) -> Recording {
    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: "decision-test".into(),
        recorded_at: "2026-12-14T00:00:00.000Z".into(),
        operation: RecordingOperation::Decision,
        target: RecordingTarget {
            model_ref,
            model: RecordedModel {
                provider: "jev".into(),
                model_id: "jev-model".into(),
            },
        },
        session_id: None,
        session_step: None,
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord {
                prompt: Vec::new(),
                options: json!({
                    "state": "test",
                    "questions": {"approve": {"type": "boolean", "instructions": "approve?"}},
                    "maxRetries": 0
                }),
            },
        },
        model_calls: vec![ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "jev".into(),
                model_id: "jev-model".into(),
            },
        }],
        exchanges: Vec::new(),
        outcome: OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: None,
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::Captured {
                value: json!({
                    "answers": {"approve": {"type": "boolean", "probability": 0.75}},
                    "usage": {"inputTokens": 1, "outputTokens": 2, "totalTokens": 3},
                    "warnings": [],
                    "response": {"id": "recorded-decision", "timestamp": "2026-10-15T00:00:00Z", "modelId": "jev-model"}
                }),
            },
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);
    rec
}

fn target(kind: &str, handle: HandleId, call_id: &str) -> Value {
    json!({"callId": call_id, "target": {"kind": kind, "handle": handle}})
}

fn stable(mut value: Value) -> Value {
    for step in value["steps"].as_array_mut().into_iter().flatten() {
        let step = step.as_object_mut().unwrap();
        step.remove("callId");
        step.remove("performance");
    }
    fn normalize(value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let Some(response) = map.get_mut("response").and_then(Value::as_object_mut) {
                    response.remove("id");
                    response.remove("timestamp");
                }
                for value in map.values_mut() {
                    normalize(value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    normalize(value);
                }
            }
            _ => {}
        }
    }
    normalize(&mut value);
    value
}

#[test]
fn metadata_marks_replay_transport_ops_current_and_declares_nested_handles_and_cancellation() {
    let capabilities = dispatch::descriptor("replay.capabilities").unwrap();
    assert_eq!(capabilities.scope, Scope::Current);
    let live = dispatch::descriptor("replay.live").unwrap();
    assert_eq!(live.cancellation, Cancellation::Abort);
    assert!(
        live.runtime_handle_fields
            .iter()
            .any(|(path, _)| *path == ["target", "handle"])
    );
    assert!(
        live.runtime_handle_fields
            .iter()
            .any(|(path, _)| *path == ["abort"])
    );
    assert!(live.side_effects);
    let offline = dispatch::descriptor("replay.offline").unwrap();
    assert_eq!(offline.cancellation, Cancellation::Abort);
    assert!(
        offline
            .runtime_handle_fields
            .iter()
            .any(|(path, _)| *path == ["model"])
    );
    assert!(
        offline
            .runtime_handle_fields
            .iter()
            .any(|(path, _)| *path == ["abort"])
    );
    assert!(offline.side_effects);
    for name in [
        "replay.create",
        "replay.capabilities",
        "replay.session",
        "replay.offlineModel",
        "replay.offline",
        "replay.inspect",
        "replay.dryRun",
        "replay.live",
    ] {
        assert_eq!(dispatch::descriptor(name).unwrap().scope, Scope::Current);
    }
}

#[tokio::test]
async fn creation_inspection_and_planning_recompute_replayability_and_map_error_codes() {
    let h = Harness::new();
    let mut rec_a = fixture(Some(RecordedModelRef {
        namespace: "work".into(),
        key: "primary".into(),
        method: "languageModel".into(),
        model_id: "gpt-4o".into(),
    }));
    // Tamper stored replayability to verify inspect/dryRun always recompute it.
    rec_a.replayability = Replayability {
        mock: false,
        live: false,
        reasons: vec!["stale".into()],
    };
    let mut rec_b = decision_fixture(None);
    rec_b.outcome.status = OutcomeStatus::Error;
    rec_b.outcome.error = Some(RecordedOutcomeError {
        name: "AI_APICallError".into(),
    });
    rec_b.outcome.error_detail = Captured::Forbidden {
        reason: ForbiddenReason::UnverifiedText,
    };
    rec_b.outcome.decision_result = Captured::NotApplicable;

    let id = h.create(&[rec_a, rec_b]).await;
    let Entry::ReplaySession(set) = HandleRegistry::global()
        .get(h.0, id, &[aimux_ops::HandleKind::ReplaySession])
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(set.recordings().len(), 2);

    let inspect = h.call(id, "replay.inspect", json!({})).await.unwrap();
    assert_eq!(inspect["recordings"][0]["callId"], "replay-test");
    assert_eq!(inspect["recordings"][0]["exchangeCount"], 1);
    assert_eq!(inspect["recordings"][0]["capturePolicy"], "payload");
    assert_eq!(inspect["recordings"][0]["replayability"]["mock"], true);
    assert_eq!(inspect["recordings"][0]["replayability"]["live"], true);
    assert!(inspect["recordings"][0].get("errorCode").is_none());
    assert_eq!(inspect["recordings"][1]["operation"], "decision");
    assert_eq!(inspect["recordings"][1]["errorCode"], 11);

    let plan = h.call(id, "replay.dryRun", json!({})).await.unwrap();
    assert_eq!(plan["calls"].as_array().unwrap().len(), 2);
    assert_eq!(plan["calls"][0]["liveSupported"], true);
    assert_eq!(plan["calls"][0]["requiresTarget"], false);
    assert_eq!(plan["calls"][1]["liveSupported"], true);
    assert_eq!(plan["calls"][1]["requiresTarget"], true);
}

#[tokio::test]
async fn replay_capabilities_reports_http_transport_support_and_offline_providers() {
    let h = Harness::new();
    let id = h.create(&[fixture(None)]).await;
    let caps = h.call(id, "replay.capabilities", json!({})).await.unwrap();
    assert_eq!(caps["http"]["matchers"], json!(["exact", "sequential"]));
    assert_eq!(caps["http"]["selection"], json!(["score", "prefix"]));
    assert_eq!(caps["http"]["pacing"], json!(["immediate"]));
    let providers: Vec<&str> = caps["http"]["offlineProviders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(providers.contains(&"openai"));
    assert!(providers.contains(&"anthropic"));
    assert!(providers.contains(&"jev"));
    assert!(!providers.contains(&"amazon_bedrock"));
    assert!(!providers.contains(&"cloudflare"));
    assert_eq!(caps["webSocket"], false);
    assert_eq!(caps["download"], false);
    assert_eq!(caps["polling"], false);
}

#[tokio::test]
async fn offline_replay_executes_jev_live_fixture_and_enforces_composite_and_unavailable_guards() {
    let h = Harness::new();
    let jsonl = include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl");
    let set_res = h
        .call(
            HandleId(0),
            "replay.create",
            json!({"recordingsJsonl": jsonl}),
        )
        .await
        .unwrap();
    let set_id: HandleId = serde_json::from_value(set_res["handle"].clone()).unwrap();
    let inspect = h.call(set_id, "replay.inspect", json!({})).await.unwrap();
    let first_call_id = inspect["recordings"][0]["callId"].as_str().unwrap();

    // Default single-model Exact offline replay through replay.session + replay.offline.
    let run_res = h
        .call(set_id, "replay.session", json!({"callId": first_call_id}))
        .await
        .unwrap();
    let run_id: HandleId = serde_json::from_value(run_res["handle"].clone()).unwrap();
    let offline = h.call(run_id, "replay.offline", json!({})).await.unwrap();
    assert_eq!(offline["consumed"], 1);
    assert_eq!(offline["total"], 1);
    assert_eq!(
        offline["result"]["answers"]["department"]["choice"],
        "billing"
    );

    // Explicit offlineModel works too.
    let run_res2 = h
        .call(
            set_id,
            "replay.session",
            json!({"callId": first_call_id, "matcher": "exact"}),
        )
        .await
        .unwrap();
    let run_id2: HandleId = serde_json::from_value(run_res2["handle"].clone()).unwrap();
    let model_res = h
        .call(run_id2, "replay.offlineModel", json!({"seq": 0}))
        .await
        .unwrap();
    assert_eq!(model_res["kind"], "Decision");
    let offline2 = h
        .call(
            run_id2,
            "replay.offline",
            json!({"model": model_res["handle"]}),
        )
        .await
        .unwrap();
    assert_eq!(offline2["consumed"], 1);
    assert_eq!(offline2["total"], 1);

    // OfflineConstructionUnavailable (code 109) for excluded providers.
    let run_res3 = h
        .call(set_id, "replay.session", json!({"callId": first_call_id}))
        .await
        .unwrap();
    let run_id3: HandleId = serde_json::from_value(run_res3["handle"].clone()).unwrap();
    for unavailable in ["amazon_bedrock", "cloudflare"] {
        let err = h
            .call(
                run_id3,
                "replay.offlineModel",
                json!({"provider": unavailable}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), 109, "{unavailable}");
        assert_eq!(
            err.envelope().error["name"],
            "OfflineConstructionUnavailable"
        );
        assert_eq!(err.envelope().error["provider"], unavailable);
    }

    // Composite recording (modelCalls with parent) rejects default replay.offline.
    let mut composite = fixture(None);
    composite.model_calls.push(ModelCallRecord {
        seq: 1,
        attempt: 1,
        parent: Some(ModelCallRef { seq: 0, attempt: 1 }),
        step_label: Some("worker".into()),
        model: RecordedModel {
            provider: "openai.chat".into(),
            model_id: "gpt-4o".into(),
        },
    });
    let comp_set = h.create(&[composite]).await;
    let comp_run_res = h
        .call(comp_set, "replay.session", json!({"callId": "replay-test"}))
        .await
        .unwrap();
    let comp_run: HandleId = serde_json::from_value(comp_run_res["handle"].clone()).unwrap();
    let err = h
        .call(comp_run, "replay.offline", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), 108);
    assert_eq!(err.envelope().error["name"], "ReplayNotPossible");
    assert_eq!(
        err.envelope().error["reasons"],
        json!(["composite-needs-model"])
    );
}

#[tokio::test]
async fn invalid_jsonl_empty_duplicate_and_non_schema3_are_rejected_with_recording_codes() {
    let h = Harness::new();
    let raw = serde_json::to_value(fixture(None)).unwrap();

    for old_schema in [1_u32, 2, 4] {
        let mut wrong = raw.clone();
        wrong["schema"] = json!(old_schema);
        let error = h
            .call(
                HandleId(0),
                "replay.create",
                json!({"recordingsJsonl": wrong.to_string()}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), 106, "schema {old_schema}");
        assert_eq!(error.envelope().error["name"], "UnsupportedRecordingSchema");
        assert_eq!(error.envelope().error["found"], old_schema);
    }

    for jsonl in [
        String::new(),
        "\n  \n".into(),
        "{broken".into(),
        format!("{raw}\n{raw}"),
    ] {
        let error = h
            .call(
                HandleId(0),
                "replay.create",
                json!({"recordingsJsonl": jsonl}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), 107, "expected InvalidFixture for {jsonl}");
        assert_eq!(error.envelope().error["name"], "InvalidFixture");
    }
}

#[tokio::test]
async fn controls_are_strict_including_nested_target_fields_and_wire_ids() {
    let h = Harness::new();
    let id = h.create(&[fixture(None)]).await;
    for op in ["replay.inspect", "replay.dryRun", "replay.capabilities"] {
        assert_eq!(
            h.call(id, op, json!({"unknown": true}))
                .await
                .unwrap_err()
                .code(),
            301
        );
    }
    assert_eq!(
        h.call(
            HandleId(0),
            "replay.create",
            json!({"recordingsJsonl": "", "settings": {}})
        )
        .await
        .unwrap_err()
        .code(),
        301
    );
    let model = h.insert(Entry::Language(Arc::new(StubLanguageModel)));
    for bad in [
        json!({"callId": "replay-test"}),
        json!({"call_id": "replay-test", "target": {"kind": "model", "handle": model}}),
        json!({"callId": "replay-test", "target": {"kind": "model", "handle": model, "apiKey": "legacy"}}),
        json!({"callId": "replay-test", "target": {"kind": "unknown", "handle": model}}),
        json!({"callId": "replay-test", "target": {"kind": "model", "handle": model.0}}),
        json!({"callId": "replay-test", "target": {"kind": "model", "handle": "+1"}}),
        json!({"callId": "replay-test", "target": {"kind": "model", "handle": "18446744073709551616"}}),
        json!({"callId": "replay-test", "target": {"kind": "model", "handle": model}, "unknown": true}),
    ] {
        assert_eq!(
            h.call(id, "replay.live", bad).await.unwrap_err().code(),
            301
        );
    }
}

#[tokio::test]
async fn language_live_matches_the_existing_core_result_twice() {
    let h = Harness::new();
    let rec = fixture(None);
    let id = h.create(std::slice::from_ref(&rec)).await;
    let model = Arc::new(StubLanguageModel);
    let model_id = h.insert(Entry::Language(model.clone()));
    let expected = stable(
        serde_json::to_value(
            aimux_devtools::replay::replay_with_model(&rec, model.as_ref(), None)
                .await
                .unwrap(),
        )
        .unwrap(),
    );
    for _ in 0..2 {
        let actual = h
            .call(id, "replay.live", target("model", model_id, "replay-test"))
            .await
            .unwrap();
        assert_eq!(stable(actual.clone()), expected);
        let decoded: aimux_core::generate::GenerateTextResult =
            serde_json::from_value(actual).unwrap();
        assert_eq!(decoded.text(), "Hello! How can I assist you today?");
    }
}

#[tokio::test]
async fn registry_live_resolves_model_ref_with_namespace_and_rejects_missing_or_mismatched_ref() {
    let h = Harness::new();
    let provider_handle = h.insert(Entry::Provider(Arc::new(custom_provider(
        CustomProviderOptions {
            language_models: [(
                "gpt-4o".into(),
                Arc::new(StubLanguageModel) as Arc<dyn LanguageModel>,
            )]
            .into(),
            decision_models: [(
                "jev-model".into(),
                Arc::new(StubDecisionModel) as Arc<dyn DecisionModel>,
            )]
            .into(),
            ..Default::default()
        },
    ))));
    let reg_result = h
        .call(
            HandleId(0),
            "registry.create",
            json!({
                "namespace": "work",
                "entries": [{"key": "alias:with:colon", "provider": provider_handle.0.to_string()}]
            }),
        )
        .await
        .unwrap();
    let registry: HandleId = serde_json::from_value(reg_result["handle"].clone()).unwrap();

    // 1. Valid language modelRef resolves via aliased key and matching namespace.
    let rec = fixture(Some(RecordedModelRef {
        namespace: "work".into(),
        key: "alias:with:colon".into(),
        method: "languageModel".into(),
        model_id: "gpt-4o".into(),
    }));
    let id = h.create(&[rec]).await;
    let actual = h
        .call(
            id,
            "replay.live",
            target("registry", registry, "replay-test"),
        )
        .await
        .unwrap();
    let decoded: aimux_core::generate::GenerateTextResult = serde_json::from_value(actual).unwrap();
    assert_eq!(decoded.text(), "Hello! How can I assist you today?");

    // 2. Valid decision modelRef resolves via decision method.
    let dec = decision_fixture(Some(RecordedModelRef {
        namespace: "work".into(),
        key: "alias:with:colon".into(),
        method: "decision".into(),
        model_id: "jev-model".into(),
    }));
    let dec_id = h.create(&[dec]).await;
    let dec_actual = h
        .call(
            dec_id,
            "replay.live",
            target("registry", registry, "decision-test"),
        )
        .await
        .unwrap();
    assert_eq!(dec_actual["answers"]["approve"]["probability"], 0.75);

    // 3. Missing modelRef, wrong namespace, and unknown method all return InvalidParams (301).
    for bad_ref in [
        None,
        Some(RecordedModelRef {
            namespace: "other".into(),
            key: "alias:with:colon".into(),
            method: "languageModel".into(),
            model_id: "gpt-4o".into(),
        }),
        Some(RecordedModelRef {
            namespace: "work".into(),
            key: "alias:with:colon".into(),
            method: "notAMethod".into(),
            model_id: "gpt-4o".into(),
        }),
        Some(RecordedModelRef {
            namespace: "work".into(),
            key: "alias:with:colon".into(),
            method: "decision".into(),
            model_id: "jev-model".into(),
        }),
    ] {
        let bad_id = h.create(&[fixture(bad_ref)]).await;
        assert_eq!(
            h.call(
                bad_id,
                "replay.live",
                target("registry", registry, "replay-test"),
            )
            .await
            .unwrap_err()
            .code(),
            301
        );
    }
}

#[tokio::test]
async fn metadata_policy_recording_returns_replay_not_possible_on_live() {
    let h = Harness::new();
    let mut rec = fixture(None);
    rec.capture_policy = CapturePolicy::Metadata;
    rec.input = Captured::Forbidden {
        reason: ForbiddenReason::CapturePolicy,
    };
    rec.exchanges[0].request.body = Captured::Forbidden {
        reason: ForbiddenReason::CapturePolicy,
    };
    rec.exchanges[0].chunks = Captured::Forbidden {
        reason: ForbiddenReason::CapturePolicy,
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);
    let id = h.create(&[rec]).await;
    let model = h.insert(Entry::Language(Arc::new(StubLanguageModel)));
    let error = h
        .call(id, "replay.live", target("model", model, "replay-test"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), 108);
    assert_eq!(error.envelope().error["name"], "ReplayNotPossible");
}

#[tokio::test]
async fn foreign_primary_and_secondary_handles_match_unknown_without_disclosure() {
    let h = Harness::new();
    let foreign = Harness::new();
    let id = h.create(&[fixture(None)]).await;
    let foreign_id = foreign.create(&[fixture(None)]).await;
    let unknown = HandleId(u64::MAX);
    for op in ["replay.inspect", "replay.capabilities", "replay.dryRun"] {
        let a = h.call(foreign_id, op, json!({})).await.unwrap_err();
        let b = h.call(unknown, op, json!({})).await.unwrap_err();
        assert_eq!(
            serde_json::to_value(a.envelope()).unwrap(),
            serde_json::to_value(b.envelope()).unwrap()
        );
    }
    let model = foreign.insert(Entry::Language(Arc::new(StubLanguageModel)));
    let a = h
        .call(id, "replay.live", target("model", model, "replay-test"))
        .await
        .unwrap_err();
    let b = h
        .call(id, "replay.live", target("model", unknown, "replay-test"))
        .await
        .unwrap_err();
    assert_eq!(a.code(), 203);
    assert_eq!(
        serde_json::to_value(a.envelope()).unwrap(),
        serde_json::to_value(b.envelope()).unwrap()
    );
}

#[tokio::test]
async fn unknown_call_and_target_kind_mismatches_do_not_replay() {
    let h = Harness::new();
    let id = h.create(&[fixture(None)]).await;
    let model = h.insert(Entry::Language(Arc::new(StubLanguageModel)));
    assert_eq!(
        h.call(id, "replay.live", target("model", model, "missing"))
            .await
            .unwrap_err()
            .code(),
        110
    );
    assert_eq!(
        h.call(id, "replay.live", target("registry", model, "replay-test"))
            .await
            .unwrap_err()
            .code(),
        203
    );
    assert_eq!(
        h.call(id, "replay.live", target("model", id, "replay-test"))
            .await
            .unwrap_err()
            .code(),
        203
    );
}

#[tokio::test]
async fn live_accepts_context_and_owner_checked_wire_abort_signals() {
    let h = Harness::new();
    let foreign = Harness::new();
    let id = h.create(&[fixture(None)]).await;
    let model = h.insert(Entry::Language(Arc::new(StubLanguageModel)));
    let signal = aimux_provider::AbortSignal::new();
    signal.abort();
    let mut ctx = h.ctx();
    ctx.abort = Some(signal.clone());
    assert_eq!(
        dispatch::call(
            ctx,
            id,
            "replay.live",
            target("model", model, "replay-test")
        )
        .await
        .unwrap_err()
        .code(),
        13
    );
    let abort = h.insert(Entry::Abort(Arc::new(signal.clone())));
    let mut params = target("model", model, "replay-test");
    params["abort"] = json!(abort);
    assert_eq!(
        h.call(id, "replay.live", params.clone())
            .await
            .unwrap_err()
            .code(),
        13
    );
    params["abort"] = json!(foreign.insert(Entry::Abort(Arc::new(signal))));
    let foreign_error = h.call(id, "replay.live", params.clone()).await.unwrap_err();
    params["abort"] = json!(HandleId(u64::MAX));
    let unknown_error = h.call(id, "replay.live", params).await.unwrap_err();
    assert_eq!(foreign_error.code(), 203);
    assert_eq!(
        serde_json::to_value(foreign_error.envelope()).unwrap(),
        serde_json::to_value(unknown_error.envelope()).unwrap()
    );
}
