//! Explicit, zero-global devtools composition (`Devtools`, `RecorderObserver`,
//! `SessionTracker`, `ActiveSessions`, RFC-0051).

mod recorder_observer;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use aimux_core::observation::{
    CallFinishEvent, CallInput, CallInputEvent, CallObserver, CallScope, CallStartEvent,
    ModelCallEvent,
};
use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider_utils::FetchObserver;

use crate::recording::{Recorder, RecordingError};
use crate::session::{SessionCall, SessionInferer, SessionSource, SessionStore};
use crate::trace::{TraceMiddleware, TraceOptions};

pub use recorder_observer::RecorderObserver;

/// Concurrency-safe map of in-flight `call_id -> resolved_session_id`.
#[derive(Clone, Default)]
pub struct ActiveSessions(Arc<Mutex<HashMap<String, String>>>);

impl ActiveSessions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn get(&self, call_id: &str) -> Option<String> {
        self.lock().get(call_id).cloned()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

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
pub struct SessionTracker {
    store: Arc<SessionStore>,
    inferer: Option<Mutex<SessionInferer>>,
    active_sessions: ActiveSessions,
}

impl SessionTracker {
    #[must_use]
    pub fn new(store: Arc<SessionStore>, infer: bool) -> Self {
        Self {
            store,
            inferer: infer.then(|| Mutex::new(SessionInferer::new(true))),
            active_sessions: ActiveSessions::new(),
        }
    }

    #[must_use]
    pub fn with_active_sessions(mut self, active_sessions: ActiveSessions) -> Self {
        self.active_sessions = active_sessions;
        self
    }

    #[must_use]
    pub fn store(&self) -> &Arc<SessionStore> {
        &self.store
    }

    #[must_use]
    pub fn infer_enabled(&self) -> bool {
        self.inferer.is_some()
    }

    #[must_use]
    pub fn active_sessions(&self) -> ActiveSessions {
        self.active_sessions.clone()
    }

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

    fn on_model_call(&self, event: &ModelCallEvent<'_>) {
        if let Some(recorder) = &self.recorder {
            recorder.on_model_call(event);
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
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn recorder(mut self, recorder: Arc<dyn Recorder>) -> Self {
        self.recorder = Some(recorder);
        self
    }

    #[must_use]
    pub fn session_store(mut self, store: Arc<SessionStore>, infer: bool) -> Self {
        self.session = Some(Arc::new(SessionTracker::new(store, infer)));
        self
    }

    #[must_use]
    pub fn session_tracker(mut self, tracker: Arc<SessionTracker>) -> Self {
        self.session = Some(tracker);
        self
    }

    #[must_use]
    pub fn active_sessions(mut self, active_sessions: ActiveSessions) -> Self {
        self.active_sessions = Some(active_sessions);
        self
    }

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
    #[must_use]
    pub fn builder() -> DevtoolsBuilder {
        DevtoolsBuilder::new()
    }

    #[must_use]
    pub fn observer(&self) -> Arc<dyn CallObserver> {
        Arc::clone(&self.inner) as Arc<dyn CallObserver>
    }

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

    #[must_use]
    pub fn active_sessions(&self) -> ActiveSessions {
        self.inner.active_sessions.clone()
    }

    #[must_use]
    pub fn recorder(&self) -> Option<&Arc<dyn Recorder>> {
        self.inner.recorder.as_ref().map(RecorderObserver::recorder)
    }

    #[must_use]
    pub fn session_store(&self) -> Option<&Arc<SessionStore>> {
        self.inner.session.as_ref().map(|tracker| tracker.store())
    }

    #[must_use]
    pub fn session_tracker(&self) -> Option<&Arc<SessionTracker>> {
        self.inner.session.as_ref()
    }

    #[must_use]
    pub fn trace_middleware(&self, options: TraceOptions) -> Arc<dyn LanguageModelMiddleware> {
        Arc::new(TraceMiddleware::new(options).with_active_sessions(self.active_sessions()))
    }

    pub fn flush(&self) {
        if let Some(recorder) = self.recorder() {
            recorder.flush();
        }
    }

    /// Synchronously flushes the attached recorder if one is configured.
    ///
    /// # Errors
    /// Returns any [`RecordingError`] reported by the attached recorder.
    pub fn try_flush(&self) -> Result<(), RecordingError> {
        self.recorder().map_or(Ok(()), |rec| rec.try_flush())
    }
}
