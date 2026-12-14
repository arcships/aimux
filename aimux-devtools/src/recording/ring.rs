//! Bounded in-memory Schema 3 ring recorder (RFC-0041 §4.2, RFC-0048 §3).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::Mutex;

use aimux_core::decide::DecideOptions;
use aimux_core::operation::OperationSettings;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{ExchangePolicyLookup, baseline_exchange_policy};

use crate::recording::Recorder;
use crate::recording::barrier::{
    PendingRecording, pop_next_pending_eviction_id, prune_order_queue,
};
use crate::recording::error_provenance::{classify_call_input, classify_decision_input};
use crate::recording::exchange::Exchange;
use crate::recording::schema::{
    CapturePolicy, ModelCallRecord, OutcomeRecord, RECORDING_IN_FLIGHT_LIMIT, Recording,
    RecordingOperation, RecordingTarget,
};

/// Default ring capacity (2048 completed recordings).
pub const DEFAULT_RING_CAPACITY: usize = 2048;

fn ring_pending_max(cap: usize) -> usize {
    cap.saturating_mul(2).max(2)
}

struct StoredRecording {
    recording: Recording,
    serialized_bytes: usize,
}

struct RingInner {
    cap: usize,
    pending_max: usize,
    capture_policy: CapturePolicy,
    exchange_policy: ExchangePolicyLookup,
    pending_order: VecDeque<String>,
    pending: HashMap<String, PendingRecording>,
    completed: VecDeque<StoredRecording>,
    completed_bytes: usize,
    dropped: u64,
    pending_evicted: u64,
    inconsistent: HashSet<String>,
}

/// Bounded in-memory Schema 3 recorder enforcing both count and 64 MiB byte budgets.
pub struct RingRecorder {
    inner: Mutex<RingInner>,
}

impl RingRecorder {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self::with_options(cap, CapturePolicy::Payload, baseline_exchange_policy)
    }

    #[must_use]
    pub fn with_options(
        cap: usize,
        capture_policy: CapturePolicy,
        exchange_policy: ExchangePolicyLookup,
    ) -> Self {
        assert!(cap > 0, "RingRecorder capacity must be > 0");
        Self {
            inner: Mutex::new(RingInner {
                cap,
                pending_max: ring_pending_max(cap),
                capture_policy,
                exchange_policy,
                pending_order: VecDeque::new(),
                pending: HashMap::new(),
                completed: VecDeque::with_capacity(cap.min(DEFAULT_RING_CAPACITY)),
                completed_bytes: 0,
                dropped: 0,
                pending_evicted: 0,
                inconsistent: HashSet::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RingInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().completed.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.lock().pending.len()
    }

    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.lock().dropped
    }

    #[must_use]
    pub fn pending_evicted_count(&self) -> u64 {
        self.lock().pending_evicted
    }

    #[must_use]
    pub fn inconsistent_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lock().inconsistent.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.pending.clear();
        inner.pending_order.clear();
        inner.completed.clear();
        inner.completed_bytes = 0;
        inner.inconsistent.clear();
        inner.dropped = 0;
        inner.pending_evicted = 0;
    }

    /// Exports all completed recordings as Schema 3 JSONL.
    ///
    /// # Errors
    /// Returns any serialization or I/O error encountered while writing to `w`.
    pub fn export_jsonl(&self, w: &mut impl Write) -> std::io::Result<()> {
        let inner = self.lock();
        for item in &inner.completed {
            let line = serde_json::to_string(&item.recording).map_err(std::io::Error::other)?;
            writeln!(w, "{line}")?;
        }
        Ok(())
    }

    #[must_use]
    pub fn completed(&self) -> Vec<Recording> {
        self.lock()
            .completed
            .iter()
            .map(|item| item.recording.clone())
            .collect()
    }

    #[must_use]
    pub fn get(&self, call_id: &str) -> Option<Recording> {
        self.lock()
            .completed
            .iter()
            .find(|item| item.recording.call_id == call_id)
            .map(|item| item.recording.clone())
    }
}

impl Default for RingRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl RingInner {
    fn entry_or_init_bounded(&mut self, call_id: &str) -> &mut PendingRecording {
        if !self.pending.contains_key(call_id) {
            self.evict_pending_if_needed();
            self.pending_order.push_back(call_id.to_owned());
            self.pending.insert(
                call_id.to_owned(),
                PendingRecording::new(call_id, self.capture_policy),
            );
        }
        self.pending.get_mut(call_id).expect("inserted")
    }

    fn evict_pending_if_needed(&mut self) {
        prune_order_queue(&self.pending, &mut self.pending_order, self.pending_max);
        while self.pending.len() >= self.pending_max {
            let Some(old) = pop_next_pending_eviction_id(&self.pending, &mut self.pending_order)
            else {
                break;
            };
            if let Some(entry) = self.pending.remove(&old) {
                self.pending_evicted += 1;
                let (rec, line) = entry.finalize(false, self.exchange_policy);
                let bytes = line.map_or(0, |s| s.len());
                self.push(rec, bytes);
            }
        }
    }

    fn finalize(&mut self, call_id: &str) {
        if self
            .pending
            .get(call_id)
            .is_some_and(PendingRecording::ready)
            && let Some(entry) = self.pending.remove(call_id)
        {
            prune_order_queue(&self.pending, &mut self.pending_order, self.pending_max);
            let complete = !self.inconsistent.contains(call_id);
            let (rec, line) = entry.finalize(complete, self.exchange_policy);
            let bytes = line.map_or(0, |s| s.len());
            self.push(rec, bytes);
        }
    }

    fn push(&mut self, recording: Recording, serialized_bytes: usize) {
        while self.completed.len() >= self.cap
            || (!self.completed.is_empty()
                && self.completed_bytes.saturating_add(serialized_bytes)
                    > RECORDING_IN_FLIGHT_LIMIT)
        {
            if let Some(evicted) = self.completed.pop_front() {
                self.completed_bytes = self
                    .completed_bytes
                    .saturating_sub(evicted.serialized_bytes);
                let evicted_id = evicted.recording.call_id;
                if !self.pending.contains_key(&evicted_id)
                    && !self
                        .completed
                        .iter()
                        .any(|r| r.recording.call_id == evicted_id)
                {
                    self.inconsistent.remove(&evicted_id);
                }
                self.dropped += 1;
            }
        }
        self.completed_bytes = self.completed_bytes.saturating_add(serialized_bytes);
        self.completed.push_back(StoredRecording {
            recording,
            serialized_bytes,
        });
    }
}

impl Recorder for RingRecorder {
    fn capture_policy(&self) -> CapturePolicy {
        self.lock().capture_policy
    }

    fn exchange_policy_lookup(&self) -> ExchangePolicyLookup {
        self.lock().exchange_policy
    }

    fn record_call_started(
        &self,
        call_id: &str,
        operation: RecordingOperation,
        target: &RecordingTarget,
    ) {
        let mut inner = self.lock();
        inner
            .entry_or_init_bounded(call_id)
            .apply_call_started(operation, target.clone());
        inner.finalize(call_id);
    }

    fn record_model_call(&self, call_id: &str, call: &ModelCallRecord) {
        let mut inner = self.lock();
        inner
            .entry_or_init_bounded(call_id)
            .upsert_model_call(call.clone());
    }

    fn record_input(&self, call_id: &str, options: &CallOptions, provider: &str, model_id: &str) {
        let settings = OperationSettings::current().unwrap_or_default();
        self.record_input_with_settings(call_id, options, &settings, provider, model_id);
    }

    fn record_input_with_settings(
        &self,
        call_id: &str,
        options: &CallOptions,
        settings: &OperationSettings,
        provider: &str,
        model_id: &str,
    ) {
        let mut inner = self.lock();
        let policy = inner.capture_policy;
        let input = classify_call_input(options, settings, policy);
        inner.entry_or_init_bounded(call_id).apply_input(
            RecordingOperation::LanguageModel,
            input,
            provider,
            model_id,
        );
        inner.finalize(call_id);
    }

    fn record_decision_input(
        &self,
        call_id: &str,
        options: &DecideOptions,
        provider: &str,
        model_id: &str,
    ) {
        let mut inner = self.lock();
        let policy = inner.capture_policy;
        let input = classify_decision_input(options, policy);
        inner.entry_or_init_bounded(call_id).apply_input(
            RecordingOperation::Decision,
            input,
            provider,
            model_id,
        );
        inner.finalize(call_id);
    }

    fn record_session(&self, call_id: &str, session_id: &str, step: u32) {
        let mut inner = self.lock();
        inner
            .entry_or_init_bounded(call_id)
            .apply_session(session_id.to_owned(), step);
        inner.finalize(call_id);
    }

    fn record_exchange(&self, call_id: &str, exchange: &Exchange) {
        let mut inner = self.lock();
        let inconsistent = inner
            .entry_or_init_bounded(call_id)
            .apply_exchange(exchange.clone());
        if inconsistent {
            inner.inconsistent.insert(call_id.to_owned());
        }
        inner.finalize(call_id);
    }

    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord) {
        let mut inner = self.lock();
        inner
            .entry_or_init_bounded(call_id)
            .apply_outcome(outcome.clone());
        inner.finalize(call_id);
    }

    fn record_transport_closed(&self, call_id: &str) {
        let mut inner = self.lock();
        if let Some(entry) = inner.pending.get_mut(call_id) {
            entry.recording.transport_closed = true;
            inner.finalize(call_id);
        }
    }

    fn flush(&self) {
        let mut inner = self.lock();
        let ready_ids: Vec<String> = inner
            .pending
            .iter()
            .filter(|(_, p)| p.ready())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ready_ids {
            inner.finalize(&id);
        }
    }
}
