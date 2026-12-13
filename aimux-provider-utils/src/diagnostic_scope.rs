//! Task-local transport correlation scope (`DiagnosticScope`, RFC-0044 §4.2).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use futures::Stream;

pub use crate::exchange_meta::{DiagnosticModel, ExchangeMeta, ExchangePhase, ModelCallAttempt};
use crate::fetch_observer::FetchObserver;

fn empty_observers() -> Arc<[Arc<dyn FetchObserver>]> {
    static EMPTY: OnceLock<Arc<[Arc<dyn FetchObserver>]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn observer_addr_eq(a: &Arc<dyn FetchObserver>, b: &Arc<dyn FetchObserver>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

fn dedup_observers(observers: Arc<[Arc<dyn FetchObserver>]>) -> Arc<[Arc<dyn FetchObserver>]> {
    let has_dup = (0..observers.len()).any(|i| {
        observers[i + 1..]
            .iter()
            .any(|o| observer_addr_eq(&observers[i], o))
    });
    if !has_dup {
        return observers;
    }
    let mut unique: Vec<Arc<dyn FetchObserver>> = Vec::with_capacity(observers.len());
    for observer in observers.iter() {
        if !unique
            .iter()
            .any(|existing| observer_addr_eq(existing, observer))
        {
            unique.push(Arc::clone(observer));
        }
    }
    Arc::from(unique)
}

pub(crate) struct ScopeCloseGuard {
    on_close: Option<Box<dyn FnOnce() + Send + Sync>>,
    _prev: Option<Arc<ScopeCloseGuard>>,
}

impl Drop for ScopeCloseGuard {
    fn drop(&mut self) {
        if let Some(on_close) = self.on_close.take() {
            on_close();
        }
    }
}

/// Task-local diagnostic scope for transport-leaf correlation and observation.
#[derive(Clone)]
pub struct DiagnosticScope {
    call_id: Arc<str>,
    parent_call_id: Option<Arc<str>>,
    operation: Option<Arc<str>>,
    phase: ExchangePhase,
    seq: u64,
    attempt: u32,
    parent: Option<ModelCallAttempt>,
    step_label: Option<Arc<str>>,
    model: Option<DiagnosticModel>,
    seq_allocator: Arc<AtomicU64>,
    attempt_allocator: Arc<AtomicU32>,
    exchange_index: Arc<AtomicU32>,
    inherited_observer_count: usize,
    observers: Arc<[Arc<dyn FetchObserver>]>,
    close_guard: Option<Arc<ScopeCloseGuard>>,
    call_id_in_use: Arc<AtomicBool>,
}

impl DiagnosticScope {
    fn with_fresh_counters(
        call_id: Arc<str>,
        parent_call_id: Option<Arc<str>>,
        operation: Option<Arc<str>>,
        model: Option<DiagnosticModel>,
        inherited_observer_count: usize,
        observers: Arc<[Arc<dyn FetchObserver>]>,
        close_guard: Option<Arc<ScopeCloseGuard>>,
    ) -> Self {
        Self {
            call_id,
            parent_call_id,
            operation,
            phase: ExchangePhase::Model,
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model,
            seq_allocator: Arc::new(AtomicU64::new(0)),
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            inherited_observer_count,
            observers,
            close_guard,
            call_id_in_use: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Creates a root scope (`seq = 0`, `attempt = 1`) with host-attached `observers`.
    #[must_use]
    pub fn new(
        call_id: impl Into<Arc<str>>,
        observers: impl Into<Arc<[Arc<dyn FetchObserver>]>>,
    ) -> Self {
        let observers = dedup_observers(observers.into());
        let inherited = observers.len();
        Self::with_fresh_counters(call_id.into(), None, None, None, inherited, observers, None)
    }

    /// Creates a root scope with no attached observers.
    #[must_use]
    pub fn without_observers(call_id: impl Into<Arc<str>>) -> Self {
        Self::new(call_id, empty_observers())
    }

    /// Sets the parent operation `call_id` for a nested operation scope.
    #[must_use]
    pub fn with_parent_call_id(mut self, parent_call_id: impl Into<Arc<str>>) -> Self {
        self.parent_call_id = Some(parent_call_id.into());
        self
    }

    /// Sets the operation label (for example, `"language-model"` or `"decision"`).
    #[must_use]
    pub fn with_operation(mut self, operation: impl Into<Arc<str>>) -> Self {
        self.operation = Some(operation.into());
        self
    }

    /// Returns a derived scope tagged with `phase` sharing counters, observers, and close guard.
    #[must_use]
    pub fn with_phase(mut self, phase: ExchangePhase) -> Self {
        self.phase = phase;
        self
    }

    /// Sets the provider/model identity for this scope.
    #[must_use]
    pub fn with_model(
        mut self,
        provider: impl Into<Arc<str>>,
        model_id: impl Into<Arc<str>>,
    ) -> Self {
        self.model = Some(DiagnosticModel::new(provider, model_id));
        self
    }

    /// Returns a scope with `observer` in the inherited prefix (`[..inherited_observer_count]`),
    /// deduplicated by thin data pointer. If `observer` is already present in the operation-scoped
    /// suffix, it is relocated to the end of the inherited prefix without duplication (which moves
    /// its callback order ahead of remaining operation-scoped observers).
    #[must_use]
    pub fn with_additional_observer(mut self, observer: Arc<dyn FetchObserver>) -> Self {
        let prefix = self.inherited_observer_count;
        if self.observers[..prefix]
            .iter()
            .any(|existing| observer_addr_eq(existing, &observer))
        {
            return self;
        }
        if let Some(rel) = self.observers[prefix..]
            .iter()
            .position(|existing| observer_addr_eq(existing, &observer))
        {
            let pos = prefix + rel;
            let mut combined: Vec<Arc<dyn FetchObserver>> =
                self.observers.iter().cloned().collect();
            let promoted = combined.remove(pos);
            combined.insert(prefix, promoted);
            self.observers = Arc::from(combined);
            self.inherited_observer_count += 1;
            return self;
        }
        let mut combined = Vec::with_capacity(self.observers.len() + 1);
        combined.extend(self.observers[..prefix].iter().cloned());
        combined.push(observer);
        combined.extend(self.observers[prefix..].iter().cloned());
        self.observers = Arc::from(combined);
        self.inherited_observer_count += 1;
        self
    }

    /// Appends operation-scoped observers after the inherited prefix, deduplicated by thin data
    /// pointer. Truncated on [`Self::nested`].
    #[must_use]
    pub fn with_operation_observers(mut self, additional: &[Arc<dyn FetchObserver>]) -> Self {
        if additional.is_empty()
            || additional
                .iter()
                .all(|cand| self.observers.iter().any(|o| observer_addr_eq(o, cand)))
        {
            return self;
        }
        let mut combined = Vec::with_capacity(self.observers.len() + additional.len());
        combined.extend(self.observers.iter().cloned());
        for cand in additional {
            if !combined.iter().any(|o| observer_addr_eq(o, cand)) {
                combined.push(Arc::clone(cand));
            }
        }
        self.observers = Arc::from(combined);
        self
    }

    /// Binds a composable RAII close callback to this scope value without mutating outer scopes.
    #[must_use]
    pub fn with_on_close(mut self, on_close: impl FnOnce() + Send + Sync + 'static) -> Self {
        let prev = self.close_guard.take();
        self.close_guard = Some(Arc::new(ScopeCloseGuard {
            on_close: Some(Box::new(on_close)),
            _prev: prev,
        }));
        self
    }

    /// Advances the per-`seq` attempt counter (`1, 2, ...`). Attempt 1 reuses `(seq, 1)`'s
    /// `exchange_index` counter so `Prepare` and attempt 1 exchanges stay strictly monotonic.
    #[must_use]
    pub fn next_attempt(&self) -> Self {
        let attempt = self.attempt_allocator.fetch_add(1, Ordering::AcqRel) + 1;
        let exchange_index = if attempt == 1 && self.attempt == 1 {
            Arc::clone(&self.exchange_index)
        } else {
            Arc::new(AtomicU32::new(0))
        };
        Self {
            attempt: attempt.max(1),
            exchange_index,
            ..self.clone()
        }
    }

    /// Derives a fresh operation frame keeping `call_id`, `parent_call_id`, `observers`,
    /// `inherited_observer_count`, and `close_guard`, while resetting `seq`, `attempt`,
    /// `parent`, `step_label`, `phase`, and all atomic counters so serial operations sharing an
    /// outer scope do not inherit earlier attempt or exchange counts.
    #[must_use]
    pub fn for_operation(&self, operation: impl Into<Arc<str>>, model: DiagnosticModel) -> Self {
        Self::with_fresh_counters(
            Arc::clone(&self.call_id),
            self.parent_call_id.clone(),
            Some(operation.into()),
            Some(model),
            self.inherited_observer_count,
            Arc::clone(&self.observers),
            self.close_guard.clone(),
        )
    }

    /// Derives a fresh operation frame for an outer scope (`operation().is_none()`).
    ///
    /// Claims `self.call_id` for the first in-flight operation (releasing the claim
    /// when the returned frame's close guard drops) and falls back to `fallback_call_id`
    /// for any overlapping concurrent operation so `call_id`-keyed observers do not collide.
    #[must_use]
    pub fn for_operation_or_fresh(
        &self,
        operation: impl Into<Arc<str>>,
        model: DiagnosticModel,
        fallback_call_id: impl FnOnce() -> Arc<str>,
    ) -> Self {
        let claimed = self
            .call_id_in_use
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        let call_id = if claimed {
            Arc::clone(&self.call_id)
        } else {
            fallback_call_id()
        };
        let mut frame = Self::with_fresh_counters(
            call_id,
            self.parent_call_id.clone(),
            Some(operation.into()),
            Some(model),
            self.inherited_observer_count,
            Arc::clone(&self.observers),
            self.close_guard.clone(),
        );
        if claimed {
            let flag = Arc::clone(&self.call_id_in_use);
            frame = frame.with_on_close(move || {
                flag.store(false, Ordering::Release);
            });
        }
        frame
    }

    /// Derives a nested operation scope (`parent_call_id = Some(self.call_id)`), inheriting only
    /// `observers[..inherited_observer_count]` and clearing `close_guard`.
    #[must_use]
    pub fn nested(&self, call_id: impl Into<Arc<str>>) -> Self {
        let inherited = self.inherited_observer_count;
        let observers = if inherited == 0 {
            empty_observers()
        } else if inherited == self.observers.len() {
            Arc::clone(&self.observers)
        } else {
            Arc::from(&self.observers[..inherited])
        };
        Self::with_fresh_counters(
            call_id.into(),
            Some(Arc::clone(&self.call_id)),
            None,
            None,
            inherited,
            observers,
            None,
        )
    }

    /// Derives a child scope for a composite step or batch/poll phase, sharing `close_guard`.
    #[must_use]
    pub fn child(&self, step_label: impl Into<Arc<str>>, model: DiagnosticModel) -> Self {
        let seq = self.seq_allocator.fetch_add(1, Ordering::AcqRel) + 1;
        Self {
            seq,
            attempt: 1,
            parent: Some(self.model_call()),
            step_label: Some(step_label.into()),
            model: Some(model),
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            ..self.clone()
        }
    }

    /// Atomically allocates the next 1-based `exchange_index` within the
    /// current `(seq, attempt)` and returns an immutable [`ExchangeMeta`].
    #[must_use]
    pub fn next_exchange_meta(&self) -> ExchangeMeta {
        let exchange_index = self.exchange_index.fetch_add(1, Ordering::AcqRel) + 1;
        ExchangeMeta {
            call_id: Arc::clone(&self.call_id),
            parent_call_id: self.parent_call_id.clone(),
            operation: self.operation.clone(),
            phase: self.phase,
            model_call: self.model_call(),
            parent: self.parent,
            step_label: self.step_label.clone(),
            model: self.model.clone(),
            exchange_index,
        }
    }

    #[must_use]
    pub fn call_id(&self) -> &str {
        &self.call_id
    }
    #[must_use]
    pub fn parent_call_id(&self) -> Option<&str> {
        self.parent_call_id.as_deref()
    }
    #[must_use]
    pub fn operation(&self) -> Option<&str> {
        self.operation.as_deref()
    }
    #[must_use]
    pub fn phase(&self) -> ExchangePhase {
        self.phase
    }
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
    #[must_use]
    pub fn model_call(&self) -> ModelCallAttempt {
        ModelCallAttempt {
            seq: self.seq,
            attempt: self.attempt,
        }
    }
    #[must_use]
    pub fn parent(&self) -> Option<ModelCallAttempt> {
        self.parent
    }
    #[must_use]
    pub fn step_label(&self) -> Option<&str> {
        self.step_label.as_deref()
    }
    #[must_use]
    pub fn model(&self) -> Option<&DiagnosticModel> {
        self.model.as_ref()
    }
    #[must_use]
    pub fn observers(&self) -> &[Arc<dyn FetchObserver>] {
        &self.observers
    }
    #[must_use]
    pub fn inherited_observer_count(&self) -> usize {
        self.inherited_observer_count
    }
    #[must_use]
    pub fn has_observers(&self) -> bool {
        !self.observers.is_empty()
    }
    #[must_use]
    pub(crate) fn observers_arc(&self) -> Arc<[Arc<dyn FetchObserver>]> {
        Arc::clone(&self.observers)
    }
    #[must_use]
    pub(crate) fn close_guard_arc(&self) -> Option<Arc<ScopeCloseGuard>> {
        self.close_guard.clone()
    }
}

impl fmt::Debug for DiagnosticScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiagnosticScope")
            .field("call_id", &self.call_id)
            .field("parent_call_id", &self.parent_call_id)
            .field("operation", &self.operation)
            .field("phase", &self.phase)
            .field("seq", &self.seq)
            .field("attempt", &self.attempt)
            .field("parent", &self.parent)
            .field("step_label", &self.step_label)
            .field("model", &self.model)
            .field("observer_count", &self.observers.len())
            .finish()
    }
}

tokio::task_local! {
    static CURRENT_SCOPE: Option<DiagnosticScope>;
}

impl DiagnosticScope {
    /// Returns the active diagnostic scope for the current task, or `None`
    /// outside a scope or inside an explicit `None` scope.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT_SCOPE.try_with(Clone::clone).ok().flatten()
    }

    /// Runs `future` with `scope` as the current task-local diagnostic scope.
    /// Passing `None` hides an enclosing scope.
    pub fn scope<F: Future>(scope: Option<Self>, future: F) -> impl Future<Output = F::Output> {
        CURRENT_SCOPE.scope(scope, future)
    }

    /// Synchronously runs `f` with `scope` bound as the current task-local diagnostic scope.
    pub fn sync_scope<R>(scope: Option<Self>, f: impl FnOnce() -> R) -> R {
        CURRENT_SCOPE.sync_scope(scope, f)
    }

    /// Wraps `stream` so `scope` is active during each `poll_next`.
    ///
    /// Note that already-open HTTP response streams observed by
    /// [`crate::ObservedFetch`] capture their [`ExchangeMeta`] and observers at
    /// request start and do not depend on `scope_stream`; this helper is only
    /// needed for streams that initiate new outbound calls while being polled.
    pub fn scope_stream<S: Stream + Unpin>(
        scope: Option<Self>,
        stream: S,
    ) -> ScopedDiagnosticStream<S> {
        ScopedDiagnosticStream { scope, stream }
    }
}

/// A stream polled with a bound [`DiagnosticScope`].
pub struct ScopedDiagnosticStream<S> {
    scope: Option<DiagnosticScope>,
    stream: S,
}

impl<S: Stream + Unpin> Stream for ScopedDiagnosticStream<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        CURRENT_SCOPE.sync_scope(this.scope.clone(), || {
            Pin::new(&mut this.stream).poll_next(cx)
        })
    }
}
