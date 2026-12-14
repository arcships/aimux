//! Gate 5: external-consumer migration test for the v0.7.0 -> v0.8.0 Rust host surface (RFC-0051 C5b/C6a).
//!
//! Compiles strictly against `pub` APIs of `aimux`, `aimux_devtools`, `aimux_provider`, and `aimux_provider_utils`.

use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use indexmap::IndexMap;
use serde_json::json;

use aimux_core::decide::{DecideOptions, decide};
use aimux_core::generate_text::{GenerateTextOptions, generate_text, stream_text};
use aimux_core::middleware::wrap_language_model;
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{OutcomeStatus, RecordingOperation, RingRecorder};
use aimux_devtools::session::SessionStore;
use aimux_devtools::trace::{RingTraceStore, TraceAuditMode, TraceOptions, TraceRecord};
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionInput, DecisionModel, DecisionQuestion,
    DecisionQuestionType, DecisionResult,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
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

struct HostModel;

#[async_trait]
impl LanguageModel for HostModel {
    fn provider(&self) -> &str {
        "openai.chat"
    }

    fn model_id(&self) -> &str {
        "gpt-5.6"
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        Ok(GenerateResult {
            content: vec![GenerateContent::Text {
                text: "ok".to_owned(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("stop".to_owned()),
            },
            usage: usage_totals(20, 5),
            provider_metadata: None,
            request: Some(RequestInfo {
                body: Some(json!({"messages": [{"role": "user", "content": "migrate"}]})),
            }),
            response: Some(ResponseInfo::default()),
            warnings: Vec::new(),
            structured_output_text: None,
        })
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        Ok(StreamResult {
            stream: Box::pin(stream::iter(vec![
                Ok(StreamPart::TextStart {
                    id: "t1".to_owned(),
                    provider_metadata: None,
                }),
                Ok(StreamPart::TextDelta {
                    id: "t1".to_owned(),
                    delta: "streamed".to_owned(),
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
                    usage: usage_totals(25, 6),
                    provider_metadata: None,
                }),
            ])),
            request: Some(RequestInfo {
                body: Some(json!({"messages": [{"role": "user", "content": "stream"}]})),
            }),
            response: Some(StreamResponseInfo::default()),
        })
    }
}

struct HostDecisionModel;

#[async_trait]
impl DecisionModel for HostDecisionModel {
    fn provider(&self) -> &str {
        "openai.chat"
    }

    fn model_id(&self) -> &str {
        "gpt-5.6"
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        &[DecisionQuestionType::Boolean]
    }

    async fn do_decide(
        &self,
        _options: &DecisionCallOptions,
    ) -> Result<DecisionResult, AiMuxError> {
        let mut answers = IndexMap::new();
        answers.insert(
            "ready".to_owned(),
            DecisionAnswer::Boolean { probability: 1.0 },
        );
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

#[tokio::test]
async fn v0_7_to_v0_8_host_surface_works_end_to_end() {
    let _ = aimux_devtools::logging::logging_initialized();

    let ring = Arc::new(RingRecorder::new());
    let session_store = Arc::new(SessionStore::new());
    let trace_store = Arc::new(RingTraceStore::new());

    let devtools = Devtools::builder()
        .recorder(ring.clone())
        .session_store(session_store.clone(), true)
        .build();

    let trace_mw = devtools.trace_middleware(TraceOptions {
        store: trace_store.clone(),
        scope_name: Some("host-migration".to_owned()),
        audit_mode: TraceAuditMode::Strict,
        default_session: None,
        audit_family: None,
    });

    let traced_model = wrap_language_model(Arc::new(HostModel), &[trace_mw], None, None);

    let generated = devtools
        .scope(generate_text(
            traced_model.as_ref(),
            "migrate",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    assert_eq!(generated.text(), "ok");

    let mut streamed = devtools
        .scope(stream_text(
            traced_model.as_ref(),
            "stream",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    while streamed.stream.next().await.is_some() {}

    let mut questions = IndexMap::new();
    questions.insert(
        "ready".to_owned(),
        DecisionQuestion::Boolean {
            instructions: Some(DecisionInput::Text("Ready?".to_owned())),
            criteria: None,
        },
    );
    let decision = devtools
        .scope(decide(
            &HostDecisionModel,
            DecideOptions::new("host state", questions),
        ))
        .await
        .unwrap();
    assert!(matches!(
        decision.answers.get("ready"),
        Some(DecisionAnswer::Boolean { probability }) if *probability > 0.5
    ));

    devtools.try_flush().unwrap();

    let recordings = ring.completed();
    assert_eq!(recordings.len(), 3);
    assert_eq!(recordings[0].outcome.status, OutcomeStatus::Success);
    assert_eq!(recordings[1].outcome.status, OutcomeStatus::Success);
    assert_eq!(recordings[2].input.operation, RecordingOperation::Decision);

    let traces = exported_traces(&trace_store);
    assert_eq!(traces.len(), 2);
    assert!(traces[0].verdict.is_some());
    assert!(
        traces[0]
            .session_id
            .as_deref()
            .is_some_and(|sid| sid.starts_with("auto-")),
        "TraceMiddleware attached to Devtools must capture inferred session_id"
    );
    assert_eq!(traces[0].call_id, recordings[0].call_id);
    assert_eq!(traces[1].call_id, recordings[1].call_id);
    assert!(devtools.active_sessions().is_empty());
    assert_eq!(session_store.list_sessions().len(), 2);
}
