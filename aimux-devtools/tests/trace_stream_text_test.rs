//! A `stream_text` call that completes through a `TraceMiddleware` is traced as
//! completed, and its trace takes part in the LCP audit.

use std::sync::Arc;

use aimux_core::generate::{GenerateTextOptions, IncludeOptions, stream_text};
use aimux_core::middleware::wrap_language_model;
use aimux_devtools::trace::{RingTraceStore, TraceMiddleware, TraceOptions, TraceRecord};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::shared::RequestInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified, InputTokenUsage, Usage};
use async_trait::async_trait;
use serde_json::json;

/// Streams one delta and `Finish` for a request body of over two 4 KiB blocks.
struct Streaming;

#[async_trait]
impl LanguageModel for Streaming {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "mock-1"
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unreachable!("stream-only mock")
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let usage = Usage {
            input_tokens: InputTokenUsage {
                total: Some(2100),
                ..InputTokenUsage::default()
            },
            ..Usage::default()
        };
        let parts: Vec<Result<StreamPart, AiMuxError>> = vec![
            Ok(StreamPart::StreamStart { warnings: vec![] }),
            Ok(StreamPart::TextStart {
                id: "t".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::TextDelta {
                id: "t".into(),
                delta: "ok".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::TextEnd {
                id: "t".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::Finish {
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage,
                provider_metadata: None,
            }),
        ];
        Ok(StreamResult {
            stream: Box::pin(futures::stream::iter(parts)),
            request: Some(RequestInfo {
                body: Some(
                    json!({ "messages": [{ "role": "user", "content": "x".repeat(8400) }] }),
                ),
            }),
            response: None,
        })
    }
}

fn records(store: &RingTraceStore) -> Vec<TraceRecord> {
    let mut buf = Vec::new();
    store.export_jsonl(&mut buf).expect("export");
    String::from_utf8(buf)
        .expect("utf-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("one TraceRecord per line"))
        .collect()
}

/// `stream_text`'s pump stops at the terminal part and drops the provider
/// stream without polling it to its end, so the trace must be written when
/// `Finish` passes: waiting for end of stream left every completed call to
/// `Drop`, which traced it as "stream dropped before completion" and skipped
/// its LCP lookup.
#[tokio::test]
async fn a_completed_stream_text_call_is_traced_as_completed() {
    let store = Arc::new(RingTraceStore::new());
    let mw = Arc::new(TraceMiddleware::new(TraceOptions::new(store.clone())));
    let traced = wrap_language_model(Arc::new(Streaming), &[mw], None, None);
    for include in [
        None,
        Some(IncludeOptions {
            request_body: Some(true),
            response_body: None,
        }),
    ] {
        let result = stream_text(
            traced.as_ref(),
            "hi",
            GenerateTextOptions {
                include,
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap();
        let result = result.consume().await.unwrap();
        assert_eq!(
            result.final_step().request.body.is_some(),
            include.is_some()
        );
    }
    for _ in 0..100 {
        if store.len() == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }

    let recs = records(&store);
    assert_eq!(
        recs.len(),
        2,
        "both traces must be present after the provider streams are released"
    );
    assert_eq!(recs[0].fingerprint.body_hash, recs[1].fingerprint.body_hash);
    assert!(recs[0].fingerprint.len_bytes > 8400);
    for rec in &recs {
        assert_eq!(rec.error, None, "{rec:?}");
    }
    assert!(
        recs[1].lcp_token_upper.is_some(),
        "the second call repeats the first body, so the LCP audit finds it"
    );
}
