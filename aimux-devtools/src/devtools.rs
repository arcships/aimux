//! Explicit, zero-global devtools composition (`Devtools`, `RecorderObserver`,
//! `SessionTracker`, `ActiveSessions`, RFC-0051).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider_utils::{FetchObserver, redact_json};

use crate::recording::{
    OutcomeRecord, OutcomeStatus, ProviderRecord, Recorder, RecorderFetchObserver, RecordingError,
};
use crate::session::{SessionCall, SessionInferer, SessionSource, SessionStore};
use crate::trace::{TraceMiddleware, TraceOptions};
use aimux_core::observation::{
    CallFinishEvent, CallInput, CallInputEvent, CallObserver, CallOutcome, CallScope,
    CallStartEvent, OperationKind,
};

/// Concurrency-safe map of in-flight `call_id -> resolved_session_id`.
///
/// Entries are inserted in [`CallObserver::on_call_input`] and removed
/// unconditionally in [`CallObserver::on_transport_closed`] (including panic
/// unwinds), preventing unbounded growth and avoiding exposing raw locks across
/// `.await` points.
#[derive(Clone, Default)]
pub struct ActiveSessions(Arc<Mutex<HashMap<String, String>>>);

impl ActiveSessions {
    /// Creates an empty active-session lookup table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the resolved session id for an in-flight `call_id`, if present.
    #[must_use]
    pub fn get(&self, call_id: &str) -> Option<String> {
        self.lock().get(call_id).cloned()
    }

    /// Returns the number of currently active tracked calls.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Returns `true` when no calls are currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn insert(&self, call_id: String, session_id: String) {
        self.lock().insert(call_id, session_id);
    }

    pub(crate) fn remove(&self, call_id: &str) {
        self.lock().remove(call_id);
    }
}

/// Scoped session tracker combining a [`SessionStore`] and optional prompt-prefix
/// [`SessionInferer`].
///
/// When `infer` is `false`, no inferer mutex is allocated or locked and prompts
/// are never cloned.
pub struct SessionTracker {
    store: Arc<SessionStore>,
    inferer: Option<Mutex<SessionInferer>>,
    active_sessions: ActiveSessions,
}

impl SessionTracker {
    /// Creates a new session tracker over `store`, enabling prompt-prefix
    /// inference only when `infer` is `true`.
    #[must_use]
    pub fn new(store: Arc<SessionStore>, infer: bool) -> Self {
        Self {
            store,
            inferer: infer.then(|| Mutex::new(SessionInferer::new(true))),
            active_sessions: ActiveSessions::new(),
        }
    }

    /// Shares an explicit [`ActiveSessions`] lookup table for standalone
    /// [`CallObserver`] usage.
    #[must_use]
    pub fn with_active_sessions(mut self, active_sessions: ActiveSessions) -> Self {
        self.active_sessions = active_sessions;
        self
    }

    /// Returns the underlying [`SessionStore`].
    #[must_use]
    pub fn store(&self) -> &Arc<SessionStore> {
        &self.store
    }

    /// Returns whether prompt-prefix session inference is enabled.
    #[must_use]
    pub fn infer_enabled(&self) -> bool {
        self.inferer.is_some()
    }

    /// Returns a cloned handle to the active-session lookup table.
    #[must_use]
    pub fn active_sessions(&self) -> ActiveSessions {
        self.active_sessions.clone()
    }

    /// Resolves explicit or inferred session identity and appends the call to
    /// the [`SessionStore`]. Releases any inferer lock before locking the store.
    pub fn track(
        &self,
        call_id: &str,
        explicit_session_id: Option<&str>,
        prompt: &LanguageModelPrompt,
    ) -> Option<(String, SessionCall)> {
        let resolved = match &self.inferer {
            Some(inferer) => {
                let mut guard = inferer.lock().unwrap_or_else(PoisonError::into_inner);
                guard.resolve(explicit_session_id, prompt)
            }
            None => explicit_session_id.map(|id| (id.to_owned(), SessionSource::Explicit)),
        };
        let (session_id, source) = resolved?;
        let call = self.store.append(&session_id, Some(call_id), source);
        Some((session_id, call))
    }
}

impl CallObserver for SessionTracker {
    fn on_call_input(&self, event: &CallInputEvent<'_>) {
        if let CallInput::LanguageModel { options, settings } = &event.input
            && let Some((session_id, _)) = self.track(
                event.call_id,
                settings.session_id.as_deref(),
                &options.prompt,
            )
        {
            self.active_sessions
                .insert(event.call_id.to_owned(), session_id);
        }
    }

    fn on_transport_closed(&self, call_id: &str) {
        self.active_sessions.remove(call_id);
    }
}

struct ActiveRecordedCall {
    provider: String,
    model_id: String,
    input_recorded: bool,
}

/// [`CallObserver`] adapter bridging call-layer lifecycle events and leaf HTTP
/// exchanges into a schema-2 [`Recorder`].
pub struct RecorderObserver {
    recorder: Arc<dyn Recorder>,
    fetch_observer: Arc<RecorderFetchObserver>,
    calls: Mutex<HashMap<String, ActiveRecordedCall>>,
}

impl RecorderObserver {
    /// Creates an observer backed by `recorder` with one shared
    /// [`RecorderFetchObserver`].
    #[must_use]
    pub fn new(recorder: Arc<dyn Recorder>) -> Self {
        let fetch_observer = Arc::new(RecorderFetchObserver::for_devtools(Arc::clone(&recorder)));
        Self {
            recorder,
            fetch_observer,
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the underlying [`Recorder`].
    #[must_use]
    pub fn recorder(&self) -> &Arc<dyn Recorder> {
        &self.recorder
    }
}

impl CallObserver for RecorderObserver {
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> {
        Some(Arc::clone(&self.fetch_observer) as Arc<dyn FetchObserver>)
    }

    fn on_call_started(&self, event: &CallStartEvent<'_>) {
        if !matches!(
            event.operation,
            OperationKind::LanguageModel | OperationKind::Decision
        ) {
            return;
        }
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        calls.insert(
            event.call_id.to_owned(),
            ActiveRecordedCall {
                provider: event.model.provider.to_string(),
                model_id: event.model.model_id.to_string(),
                input_recorded: false,
            },
        );
    }

    fn on_call_input(&self, event: &CallInputEvent<'_>) {
        if !matches!(
            event.input,
            CallInput::LanguageModel { .. } | CallInput::Decision { .. }
        ) {
            return;
        }
        let Some((provider, model_id)) = ({
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls.get_mut(event.call_id).map(|entry| {
                entry.input_recorded = true;
                (entry.provider.clone(), entry.model_id.clone())
            })
        }) else {
            return;
        };
        match &event.input {
            CallInput::LanguageModel { options, settings } => {
                self.recorder.record_input_with_settings(
                    event.call_id,
                    options,
                    settings,
                    &provider,
                    &model_id,
                );
            }
            CallInput::Decision { options } => {
                self.recorder
                    .record_decision_input(event.call_id, options, &provider, &model_id);
            }
            _ => return,
        }
        self.recorder.record_provider(
            event.call_id,
            &ProviderRecord::from_model(&provider, &model_id),
        );
    }

    fn on_call_finished(&self, event: &CallFinishEvent<'_>) {
        let should_record = {
            let calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls
                .get(event.call_id)
                .is_some_and(|entry| entry.input_recorded)
        };
        if !should_record {
            return;
        }
        let outcome = match &event.outcome {
            CallOutcome::LanguageModel {
                finish_reason,
                usage,
            } => OutcomeRecord::success(*finish_reason, usage),
            CallOutcome::Decision { result } => OutcomeRecord {
                status: OutcomeStatus::Success,
                usage: serde_json::to_value(result.usage).ok(),
                decision_result: serde_json::to_value(result).ok().map(redact_json),
                ..Default::default()
            },
            CallOutcome::Error { error, usage } => {
                let mut record = OutcomeRecord::from_error(error);
                if let Some(usage) = usage {
                    record.usage = serde_json::to_value(usage).ok();
                }
                record
            }
            CallOutcome::Cancelled => OutcomeRecord {
                status: OutcomeStatus::Cancelled,
                ..Default::default()
            },
            CallOutcome::Incomplete => OutcomeRecord {
                status: OutcomeStatus::Incomplete,
                ..Default::default()
            },
            _ => return,
        };
        self.recorder.record_outcome(event.call_id, &outcome);
    }

    fn on_transport_closed(&self, call_id: &str) {
        let removed = {
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls.remove(call_id)
        };
        self.fetch_observer.clear_call(call_id);
        if removed.is_some_and(|entry| entry.input_recorded) {
            self.recorder.record_transport_closed(call_id);
        }
    }
}

struct DevtoolsInner {
    recorder: Option<RecorderObserver>,
    session: Option<Arc<SessionTracker>>,
    active_sessions: ActiveSessions,
}

impl CallObserver for DevtoolsInner {
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> {
        self.recorder
            .as_ref()
            .and_then(CallObserver::fetch_observer)
    }

    fn on_call_started(&self, event: &CallStartEvent<'_>) {
        if let Some(recorder) = &self.recorder {
            recorder.on_call_started(event);
        }
    }

    fn on_call_input(&self, event: &CallInputEvent<'_>) {
        if let Some(recorder) = &self.recorder {
            recorder.on_call_input(event);
        }
        if let CallInput::LanguageModel { options, settings } = &event.input
            && let Some(session) = &self.session
            && let Some((session_id, call)) = session.track(
                event.call_id,
                settings.session_id.as_deref(),
                &options.prompt,
            )
        {
            self.active_sessions
                .insert(event.call_id.to_owned(), session_id.clone());
            if let Some(recorder) = &self.recorder {
                recorder
                    .recorder()
                    .record_session(event.call_id, &session_id, call.step);
            }
        }
    }

    fn on_call_finished(&self, event: &CallFinishEvent<'_>) {
        if let Some(recorder) = &self.recorder {
            recorder.on_call_finished(event);
        }
    }

    fn on_transport_closed(&self, call_id: &str) {
        self.active_sessions.remove(call_id);
        if let Some(recorder) = &self.recorder {
            recorder.on_transport_closed(call_id);
        }
    }
}

/// Unified, zero-global coordinator for call recording, session tracking, and
/// cache-trace middleware wiring.
#[derive(Clone)]
pub struct Devtools {
    inner: Arc<DevtoolsInner>,
}

/// Builder for [`Devtools`].
#[derive(Default)]
pub struct DevtoolsBuilder {
    recorder: Option<Arc<dyn Recorder>>,
    session: Option<Arc<SessionTracker>>,
    active_sessions: Option<ActiveSessions>,
}

impl DevtoolsBuilder {
    /// Creates an empty builder with no recorder or session tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a [`Recorder`] to the built [`Devtools`].
    #[must_use]
    pub fn recorder(mut self, recorder: Arc<dyn Recorder>) -> Self {
        self.recorder = Some(recorder);
        self
    }
    /// Attaches a [`SessionStore`] with explicit prompt-prefix inference control.
    #[must_use]
    pub fn session_store(mut self, store: Arc<SessionStore>, infer: bool) -> Self {
        self.session = Some(Arc::new(SessionTracker::new(store, infer)));
        self
    }
    /// Attaches a pre-built [`SessionTracker`], preserving its inferer state.
    #[must_use]
    pub fn session_tracker(mut self, tracker: Arc<SessionTracker>) -> Self {
        self.session = Some(tracker);
        self
    }
    /// Reuses an existing [`ActiveSessions`] lookup table so previously created
    /// [`TraceMiddleware`] instances observe calls under this [`Devtools`].
    #[must_use]
    pub fn active_sessions(mut self, active_sessions: ActiveSessions) -> Self {
        self.active_sessions = Some(active_sessions);
        self
    }
    /// Finalizes the [`Devtools`] coordinator.
    #[must_use]
    pub fn build(self) -> Devtools {
        Devtools {
            inner: Arc::new(DevtoolsInner {
                recorder: self.recorder.map(RecorderObserver::new),
                session: self.session,
                active_sessions: self.active_sessions.unwrap_or_default(),
            }),
        }
    }
}

impl Devtools {
    /// Starts configuring a [`Devtools`] instance.
    #[must_use]
    pub fn builder() -> DevtoolsBuilder {
        DevtoolsBuilder::new()
    }

    /// Returns a reusable [`CallObserver`] backed by this [`Devtools`].
    #[must_use]
    pub fn observer(&self) -> Arc<dyn CallObserver> {
        Arc::clone(&self.inner) as Arc<dyn CallObserver>
    }

    /// Executes `future` with this [`Devtools`] observer attached to the task's
    /// [`CallScope`], composing onto any outer scope and deduplicating repeated
    /// attachment of the same [`Devtools`].
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        if self.inner.recorder.is_none() && self.inner.session.is_none() {
            return future.await;
        }
        let observer = self.observer();
        let scope = match CallScope::current() {
            Some(current) => current.with_additional_observer(observer),
            None => CallScope::new(vec![observer]),
        };
        scope.scope(future).await
    }

    /// Returns a cloned handle to the shared in-flight [`ActiveSessions`] map.
    #[must_use]
    pub fn active_sessions(&self) -> ActiveSessions {
        self.inner.active_sessions.clone()
    }

    /// Returns the attached [`Recorder`], if any.
    #[must_use]
    pub fn recorder(&self) -> Option<&Arc<dyn Recorder>> {
        self.inner.recorder.as_ref().map(RecorderObserver::recorder)
    }

    /// Returns the attached [`SessionStore`], if any.
    #[must_use]
    pub fn session_store(&self) -> Option<&Arc<SessionStore>> {
        self.inner.session.as_ref().map(|tracker| tracker.store())
    }

    /// Returns the attached [`SessionTracker`], if any.
    #[must_use]
    pub fn session_tracker(&self) -> Option<&Arc<SessionTracker>> {
        self.inner.session.as_ref()
    }

    /// Builds a [`TraceMiddleware`] linked to this [`Devtools`]'s [`ActiveSessions`]
    /// so inferred `auto-*` sessions populate `TraceRecord.session_id`.
    #[must_use]
    pub fn trace_middleware(&self, options: TraceOptions) -> Arc<dyn LanguageModelMiddleware> {
        Arc::new(TraceMiddleware::new(options).with_active_sessions(self.active_sessions()))
    }

    /// Flushes the attached recorder, if any, ignoring I/O errors.
    /// Trace sinks passed to [`Self::trace_middleware`] are flushed by their owner.
    pub fn flush(&self) {
        if let Some(recorder) = self.recorder() {
            recorder.flush();
        }
    }

    /// Flushes the attached recorder, returning any [`RecordingError`].
    /// Trace sinks passed to [`Self::trace_middleware`] are flushed by their owner.
    ///
    /// # Errors
    ///
    /// Returns [`RecordingError`] when the underlying recorder fails to flush.
    pub fn try_flush(&self) -> Result<(), RecordingError> {
        self.recorder().map_or(Ok(()), |rec| rec.try_flush())
    }
}
