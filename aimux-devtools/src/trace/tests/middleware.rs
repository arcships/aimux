//! Contract and E2E tests for `TraceMiddleware` (RFC-0051 C5b M3).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use serde_json::json;

use crate::devtools::Devtools;
use crate::recording::RingRecorder;
use crate::session::SessionStore;
use crate::trace::stream_guard::{BoundedSessionTracker, MAX_TRACKED_SESSIONS};
use crate::trace::{
    CacheAuditor, DefaultSession, JudgmentInput, ProviderFamily, RingTraceStore, TraceAuditMode,
    TraceMiddleware, TraceOptions, TraceRecord, TraceSink, Verdict, VerdictConfidence, VerdictKind,
};
use aimux_core::generate_text::{GenerateTextOptions, generate_text, stream_text};
use aimux_core::middleware::wrap_language_model;
use aimux_core::registry::wrap_provider;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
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

struct FakeModel {
    provider: String,
    model_id: String,
    body: serde_json::Value,
    usage: Usage,
    headers: Option<HashMap<String, String>>,
    request_id: Option<String>,
    fail_generate: bool,
    stream_delay_ms: u64,
    stream_error_part: bool,
    stream_hang_after_first: bool,
}

impl FakeModel {
    fn new(provider: &str, model_id: &str, body: serde_json::Value) -> Self {
        Self {
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
            body,
            usage: usage_totals(2000, 10),
            headers: None,
            request_id: Some("req-1".to_owned()),
            fail_generate: false,
            stream_delay_ms: 0,
            stream_error_part: false,
            stream_hang_after_first: false,
        }
    }
}

#[async_trait]
impl LanguageModel for FakeModel {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        if self.fail_generate {
            return Err(AiMuxError::other("generate failed"));
        }
        Ok(GenerateResult {
            content: vec![GenerateContent::Text {
                text: "ok".to_owned(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("stop".to_owned()),
            },
            usage: self.usage.clone(),
            provider_metadata: None,
            request: Some(RequestInfo {
                body: Some(self.body.clone()),
            }),
            response: Some(ResponseInfo {
                id: self.request_id.clone(),
                timestamp: None,
                model_id: Some(self.model_id.clone()),
                headers: self.headers.clone(),
                body: None,
            }),
            warnings: Vec::new(),
            structured_output_text: None,
        })
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let delay = self.stream_delay_ms;
        let usage = self.usage.clone();
        let error_part = self.stream_error_part;
        let hang = self.stream_hang_after_first;
        let stream: std::pin::Pin<
            Box<dyn futures::Stream<Item = Result<StreamPart, AiMuxError>> + Send>,
        > = if hang {
            let first = stream::iter(vec![Ok(StreamPart::TextDelta {
                id: "t1".to_owned(),
                delta: "first".to_owned(),
                provider_metadata: None,
            })]);
            Box::pin(first.chain(stream::pending()))
        } else if error_part {
            Box::pin(stream::iter(vec![
                Ok(StreamPart::Error {
                    error: AiMuxError::other("stream provider err"),
                }),
                Ok(StreamPart::Finish {
                    finish_reason: FinishReason {
                        unified: FinishReasonUnified::Error,
                        raw: None,
                    },
                    usage,
                    provider_metadata: None,
                }),
            ]))
        } else {
            Box::pin(async_stream::stream! {
                yield Ok(StreamPart::StreamStart { warnings: Vec::new() });
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                yield Ok(StreamPart::TextStart {
                    id: "t1".to_owned(),
                    provider_metadata: None,
                });
                yield Ok(StreamPart::TextDelta {
                    id: "t1".to_owned(),
                    delta: "chunk".to_owned(),
                    provider_metadata: None,
                });
                yield Ok(StreamPart::TextEnd {
                    id: "t1".to_owned(),
                    provider_metadata: None,
                });
                yield Ok(StreamPart::Finish {
                    finish_reason: FinishReason {
                        unified: FinishReasonUnified::Stop,
                        raw: None,
                    },
                    usage,
                    provider_metadata: None,
                });
            })
        };

        Ok(StreamResult {
            stream,
            request: Some(RequestInfo {
                body: Some(self.body.clone()),
            }),
            response: Some(StreamResponseInfo {
                headers: self.headers.clone(),
                body: None,
            }),
        })
    }
}

struct TwoModelProvider {
    body: serde_json::Value,
}

impl Provider for TwoModelProvider {
    fn language_model(&self, model_id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        let mut model = FakeModel::new("openai.chat", model_id, self.body.clone());
        model.usage = Usage {
            input_tokens: InputTokenUsage {
                total: Some(5000),
                no_cache: Some(5000),
                cache_read: Some(0),
                cache_write: None,
            },
            output_tokens: OutputTokenUsage {
                total: Some(10),
                text: Some(10),
                reasoning: None,
            },
            raw: None,
        };
        Ok(Arc::new(model))
    }

    fn embedding_model(&self, _id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Err(AiMuxError::other("embedding unsupported"))
    }

    fn image_model(&self, _id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Err(AiMuxError::other("image unsupported"))
    }
}

#[tokio::test]
async fn wrap_language_model_traces_generate_stream_ttft_early_drop_and_modes() {
    let body = json!({"messages": [{"role": "user", "content": "x".repeat(6000)}]});
    for mode in [
        TraceAuditMode::Off,
        TraceAuditMode::Shared,
        TraceAuditMode::Strict,
    ] {
        let store = Arc::new(RingTraceStore::new());
        let mw = Arc::new(TraceMiddleware::new(TraceOptions {
            store: store.clone(),
            scope_name: None,
            audit_mode: mode,
            default_session: None,
            audit_family: None,
        }));
        let mut inner = FakeModel::new("openai.chat", "gpt-5.6", body.clone());
        inner.stream_delay_ms = 15;
        let model = wrap_language_model(Arc::new(inner), &[mw], None, None);

        generate_text(model.as_ref(), "hello", GenerateTextOptions::default())
            .await
            .unwrap();
        let mut s = stream_text(model.as_ref(), "hello", GenerateTextOptions::default())
            .await
            .unwrap();
        while s.stream.next().await.is_some() {}

        let recs = exported_traces(&store);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].request_id.as_deref(), Some("req-1"));
        assert!(recs[0].ttft_ms.is_none());
        assert!(recs[1].ttft_ms.is_some_and(|ms| ms >= 10));
        assert!(recs[1].lcp_token_upper.is_some());
        if mode == TraceAuditMode::Off {
            assert!(recs[0].verdict.is_none());
            assert!(recs[1].verdict.is_none());
        } else {
            assert!(recs[0].verdict.is_some());
            assert!(recs[1].verdict.is_some());
        }
    }

    // Early drop records non-success marker once stream pump releases TraceRecordingStream.
    let store = Arc::new(RingTraceStore::new());
    let mw = Arc::new(TraceMiddleware::new(TraceOptions::new(store.clone())));
    let mut inner = FakeModel::new("openai.chat", "gpt-5.6", body.clone());
    inner.stream_hang_after_first = true;
    let model = wrap_language_model(Arc::new(inner), &[mw], None, None);
    let mut res = stream_text(model.as_ref(), "hello", GenerateTextOptions::default())
        .await
        .unwrap();
    let _ = res.stream.next().await;
    drop(res);
    tokio::time::timeout(Duration::from_secs(2), async {
        while store.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("TraceRecordingStream drop must record trace after pump aborts");
    let recs = exported_traces(&store);
    assert_eq!(recs.len(), 1);
    assert_eq!(
        recs[0].error.as_deref(),
        Some("stream dropped before completion")
    );

    // Stream error part preserves error string in TraceRecord.
    let store_err = Arc::new(RingTraceStore::new());
    let mw_err = Arc::new(TraceMiddleware::new(TraceOptions::new(store_err.clone())));
    let mut inner_err = FakeModel::new("openai.chat", "gpt-5.6", body);
    inner_err.stream_error_part = true;
    let model_err = wrap_language_model(Arc::new(inner_err), &[mw_err], None, None);
    let mut res_err = stream_text(model_err.as_ref(), "hello", GenerateTextOptions::default())
        .await
        .unwrap();
    while res_err.stream.next().await.is_some() {}
    let recs_err = exported_traces(&store_err);
    assert_eq!(recs_err.len(), 1);
    assert!(
        recs_err[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("stream provider err")
    );
}

#[tokio::test]
async fn scope_name_and_default_session_salt_isolate_scopes() {
    let body = json!({"messages": [{"role": "user", "content": "same".repeat(400)}]});
    let store = Arc::new(RingTraceStore::new());

    let mw_a = Arc::new(TraceMiddleware::new(TraceOptions {
        store: store.clone(),
        scope_name: Some("openai.chat @ http://a/v1".to_owned()),
        audit_mode: TraceAuditMode::Off,
        default_session: Some(DefaultSession {
            session_id: "default-a".to_owned(),
            key: [1u8; 32],
        }),
        audit_family: None,
    }));
    let mw_b = Arc::new(TraceMiddleware::new(TraceOptions {
        store: store.clone(),
        scope_name: Some("openai.chat @ http://b/v1".to_owned()),
        audit_mode: TraceAuditMode::Off,
        default_session: Some(DefaultSession {
            session_id: "default-b".to_owned(),
            key: [2u8; 32],
        }),
        audit_family: None,
    }));

    let model_a = wrap_language_model(
        Arc::new(FakeModel::new("openai.chat", "m", body.clone())),
        &[mw_a],
        None,
        None,
    );
    let model_b = wrap_language_model(
        Arc::new(FakeModel::new("openai.chat", "m", body)),
        &[mw_b],
        None,
        None,
    );

    generate_text(model_a.as_ref(), "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let explicit = GenerateTextOptions {
        session_id: Some("explicit-b".to_owned()),
        ..Default::default()
    };
    generate_text(model_b.as_ref(), "hi", explicit.clone())
        .await
        .unwrap();
    generate_text(model_b.as_ref(), "hi", explicit)
        .await
        .unwrap();

    let recs = exported_traces(&store);
    assert_eq!(recs.len(), 3);
    assert_eq!(recs[0].provider, "openai.chat");
    assert_eq!(recs[0].session_id.as_deref(), Some("default-a"));
    assert_eq!(recs[1].session_id.as_deref(), Some("explicit-b"));
    assert!(
        recs[1].lcp_token_upper.is_none(),
        "isolated scope B must not match LCP history from scope A"
    );
    assert!(
        recs[2].lcp_token_upper.is_some(),
        "second call in scope B must match scope B's own prior fingerprint"
    );
}

#[tokio::test]
async fn audit_family_override_selects_explicit_matrix_spec() {
    // DeepSeek checks hit + miss == prompt_tokens (R-1.3). With provider="custom.proxy"
    // and audit_family=Some(DeepSeek), a mismatched hit+miss must trigger R-1.3.
    let body = json!({"messages": [{"role": "user", "content": "x".repeat(400)}]});
    let store = Arc::new(RingTraceStore::new());
    let mw = Arc::new(TraceMiddleware::new(TraceOptions {
        store: store.clone(),
        scope_name: None,
        audit_mode: TraceAuditMode::Strict,
        default_session: None,
        audit_family: Some(ProviderFamily::DeepSeek),
    }));
    let mut inner = FakeModel::new("custom.proxy", "custom-model", body);
    let mut raw = serde_json::Map::new();
    raw.insert("prompt_cache_hit_tokens".to_owned(), json!(64));
    raw.insert("prompt_cache_miss_tokens".to_owned(), json!(64));
    inner.usage = Usage {
        input_tokens: InputTokenUsage {
            total: Some(500),
            no_cache: Some(436),
            cache_read: Some(64),
            cache_write: None,
        },
        output_tokens: OutputTokenUsage {
            total: Some(10),
            text: Some(10),
            reasoning: None,
        },
        raw: Some(raw),
    };
    let model = wrap_language_model(Arc::new(inner), &[mw], None, None);
    generate_text(model.as_ref(), "hi", GenerateTextOptions::default())
        .await
        .unwrap();

    let recs = exported_traces(&store);
    assert_eq!(recs.len(), 1);
    let verdict = recs[0].verdict.as_ref().expect("strict verdict");
    assert!(
        verdict.violated.iter().any(|r| r == "R-1.3"),
        "expected DeepSeek R-1.3 violation via audit_family override, got {:?}",
        verdict.violated
    );
}

#[tokio::test]
async fn devtools_trace_middleware_records_inferred_session_for_generate_and_stream() {
    let ring = Arc::new(RingRecorder::new());
    let sess = Arc::new(SessionStore::new());
    let trace_store = Arc::new(RingTraceStore::new());
    let devtools = Devtools::builder()
        .recorder(ring.clone())
        .session_store(sess, true)
        .build();

    let mw = devtools.trace_middleware(TraceOptions::new(trace_store.clone()));
    let body = json!({"messages": [{"role": "user", "content": "turn 1"}]});
    let model = wrap_language_model(
        Arc::new(FakeModel::new("openai.chat", "gpt-5.6", body)),
        &[mw],
        None,
        None,
    );

    devtools
        .scope(generate_text(
            model.as_ref(),
            "turn 1",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();

    let mut streamed = devtools
        .scope(stream_text(
            model.as_ref(),
            "turn 1",
            GenerateTextOptions::default(),
        ))
        .await
        .unwrap();
    while streamed.stream.next().await.is_some() {}

    let traces = exported_traces(&trace_store);
    assert_eq!(traces.len(), 2);
    let sid0 = traces[0]
        .session_id
        .as_deref()
        .expect("inferred session on generate");
    assert!(sid0.starts_with("auto-"), "got {sid0}");
    assert_eq!(
        traces[1].session_id.as_deref(),
        Some(sid0),
        "stream_text must capture inferred session_id synchronously at wrap_stream entry"
    );
    assert!(devtools.active_sessions().is_empty());
}

#[tokio::test]
async fn shared_trace_middleware_via_wrap_provider_isolates_session_tracker_per_model() {
    struct CaptureRoundsAuditor {
        rounds: Arc<std::sync::Mutex<Vec<u32>>>,
    }

    impl CacheAuditor for CaptureRoundsAuditor {
        fn judge(&self, input: &JudgmentInput) -> Verdict {
            if let Some(stats) = input.session_stats {
                self.rounds.lock().unwrap().push(stats.same_session_rounds);
            }
            Verdict {
                kind: VerdictKind::Trusted,
                confidence: VerdictConfidence::High,
                violated: Vec::new(),
                expected_max: 0,
                claimed: 0,
                lcp_bytes: 0,
                notes: Vec::new(),
            }
        }
    }

    let rounds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let store: Arc<dyn TraceSink> = Arc::new(RingTraceStore::new());
    let mw: Arc<dyn LanguageModelMiddleware> = Arc::new(
        TraceMiddleware::new(TraceOptions::new(store)).with_auditor(Arc::new(
            CaptureRoundsAuditor {
                rounds: rounds.clone(),
            },
        )),
    );
    let body = json!({"messages": [{"role": "user", "content": "x".repeat(8000)}]});
    let wrapped = wrap_provider(Arc::new(TwoModelProvider { body }), &[mw], &[]);

    let model_a = wrapped.language_model("model-a").unwrap();
    let model_b = wrapped.language_model("model-b").unwrap();

    let opts = GenerateTextOptions {
        session_id: Some("shared-sid".to_owned()),
        ..Default::default()
    };

    generate_text(model_a.as_ref(), "a1", opts.clone())
        .await
        .unwrap();
    generate_text(model_a.as_ref(), "a2", opts.clone())
        .await
        .unwrap();
    generate_text(model_b.as_ref(), "b1", opts).await.unwrap();

    let seen = rounds.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![1, 2, 1],
        "model-b must start at round 1 instead of inheriting model-a's session_tracker state"
    );
}

#[test]
fn bounded_session_tracker_evicts_oldest_at_257_entries() {
    let mut tracker = BoundedSessionTracker::default();
    for i in 0..MAX_TRACKED_SESSIONS {
        let sid = format!("session-{i}");
        let stats = tracker.update(1, &sid, 0, 1_000);
        assert_eq!(stats.same_session_rounds, 1);
        assert!(!stats.prefix_stable);
    }
    assert_eq!(tracker.len(), MAX_TRACKED_SESSIONS);
    assert_eq!(tracker.evicted_sessions(), 0);

    let stats_256 = tracker.update(1, "session-256", 0, 1_000);
    assert_eq!(stats_256.same_session_rounds, 1);
    assert_eq!(tracker.len(), MAX_TRACKED_SESSIONS);
    assert_eq!(tracker.evicted_sessions(), 1);
    assert!(!tracker.contains_key(1, "session-0"));
    assert!(tracker.contains_key(1, "session-1"));

    // Different scope_key with the same session_id is isolated.
    let stats_scope2 = tracker.update(2, "session-1", 960, 1_200);
    assert_eq!(stats_scope2.same_session_rounds, 1);
    assert!(!stats_scope2.prefix_stable);

    assert_eq!(tracker.evicted_sessions(), 2);
}
