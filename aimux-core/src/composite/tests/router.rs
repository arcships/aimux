use super::super::router::*;
use crate::composite::ChildModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::options::CallOptions;
use aimux_provider::result::GenerateResult;
use aimux_provider::result::StreamResult;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use aimux_provider_utils::{DiagnosticModel, DiagnosticScope, ModelCallAttempt};
use async_trait::async_trait;
use futures::stream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A mock child that either succeeds with `text` or always fails.
struct MockChild {
    name: &'static str,
    text: String,
    fail: bool,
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
            return Err(AiMuxError::other(format!("{} always fails", self.name)));
        }
        if attempt <= self.retry_failures {
            return Err(retryable_error(self.name));
        }
        Ok(GenerateResult {
            structured_output_text: None,
            content: vec![aimux_provider::result::GenerateContent::Text {
                text: self.text.clone(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: None,
            },
            usage: Usage::default(),
            warnings: vec![],
            provider_metadata: None,
            response: None,
            request: None,
        })
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail {
            return Err(AiMuxError::other(format!("{} always fails", self.name)));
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
            retry_failures,
            calls: calls.clone(),
        }),
        calls,
    )
}

struct CountingRuleRouter(Arc<AtomicUsize>);

impl Router for CountingRuleRouter {
    fn route(
        &self,
        prompt: &LanguageModelPrompt,
        models: &[ChildModel],
    ) -> Result<usize, AiMuxError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        RuleRouter.route(prompt, models)
    }
}

fn child(name: &'static str, text: &str, fail: bool) -> ChildModel {
    Arc::new(MockChild {
        name,
        text: text.into(),
        fail,
        retry_failures: 0,
        calls: Arc::new(AtomicUsize::new(0)),
    })
}

fn opts() -> CallOptions {
    CallOptions {
        prompt: vec![],
        ..Default::default()
    }
}

#[tokio::test]
async fn routes_to_first_with_rule_router() {
    let router = RouterModel::new(
        vec![child("a", "from-a", false), child("b", "from-b", false)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let r = router.do_generate(&opts()).await.unwrap();
    let text = crate::composite::extract_text(&r.content);
    assert_eq!(text, "from-a");
}

#[tokio::test]
async fn weighted_router_picks_max() {
    let router = RouterModel::new(
        vec![child("a", "from-a", false), child("b", "from-b", false)],
        Box::new(WeightedRouter::new(vec![1.0, 5.0])),
        FallbackPolicy::None,
        RouterConfig::default(),
    );
    let r = router.do_generate(&opts()).await.unwrap();
    assert_eq!(crate::composite::extract_text(&r.content), "from-b");
}

#[tokio::test]
async fn fallback_on_error_walks_remaining() {
    // Primary fails, second fails, third succeeds.
    let router = RouterModel::new(
        vec![
            child("a", "from-a", true),
            child("b", "from-b", true),
            child("c", "from-c", false),
        ],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let r = router.do_generate(&opts()).await.unwrap();
    assert_eq!(crate::composite::extract_text(&r.content), "from-c");
}

#[tokio::test]
async fn fallback_none_propagates_error() {
    let router = RouterModel::new(
        vec![child("a", "from-a", true), child("b", "from-b", false)],
        Box::new(RuleRouter),
        FallbackPolicy::None,
        RouterConfig::default(),
    );
    let err = router.do_generate(&opts()).await.unwrap_err();
    assert!(err.to_string().contains("always fails"));
}

#[tokio::test]
async fn all_fail_returns_last_error() {
    let router = RouterModel::new(
        vec![child("a", "from-a", true), child("b", "from-b", true)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let err = router.do_generate(&opts()).await.unwrap_err();
    assert!(err.to_string().contains("always fails"));
}

#[tokio::test]
async fn stream_routes_without_fallback() {
    // Primary is selected by RuleRouter; even though it would fail, stream
    // does not fall back. Use a healthy primary to confirm the happy path.
    let router = RouterModel::new(
        vec![child("a", "from-a", false), child("b", "from-b", false)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let result = router.do_stream(&opts()).await.unwrap();
    use futures::StreamExt;
    let mut s = result.stream;
    let mut text = String::new();
    while let Some(part) = s.next().await {
        if let Ok(StreamPart::TextDelta { delta, .. }) = part {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "from-a");
}

#[tokio::test]
async fn single_child_failure_preserves_real_error() {
    // B1 regression guard: a single failing child must surface its real
    // error, not a generic "all models failed".
    let router = RouterModel::new(
        vec![child("solo", "solo-out", true)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let err = router.do_generate(&opts()).await.unwrap_err();
    assert!(
        err.to_string().contains("solo always fails"),
        "expected the real child error, got: {err}"
    );
}

#[tokio::test]
async fn single_child_success_works() {
    let router = RouterModel::new(
        vec![child("solo", "solo-out", false)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let r = router.do_generate(&opts()).await.unwrap();
    assert_eq!(crate::composite::extract_text(&r.content), "solo-out");
}

#[tokio::test]
async fn out_of_bounds_router_index_is_invalid_argument() {
    // A buggy/hostile Router returning an OOB index must not panic; it
    // surfaces as InvalidArgument.
    struct OobRouter;
    impl Router for OobRouter {
        fn route(
            &self,
            _prompt: &LanguageModelPrompt,
            _models: &[ChildModel],
        ) -> Result<usize, AiMuxError> {
            Ok(99)
        }
    }
    let router = RouterModel::new(
        vec![child("a", "from-a", false)],
        Box::new(OobRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let err = router.do_generate(&opts()).await.unwrap_err();
    match err {
        AiMuxError::InvalidArgument { message: msg, .. } => {
            assert!(msg.contains("out-of-bounds"), "got: {msg}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[tokio::test]
async fn weighted_router_ties_pick_earliest() {
    // S2 regression guard: equal weights resolve to the lowest index.
    let router = RouterModel::new(
        vec![child("a", "from-a", false), child("b", "from-b", false)],
        Box::new(WeightedRouter::new(vec![1.0, 1.0])),
        FallbackPolicy::None,
        RouterConfig::default(),
    );
    let r = router.do_generate(&opts()).await.unwrap();
    assert_eq!(crate::composite::extract_text(&r.content), "from-a");
}

#[tokio::test]
async fn empty_models_is_error() {
    let router = RouterModel::new(
        vec![],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let err = router.do_generate(&opts()).await.unwrap_err();
    assert!(err.to_string().contains("no models"));
}

#[tokio::test]
async fn stream_does_not_fallback_when_routed_child_fails() {
    // G3: the key streaming invariant — even with FallbackPolicy::OnError,
    // a failing primary is NOT retried via the backup during do_stream.
    // (StreamStart is already emitted by the time a retry would matter.)
    let router = RouterModel::new(
        vec![
            child("primary", "primary-out", true),
            child("backup", "backup-out", false),
        ],
        Box::new(RuleRouter),
        FallbackPolicy::OnError, // would fall back in do_generate, must NOT here
        RouterConfig::default(),
    );
    let err = router.do_stream(&opts()).await.unwrap_err();
    assert!(
        err.to_string().contains("primary always fails"),
        "do_stream must surface the primary error, not fall back; got: {err}"
    );
}

#[cfg(feature = "generate-text")]
#[tokio::test]
async fn usable_as_dyn_language_model_via_generate_text() {
    // G7: the RFCs' headline claim — composite models drop into the
    // generate_text free function unchanged via &dyn LanguageModel.
    let router = RouterModel::new(
        vec![child("a", "works through trait object", false)],
        Box::new(RuleRouter),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );
    let r = crate::generate::generate_text(
        &router,
        "hello",
        crate::generate::GenerateTextOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(r.text(), "works through trait object");
}

#[cfg(feature = "generate-text")]
#[tokio::test]
async fn retries_each_child_before_falling_back_without_rerouting() {
    let (primary, primary_calls) = retry_child("primary", "primary", usize::MAX);
    let (backup, backup_calls) = retry_child("backup", "backup", 1);
    let route_calls = Arc::new(AtomicUsize::new(0));
    let router = RouterModel::new(
        vec![primary, backup],
        Box::new(CountingRuleRouter(route_calls.clone())),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );

    let result = crate::generate::generate_text(
        &router,
        "hello",
        crate::generate::GenerateTextOptions {
            max_retries: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(result.text(), "backup");
    assert_eq!(route_calls.load(Ordering::SeqCst), 1);
    assert_eq!(primary_calls.load(Ordering::SeqCst), 3);
    assert_eq!(backup_calls.load(Ordering::SeqCst), 2);
}

/// Children must receive a step-labeled child diagnostic scope with a new
/// `seq`, parent `(seq, attempt)`, and child model identity.
#[tokio::test]
async fn children_receive_step_labeled_diagnostic_scopes() {
    struct ScopeSnapshot {
        step_label: Option<String>,
        seq: u64,
        attempt: u32,
        parent: Option<ModelCallAttempt>,
        model: Option<DiagnosticModel>,
    }

    struct StepProbe {
        seen: std::sync::Mutex<Vec<Option<ScopeSnapshot>>>,
    }

    #[async_trait]
    impl LanguageModel for StepProbe {
        fn provider(&self) -> &str {
            "mock"
        }
        fn model_id(&self) -> &str {
            "probe"
        }
        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            self.seen
                .lock()
                .unwrap()
                .push(DiagnosticScope::current().map(|scope| ScopeSnapshot {
                    step_label: scope.step_label().map(str::to_owned),
                    seq: scope.seq(),
                    attempt: scope.attempt(),
                    parent: scope.parent(),
                    model: scope.model().cloned(),
                }));
            Err(AiMuxError::other("probe fails"))
        }
        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            unreachable!()
        }
    }

    let probe = Arc::new(StepProbe {
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let router = RouterModel::new(
        vec![probe.clone()],
        Box::new(CountingRuleRouter(Arc::new(AtomicUsize::new(0)))),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );

    let root = DiagnosticScope::without_observers("call-1");
    let _ = DiagnosticScope::scope(Some(root), router.do_generate(&CallOptions::default())).await;

    let seen = probe.seen.lock().unwrap();
    assert!(!seen.is_empty());
    let first = seen[0].as_ref().expect("child received diagnostic scope");
    assert_eq!(first.step_label.as_deref(), Some("router[0]:mock/probe"));
    assert_eq!(first.seq, 1);
    assert_eq!(first.attempt, 1);
    assert_eq!(first.parent, Some(ModelCallAttempt { seq: 0, attempt: 1 }));
    assert_eq!(first.model, Some(DiagnosticModel::new("mock", "probe")));
}

/// Even when every child fails and the caller asked for per-call retries,
/// the composite operation must run exactly once: the exhausted child's
/// `Retry` error passes through the outer retry loop instead of replaying
/// routing and fallback.
#[cfg(feature = "generate-text")]
#[tokio::test]
async fn all_children_failing_does_not_replay_the_composite() {
    let (primary, primary_calls) = retry_child("primary", "primary", usize::MAX);
    let (backup, backup_calls) = retry_child("backup", "backup", usize::MAX);
    let route_calls = Arc::new(AtomicUsize::new(0));
    let router = RouterModel::new(
        vec![primary, backup],
        Box::new(CountingRuleRouter(route_calls.clone())),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );

    let error = crate::generate::generate_text(
        &router,
        "hello",
        crate::generate::GenerateTextOptions {
            max_retries: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();

    assert!(
        matches!(error, aimux_provider::AiMuxError::Retry(_)),
        "{error:?}"
    );
    assert_eq!(route_calls.load(Ordering::SeqCst), 1);
    assert_eq!(primary_calls.load(Ordering::SeqCst), 3);
    assert_eq!(backup_calls.load(Ordering::SeqCst), 3);
}

#[cfg(feature = "generate-text")]
#[tokio::test]
async fn retries_stream_setup_on_selected_child_without_fallback_or_rerouting() {
    let (primary, primary_stream_calls) = retry_child("primary", "primary", 1);
    let (backup, backup_stream_calls) = retry_child("backup", "backup", 0);
    let route_calls = Arc::new(AtomicUsize::new(0));
    let router = RouterModel::new(
        vec![primary, backup],
        Box::new(CountingRuleRouter(route_calls.clone())),
        FallbackPolicy::OnError,
        RouterConfig::default(),
    );

    let _result = crate::generate::stream_text(
        &router,
        "hello",
        crate::generate::GenerateTextOptions {
            max_retries: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(route_calls.load(Ordering::SeqCst), 1);
    assert_eq!(primary_stream_calls.load(Ordering::SeqCst), 2);
    assert_eq!(backup_stream_calls.load(Ordering::SeqCst), 0);
}
