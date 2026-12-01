use std::sync::Arc;

use futures::StreamExt;

use crate::diagnostic_scope::{DiagnosticModel, DiagnosticScope, ExchangePhase, ModelCallAttempt};
use crate::fetch_observer::FetchObserver;

struct NoopObserver;
impl FetchObserver for NoopObserver {}

#[tokio::test]
async fn scope_is_current_only_inside_scope_and_can_be_hidden() {
    assert!(DiagnosticScope::current().is_none());

    let root = DiagnosticScope::without_observers("call-root")
        .with_operation("language-model")
        .with_parent_call_id("call-outer")
        .with_model("openai.chat", "gpt-4o");

    let (inside, hidden) = DiagnosticScope::scope(Some(root.clone()), async {
        let cur = DiagnosticScope::current().expect("scope active");
        assert_eq!(cur.call_id(), "call-root");
        assert_eq!(cur.parent_call_id(), Some("call-outer"));
        assert_eq!(cur.operation(), Some("language-model"));
        assert_eq!(cur.phase(), ExchangePhase::Model);
        assert_eq!(cur.model_call(), ModelCallAttempt { seq: 0, attempt: 1 });
        assert_eq!(cur.parent(), None);
        assert_eq!(
            cur.model(),
            Some(&DiagnosticModel::new("openai.chat", "gpt-4o"))
        );
        let hidden = DiagnosticScope::scope(None, async { DiagnosticScope::current() }).await;
        (cur.call_id().to_owned(), hidden)
    })
    .await;

    assert_eq!(inside, "call-root");
    assert!(hidden.is_none());
    assert!(DiagnosticScope::current().is_none());
}

#[test]
fn retries_and_composite_children_keep_isolated_seq_attempt_and_exchange_counters() {
    let observer: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let root = DiagnosticScope::new("call-1", vec![observer.clone()])
        .with_operation("language-model")
        .with_model("moa", "moa");

    let root_a1 = root.next_attempt();
    assert_eq!(
        root_a1.model_call(),
        ModelCallAttempt { seq: 0, attempt: 1 }
    );
    let root_ex1 = root_a1.next_exchange_meta();
    assert_eq!(root_ex1.exchange_id(), "0.1.1");

    let child_a = root_a1.child(
        "moa.ref[0]:openai/gpt-4o",
        DiagnosticModel::new("openai.chat", "gpt-4o"),
    );
    let child_b = root_a1.child(
        "moa.ref[1]:anthropic/claude",
        DiagnosticModel::new("anthropic.messages", "claude"),
    );

    assert_eq!(child_a.seq(), 1);
    assert_eq!(child_b.seq(), 2);
    assert_eq!(
        child_a.parent(),
        Some(ModelCallAttempt { seq: 0, attempt: 1 })
    );
    assert_eq!(
        child_b.parent(),
        Some(ModelCallAttempt { seq: 0, attempt: 1 })
    );
    assert_eq!(child_a.step_label(), Some("moa.ref[0]:openai/gpt-4o"));
    assert_eq!(child_b.step_label(), Some("moa.ref[1]:anthropic/claude"));
    assert_eq!(child_a.observers().len(), 1);

    // Concurrent retry loops on child_a and child_b own independent attempt and
    // exchange counters.
    let a_attempt1 = child_a.next_attempt();
    let b_attempt1 = child_b.next_attempt();
    assert_eq!(a_attempt1.next_exchange_meta().exchange_id(), "1.1.1");
    assert_eq!(b_attempt1.next_exchange_meta().exchange_id(), "2.1.1");

    let a_attempt2 = child_a.next_attempt();
    assert_eq!(a_attempt2.next_exchange_meta().exchange_id(), "1.2.1");
    assert_eq!(b_attempt1.next_exchange_meta().exchange_id(), "2.1.2");
    assert_eq!(root_a1.next_exchange_meta().exchange_id(), "0.1.2");

    // Nested child under child_a draws from the same root seq allocator.
    let grandchild = a_attempt2.child("router[0]:mock/g", DiagnosticModel::new("mock", "g"));
    assert_eq!(grandchild.seq(), 3);
    assert_eq!(
        grandchild.parent(),
        Some(ModelCallAttempt { seq: 1, attempt: 2 })
    );
}

#[tokio::test]
async fn scope_stream_binds_scope_during_polls_and_additional_observer_preserves_existing() {
    let obs1: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let obs2: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let scope = DiagnosticScope::new("call-stream", vec![obs1])
        .with_phase(ExchangePhase::Prepare)
        .with_additional_observer(obs2);
    assert_eq!(scope.observers().len(), 2);
    assert_eq!(scope.phase(), ExchangePhase::Prepare);

    let child = scope.child("router[0]:p/m", DiagnosticModel::new("p", "m"));
    let seen: Vec<_> = DiagnosticScope::scope_stream(
        Some(child),
        futures::stream::iter(0..2)
            .map(|_| DiagnosticScope::current().map(|s| s.step_label().map(str::to_owned))),
    )
    .collect()
    .await;
    assert_eq!(seen, vec![Some(Some("router[0]:p/m".to_owned())); 2]);
    assert!(DiagnosticScope::current().is_none());
}
