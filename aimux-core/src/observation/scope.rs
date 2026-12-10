//! Task-local `CallScope`, zero-overhead scope futures, and process-unique call IDs.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use pin_project_lite::pin_project;

use aimux_provider_utils::DiagnosticScope;

use super::{CallObserver, CallTargetRef};

pub(super) fn empty_call_observers() -> Arc<[Arc<dyn CallObserver>]> {
    static EMPTY: OnceLock<Arc<[Arc<dyn CallObserver>]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn call_observer_addr_eq(a: &Arc<dyn CallObserver>, b: &Arc<dyn CallObserver>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

fn dedup_call_observers(observers: Arc<[Arc<dyn CallObserver>]>) -> Arc<[Arc<dyn CallObserver>]> {
    let has_dup = (0..observers.len()).any(|i| {
        observers[i + 1..]
            .iter()
            .any(|o| call_observer_addr_eq(&observers[i], o))
    });
    if !has_dup {
        return observers;
    }
    let mut unique: Vec<Arc<dyn CallObserver>> = Vec::with_capacity(observers.len());
    for observer in observers.iter() {
        if !unique
            .iter()
            .any(|existing| call_observer_addr_eq(existing, observer))
        {
            unique.push(Arc::clone(observer));
        }
    }
    Arc::from(unique)
}

#[derive(Clone)]
pub(super) enum CallScopeState {
    Active {
        observers: Arc<[Arc<dyn CallObserver>]>,
        target_ref: Option<Arc<CallTargetRef>>,
    },
    Silenced,
}

/// Task-local scope carrying active [`CallObserver`]s and an optional [`CallTargetRef`].
#[derive(Clone)]
pub struct CallScope {
    pub(super) state: CallScopeState,
}

tokio::task_local! {
    static CURRENT_CALL_SCOPE: Option<CallScope>;
}

impl CallScope {
    /// Creates an active scope with `observers`, deduplicated by thin data pointer.
    #[must_use]
    pub fn new(observers: impl Into<Arc<[Arc<dyn CallObserver>]>>) -> Self {
        Self {
            state: CallScopeState::Active {
                observers: dedup_call_observers(observers.into()),
                target_ref: None,
            },
        }
    }

    /// Creates an explicitly silenced scope that suppresses both outer [`CallScope`] and
    /// outer [`DiagnosticScope`] observers.
    #[must_use]
    pub fn none() -> Self {
        Self {
            state: CallScopeState::Silenced,
        }
    }

    /// Attaches a host-provided [`CallTargetRef`] to an active scope (no-op when silenced).
    #[must_use]
    pub fn with_target_ref(mut self, target_ref: CallTargetRef) -> Self {
        if let CallScopeState::Active {
            target_ref: slot, ..
        } = &mut self.state
        {
            *slot = Some(Arc::new(target_ref));
        }
        self
    }

    /// Appends `observer` (deduplicated by thin data pointer). Upgrades [`Self::none`] to an
    /// active scope containing `[observer]`.
    #[must_use]
    pub fn with_additional_observer(self, observer: Arc<dyn CallObserver>) -> Self {
        match self.state {
            CallScopeState::Silenced => Self {
                state: CallScopeState::Active {
                    observers: Arc::from([observer]),
                    target_ref: None,
                },
            },
            CallScopeState::Active {
                observers,
                target_ref,
            } => {
                if observers
                    .iter()
                    .any(|existing| call_observer_addr_eq(existing, &observer))
                {
                    return Self {
                        state: CallScopeState::Active {
                            observers,
                            target_ref,
                        },
                    };
                }
                let mut combined = Vec::with_capacity(observers.len() + 1);
                combined.extend(observers.iter().cloned());
                combined.push(observer);
                Self {
                    state: CallScopeState::Active {
                        observers: Arc::from(combined),
                        target_ref,
                    },
                }
            }
        }
    }

    /// Returns the active [`CallScope`] for the current task, if any.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT_CALL_SCOPE.try_with(Clone::clone).ok().flatten()
    }

    /// Runs `future` with `self` as the current task-local [`CallScope`].
    /// When `self` is [`Self::none`], also clears the task-local [`DiagnosticScope`].
    pub fn scope<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        let clear = matches!(self.state, CallScopeState::Silenced);
        CURRENT_CALL_SCOPE.scope(Some(self), MaybeClearDiag { clear, future })
    }
}

pub(super) fn with_current_call_observers(f: impl FnOnce(&[Arc<dyn CallObserver>])) {
    let _ = CURRENT_CALL_SCOPE.try_with(|slot| {
        if let Some(CallScope {
            state: CallScopeState::Active { observers, .. },
        }) = slot
            && !observers.is_empty()
        {
            f(observers);
        }
    });
}

pub(super) fn sync_call_scope<R>(scope: Option<CallScope>, f: impl FnOnce() -> R) -> R {
    match scope {
        Some(scope) => CURRENT_CALL_SCOPE.sync_scope(Some(scope), f),
        None => f(),
    }
}

pin_project! {
    struct MaybeClearDiag<F> {
        #[pin]
        future: F,
        clear: bool,
    }
}

impl<F: Future> Future for MaybeClearDiag<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if *this.clear {
            DiagnosticScope::sync_scope(None, || this.future.poll(cx))
        } else {
            this.future.poll(cx)
        }
    }
}

pin_project! {
    struct MaybeScopeCall<F> {
        #[pin]
        future: F,
        scope: Option<CallScope>,
    }
}

impl<F: Future> Future for MaybeScopeCall<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        match this.scope {
            Some(scope) => {
                CURRENT_CALL_SCOPE.sync_scope(Some(scope.clone()), || this.future.poll(cx))
            }
            None => this.future.poll(cx),
        }
    }
}

static CALL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Process-unique call identifier (`call-{unix_nanos}-{seq}`).
pub(crate) fn new_call_id() -> String {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("call-{ns}-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn scope_call<F: Future>(
    scope: Option<CallScope>,
    future: F,
) -> impl Future<Output = F::Output> {
    MaybeScopeCall { scope, future }
}
