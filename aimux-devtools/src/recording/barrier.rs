//! Shared Schema 3 completion barrier, pending-call merging, eviction priority,
//! and UTC timestamp formatting.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aimux_provider_utils::ExchangePolicyLookup;

use crate::recording::exchange::Exchange;
use crate::recording::sanitize::enforce_line_limit;
use crate::recording::schema::{
    CapturePolicy, Captured, ForbiddenReason, InputRecord, MissingReason, ModelCallRecord,
    OutcomeRecord, OutcomeStatus, RECORDING_SCHEMA, RecordedModel, Recording, RecordingOperation,
    RecordingTarget, Replayability,
};

/// In-progress recording assembling call metadata, model calls, exchanges, and outcome.
pub(crate) struct PendingRecording {
    pub(crate) has_call_meta: bool,
    pub(crate) has_input: bool,
    pub(crate) has_outcome: bool,
    pub(crate) recording: Recording,
}

impl PendingRecording {
    pub(crate) fn new(call_id: &str, capture_policy: CapturePolicy) -> Self {
        let initial_input = match capture_policy {
            CapturePolicy::Metadata => Captured::Forbidden {
                reason: ForbiddenReason::CapturePolicy,
            },
            CapturePolicy::Payload => Captured::Missing {
                reason: MissingReason::NotObserved,
            },
        };
        Self {
            has_call_meta: false,
            has_input: false,
            has_outcome: false,
            recording: Recording {
                schema: RECORDING_SCHEMA,
                call_id: call_id.to_owned(),
                recorded_at: iso8601_now(),
                operation: RecordingOperation::LanguageModel,
                target: RecordingTarget::default(),
                session_id: None,
                session_step: None,
                capture_policy,
                input: initial_input,
                model_calls: Vec::new(),
                exchanges: Vec::new(),
                outcome: OutcomeRecord::incomplete(),
                complete: false,
                transport_closed: false,
                replayability: Replayability::default(),
            },
        }
    }

    pub(crate) fn apply_call_started(
        &mut self,
        operation: RecordingOperation,
        target: RecordingTarget,
    ) {
        self.has_call_meta = true;
        self.recording.operation = operation;
        let model = target.model.clone();
        self.recording.target = target;
        self.upsert_model_call(ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model,
        });
    }

    pub(crate) fn upsert_model_call(&mut self, call: ModelCallRecord) {
        if let Some(existing) = self
            .recording
            .model_calls
            .iter_mut()
            .find(|mc| mc.seq == call.seq && mc.attempt == call.attempt)
        {
            if existing.parent.is_none() {
                existing.parent = call.parent;
            }
            if existing.step_label.is_none() {
                existing.step_label = call.step_label;
            }
            if existing.model.provider.is_empty() && !call.model.provider.is_empty() {
                existing.model.provider = call.model.provider;
            }
            if existing.model.model_id.is_empty() && !call.model.model_id.is_empty() {
                existing.model.model_id = call.model.model_id;
            }
            return;
        }
        self.recording.model_calls.push(call);
    }

    pub(crate) fn apply_input(
        &mut self,
        operation: RecordingOperation,
        input: Captured<InputRecord>,
        provider: &str,
        model_id: &str,
    ) {
        self.has_call_meta = true;
        self.has_input = true;
        self.recording.operation = operation;
        self.recording.input = input;
        if self.recording.target.model.provider.is_empty() && !provider.is_empty() {
            self.recording.target.model.provider = provider.to_owned();
        }
        if self.recording.target.model.model_id.is_empty() && !model_id.is_empty() {
            self.recording.target.model.model_id = model_id.to_owned();
        }
        self.upsert_model_call(ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: provider.to_owned(),
                model_id: model_id.to_owned(),
            },
        });
    }

    pub(crate) fn apply_session(&mut self, session_id: String, step: u32) {
        self.recording.session_id = Some(session_id);
        self.recording.session_step = Some(step);
    }

    /// Inserts or finalizes an exchange. Returns `true` when an inconsistent duplicate
    /// (two skeletons or two finalized writes for the same `(modelCall, exchangeIndex)`)
    /// is observed.
    pub(crate) fn apply_exchange(&mut self, exchange: Exchange) -> bool {
        self.upsert_model_call(ModelCallRecord {
            seq: exchange.model_call.seq,
            attempt: exchange.model_call.attempt,
            parent: None,
            step_label: None,
            model: self.recording.target.model.clone(),
        });
        if let Some(existing) = self.recording.exchanges.iter_mut().find(|e| {
            e.model_call == exchange.model_call && e.exchange_index == exchange.exchange_index
        }) {
            if existing.terminal.is_none() && exchange.terminal.is_some() {
                *existing = exchange;
                return false;
            }
            if existing.terminal.is_none() || exchange.terminal.is_some() {
                *existing = exchange;
            }
            return true;
        }
        self.recording.exchanges.push(exchange);
        false
    }

    pub(crate) fn apply_outcome(&mut self, outcome: OutcomeRecord) {
        self.has_outcome = true;
        self.recording.outcome = outcome;
    }

    /// Completion barrier (RFC-0041 §4.2, RFC-0048 §3):
    /// transport closed + outcome arrived + (input arrived OR pre-input non-success
    /// call that started cleanly) + every registered exchange has reached a terminal state.
    pub(crate) fn ready(&self) -> bool {
        self.recording.transport_closed
            && self.has_outcome
            && (self.has_input
                || (self.has_call_meta && self.recording.outcome.status != OutcomeStatus::Success))
            && self
                .recording
                .exchanges
                .iter()
                .all(|ex| ex.terminal.is_some())
    }

    pub(crate) fn is_empty_placeholder(&self) -> bool {
        !self.has_call_meta && !self.has_input && self.recording.exchanges.is_empty()
    }

    pub(crate) fn is_inactive_or_missing_input(&self) -> bool {
        !self.has_input || self.recording.transport_closed || self.has_outcome
    }

    /// Finalizes the pending entry into a Schema 3 [`Recording`] and its line JSON
    /// (guaranteed `<= RECORDING_LINE_LIMIT`).
    pub(crate) fn finalize(
        mut self,
        complete: bool,
        policy: ExchangePolicyLookup,
    ) -> (Recording, Result<String, serde_json::Error>) {
        if !self.has_outcome {
            self.recording.outcome = OutcomeRecord::incomplete();
        }
        let all_terminated = self
            .recording
            .exchanges
            .iter()
            .all(|ex| ex.terminal.is_some());
        self.recording.complete = complete && self.recording.transport_closed && all_terminated;
        let line = enforce_line_limit(&mut self.recording, policy);
        (self.recording, line)
    }
}

/// Three-tier eviction order: empty placeholders → stalled/inputless → oldest active call.
pub(crate) fn pop_next_pending_eviction_id(
    pending: &HashMap<String, PendingRecording>,
    pending_order: &mut VecDeque<String>,
) -> Option<String> {
    while pending_order
        .front()
        .is_some_and(|id| !pending.contains_key(id))
    {
        pending_order.pop_front();
    }
    if let Some(pos) = pending_order.iter().position(|id| {
        pending
            .get(id)
            .is_some_and(PendingRecording::is_empty_placeholder)
    }) {
        return pending_order.remove(pos);
    }
    if let Some(pos) = pending_order.iter().position(|id| {
        pending
            .get(id)
            .is_some_and(PendingRecording::is_inactive_or_missing_input)
    }) {
        return pending_order.remove(pos);
    }
    while let Some(id) = pending_order.pop_front() {
        if pending.contains_key(&id) {
            return Some(id);
        }
    }
    pending.keys().next().cloned()
}

pub(crate) fn prune_order_queue(
    pending: &HashMap<String, PendingRecording>,
    pending_order: &mut VecDeque<String>,
    pending_max: usize,
) {
    while pending_order
        .front()
        .is_some_and(|id| !pending.contains_key(id))
    {
        pending_order.pop_front();
    }
    if pending_order.len() > pending_max.saturating_mul(2) {
        pending_order.retain(|id| pending.contains_key(id));
        if pending_order.capacity() > pending_max.saturating_mul(4) {
            pending_order.shrink_to(pending_max.saturating_mul(2));
        }
    }
}

/// Current UTC timestamp formatted as RFC 3339 with millisecond precision (`...Z`).
pub(crate) fn iso8601_now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_rfc3339_utc(d)
}

fn format_rfc3339_utc(d: Duration) -> String {
    let secs = d.as_secs() as i64;
    let millis = d.subsec_millis();
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let hms = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        hms / 3600,
        (hms % 3600) / 60,
        hms % 60,
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
