use super::super::moa::*;
use crate::composite::{ChildModel, build_aggregator_prompt, extract_text};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::{LanguageModelMessage, TextPart, UserPart};
use aimux_provider::options::CallOptions;
use aimux_provider::options::LanguageModelV4ToolChoice;
use aimux_provider::result::GenerateContent;
use aimux_provider::result::Source;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::shared::ResponseInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::tool::RawToolCall;
use aimux_provider::types::{FinishReason, FinishReasonUnified, InputTokenUsage, OutputTokenUsage};
use aimux_provider::types::{Usage, Warning};
use async_trait::async_trait;
use futures::StreamExt;
use futures::stream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A mock child that returns fixed text with fixed usage. `fail` forces an
/// error. Used as both reference and aggregator.
struct MockChild {
    name: &'static str,
    text: String,
    fail: bool,
    usage: Usage,
    retry_failures: usize,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LanguageModel for MockChild {
    fn provider(&self) -> &str {
        "mock"
    }
    fn model_id(&self) -> &str {
        self.name
    }
    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail {
            return Err(AiMuxError::other(format!("{} failed", self.name)));
        }
        if attempt <= self.retry_failures {
            return Err(retryable_error(self.name));
        }
        Ok(GenerateResult {
            structured_output_text: None,
            content: vec![GenerateContent::Text {
                text: self.text.clone(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: None,
            },
            usage: self.usage.clone(),
            warnings: vec![],
            provider_metadata: None,
            response: Some(ResponseInfo {
                model_id: Some(self.name.into()),
                ..Default::default()
            }),
            request: None,
        })
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail {
            return Err(AiMuxError::other(format!("{} failed", self.name)));
        }
        if attempt <= self.retry_failures {
            return Err(retryable_error(self.name));
        }
        let parts: Vec<Result<StreamPart, AiMuxError>> = vec![
            Ok(StreamPart::StreamStart { warnings: vec![] }),
            Ok(StreamPart::TextDelta {
                id: "t1".into(),
                delta: self.text.clone(),
                provider_metadata: None,
            }),
            Ok(StreamPart::Finish {
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: self.usage.clone(),
                provider_metadata: None,
            }),
        ];
        Ok(StreamResult {
            stream: Box::pin(stream::iter(parts)),
            request: None,
            response: None,
        })
    }
}

fn retryable_error(name: &str) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(aimux_provider::ApiCallError {
        status_code: Some(503),
        response_headers: Some(std::collections::HashMap::from([(
            "retry-after-ms".into(),
            "0".into(),
        )])),
        is_retryable: true,
        ..aimux_provider::ApiCallError::new(
            format!("{name} retryable failure"),
            "https://example.test",
            serde_json::json!({}),
        )
    }))
}

#[cfg(feature = "generate-text")]
fn retry_child(
    name: &'static str,
    text: &str,
    retry_failures: usize,
) -> (ChildModel, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (
        Arc::new(MockChild {
            name,
            text: text.into(),
            fail: false,
            usage: Usage::default(),
            retry_failures,
            calls: calls.clone(),
        }),
        calls,
    )
}

fn mk(name: &'static str, text: &str, fail: bool, total: u64) -> ChildModel {
    Arc::new(MockChild {
        name,
        text: text.into(),
        fail,
        usage: Usage {
            input_tokens: InputTokenUsage {
                total: Some(total),
                ..Default::default()
            },
            output_tokens: OutputTokenUsage {
                total: Some(total),
                ..Default::default()
            },
            raw: None,
        },
        retry_failures: 0,
        calls: Arc::new(AtomicUsize::new(0)),
    })
}

fn opts_with_prompt() -> CallOptions {
    CallOptions {
        prompt: vec![LanguageModelMessage::user_text("What is Rust?")],
        ..Default::default()
    }
}

#[tokio::test]
async fn generate_fans_out_and_aggregates() {
    let refs = vec![
        mk("ref-a", "A says hi", false, 10),
        mk("ref-b", "B says hi", false, 20),
    ];
    let agg = mk("aggregator", "aggregated answer", false, 5);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());

    let r = moa.do_generate(&opts_with_prompt()).await.unwrap();
    // Aggregator text wins as the content.
    assert_eq!(extract_text(&r.content), "aggregated answer");
    // usage = references(10 + 20) + aggregator(5) = 35 on each side.
    assert_eq!(r.usage.input_tokens.total, Some(35));
    assert_eq!(r.usage.output_tokens.total, Some(35));
}

#[tokio::test]
async fn best_effort_drops_failed_reference_and_warns() {
    let refs = vec![mk("ref-a", "A ok", false, 10), mk("ref-b", "B", true, 0)];
    let agg = mk("aggregator", "final", false, 1);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());

    let r = moa.do_generate(&opts_with_prompt()).await.unwrap();
    assert_eq!(extract_text(&r.content), "final");
    // Failed reference still contributed its (zero) usage; only ref-a (10) + agg (1).
    assert_eq!(r.usage.input_tokens.total, Some(11));
    assert!(r.warnings.iter().any(|w| matches!(
        w,
        Warning::Other { message } if message.contains("reference 1 failed")
    )));
}

#[tokio::test]
async fn fail_fast_propagates_first_reference_error() {
    let refs = vec![mk("ref-a", "A", true, 0), mk("ref-b", "B ok", false, 10)];
    let agg = mk("aggregator", "final", false, 1);
    let moa = MoaModel::new(
        refs,
        agg,
        MoaConfig {
            fail_mode: MoaFailMode::FailFast,
            ..Default::default()
        },
    );
    let err = moa.do_generate(&opts_with_prompt()).await.unwrap_err();
    assert!(err.to_string().contains("ref-a failed"));
}

#[tokio::test]
async fn all_references_fail_is_error() {
    let refs = vec![mk("ref-a", "A", true, 0), mk("ref-b", "B", true, 0)];
    let agg = mk("aggregator", "final", false, 1);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());
    let err = moa.do_generate(&opts_with_prompt()).await.unwrap_err();
    assert!(err.to_string().contains("all reference models failed"));
}

#[tokio::test]
async fn no_references_degrades_to_aggregator() {
    // With 0 references, aggregator runs the original prompt directly.
    let agg = mk("aggregator", "solo answer", false, 3);
    let moa = MoaModel::new(vec![], agg, MoaConfig::default());
    let r = moa.do_generate(&opts_with_prompt()).await.unwrap();
    assert_eq!(extract_text(&r.content), "solo answer");
    assert_eq!(r.usage.input_tokens.total, Some(3));
}

#[tokio::test]
async fn stream_runs_references_then_streams_aggregator() {
    let refs = vec![mk("ref-a", "A", false, 7), mk("ref-b", "B", false, 8)];
    let agg = mk("aggregator", "streamed", false, 2);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());

    let result = moa.do_stream(&opts_with_prompt()).await.unwrap();
    let mut s = result.stream;
    let mut saw_start = false;
    let mut text = String::new();
    let mut finish_usage: Option<Usage> = None;
    while let Some(part) = s.next().await {
        match part.unwrap() {
            StreamPart::StreamStart { .. } => saw_start = true,
            StreamPart::TextDelta { delta, .. } => text.push_str(&delta),
            StreamPart::Finish { usage, .. } => finish_usage = Some(usage),
            _ => {}
        }
    }
    assert!(saw_start);
    assert_eq!(text, "streamed");
    // references(7 + 8) + aggregator(2) = 17 on each side.
    assert_eq!(finish_usage.unwrap().input_tokens.total, Some(17));
}

#[cfg(feature = "generate-text")]
#[tokio::test]
async fn retries_references_and_aggregator_independently_without_replaying_fanout() {
    let (ref_a, ref_a_calls) = retry_child("ref-a", "A", 1);
    let (ref_b, ref_b_calls) = retry_child("ref-b", "B", 0);
    let (aggregator, aggregator_calls) = retry_child("aggregator", "final", 1);
    let moa = MoaModel::new(vec![ref_a, ref_b], aggregator, MoaConfig::default());

    let result = crate::generate::generate_text(
        &moa,
        "hello",
        crate::generate::GenerateTextOptions {
            max_retries: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(result.text(), "final");
    assert_eq!(ref_a_calls.load(Ordering::SeqCst), 2);
    assert_eq!(ref_b_calls.load(Ordering::SeqCst), 1);
    assert_eq!(aggregator_calls.load(Ordering::SeqCst), 2);
}

#[cfg(feature = "generate-text")]
#[tokio::test]
async fn retries_aggregator_stream_setup_without_replaying_references() {
    let (reference, reference_calls) = retry_child("reference", "A", 0);
    let (aggregator, aggregator_stream_calls) = retry_child("aggregator", "final", 1);
    let moa = MoaModel::new(vec![reference], aggregator, MoaConfig::default());

    let _result = crate::generate::stream_text(
        &moa,
        "hello",
        crate::generate::GenerateTextOptions {
            max_retries: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(reference_calls.load(Ordering::SeqCst), 1);
    assert_eq!(aggregator_stream_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn stream_best_effort_emits_drop_warning_in_start() {
    let refs = vec![mk("ref-a", "A", false, 5), mk("ref-b", "B", true, 0)];
    let agg = mk("aggregator", "out", false, 1);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());

    let result = moa.do_stream(&opts_with_prompt()).await.unwrap();
    let mut s = result.stream;
    // First item is our StreamStart, which should carry the drop warning.
    match s.next().await.unwrap().unwrap() {
        StreamPart::StreamStart { warnings } => {
            assert!(warnings
                .iter()
                .any(|w| matches!(w, Warning::Other { message } if message.contains("reference 1 failed"))));
        }
        other => panic!("expected StreamStart, got {other:?}"),
    }
}

#[tokio::test]
async fn strip_reference_tools_default_clears_tools() {
    // Verify the helper clears tools/tool_choice when configured (default).
    let agg = mk("agg", "x", false, 0);
    let moa = MoaModel::new(vec![], agg, MoaConfig::default());
    let opts = CallOptions {
        prompt: vec![],
        tools: Some(vec![].into()),
        tool_choice: Some(LanguageModelV4ToolChoice::Required),
        ..Default::default()
    };
    let ref_opts = moa.reference_options(&opts);
    assert!(ref_opts.tools.is_none());
    assert_eq!(ref_opts.tool_choice, None);
    // The original options are untouched (clone, not mutate).
    assert_eq!(opts.tool_choice, Some(LanguageModelV4ToolChoice::Required));
}

#[tokio::test]
async fn no_references_does_not_inject_empty_heading() {
    // S4 regression guard: with 0 references the aggregator prompt is the
    // original prompt verbatim — no "# Reference model responses" heading.
    let prompt = vec![LanguageModelMessage::user_text("hello")];
    let built = build_aggregator_prompt(&prompt, None, &[]);
    // Still just the single original message; nothing appended.
    assert_eq!(built.len(), 1);
    // Heading must NOT appear.
    let LanguageModelMessage::User { content, .. } = &built[0] else {
        panic!("expected the original user message");
    };
    assert!(!content.iter().any(|p| matches!(
        p,
        UserPart::Text(TextPart { text, .. }) if text.contains("Reference model responses")
    )));
}

/// A mock aggregator whose stream yields TextDelta then a transport Err,
/// then (misbehaving) more parts. Guards that MoA relays the Err and stops.
struct MidStreamErrorAggregator;

#[async_trait]
impl LanguageModel for MidStreamErrorAggregator {
    fn provider(&self) -> &str {
        "mock"
    }
    fn model_id(&self) -> &str {
        "agg-err"
    }
    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unimplemented!()
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let parts: Vec<Result<StreamPart, AiMuxError>> = vec![
            Ok(StreamPart::StreamStart { warnings: vec![] }),
            Ok(StreamPart::TextDelta {
                id: "t1".into(),
                delta: "partial".into(),
                provider_metadata: None,
            }),
            // A transport error mid-stream.
            Err(AiMuxError::other("aggregator transport blew up")),
            // A misbehaving aggregator that keeps going after the Err.
            Ok(StreamPart::TextDelta {
                id: "t2".into(),
                delta: "should-not-see".into(),
                provider_metadata: None,
            }),
        ];
        Ok(StreamResult {
            stream: Box::pin(stream::iter(parts)),
            request: None,
            response: None,
        })
    }
}

#[tokio::test]
async fn stream_relays_aggregator_transport_error_and_stops() {
    // N3 regression guard: a mid-stream transport Err from the aggregator
    // is relayed and the stream terminates — no subsequent parts forwarded.
    let refs = vec![mk("ref-a", "A", false, 5)];
    let agg = Arc::new(MidStreamErrorAggregator);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());
    let result = moa.do_stream(&opts_with_prompt()).await.unwrap();
    let parts: Vec<_> = result.stream.collect().await;
    let mut saw_error = false;
    let mut text = String::new();
    for part in parts {
        match part {
            Ok(StreamPart::StreamStart { .. }) => {}
            Ok(StreamPart::TextDelta { delta, .. }) => text.push_str(&delta),
            Err(e) => {
                saw_error = true;
                assert!(e.to_string().contains("blew up"), "got: {e}");
            }
            _ => {}
        }
    }
    assert!(
        saw_error,
        "expected the aggregator transport error to be relayed"
    );
    assert!(
        !text.contains("should-not-see"),
        "parts after the terminal Err must not be forwarded; got: {text}"
    );
}

struct RecoverableFrameErrorAggregator;

#[async_trait]
impl LanguageModel for RecoverableFrameErrorAggregator {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "agg-recoverable-error"
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unimplemented!()
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        Ok(StreamResult {
            stream: Box::pin(stream::iter([
                Ok(StreamPart::StreamStart { warnings: vec![] }),
                Err(AiMuxError::json_parse("malformed SSE data")),
                Ok(StreamPart::TextDelta {
                    id: "t1".into(),
                    delta: "after-error".into(),
                    provider_metadata: None,
                }),
                Ok(StreamPart::Finish {
                    finish_reason: FinishReason {
                        unified: FinishReasonUnified::Stop,
                        raw: Some("stop".into()),
                    },
                    usage: Usage::default(),
                    provider_metadata: None,
                }),
            ])),
            request: None,
            response: None,
        })
    }
}

#[tokio::test]
async fn stream_continues_after_recoverable_aggregator_frame_error() {
    let refs = vec![mk("ref-a", "A", false, 5)];
    let moa = MoaModel::new(
        refs,
        Arc::new(RecoverableFrameErrorAggregator),
        MoaConfig::default(),
    );
    let result = moa.do_stream(&opts_with_prompt()).await.unwrap();
    let outcomes: Vec<_> = result.stream.collect().await;
    let error_index = outcomes
        .iter()
        .position(|outcome| matches!(outcome, Err(AiMuxError::JsonParse { .. })))
        .expect("parse error should be relayed");

    assert!(outcomes[error_index + 1..].iter().any(|outcome| matches!(
        outcome,
        Ok(StreamPart::TextDelta { delta, .. }) if delta == "after-error"
    )));
    assert!(outcomes.iter().any(|outcome| matches!(
        outcome,
        Ok(StreamPart::Finish { finish_reason, .. })
            if finish_reason.unified == FinishReasonUnified::Stop
    )));
}

/// Like `mk` but with full per-field usage (for G4 accumulation testing).
fn mk_full(
    name: &'static str,
    text: &str,
    total: u64,
    cache_read: u64,
    cache_write: u64,
    text_tokens: u64,
    reasoning_tokens: u64,
) -> ChildModel {
    Arc::new(MockChild {
        name,
        text: text.into(),
        fail: false,
        usage: Usage {
            input_tokens: InputTokenUsage {
                total: Some(total),
                cache_read: Some(cache_read),
                cache_write: Some(cache_write),
                ..Default::default()
            },
            output_tokens: OutputTokenUsage {
                total: Some(total),
                text: Some(text_tokens),
                reasoning: Some(reasoning_tokens),
            },
            raw: None,
        },
        retry_failures: 0,
        calls: Arc::new(AtomicUsize::new(0)),
    })
}

#[tokio::test]
async fn generate_accumulates_per_field_usage() {
    // G4: add_usage must sum cache_read/cache_write/text/reasoning, not
    // just total. ref-a: cache_read=5,cache_write=2,text=3,reasoning=1;
    // ref-b: cache_read=7,cache_write=4,text=6,reasoning=2; agg totals=1.
    let refs = vec![
        mk_full("ref-a", "A", 10, 5, 2, 3, 1),
        mk_full("ref-b", "B", 20, 7, 4, 6, 2),
    ];
    let agg = mk_full("aggregator", "out", 1, 0, 0, 1, 0);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());
    let r = moa.do_generate(&opts_with_prompt()).await.unwrap();
    // input: cache_read 5+7+0=12, cache_write 2+4+0=6
    assert_eq!(r.usage.input_tokens.cache_read, Some(12));
    assert_eq!(r.usage.input_tokens.cache_write, Some(6));
    // output: text 3+6+1=10, reasoning 1+2+0=3
    assert_eq!(r.usage.output_tokens.text, Some(10));
    assert_eq!(r.usage.output_tokens.reasoning, Some(3));
}

#[tokio::test]
async fn strip_reference_tools_false_preserves_tools() {
    // G5: strip_reference_tools=false keeps tools/tool_choice on references.
    let agg = mk("agg", "x", false, 0);
    let moa = MoaModel::new(
        vec![],
        agg,
        MoaConfig {
            strip_reference_tools: false,
            ..Default::default()
        },
    );
    let opts = CallOptions {
        prompt: vec![],
        tools: Some(vec![].into()),
        tool_choice: Some(LanguageModelV4ToolChoice::Required),
        ..Default::default()
    };
    let ref_opts = moa.reference_options(&opts);
    assert_eq!(ref_opts.tools.as_deref().map(<[_]>::len), Some(0));
    assert_eq!(
        ref_opts.tool_choice,
        Some(LanguageModelV4ToolChoice::Required)
    );
}

#[tokio::test]
async fn aggregator_failure_on_generate_propagates() {
    // G11: if the aggregator's do_generate fails, the error surfaces
    // (references already ran successfully).
    let refs = vec![mk("ref-a", "A", false, 5)];
    let agg = mk("aggregator", "out", true, 1);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());
    let err = moa.do_generate(&opts_with_prompt()).await.unwrap_err();
    assert!(err.to_string().contains("aggregator failed"));
}

/// A mock aggregator whose stream emits non-text parts (ToolCall, Source,
/// Reasoning) so we can verify they're forwarded by MoA's do_stream.
struct RichStreamAggregator;

#[async_trait]
impl LanguageModel for RichStreamAggregator {
    fn provider(&self) -> &str {
        "mock"
    }
    fn model_id(&self) -> &str {
        "rich-agg"
    }
    async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unimplemented!()
    }
    async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let parts: Vec<Result<StreamPart, AiMuxError>> = vec![
            Ok(StreamPart::StreamStart { warnings: vec![] }),
            Ok(StreamPart::TextDelta {
                id: "t1".into(),
                delta: "answer".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::ToolCall(RawToolCall {
                tool_call_id: "tc1".into(),
                tool_name: "search".into(),
                input: r#"{"q":"rust"}"#.into(),
                provider_executed: None,
                dynamic: None,
                provider_metadata: None,
            })),
            Ok(StreamPart::Source(Source::Url {
                id: "s1".into(),
                url: "https://example.com".into(),
                title: Some("Ex".into()),
                provider_metadata: None,
            })),
            Ok(StreamPart::Finish {
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Usage::default(),
                provider_metadata: None,
            }),
        ];
        Ok(StreamResult {
            stream: Box::pin(stream::iter(parts)),
            request: None,
            response: None,
        })
    }
}

#[tokio::test]
async fn stream_forwards_non_text_parts() {
    // G10: ToolCall/Source deltas from the aggregator must pass through
    // (not just TextDelta).
    let refs = vec![mk("ref-a", "A", false, 5)];
    let agg = Arc::new(RichStreamAggregator);
    let moa = MoaModel::new(refs, agg, MoaConfig::default());
    let result = moa.do_stream(&opts_with_prompt()).await.unwrap();
    let parts: Vec<_> = result.stream.collect().await;
    let mut saw_tool_call = false;
    let mut saw_source = false;
    for part in parts {
        match part.unwrap() {
            StreamPart::ToolCall(call) => {
                saw_tool_call = true;
                assert_eq!(call.tool_name, "search");
                assert_eq!(call.input, r#"{"q":"rust"}"#);
            }
            StreamPart::Source(Source::Url { id, .. }) => {
                saw_source = true;
                assert_eq!(id, "s1");
            }
            _ => {}
        }
    }
    assert!(saw_tool_call, "aggregator ToolCall must be forwarded");
    assert!(saw_source, "aggregator Source must be forwarded");
}

#[tokio::test]
async fn nested_router_as_moa_reference() {
    // G8: composability — a RouterModel can be used as a MoaModel reference
    // (both are Arc<dyn LanguageModel>). RFC-0022 §6.2 explicitly says this
    // is supported and "needs testing". The router's fallback should run
    // inside the MoA fanout, and its output feeds the aggregator.
    let router = crate::router::RouterModel::new(
        vec![
            mk("router-primary", "router picked primary", true, 0),
            mk("router-backup", "router fell back", false, 4),
        ],
        Box::new(crate::router::RuleRouter),
        crate::router::FallbackPolicy::OnError,
        crate::router::RouterConfig::default(),
    );
    let router_child: ChildModel = Arc::new(router);
    let plain_ref = mk("plain-ref", "plain reference", false, 3);
    let agg = mk("aggregator", "aggregated", false, 1);
    let moa = MoaModel::new(vec![router_child, plain_ref], agg, MoaConfig::default());

    let r = moa.do_generate(&opts_with_prompt()).await.unwrap();
    // Aggregator output wins as content.
    assert_eq!(extract_text(&r.content), "aggregated");
    // Usage: router(fell back to backup=4) + plain_ref(3) + aggregator(1) = 8.
    assert_eq!(r.usage.input_tokens.total, Some(8));
}
