//! Schema 3 transport-leaf [`FetchObserver`] adapter (RFC-0048 §3 / §4.1).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aimux_provider_utils::{
    ExchangeMeta, FetchExchangeTerminal, FetchObserver, ObservedRequest, ObservedResponseHead,
};
use bytes::Bytes;

use crate::recording::Recorder;
use crate::recording::exchange::{
    Exchange, ExchangeBoundary, ExchangeRequest, ExchangeResponse, ExchangeTiming,
    RecordedExchangePhase, RecordedHeader, TruncationInfo,
};
use crate::recording::sanitize::{
    base64_encoded_len, classify_request_body, classify_response_chunks, record_headers,
};
use crate::recording::schema::{
    CapturePolicy, Captured, ModelCallRecord, ModelCallRef, RECORDING_BODY_BUDGET,
    RECORDING_IN_FLIGHT_LIMIT, RecordedModel,
};
use crate::recording::sse_completion::{
    SseCompletionTracker, classify_exchange_terminal, is_sse_candidate,
};

/// Sanitized exchange provenance snapshot retained until `on_transport_closed`
/// so `RecorderObserver` can verify `outcome.errorDetail` without raw secrets.
#[derive(Debug, Clone)]
pub(crate) struct VerifiedExchange {
    pub(crate) sanitized_url: String,
    pub(crate) status: Option<u16>,
    pub(crate) response_headers: Vec<RecordedHeader>,
    pub(crate) request_body_captured: bool,
    pub(crate) response_text: Option<String>,
}

/// Adapts any [`Recorder`] into a transport-leaf [`FetchObserver`] writing Schema 3 exchanges.
///
/// Hosts calling `LanguageModel::do_generate` or `do_stream` directly construct an observer
/// via [`Self::new`] or [`Self::for_call`] and attach it to a
/// [`aimux_provider_utils::DiagnosticScope`].
pub struct RecorderFetchObserver {
    recorder: Arc<dyn Recorder>,
    filter_call_id: Option<Arc<str>>,
    close_on_exchange_finish: bool,
    in_flight_bytes: AtomicUsize,
    state: Mutex<ObserverState>,
}

impl RecorderFetchObserver {
    /// Creates an observer recording all `language-model`/`decision` exchanges (all phases)
    /// made while attached to a [`aimux_provider_utils::DiagnosticScope`].
    #[must_use]
    pub fn new(recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: None,
            close_on_exchange_finish: true,
            in_flight_bytes: AtomicUsize::new(0),
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Creates an observer restricted to exchanges whose [`ExchangeMeta::call_id`] equals `call_id`.
    #[must_use]
    pub fn for_call(call_id: impl Into<Arc<str>>, recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: Some(call_id.into()),
            close_on_exchange_finish: true,
            in_flight_bytes: AtomicUsize::new(0),
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Creates an observer owned by [`crate::devtools::RecorderObserver`], where
    /// `CallObserver::on_transport_closed` closes the call across retries and sub-calls.
    #[must_use]
    pub(crate) fn for_devtools(recorder: Arc<dyn Recorder>) -> Self {
        Self {
            recorder,
            filter_call_id: None,
            close_on_exchange_finish: false,
            in_flight_bytes: AtomicUsize::new(0),
            state: Mutex::new(ObserverState::default()),
        }
    }

    /// Returns verified exchange summaries captured for `call_id`.
    pub(crate) fn verified_exchanges(&self, call_id: &str) -> Vec<VerifiedExchange> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.verified.get(call_id).cloned().unwrap_or_default()
    }

    /// Releases per-call state once `CallObserver::on_transport_closed` runs.
    pub(crate) fn clear_call(&self, call_id: &str) {
        let mut released_bytes = 0usize;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.body_budget.remove(call_id);
            state.verified.remove(call_id);
            state.in_flight.retain(|key, active| {
                if key.0 == call_id {
                    released_bytes = released_bytes.saturating_add(active.buffered_bytes);
                    false
                } else {
                    true
                }
            });
        }
        if released_bytes > 0 {
            self.in_flight_bytes
                .fetch_sub(released_bytes, Ordering::AcqRel);
        }
    }

    fn accepts(&self, meta: &ExchangeMeta) -> bool {
        meta.operation
            .as_deref()
            .is_none_or(|op| matches!(op, "language-model" | "decision"))
            && self
                .filter_call_id
                .as_deref()
                .is_none_or(|expected| expected == meta.call_id.as_ref())
    }

    fn try_reserve_in_flight(&self, delta: usize) -> bool {
        let mut current = self.in_flight_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = current.checked_add(delta) else {
                return false;
            };
            if next > RECORDING_IN_FLIGHT_LIMIT {
                return false;
            }
            match self.in_flight_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }
}

type ExchangeKey = (String, u64, u32, u32);

#[derive(Default)]
struct ObserverState {
    body_budget: HashMap<String, usize>,
    in_flight: HashMap<ExchangeKey, ActiveExchange>,
    verified: HashMap<String, Vec<VerifiedExchange>>,
}

struct ActiveExchange {
    exchange_id: String,
    phase: RecordedExchangePhase,
    model_call: ModelCallRef,
    exchange_index: u32,
    model_provider: String,
    request: ExchangeRequest,
    request_truncated: Option<TruncationInfo>,
    response: Option<ExchangeResponse>,
    raw_response_headers: http::HeaderMap,
    sse_completion: Option<SseCompletionTracker>,
    head_offset_us: Option<u64>,
    last_chunk_offset_us: u64,
    raw_chunks: Vec<(u64, Bytes)>,
    buffered_bytes: usize,
    original_response_bytes: u64,
    captured_response_bytes: u64,
    response_truncated: bool,
}

fn duration_to_us(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn exchange_key(meta: &ExchangeMeta) -> ExchangeKey {
    (
        meta.call_id.to_string(),
        meta.model_call.seq,
        meta.model_call.attempt,
        meta.exchange_index,
    )
}

impl FetchObserver for RecorderFetchObserver {
    fn on_request_started(&self, meta: &ExchangeMeta, request: ObservedRequest<'_>) {
        if !self.accepts(meta) {
            return;
        }
        let capture_policy = self.recorder.capture_policy();
        let model_provider = meta
            .model
            .as_ref()
            .map_or("", |m| m.provider.as_ref())
            .to_owned();
        let policy = (self.recorder.exchange_policy_lookup())(&model_provider);

        let model_record = ModelCallRecord {
            seq: meta.model_call.seq,
            attempt: meta.model_call.attempt,
            parent: meta.parent.map(|p| ModelCallRef {
                seq: p.seq,
                attempt: p.attempt,
            }),
            step_label: meta.step_label.as_deref().map(str::to_owned),
            model: meta
                .model
                .as_ref()
                .map_or_else(RecordedModel::default, |m| RecordedModel {
                    provider: m.provider.to_string(),
                    model_id: m.model_id.to_string(),
                }),
        };
        self.recorder
            .record_model_call(&meta.call_id, &model_record);

        let key = exchange_key(meta);
        let exchange_id = meta.exchange_id();
        let phase = RecordedExchangePhase::from(meta.phase);
        let model_call = ModelCallRef {
            seq: meta.model_call.seq,
            attempt: meta.model_call.attempt,
        };
        let sanitized_url = policy.sanitize_url(request.url);
        let recorded_headers = record_headers(request.headers, &policy);

        let (req_body, req_truncated) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let budget = state
                .body_budget
                .entry(meta.call_id.to_string())
                .or_insert(RECORDING_BODY_BUDGET);
            let (body, truncated) =
                classify_request_body(request.body, request.headers, capture_policy, budget);
            let req = ExchangeRequest {
                method: request.method.as_str().to_owned(),
                url: sanitized_url,
                headers: recorded_headers,
                body,
            };
            let active = ActiveExchange {
                exchange_id: exchange_id.clone(),
                phase,
                model_call,
                exchange_index: meta.exchange_index,
                model_provider,
                request: req.clone(),
                request_truncated: truncated,
                response: None,
                raw_response_headers: http::HeaderMap::new(),
                sse_completion: None,
                head_offset_us: None,
                last_chunk_offset_us: 0,
                raw_chunks: Vec::new(),
                buffered_bytes: 0,
                original_response_bytes: 0,
                captured_response_bytes: 0,
                response_truncated: false,
            };
            state.in_flight.insert(key, active);
            (req, truncated)
        };

        let skeleton = Exchange {
            exchange_id,
            phase,
            model_call,
            exchange_index: meta.exchange_index,
            boundary: ExchangeBoundary::TransportLeaf,
            request: req_body,
            response: None,
            chunks: Captured::NotApplicable,
            timing: ExchangeTiming::default(),
            terminal: None,
            truncated: req_truncated,
        };
        self.recorder.record_exchange(&meta.call_id, &skeleton);
    }

    fn on_response_head(&self, meta: &ExchangeMeta, response: ObservedResponseHead<'_>) {
        if !self.accepts(meta) {
            return;
        }
        let key = exchange_key(meta);
        let head_us = duration_to_us(response.head_offset);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(active) = state.in_flight.get_mut(&key) else {
            return;
        };
        let status = response.status.as_u16();
        let policy = (self.recorder.exchange_policy_lookup())(&active.model_provider);
        active.response = Some(ExchangeResponse {
            status,
            headers: record_headers(response.headers, &policy),
        });
        active.sse_completion = ((200..300).contains(&status)
            && is_sse_candidate(response.headers))
        .then(SseCompletionTracker::new);
        active.raw_response_headers = response.headers.clone();
        active.head_offset_us = Some(head_us);
        active.last_chunk_offset_us = active.last_chunk_offset_us.max(head_us);
    }

    fn on_response_chunk(&self, meta: &ExchangeMeta, offset: Duration, chunk: &Bytes) {
        if !self.accepts(meta) {
            return;
        }
        let capture_policy = self.recorder.capture_policy();
        let key = exchange_key(meta);
        let mut released_bytes = 0usize;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let budget_remaining = state
                .body_budget
                .get(meta.call_id.as_ref())
                .copied()
                .unwrap_or(RECORDING_BODY_BUDGET);
            let Some(active) = state.in_flight.get_mut(&key) else {
                return;
            };
            let offset_us = duration_to_us(offset)
                .max(active.head_offset_us.unwrap_or(0))
                .max(active.last_chunk_offset_us);
            active.last_chunk_offset_us = offset_us;
            active.original_response_bytes = active
                .original_response_bytes
                .saturating_add(chunk.len() as u64);
            if let Some(tracker) = &mut active.sse_completion {
                tracker.push(chunk);
            }

            if capture_policy == CapturePolicy::Metadata || active.response_truncated {
                return;
            }
            let encoded_len = base64_encoded_len(chunk.len());
            if encoded_len > budget_remaining || !self.try_reserve_in_flight(chunk.len()) {
                active.response_truncated = true;
                released_bytes = active.buffered_bytes;
                active.buffered_bytes = 0;
                active.raw_chunks.clear();
            } else {
                active.buffered_bytes = active.buffered_bytes.saturating_add(chunk.len());
                active.captured_response_bytes = active
                    .captured_response_bytes
                    .saturating_add(chunk.len() as u64);
                active.raw_chunks.push((offset_us, chunk.clone()));
                if let Some(budget) = state.body_budget.get_mut(meta.call_id.as_ref()) {
                    *budget = budget.saturating_sub(encoded_len);
                }
            }
        }
        if released_bytes > 0 {
            self.in_flight_bytes
                .fetch_sub(released_bytes, Ordering::AcqRel);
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
        let capture_policy = self.recorder.capture_policy();
        let key = exchange_key(meta);
        let active = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = state.in_flight.remove(&key);
            if self.close_on_exchange_finish
                && !state.in_flight.keys().any(|k| k.0 == meta.call_id.as_ref())
            {
                state.body_budget.remove(meta.call_id.as_ref());
            }
            removed
        };
        let Some(active) = active else {
            return;
        };
        if active.buffered_bytes > 0 {
            self.in_flight_bytes
                .fetch_sub(active.buffered_bytes, Ordering::AcqRel);
        }

        let terminal_offset_us = duration_to_us(offset)
            .max(active.head_offset_us.unwrap_or(0))
            .max(active.last_chunk_offset_us);
        let recorded_terminal = classify_exchange_terminal(
            active.response.as_ref().map(|r| r.status),
            active
                .sse_completion
                .as_ref()
                .is_some_and(SseCompletionTracker::is_complete),
            terminal,
        );

        let chunks = if active.response.is_some() {
            classify_response_chunks(
                &active.raw_chunks,
                &active.raw_response_headers,
                capture_policy,
                active.response_truncated,
            )
        } else {
            Captured::NotApplicable
        };

        let truncated = if active.response_truncated {
            Some(TruncationInfo {
                original_bytes: active.original_response_bytes,
                captured_bytes: active.captured_response_bytes,
            })
        } else {
            active.request_truncated
        };

        if !self.close_on_exchange_finish {
            let response_text = if chunks.is_captured() {
                let mut joined = Vec::new();
                for (_, bytes) in &active.raw_chunks {
                    joined.extend_from_slice(bytes);
                }
                String::from_utf8(joined).ok()
            } else {
                None
            };
            let verified = VerifiedExchange {
                sanitized_url: active.request.url.clone(),
                status: active.response.as_ref().map(|r| r.status),
                response_headers: active
                    .response
                    .as_ref()
                    .map_or_else(Vec::new, |r| r.headers.clone()),
                request_body_captured: active.request.body.is_captured(),
                response_text,
            };
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .verified
                .entry(meta.call_id.to_string())
                .or_default()
                .push(verified);
        }

        let exchange = Exchange {
            exchange_id: active.exchange_id,
            phase: active.phase,
            model_call: active.model_call,
            exchange_index: active.exchange_index,
            boundary: ExchangeBoundary::TransportLeaf,
            request: active.request,
            response: active.response,
            chunks,
            timing: ExchangeTiming {
                response_head_offset_us: active.head_offset_us,
                terminal_offset_us: Some(terminal_offset_us),
            },
            terminal: Some(recorded_terminal),
            truncated,
        };
        self.recorder.record_exchange(&meta.call_id, &exchange);
        if self.close_on_exchange_finish {
            self.recorder.record_transport_closed(&meta.call_id);
        }
    }
}
