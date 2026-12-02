//! Task-local transport correlation scope (`DiagnosticScope`, RFC-0044 §4.2).
//!
//! Separate from `OperationSettings` (which is serializable/comparable call
//! configuration): `DiagnosticScope` carries immutable operation correlation
//! metadata, per-`(seq, attempt)` atomic exchange counters, and the immutable
//! slice of [`FetchObserver`]s attached to the active operation.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use futures::Stream;

use crate::fetch_observer::FetchObserver;

/// Identifies one logical model-call attempt within an operation
/// (`(seq, attempt)` in RFC-0044 §4.2 and RFC-0048 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelCallAttempt {
    /// Logical model call sequence within the operation (`0` for the root
    /// operation; `1, 2, ...` for composite children such as Router or MoA).
    pub seq: u64,
    /// 1-based retry attempt within `seq`.
    pub attempt: u32,
}

/// Phase of an HTTP exchange relative to the enclosing operation
/// (RFC-0048 §3: `"prepare" | "model" | "auxiliary"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExchangePhase {
    /// Pre-model preparation (for example, prompt asset downloads).
    Prepare,
    /// Primary model invocation exchange.
    #[default]
    Model,
    /// Auxiliary exchange (for example, credential fetch or model discovery).
    Auxiliary,
}

/// Provider/model identity visible to transport observers (RFC-0048 §3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiagnosticModel {
    pub provider: Arc<str>,
    pub model_id: Arc<str>,
}

impl DiagnosticModel {
    #[must_use]
    pub fn new(provider: impl Into<Arc<str>>, model_id: impl Into<Arc<str>>) -> Self {
        Self {
            provider: provider.into(),
            model_id: model_id.into(),
        }
    }
}

/// Immutable correlation snapshot captured when a leaf HTTP exchange starts.
///
/// Captured once in [`crate::ObservedFetch`] and moved into the response body
/// stream wrapper so chunk and terminal callbacks never depend on the polling
/// task's task-local scope (RFC-0044 §3.5 / §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeMeta {
    pub call_id: Arc<str>,
    /// Enclosing operation `call_id` when this exchange belongs to a nested
    /// operation (for example a tool-call repair running inside a generation).
    pub parent_call_id: Option<Arc<str>>,
    /// Enclosing Core operation name (for example `"language-model"` or
    /// `"decision"`) for transport-level telemetry and diagnostics.
    pub operation: Option<Arc<str>>,
    pub phase: ExchangePhase,
    pub model_call: ModelCallAttempt,
    pub parent: Option<ModelCallAttempt>,
    pub step_label: Option<Arc<str>>,
    pub model: Option<DiagnosticModel>,
    /// 1-based exchange index within `model_call` (each redirect hop increments
    /// independently).
    pub exchange_index: u32,
}

impl ExchangeMeta {
    /// Formats `"<seq>.<attempt>.<exchange_index>"` (RFC-0048 §3 `exchangeId`).
    #[must_use]
    pub fn exchange_id(&self) -> String {
        format!(
            "{}.{}.{}",
            self.model_call.seq, self.model_call.attempt, self.exchange_index
        )
    }
}

fn empty_observers() -> Arc<[Arc<dyn FetchObserver>]> {
    static EMPTY: OnceLock<Arc<[Arc<dyn FetchObserver>]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// Task-local diagnostic scope for transport-leaf correlation and observation.
///
/// Cloning is O(1) (reference-counted fields only, no `Vec` allocation on the
/// read path). Each `(seq, attempt)` owns an independent atomic `exchange_index`
/// counter so concurrent composite siblings or consecutive retry attempts never
/// interfere with one another.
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
    observers: Arc<[Arc<dyn FetchObserver>]>,
}

impl DiagnosticScope {
    /// Creates a root scope (`seq = 0`, `attempt = 1`) with `observers`.
    #[must_use]
    pub fn new(
        call_id: impl Into<Arc<str>>,
        observers: impl Into<Arc<[Arc<dyn FetchObserver>]>>,
    ) -> Self {
        Self {
            call_id: call_id.into(),
            parent_call_id: None,
            operation: None,
            phase: ExchangePhase::Model,
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: None,
            seq_allocator: Arc::new(AtomicU64::new(0)),
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            observers: observers.into(),
        }
    }

    /// Creates a root scope with no attached observers (triggers the zero-copy
    /// passthrough fast path in [`crate::ObservedFetch`]).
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

    /// Returns a derived scope tagged with `phase` sharing the same counters
    /// and observers.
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

    /// Returns a scope carrying all current observers plus `observer`.
    #[must_use]
    pub fn with_additional_observer(mut self, observer: Arc<dyn FetchObserver>) -> Self {
        let mut combined = Vec::with_capacity(self.observers.len() + 1);
        combined.extend(self.observers.iter().cloned());
        combined.push(observer);
        self.observers = Arc::from(combined);
        self
    }

    /// Advances the per-`seq` attempt counter (`1, 2, ...`) and returns a
    /// derived scope for that attempt with a fresh `exchange_index` counter.
    #[must_use]
    pub fn next_attempt(&self) -> Self {
        let attempt = self.attempt_allocator.fetch_add(1, Ordering::AcqRel) + 1;
        self.for_attempt(attempt)
    }

    #[must_use]
    fn for_attempt(&self, attempt: u32) -> Self {
        Self {
            call_id: Arc::clone(&self.call_id),
            parent_call_id: self.parent_call_id.clone(),
            operation: self.operation.clone(),
            phase: self.phase,
            seq: self.seq,
            attempt: attempt.max(1),
            parent: self.parent,
            step_label: self.step_label.clone(),
            model: self.model.clone(),
            seq_allocator: Arc::clone(&self.seq_allocator),
            attempt_allocator: Arc::clone(&self.attempt_allocator),
            exchange_index: Arc::new(AtomicU32::new(0)),
            observers: Arc::clone(&self.observers),
        }
    }

    /// Derives a nested operation scope with a fresh `call_id`, recording
    /// `parent_call_id` as this scope's `call_id` and inheriting its observers.
    ///
    /// Resets `seq = 0`, `attempt = 1`, and allocates fresh sequence/attempt/
    /// exchange counters for the nested operation.
    #[must_use]
    pub fn nested(&self, call_id: impl Into<Arc<str>>) -> Self {
        Self {
            call_id: call_id.into(),
            parent_call_id: Some(Arc::clone(&self.call_id)),
            operation: None,
            phase: ExchangePhase::Model,
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: None,
            seq_allocator: Arc::new(AtomicU64::new(0)),
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            observers: Arc::clone(&self.observers),
        }
    }

    /// Derives a child scope for a composite step (Router child, MoA reference,
    /// or MoA aggregator).
    ///
    /// Allocates a new `seq` from the root sequence allocator, records the
    /// parent `(seq, attempt)`, and resets local `attempt` and `exchange_index`
    /// counters so concurrent siblings cannot interfere with each other.
    #[must_use]
    pub fn child(&self, step_label: impl Into<Arc<str>>, model: DiagnosticModel) -> Self {
        let seq = self.seq_allocator.fetch_add(1, Ordering::AcqRel) + 1;
        Self {
            call_id: Arc::clone(&self.call_id),
            parent_call_id: self.parent_call_id.clone(),
            operation: self.operation.clone(),
            phase: self.phase,
            seq,
            attempt: 1,
            parent: Some(self.model_call()),
            step_label: Some(step_label.into()),
            model: Some(model),
            seq_allocator: Arc::clone(&self.seq_allocator),
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            observers: Arc::clone(&self.observers),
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
    pub fn has_observers(&self) -> bool {
        !self.observers.is_empty()
    }

    #[must_use]
    pub(crate) fn observers_arc(&self) -> Arc<[Arc<dyn FetchObserver>]> {
        Arc::clone(&self.observers)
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
    pub async fn scope<F: Future>(scope: Option<Self>, future: F) -> F::Output {
        CURRENT_SCOPE.scope(scope, future).await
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
