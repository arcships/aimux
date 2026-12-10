//! Transitional schema-2 [`FetchObserver`] adapter over [`Recorder`] (RFC-0044 C3).
//!
//! Bridges leaf transport events from `aimux_provider_utils::ObservedFetch`
//! back into `aimux-core`'s existing schema-2 `Recorder` methods so schema-2
//! recording, replay, decide, and trace behavior stays intact until C5/C6
//! moves recording into `aimux-devtools` and RFC-0048 switches to schema 3.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;

use aimux_provider_utils::extract_response_headers::extract_response_header_pairs;
use aimux_provider_utils::{
    ExchangeMeta, ExchangePhase, FetchExchangeTerminal, FetchObserver, ObservedRequest,
    ObservedResponseHead, is_sensitive_key, redact_json, sanitize_url,
};

use crate::recording::{HttpExchange, HttpRecord, Recorder, ResponseRecord, TimingRecord};

mod sse_completion;
use self::sse_completion::SseCompletionTracker;

const RECORD_BODY_CAP: usize = 1 << 20;

/// Adapts any [`Recorder`] into a leaf [`FetchObserver`].
///
/// This is the transitional schema-2 recording adapter described by RFC-0051.
/// Hosts outside the aimux workspace that call `LanguageModel::do_generate`
/// directly -- rather than going through `generate_text` -- construct one and
/// attach it to a [`aimux_provider_utils::DiagnosticScope`] so their model HTTP
/// exchanges reach a [`Recorder`]. The RFC-0051 C6a split moves this adapter
/// to aimux-devtools; until that lands, both constructors are public and
/// available without the `test-support` feature so those hosts can record
/// without enabling a test feature.
pub struct RecorderFetchObserver {
    recorder: Arc<dyn Recorder>,
    filter_call_id: Option<Arc<str>>,
    close_on_exchange_finish: bool,
    state: Mutex<ObserverState>,
}

impl RecorderFetchObserver {
    /// Creates an observer that records every model-phase exchange made while
    /// it is attached to a [`aimux_provider_utils::DiagnosticScope`].
    ///
    /// Hosts that call `LanguageModel::do_generate` directly use this when the
    /// scope covers a single logical call. Attach it with
    /// [`aimux_provider_utils::DiagnosticScope::new`] or
    /// [`aimux_provider_utils::DiagnosticScope::with_additional_observer`] and
    /// the exchanges are written through the schema-2 [`Recorder`] interface.
    /// Available without the `test-support` feature. RFC-0051 moves this
    /// transitional adapter to aimux-devtools with the C6a split; until then it
    /// is the public recording entry point in aimux-core.
    ///
    /// Use [`for_call`](Self::for_call) to record only one `call_id` when the
    /// scope may carry several.
    ///
    /// A host that calls `LanguageModel::do_stream` directly runs that future
    /// inside `DiagnosticScope::scope` and, when polling the stream starts new
    /// requests, wraps the stream with `DiagnosticScope::scope_stream`. The
    /// observer records transport exchanges only: the host still supplies
    /// `record_input` and `record_outcome`, closes the call, and flushes the
    /// recorder. The recording section of the 0.8 upgrade guide shows the full
    /// direct-call sequence.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use aimux_devtools::recording::{JsonlRecorder, Recorder, RecorderFetchObserver};
    /// use aimux_provider_utils::{DiagnosticScope, FetchObserver};
    ///
    /// let recorder: Arc<dyn Recorder> = Arc::new(JsonlRecorder::new("recordings"));
    /// let observer: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder));
    /// let scope = DiagnosticScope::new("call-1", vec![observer]);
    /// ```
    #[must_use]
    pub fn new(recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: None,
            close_on_exchange_finish: true,
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Creates an observer that records only the model-phase exchanges whose
    /// [`ExchangeMeta::call_id`] equals `call_id`.
    ///
    /// A host that drives `LanguageModel::do_generate` itself and creates a
    /// [`aimux_provider_utils::DiagnosticScope`] per logical call passes the
    /// same id here and to [`aimux_provider_utils::DiagnosticScope::new`], so
    /// concurrent calls do not record into each other. This is the per-call
    /// form of [`new`](Self::new) and part of the same transitional adapter;
    /// RFC-0051 C6a moves it to aimux-devtools. Available without the
    /// `test-support` feature. See [`new`](Self::new) for the host
    /// responsibilities around a direct `do_stream` call.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use aimux_devtools::recording::{JsonlRecorder, Recorder, RecorderFetchObserver};
    /// use aimux_provider_utils::{DiagnosticScope, FetchObserver};
    ///
    /// let recorder: Arc<dyn Recorder> = Arc::new(JsonlRecorder::new("recordings"));
    /// let observer: Arc<dyn FetchObserver> =
    ///     Arc::new(RecorderFetchObserver::for_call("call-1", recorder));
    /// let scope = DiagnosticScope::new("call-1", vec![observer]);
    /// ```
    #[must_use]
    pub fn for_call(call_id: impl Into<Arc<str>>, recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: Some(call_id.into()),
            close_on_exchange_finish: true,
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Creates an observer managed by [`crate::devtools::Devtools`] /
    /// [`crate::devtools::RecorderObserver`], where `CallObserver::on_transport_closed`
    /// owns closing the call's transport record across retries and sub-calls.
    #[must_use]
    pub(crate) fn for_devtools(recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: None,
            close_on_exchange_finish: false,
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Removes per-call attempt-mapping state once the call's transport scope closes.
    pub(crate) fn clear_call(&self, call_id: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.calls.remove(call_id);
        state
            .in_flight
            .retain(|(in_flight_call_id, _, _, _), _| in_flight_call_id != call_id);
    }

    fn accepts(&self, meta: &ExchangeMeta) -> bool {
        meta.phase == ExchangePhase::Model
            && meta
                .operation
                .as_deref()
                .is_none_or(|op| matches!(op, "language-model" | "decision"))
            && self
                .filter_call_id
                .as_deref()
                .is_none_or(|expected| expected == meta.call_id.as_ref())
    }
}

#[derive(Default)]
struct CallFetchState {
    next_attempt: u32,
    attempt_ids: HashMap<(u64, u32), u32>,
}

#[derive(Default)]
struct ObserverState {
    /// Per-call mapping from `(seq, attempt)` to call-unique schema-2 `attempt`
    /// numbers so concurrent composite children never collide on schema 2's
    /// `(attempt, exchange_index)` key.
    calls: HashMap<String, CallFetchState>,
    in_flight: HashMap<(String, u64, u32, u32), ActiveExchange>,
}

impl ObserverState {
    fn schema2_attempt(&mut self, call_id: &str, seq: u64, attempt: u32) -> u32 {
        let call_state = self.calls.entry(call_id.to_owned()).or_default();
        if let Some(&mapped) = call_state.attempt_ids.get(&(seq, attempt)) {
            return mapped;
        }
        call_state.next_attempt += 1;
        let allocated = call_state.next_attempt;
        call_state.attempt_ids.insert((seq, attempt), allocated);
        allocated
    }
}

struct ActiveExchange {
    s2_attempt: u32,
    step: Option<String>,
    request: HttpRecord,
    response_head: Option<ActiveResponseHead>,
    body: ByteAccumulator,
    sse_completion: Option<SseCompletionTracker>,
    chunks: usize,
}

struct ActiveResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
    ttfb_ms: u64,
}

impl FetchObserver for RecorderFetchObserver {
    fn on_request_started(&self, meta: &ExchangeMeta, request: ObservedRequest<'_>) {
        if !self.accepts(meta) {
            return;
        }
        let record = build_http_record(request);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s2_attempt =
            state.schema2_attempt(&meta.call_id, meta.model_call.seq, meta.model_call.attempt);
        let key = (
            meta.call_id.to_string(),
            meta.model_call.seq,
            meta.model_call.attempt,
            meta.exchange_index,
        );
        state.in_flight.insert(
            key,
            ActiveExchange {
                s2_attempt,
                step: meta.step_label.as_deref().map(str::to_owned),
                request: record,
                response_head: None,
                body: ByteAccumulator::new(RECORD_BODY_CAP),
                sse_completion: None,
                chunks: 0,
            },
        );
    }

    fn on_response_head(&self, meta: &ExchangeMeta, response: ObservedResponseHead<'_>) {
        if !self.accepts(meta) {
            return;
        }
        let redacted_headers = extract_response_header_pairs(response.headers);
        let ttfb_ms = response.head_offset.as_millis() as u64;
        let status = response.status.as_u16();
        let key = (
            meta.call_id.to_string(),
            meta.model_call.seq,
            meta.model_call.attempt,
            meta.exchange_index,
        );
        let skeleton = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.in_flight.get_mut(&key).map(|active| {
                active.sse_completion = ((200..300).contains(&status)
                    && is_sse_candidate(&redacted_headers))
                .then(SseCompletionTracker::new);
                active.response_head = Some(ActiveResponseHead {
                    status,
                    headers: redacted_headers.clone(),
                    ttfb_ms,
                });
                HttpExchange {
                    step: active.step.clone(),
                    attempt: active.s2_attempt,
                    exchange_index: meta.exchange_index,
                    request: active.request.clone(),
                    response: Some(ResponseRecord {
                        status,
                        headers: redacted_headers,
                        body: None,
                        stream_chunks: Some(0),
                        ttfb_ms: Some(ttfb_ms),
                    }),
                    timing: TimingRecord {
                        latency_ms: ttfb_ms,
                        ttfb_ms: Some(ttfb_ms),
                    },
                    error: None,
                    finalized: false,
                }
            })
        };
        if let Some(exchange) = skeleton {
            self.recorder.record_exchange(&meta.call_id, &exchange);
        }
    }

    fn on_response_chunk(&self, meta: &ExchangeMeta, _offset: Duration, chunk: &Bytes) {
        if !self.accepts(meta) {
            return;
        }
        let key = (
            meta.call_id.to_string(),
            meta.model_call.seq,
            meta.model_call.attempt,
            meta.exchange_index,
        );
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = state.in_flight.get_mut(&key) {
            active.body.push(chunk);
            if let Some(tracker) = &mut active.sse_completion {
                tracker.push(chunk);
            }
            active.chunks += 1;
        }
    }

    fn on_exchange_finished(
        &self,
        meta: &ExchangeMeta,
        offset: Duration,
        terminal: &FetchExchangeTerminal,
    ) {
        if !self.accepts(meta) {
            return;
        }
        let key = (
            meta.call_id.to_string(),
            meta.model_call.seq,
            meta.model_call.attempt,
            meta.exchange_index,
        );
        let active = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.in_flight.remove(&key)
        };
        let Some(active) = active else {
            return;
        };
        if let Some(head) = active.response_head {
            let error = match terminal {
                FetchExchangeTerminal::Eof => None,
                FetchExchangeTerminal::Abandoned => {
                    let confirmed_complete = is_redirect_status(head.status)
                        || ((200..300).contains(&head.status)
                            && active
                                .sse_completion
                                .as_ref()
                                .is_some_and(SseCompletionTracker::is_complete));
                    if confirmed_complete {
                        None
                    } else {
                        Some("response body abandoned".to_owned())
                    }
                }
                FetchExchangeTerminal::Error { message, .. } => Some(message.clone()),
            };
            self.recorder.record_exchange_update(
                &meta.call_id,
                active.s2_attempt,
                meta.exchange_index,
                &ResponseRecord {
                    status: head.status,
                    headers: head.headers,
                    body: active.body.decode(),
                    stream_chunks: Some(active.chunks),
                    ttfb_ms: Some(head.ttfb_ms),
                },
                error,
            );
        } else {
            let error = match terminal {
                FetchExchangeTerminal::Error { message, .. } => message.clone(),
                FetchExchangeTerminal::Abandoned => "exchange future cancelled".to_owned(),
                FetchExchangeTerminal::Eof => "exchange ended without response".to_owned(),
            };
            self.recorder.record_exchange(
                &meta.call_id,
                &HttpExchange {
                    step: active.step,
                    attempt: active.s2_attempt,
                    exchange_index: meta.exchange_index,
                    request: active.request,
                    response: None,
                    timing: TimingRecord {
                        latency_ms: offset.as_millis() as u64,
                        ttfb_ms: None,
                    },
                    error: Some(error),
                    finalized: true,
                },
            );
        }
        if self.close_on_exchange_finish {
            self.recorder.record_transport_closed(&meta.call_id);
        }
    }
}

fn build_http_record(request: ObservedRequest<'_>) -> HttpRecord {
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(name, value)| {
            let name = name.as_str().to_ascii_lowercase();
            let value = if is_sensitive_key(&name) {
                "[REDACTED]".to_owned()
            } else {
                value.to_str().unwrap_or_default().to_owned()
            };
            (name, value)
        })
        .collect();
    headers.sort_by(|a, b| a.0.cmp(&b.0));

    let body = if request.body.is_empty() {
        None
    } else if let Ok(value) = serde_json::from_slice::<serde_json::Value>(request.body) {
        serde_json::to_string(&redact_json(value)).ok()
    } else {
        Some(String::from_utf8_lossy(request.body).into_owned())
    }
    .map(|mut body| {
        if body.len() > RECORD_BODY_CAP {
            let end = truncate_utf8(&body, RECORD_BODY_CAP).len();
            body.truncate(end);
        }
        body
    });

    HttpRecord {
        method: request.method.as_str().to_owned(),
        url: sanitize_url(request.url),
        headers,
        body,
    }
}

struct ByteAccumulator {
    bytes: Vec<u8>,
    truncated: bool,
}

impl ByteAccumulator {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity.min(8 * 1024)),
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let remaining = RECORD_BODY_CAP.saturating_sub(self.bytes.len());
        if bytes.len() > remaining {
            self.bytes.extend_from_slice(&bytes[..remaining]);
            self.truncated = true;
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn decode(&self) -> Option<String> {
        if self.bytes.is_empty() {
            return None;
        }
        let mut value = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.truncated {
            while value.ends_with('\u{FFFD}') {
                value.pop();
            }
            value.push_str("…(truncated)");
        }
        Some(value)
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn is_sse_candidate(headers: &[(String, String)]) -> bool {
    let mut saw_content_type = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-type") {
            saw_content_type = true;
            if value.split(';').next().is_some_and(|media_type| {
                let media_type = media_type.trim();
                media_type.eq_ignore_ascii_case("text/event-stream")
                    || media_type.eq_ignore_ascii_case("text/plain")
            }) {
                return true;
            }
        }
    }
    !saw_content_type
}

fn truncate_utf8(value: &str, maximum: usize) -> &str {
    if value.len() <= maximum {
        return value;
    }
    let mut end = maximum;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
