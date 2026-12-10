//! Per-`Owner` devtools state (`Recorder` + `SessionTracker` + `ActiveSessions`)
//! stored on [`crate::handle::HandleRegistry`] (RFC-0051 C5b; closes RFC-0039 Gap G-a).

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use aimux_core::observation::{CallObserver, CallScope, CallTargetRef};
use aimux_devtools::devtools::{ActiveSessions, Devtools, SessionTracker};
use aimux_devtools::recording::Recorder;

use crate::dispatch::Target;
use crate::handle::{HandleRegistry, Owner};

struct OwnerDevtoolsState {
    recorder: Option<Arc<dyn Recorder>>,
    session: Option<Arc<SessionTracker>>,
    active_sessions: ActiveSessions,
    cached: Option<Devtools>,
}

impl OwnerDevtoolsState {
    fn new() -> Self {
        Self {
            recorder: None,
            session: None,
            active_sessions: ActiveSessions::new(),
            cached: None,
        }
    }

    fn rebuild(&mut self) {
        if self.recorder.is_none() && self.session.is_none() {
            self.cached = None;
            return;
        }
        let mut builder = Devtools::builder().active_sessions(self.active_sessions.clone());
        if let Some(recorder) = &self.recorder {
            builder = builder.recorder(Arc::clone(recorder));
        }
        if let Some(session) = &self.session {
            builder = builder.session_tracker(Arc::clone(session));
        }
        self.cached = Some(builder.build());
    }
}

pub(crate) struct RemovedOwnerDevtools {
    _recorder: Option<Arc<dyn Recorder>>,
    _session: Option<Arc<SessionTracker>>,
    _cached: Option<Devtools>,
}

#[derive(Default)]
pub(crate) struct OwnerDevtoolsTable {
    owners: Mutex<HashMap<Owner, OwnerDevtoolsState>>,
    active_owners: AtomicUsize,
}

impl OwnerDevtoolsTable {
    fn sync_active_count(&self, had_cached: bool, has_cached: bool) {
        match (had_cached, has_cached) {
            (false, true) => {
                self.active_owners.fetch_add(1, Ordering::AcqRel);
            }
            (true, false) => {
                self.active_owners.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    pub(crate) fn attach_recorder(
        &self,
        owner: Owner,
        recorder: Arc<dyn Recorder>,
    ) -> (Option<Arc<dyn Recorder>>, Option<Devtools>) {
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        let state = owners.entry(owner).or_insert_with(OwnerDevtoolsState::new);
        let had_cached = state.cached.is_some();
        let previous_recorder = state.recorder.replace(recorder);
        let previous_cached = state.cached.take();
        state.rebuild();
        self.sync_active_count(had_cached, state.cached.is_some());
        (previous_recorder, previous_cached)
    }

    pub(crate) fn detach_recorder_if(
        &self,
        owner: Owner,
        expected: &Arc<dyn Recorder>,
    ) -> (Option<Arc<dyn Recorder>>, Option<Devtools>) {
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(state) = owners.get_mut(&owner) else {
            return (None, None);
        };
        if !state
            .recorder
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, expected))
        {
            return (None, None);
        }
        let had_cached = state.cached.is_some();
        let removed = state.recorder.take();
        let previous_cached = state.cached.take();
        state.rebuild();
        self.sync_active_count(had_cached, state.cached.is_some());
        (removed, previous_cached)
    }

    pub(crate) fn attach_session(
        &self,
        owner: Owner,
        tracker: Arc<SessionTracker>,
    ) -> (Option<Arc<SessionTracker>>, Option<Devtools>) {
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        let state = owners.entry(owner).or_insert_with(OwnerDevtoolsState::new);
        let had_cached = state.cached.is_some();
        let previous_session = state.session.replace(tracker);
        let previous_cached = state.cached.take();
        state.rebuild();
        self.sync_active_count(had_cached, state.cached.is_some());
        (previous_session, previous_cached)
    }

    pub(crate) fn active_sessions(&self, owner: Owner) -> ActiveSessions {
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners
            .entry(owner)
            .or_insert_with(OwnerDevtoolsState::new)
            .active_sessions
            .clone()
    }

    pub(crate) fn observer(&self, owner: Owner) -> Option<Arc<dyn CallObserver>> {
        if self.active_owners.load(Ordering::Acquire) == 0 {
            return None;
        }
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners
            .get(&owner)
            .and_then(|state| state.cached.as_ref())
            .map(Devtools::observer)
    }

    pub(crate) fn recorder(&self, owner: Owner) -> Option<Arc<dyn Recorder>> {
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(&owner).and_then(|state| state.recorder.clone())
    }

    pub(crate) fn session_tracker(&self, owner: Owner) -> Option<Arc<SessionTracker>> {
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(&owner).and_then(|state| state.session.clone())
    }

    pub(crate) fn remove_owner(&self, owner: Owner) -> Option<RemovedOwnerDevtools> {
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.remove(&owner).map(|state| {
            self.sync_active_count(state.cached.is_some(), false);
            RemovedOwnerDevtools {
                _recorder: state.recorder,
                _session: state.session,
                _cached: state.cached,
            }
        })
    }
}

pub(crate) fn target_ref_for(owner: Owner, target: &Target) -> Option<CallTargetRef> {
    match target {
        Target::Handle(entry) => crate::ops::registry::single_target_ref(owner, entry),
        Target::Global => None,
    }
}

/// Captures a [`CallScope`] for stream setup futures that outlive the current call frame.
pub(crate) fn capture_owner_call_scope(
    owner: Owner,
    target_ref: Option<CallTargetRef>,
) -> Option<CallScope> {
    let owner_obs = HandleRegistry::global().owner_observer(owner);
    match (CallScope::current(), owner_obs, target_ref) {
        (None, None, _) => None,
        (Some(outer), Some(obs), Some(tref)) => {
            Some(outer.with_additional_observer(obs).with_target_ref(tref))
        }
        (Some(outer), Some(obs), None) => Some(outer.with_additional_observer(obs)),
        (Some(outer), None, Some(tref)) => Some(outer.with_target_ref(tref)),
        (Some(outer), None, None) => Some(outer),
        (None, Some(obs), Some(tref)) => Some(CallScope::new(vec![obs]).with_target_ref(tref)),
        (None, Some(obs), None) => Some(CallScope::new(vec![obs])),
    }
}

/// Runs `future` under the owner's attached [`Devtools`] and optional single-source
/// [`CallTargetRef`], staying on the bare zero-scope path when neither the owner nor
/// an outer caller has observers attached.
pub(crate) async fn scope_owner_call<F: Future>(
    owner: Owner,
    target_ref: Option<CallTargetRef>,
    future: F,
) -> F::Output {
    let owner_obs = HandleRegistry::global().owner_observer(owner);
    let scope = match (CallScope::current(), owner_obs, target_ref) {
        (None, None, _) | (Some(_), None, None) => return future.await,
        (Some(outer), Some(obs), Some(tref)) => {
            outer.with_additional_observer(obs).with_target_ref(tref)
        }
        (Some(outer), Some(obs), None) => outer.with_additional_observer(obs),
        (Some(outer), None, Some(tref)) => outer.with_target_ref(tref),
        (None, Some(obs), Some(tref)) => CallScope::new(vec![obs]).with_target_ref(tref),
        (None, Some(obs), None) => CallScope::new(vec![obs]),
    };
    scope.scope(future).await
}
