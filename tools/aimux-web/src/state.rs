//! Console state: scoped recording / trace / session wiring (RFC-0029 §4, RFC-0051).
//!
//! Wires a [`Devtools`] coordinator (`RingRecorder` + `SessionStore`) and the
//! shared trace sink (`WebTraceSink` → `RingTraceStore` + side list). Every
//! model built by the console is wrapped with `TraceMiddleware`, and handlers
//! execute inside `state.devtools.scope(...)`, producing both a `Recording`
//! (RFC-0023) and a `TraceRecord` (RFC-0015).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use aimux_core::middleware::wrap_language_model;
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{CapturePolicy, DEFAULT_RING_CAPACITY, Recording, RingRecorder};
use aimux_devtools::replay::ReplaySet;
use aimux_devtools::session::SessionStore;
use aimux_devtools::trace::{RingTraceStore, TraceAuditMode, TraceOptions, TraceRecord, TraceSink};
use aimux_provider::language_model::LanguageModel;

/// Bounded side list of `TraceRecord`s for the console UI.
const TRACE_RECORD_CAP: usize = 4096;

/// A `TraceSink` that forwards every record into a `RingTraceStore` (LCP +
/// cache verdicts) while keeping a bounded list of `TraceRecord`s for listing.
///
/// `as_any` exposes the inner `RingTraceStore` — `TraceMiddleware` reaches the LCP
/// index via `sink.as_any().downcast_ref::<RingTraceStore>()`.
pub struct WebTraceSink {
    inner: Arc<RingTraceStore>,
    records: Arc<Mutex<VecDeque<TraceRecord>>>,
}

impl WebTraceSink {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RingTraceStore::new()),
            records: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// The underlying `RingTraceStore` (LCP / cache logic).
    pub fn inner(&self) -> Arc<RingTraceStore> {
        self.inner.clone()
    }

    /// All probed trace records, oldest first.
    pub fn records(&self) -> Vec<TraceRecord> {
        self.records.lock().unwrap().iter().cloned().collect()
    }
}

impl Default for WebTraceSink {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceSink for WebTraceSink {
    fn record(&self, rec: TraceRecord) {
        self.inner.record(rec.clone());
        let mut r = self.records.lock().unwrap();
        if r.len() >= TRACE_RECORD_CAP {
            r.pop_front();
        }
        r.push_back(rec);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self.inner.as_any()
    }
}

/// Shared application state handed to every handler.
#[derive(Clone)]
pub struct AppState {
    /// Scoped recorder (RFC-0023): calls executed under `devtools.scope` land here.
    pub recorder: Arc<RingRecorder>,
    /// Shared trace sink (RFC-0015): cache probing + trace record list.
    pub trace_sink: Arc<WebTraceSink>,
    /// Session grouping (RFC-0024).
    pub session_store: Arc<SessionStore>,
    /// Scoped devtools coordinator attaching `recorder` and `session_store`.
    pub devtools: Devtools,
    /// Recordings imported from jsonl (Schema 3), merged into listings.
    pub imported: Arc<Mutex<Vec<Recording>>>,
    /// Schema 3 replay set loaded via `POST /api/mock/load` for offline console mock mode.
    pub mock_set: Arc<Mutex<Option<ReplaySet>>>,
    /// Console credential store (RFC-0029 §5.5): per-provider keys saved
    /// from the Settings page, optionally persisted under the config dir.
    pub keys: Arc<crate::settings::KeyStore>,
    /// Whether the server is bound to a loopback host — gates plaintext key
    /// entry (Settings PUT/DELETE and per-request key literals).
    pub loopback: bool,
}

impl AppState {
    pub fn new() -> Self {
        Self::with_bind_host("127.0.0.1")
    }

    /// State for a given bind host: loopback detection + key store loaded
    /// from the default config path (when a remembered-keys file exists).
    pub fn with_bind_host(host: &str) -> Self {
        let keys = crate::settings::KeyStore::load_default();
        Self::build(crate::settings::is_loopback_host(host), keys)
    }

    /// Test constructor: explicit bind host + injected key store (tempdir).
    #[cfg(test)]
    pub fn with_bind_host_and_store(host: &str, keys: crate::settings::KeyStore) -> Self {
        Self::build(crate::settings::is_loopback_host(host), keys)
    }

    fn build(loopback: bool, keys: crate::settings::KeyStore) -> Self {
        let recorder = Arc::new(RingRecorder::with_options(
            DEFAULT_RING_CAPACITY,
            CapturePolicy::Payload,
            aimux_providers::exchange_policy,
        ));
        let trace_sink = Arc::new(WebTraceSink::new());
        let session_store = Arc::new(SessionStore::new());
        let devtools = Devtools::builder()
            .recorder(recorder.clone())
            .session_store(session_store.clone(), false)
            .build();

        Self {
            recorder,
            trace_sink,
            session_store,
            devtools,
            imported: Arc::new(Mutex::new(Vec::new())),
            mock_set: Arc::new(Mutex::new(None)),
            keys: Arc::new(keys),
            loopback,
        }
    }

    /// Wrap a model in `TraceMiddleware` bound to the shared sink, so every call
    /// executed inside `self.devtools.scope(...)` is both recorded (RFC-0023)
    /// and probed (RFC-0015).
    ///
    /// The trace scope isolates by provider name and model, and every call of
    /// one provider has the same name, so a call at a custom `base_url` gets
    /// a scope named after that endpoint: two endpoints never share cache
    /// history.
    pub fn traced(
        &self,
        model: Arc<dyn LanguageModel>,
        provider: &str,
        base_url: Option<&str>,
    ) -> Arc<dyn LanguageModel> {
        let scope_name = match base_url {
            Some(url) if crate::model_builder::is_custom_base_url(provider, Some(url)) => Some(
                format!("{} @ {}", model.provider(), url.trim_end_matches('/')),
            ),
            _ => None,
        };
        let middleware = self.devtools.trace_middleware(TraceOptions {
            store: self.trace_sink.clone(),
            scope_name,
            audit_mode: TraceAuditMode::Off,
            default_session: None,
            audit_family: None,
        });
        wrap_language_model(model, &[middleware], None, None)
    }

    /// All completed recordings: in-ring plus imported (imported appended).
    pub fn all_recordings(&self) -> Vec<Recording> {
        let mut recs = self.recorder.completed();
        recs.extend(self.imported.lock().unwrap().iter().cloned());
        recs
    }

    /// The single recording for a `call_id` (ring first, then imported).
    pub fn recording(&self, call_id: &str) -> Option<Recording> {
        self.recorder.get(call_id).or_else(|| {
            self.imported
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.call_id == call_id)
                .cloned()
        })
    }

    /// Best-effort metadata for the call just completed: the newest completed
    /// recording, optionally narrowed by session id.
    pub fn last_meta(&self, session_id: Option<&str>) -> Option<crate::wire::WireMeta> {
        let recs = self.recorder.completed();
        let rec = recs
            .iter()
            .rev()
            .find(|r| session_id.is_none_or(|s| r.session_id.as_deref() == Some(s)))
            .or_else(|| recs.last())?;
        Some(crate::wire::WireMeta {
            call_id: rec.call_id.clone(),
            session_id: rec.session_id.clone(),
            step: rec.session_step,
            outcome: format!("{:?}", rec.outcome.status).to_lowercase(),
            approximate: None,
        })
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
