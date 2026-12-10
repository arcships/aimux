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

#[test]
fn next_attempt_reuses_exchange_counter_for_first_attempt_and_resets_on_retry() {
    let root = DiagnosticScope::without_observers("call-prepare-retry")
        .with_operation("language-model")
        .with_model("openai.chat", "gpt-4o");

    let prepare = root.clone().with_phase(ExchangePhase::Prepare);
    assert_eq!(prepare.next_exchange_meta().exchange_id(), "0.1.1");
    assert_eq!(prepare.next_exchange_meta().exchange_id(), "0.1.2");

    let attempt1 = root.next_attempt();
    assert_eq!(
        attempt1.model_call(),
        ModelCallAttempt { seq: 0, attempt: 1 }
    );
    assert_eq!(attempt1.next_exchange_meta().exchange_id(), "0.1.3");

    let attempt2 = root.next_attempt();
    assert_eq!(
        attempt2.model_call(),
        ModelCallAttempt { seq: 0, attempt: 2 }
    );
    assert_eq!(attempt2.next_exchange_meta().exchange_id(), "0.2.1");

    let auxiliary = root.clone().with_phase(ExchangePhase::Auxiliary);
    assert_eq!(auxiliary.next_exchange_meta().exchange_id(), "0.1.4");
}

#[test]
fn observer_deduplication_promotion_and_nested_truncation() {
    let obs1: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let obs2: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let obs3: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let obs4: Arc<dyn FetchObserver> = Arc::new(NoopObserver);

    let root = DiagnosticScope::new("call-root", vec![obs1.clone(), obs1.clone()]);
    assert_eq!(root.observers().len(), 1);
    assert_eq!(root.inherited_observer_count(), 1);

    let with_ops = root.clone().with_operation_observers(&[
        obs1.clone(),
        obs2.clone(),
        obs2.clone(),
        obs3.clone(),
    ]);
    assert_eq!(
        root.observers().len(),
        1,
        "outer scope must remain immutable"
    );
    assert_eq!(with_ops.observers().len(), 3);
    assert_eq!(with_ops.inherited_observer_count(), 1);

    let same = with_ops.clone().with_additional_observer(obs1.clone());
    assert_eq!(same.observers().len(), 3);
    assert_eq!(same.inherited_observer_count(), 1);

    let promoted = with_ops.with_additional_observer(obs3.clone());
    assert_eq!(promoted.observers().len(), 3);
    assert_eq!(promoted.inherited_observer_count(), 2);
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&promoted.observers()[0]),
        Arc::as_ptr(&obs1)
    ));
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&promoted.observers()[1]),
        Arc::as_ptr(&obs3)
    ));
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&promoted.observers()[2]),
        Arc::as_ptr(&obs2)
    ));

    let inserted = promoted.with_additional_observer(obs4.clone());
    assert_eq!(inserted.observers().len(), 4);
    assert_eq!(inserted.inherited_observer_count(), 3);
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&inserted.observers()[2]),
        Arc::as_ptr(&obs4)
    ));
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&inserted.observers()[3]),
        Arc::as_ptr(&obs2)
    ));

    let nested = inserted.nested("call-nested");
    assert_eq!(nested.parent_call_id(), Some("call-root"));
    assert_eq!(nested.observers().len(), 3);
    assert_eq!(nested.inherited_observer_count(), 3);
    assert!(
        !nested
            .observers()
            .iter()
            .any(|o| std::ptr::addr_eq(Arc::as_ptr(o), Arc::as_ptr(&obs2)))
    );

    let empty_nested = DiagnosticScope::without_observers("c1")
        .with_operation_observers(&[obs2])
        .nested("c2");
    assert!(empty_nested.observers().is_empty());
    assert_eq!(empty_nested.inherited_observer_count(), 0);
}

#[test]
fn with_on_close_composes_inner_before_outer_and_respects_nested_child_and_attempt() {
    let events = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    let base = DiagnosticScope::new(
        "c-serial",
        vec![Arc::new(NoopObserver) as Arc<dyn FetchObserver>],
    );
    {
        let log = events.clone();
        let op1 = base
            .clone()
            .with_on_close(move || log.lock().unwrap().push("op1"));
        drop(op1);
    }
    assert_eq!(*events.lock().unwrap(), vec!["op1"]);

    let log_outer = events.clone();
    let log_inner = events.clone();
    let outer = DiagnosticScope::without_observers("c-comp")
        .with_on_close(move || log_outer.lock().unwrap().push("outer"));
    let composed = outer
        .clone()
        .with_on_close(move || log_inner.lock().unwrap().push("inner"));
    let nested = composed.nested("c-nested");
    let child = composed.child("step", DiagnosticModel::new("p", "m"));
    let attempt = composed.next_attempt();

    drop(nested);
    assert_eq!(*events.lock().unwrap(), vec!["op1"]);

    drop(composed);
    assert_eq!(*events.lock().unwrap(), vec!["op1"]);
    drop(child);
    assert_eq!(*events.lock().unwrap(), vec!["op1"]);
    drop(attempt);
    assert_eq!(*events.lock().unwrap(), vec!["op1", "inner"]);
    drop(outer);
    assert_eq!(*events.lock().unwrap(), vec!["op1", "inner", "outer"]);
    drop(base);

    let chain_events = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let c1 = chain_events.clone();
    let c2 = chain_events.clone();
    let chained = DiagnosticScope::without_observers("c-chain")
        .with_on_close(move || c1.lock().unwrap().push("outer"))
        .with_on_close(move || c2.lock().unwrap().push("inner"));
    drop(chained);
    assert_eq!(*chain_events.lock().unwrap(), vec!["inner", "outer"]);
}

#[tokio::test]
async fn sync_scope_binds_and_restores_current_scope() {
    assert!(DiagnosticScope::current().is_none());
    let scope = DiagnosticScope::without_observers("call-sync");
    let seen = DiagnosticScope::sync_scope(Some(scope), || {
        DiagnosticScope::current().map(|s| s.call_id().to_owned())
    });
    assert_eq!(seen.as_deref(), Some("call-sync"));
    assert!(DiagnosticScope::current().is_none());
}

#[test]
fn for_operation_rebases_counters_without_mutating_outer_scope() {
    let obs: Arc<dyn FetchObserver> = Arc::new(NoopObserver);
    let outer = DiagnosticScope::new("host-id", vec![obs]);

    let op1 = outer.for_operation("language-model", DiagnosticModel::new("p", "m1"));
    let op1_a1 = op1.next_attempt();
    assert_eq!(op1_a1.model_call(), ModelCallAttempt { seq: 0, attempt: 1 });
    assert_eq!(op1_a1.next_exchange_meta().exchange_id(), "0.1.1");

    let op2 = outer.for_operation("language-model", DiagnosticModel::new("p", "m2"));
    let op2_a1 = op2.next_attempt();
    assert_eq!(op2_a1.call_id(), "host-id");
    assert_eq!(op2_a1.observers().len(), 1);
    assert_eq!(op2_a1.model_call(), ModelCallAttempt { seq: 0, attempt: 1 });
    assert_eq!(op2_a1.next_exchange_meta().exchange_id(), "0.1.1");
}
