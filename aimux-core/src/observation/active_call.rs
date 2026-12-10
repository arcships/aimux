//! RAII `CallGuard`, `ActiveCall`, operation entry, and retry/child attempt scoping.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use pin_project_lite::pin_project;

use aimux_provider::error::AiMuxError;
use aimux_provider_utils::{
    DiagnosticModel, DiagnosticScope, ExchangePhase, FetchObserver, ModelCallAttempt,
};

use super::scope::{
    CallScope, CallScopeState, empty_call_observers, new_call_id, scope_call,
    with_current_call_observers,
};
use super::{
    CallFinishEvent, CallInput, CallInputEvent, CallObserver, CallOutcome, CallStartEvent,
    ModelCallEvent, OperationKind,
};
use crate::operation::OperationSettings;

pub(crate) struct CallGuard {
    call_id: Arc<str>,
    observers: Arc<[Arc<dyn CallObserver>]>,
    scope: Option<DiagnosticScope>,
    finished: bool,
}

impl CallGuard {
    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    pub(crate) fn scope_clone(&self) -> Option<DiagnosticScope> {
        self.scope.clone()
    }

    pub(crate) fn finish(&mut self, outcome: CallOutcome<'_>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let scope = self.scope.take();
        if !self.observers.is_empty() {
            let event = CallFinishEvent {
                call_id: &self.call_id,
                outcome,
            };
            for observer in self.observers.iter() {
                observer.on_call_finished(&event);
            }
        }
        drop(scope);
    }

    pub(crate) fn abort_on_panic(&mut self) {
        self.finished = true;
        drop(self.scope.take());
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if !self.finished {
            if std::thread::panicking() {
                self.abort_on_panic();
            } else {
                self.finish(CallOutcome::Cancelled);
            }
        }
    }
}

pub(crate) struct ActiveCall {
    guard: CallGuard,
    inner_call_scope: Option<CallScope>,
    silenced: bool,
}

impl ActiveCall {
    pub(crate) fn call_id(&self) -> &str {
        &self.guard.call_id
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.guard.observers.is_empty()
    }

    pub(crate) fn is_silenced(&self) -> bool {
        self.silenced
    }

    pub(crate) fn has_fetch_observers(&self) -> bool {
        self.guard
            .scope
            .as_ref()
            .is_some_and(DiagnosticScope::has_observers)
    }

    pub(crate) fn diagnostic_scope(&self) -> DiagnosticScope {
        self.guard
            .scope
            .as_ref()
            .expect("ActiveCall holds DiagnosticScope until consumed")
            .clone()
    }

    pub(crate) fn inner_call_scope(&self) -> Option<CallScope> {
        self.inner_call_scope.clone()
    }

    pub(crate) fn attach_operation_fetch_observer(&mut self, observer: Arc<dyn FetchObserver>) {
        if let Some(scope) = self.guard.scope.take() {
            self.guard.scope = Some(scope.with_operation_observers(&[observer]));
        }
    }

    pub(crate) fn emit_input(&self, input: CallInput<'_>) {
        if !self.guard.observers.is_empty() {
            let event = CallInputEvent {
                call_id: &self.guard.call_id,
                input,
            };
            for observer in self.guard.observers.iter() {
                observer.on_call_input(&event);
            }
        }
    }

    pub(crate) fn run_scoped<F: Future>(&self, future: F) -> impl Future<Output = F::Output> {
        let diag = self.diagnostic_scope();
        scope_call(
            self.inner_call_scope.clone(),
            DiagnosticScope::scope(Some(diag), future),
        )
    }

    pub(crate) fn run_phase<F: Future>(
        &self,
        phase: ExchangePhase,
        future: F,
    ) -> impl Future<Output = F::Output> {
        let diag = self.diagnostic_scope().with_phase(phase);
        scope_call(
            self.inner_call_scope.clone(),
            DiagnosticScope::scope(Some(diag), future),
        )
    }

    pub(crate) fn finish_result<T>(
        mut self,
        result: &Result<T, AiMuxError>,
        on_ok: impl FnOnce(&T) -> CallOutcome<'_>,
    ) {
        match result {
            Ok(value) => self.guard.finish(on_ok(value)),
            Err(error) => self.guard.finish(CallOutcome::Error { error, usage: None }),
        }
    }

    pub(crate) fn finish_error(mut self, error: &AiMuxError) {
        self.guard.finish(CallOutcome::Error { error, usage: None });
    }

    pub(crate) fn into_guard(self) -> CallGuard {
        self.guard
    }

    pub(crate) fn into_diagnostic_scope(mut self) -> DiagnosticScope {
        self.guard.finished = true;
        self.guard
            .scope
            .take()
            .expect("ActiveCall holds DiagnosticScope until consumed")
    }
}

pub(crate) fn enter_operation(
    kind: OperationKind,
    provider: &str,
    model_id: &str,
    settings: &OperationSettings,
) -> ActiveCall {
    let model = DiagnosticModel::new(provider, model_id);
    let (silenced, call_observers, target_ref, inner_call_scope) = match CallScope::current() {
        Some(CallScope {
            state: CallScopeState::Silenced,
        }) => (true, empty_call_observers(), None, Some(CallScope::none())),
        Some(CallScope {
            state:
                CallScopeState::Active {
                    observers,
                    target_ref,
                },
        }) => {
            let inner = CallScope {
                state: CallScopeState::Active {
                    observers: Arc::clone(&observers),
                    target_ref: None,
                },
            };
            (false, observers, target_ref, Some(inner))
        }
        None => (false, empty_call_observers(), None, None),
    };

    let (mut scope, call_id): (DiagnosticScope, Arc<str>) = if silenced {
        let id: Arc<str> = Arc::from(new_call_id());
        let s = DiagnosticScope::without_observers(Arc::clone(&id))
            .with_operation(kind.as_str())
            .with_model(Arc::clone(&model.provider), Arc::clone(&model.model_id));
        (s, id)
    } else {
        match DiagnosticScope::current() {
            Some(outer) if outer.operation().is_none() => {
                let id: Arc<str> = Arc::from(outer.call_id());
                let s = outer.for_operation(kind.as_str(), model.clone());
                (s, id)
            }
            Some(outer) => {
                let id: Arc<str> = Arc::from(new_call_id());
                let s = outer
                    .nested(Arc::clone(&id))
                    .with_operation(kind.as_str())
                    .with_model(Arc::clone(&model.provider), Arc::clone(&model.model_id));
                (s, id)
            }
            None => {
                let id: Arc<str> = Arc::from(new_call_id());
                let s = DiagnosticScope::without_observers(Arc::clone(&id))
                    .with_operation(kind.as_str())
                    .with_model(Arc::clone(&model.provider), Arc::clone(&model.model_id));
                (s, id)
            }
        }
    };

    let has_call_observers = !call_observers.is_empty();
    if has_call_observers {
        let fetch_observers: Vec<Arc<dyn FetchObserver>> = call_observers
            .iter()
            .filter_map(|observer| observer.fetch_observer())
            .collect();
        scope = scope.with_operation_observers(&fetch_observers);
        let close_observers = Arc::clone(&call_observers);
        let close_call_id = Arc::clone(&call_id);
        scope = scope.with_on_close(move || {
            for observer in close_observers.iter() {
                observer.on_transport_closed(&close_call_id);
            }
        });

        let start_event = CallStartEvent {
            call_id: &call_id,
            parent_call_id: scope.parent_call_id(),
            operation: kind,
            model: &model,
            target_ref: target_ref.as_deref(),
            settings,
        };
        for observer in call_observers.iter() {
            observer.on_call_started(&start_event);
        }

        let root_model_call = ModelCallEvent {
            call_id: &call_id,
            model_call: ModelCallAttempt { seq: 0, attempt: 1 },
            parent: None,
            step_label: None,
            model: Some(&model),
        };
        for observer in call_observers.iter() {
            observer.on_model_call(&root_model_call);
        }
    }

    ActiveCall {
        guard: CallGuard {
            call_id,
            observers: call_observers,
            scope: Some(scope),
            finished: !has_call_observers,
        },
        inner_call_scope,
        silenced,
    }
}

pin_project! {
    struct AttemptScopeFuture<F> {
        #[pin]
        future: F,
        scope: Option<Option<DiagnosticScope>>,
    }
}

impl<F: Future> Future for AttemptScopeFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let scope = this.scope.get_or_insert_with(|| {
            DiagnosticScope::current().map(|base| {
                let attempt_scope = base.next_attempt();
                if attempt_scope.seq() > 0 || attempt_scope.attempt() > 1 {
                    with_current_call_observers(|observers| {
                        let event = ModelCallEvent {
                            call_id: attempt_scope.call_id(),
                            model_call: attempt_scope.model_call(),
                            parent: attempt_scope.parent(),
                            step_label: attempt_scope.step_label(),
                            model: attempt_scope.model(),
                        };
                        for observer in observers {
                            observer.on_model_call(&event);
                        }
                    });
                }
                attempt_scope
            })
        });
        DiagnosticScope::sync_scope(scope.clone(), || this.future.poll(cx))
    }
}

/// Runs one retry/child model attempt under the next [`DiagnosticScope`] attempt and emits
/// [`ModelCallEvent`] for retries (`attempt > 1`) and child steps (`seq > 0`).
pub(crate) fn run_attempt<F: Future>(future: F) -> impl Future<Output = F::Output> {
    AttemptScopeFuture {
        future,
        scope: None,
    }
}
