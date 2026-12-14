//! Dedicated writer-thread event loop for [`crate::recording::JsonlRecorder`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex};

use aimux_provider_utils::ExchangePolicyLookup;

use crate::recording::RecordingError;
use crate::recording::barrier::{
    PendingRecording, pop_next_pending_eviction_id, prune_order_queue,
};
use crate::recording::exchange::Exchange;
use crate::recording::schema::{
    CapturePolicy, Captured, InputRecord, ModelCallRecord, OutcomeRecord, RecordingOperation,
    RecordingTarget,
};

const JSONL_PENDING_MAX: usize = 128;
const JSONL_EVICTED_TRACK_MAX: usize = 2048;

pub(crate) enum RecordEvent {
    CallStarted {
        call_id: String,
        operation: RecordingOperation,
        target: RecordingTarget,
    },
    ModelCall {
        call_id: String,
        call: ModelCallRecord,
    },
    Input {
        call_id: String,
        operation: RecordingOperation,
        input: Captured<InputRecord>,
        provider: String,
        model_id: String,
    },
    Session {
        call_id: String,
        session_id: String,
        step: u32,
    },
    Exchange {
        call_id: String,
        exchange: Exchange,
    },
    Outcome {
        call_id: String,
        outcome: OutcomeRecord,
    },
    TransportClosed {
        call_id: String,
    },
    Flush {
        ack: SyncSender<Result<(), RecordingError>>,
    },
}

impl RecordEvent {
    pub(crate) fn call_id(&self) -> Option<&str> {
        match self {
            Self::CallStarted { call_id, .. }
            | Self::ModelCall { call_id, .. }
            | Self::Input { call_id, .. }
            | Self::Session { call_id, .. }
            | Self::Exchange { call_id, .. }
            | Self::Outcome { call_id, .. }
            | Self::TransportClosed { call_id } => Some(call_id),
            Self::Flush { .. } => None,
        }
    }
}

pub(crate) struct DamagedCalls {
    inconsistent: Arc<Mutex<HashSet<String>>>,
    lossy: Arc<Mutex<HashSet<String>>>,
    dropped: Arc<AtomicU64>,
    pending_evicted: Arc<AtomicU64>,
}

impl DamagedCalls {
    pub(crate) fn new(
        inconsistent: Arc<Mutex<HashSet<String>>>,
        lossy: Arc<Mutex<HashSet<String>>>,
        dropped: Arc<AtomicU64>,
        pending_evicted: Arc<AtomicU64>,
    ) -> Self {
        Self {
            inconsistent,
            lossy,
            dropped,
            pending_evicted,
        }
    }

    fn note_pending_evicted(&self, call_id: &str) {
        self.pending_evicted.fetch_add(1, Ordering::Relaxed);
        self.mark_lossy(call_id);
    }

    fn note_dropped_evicted_event(&self, call_id: &str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        self.mark_lossy(call_id);
    }

    fn mark_lossy(&self, call_id: &str) {
        if let Ok(mut set) = self.lossy.lock() {
            set.insert(call_id.to_owned());
        }
    }

    fn unmark_lossy(&self, call_id: &str) {
        if let Ok(mut set) = self.lossy.lock() {
            set.remove(call_id);
        }
    }

    fn mark_inconsistent(&self, call_id: &str) {
        if let Ok(mut set) = self.inconsistent.lock() {
            set.insert(call_id.to_owned());
        }
    }

    fn take_damaged(&self, call_id: &str) -> bool {
        let lossy = self
            .lossy
            .lock()
            .map(|mut set| set.remove(call_id))
            .unwrap_or(true);
        let inconsistent = self
            .inconsistent
            .lock()
            .map(|set| set.contains(call_id))
            .unwrap_or(true);
        lossy || inconsistent
    }
}

#[derive(Default)]
struct EvictedTracker {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl EvictedTracker {
    fn contains(&self, call_id: &str) -> bool {
        self.set.contains(call_id)
    }

    fn insert(
        &mut self,
        call_id: String,
        damaged: &DamagedCalls,
        pending: &HashMap<String, PendingRecording>,
    ) {
        if !self.set.insert(call_id.clone()) {
            return;
        }
        while self.order.front().is_some_and(|id| !self.set.contains(id)) {
            self.order.pop_front();
        }
        while self.set.len() > JSONL_EVICTED_TRACK_MAX {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if self.set.remove(&old) && !pending.contains_key(&old) {
                damaged.unmark_lossy(&old);
            }
        }
        self.order.push_back(call_id);
    }
}

struct WriterState<W: Write> {
    writer: W,
    capture_policy: CapturePolicy,
    exchange_policy: ExchangePolicyLookup,
    pending: HashMap<String, PendingRecording>,
    pending_order: VecDeque<String>,
    evicted: EvictedTracker,
    damaged: DamagedCalls,
    write_error: Arc<Mutex<Option<String>>>,
}

impl<W: Write> WriterState<W> {
    fn reject_if_evicted(&self, call_id: &str) -> bool {
        if !self.pending.contains_key(call_id) && self.evicted.contains(call_id) {
            self.damaged.note_dropped_evicted_event(call_id);
            true
        } else {
            false
        }
    }

    fn entry_or_init(&mut self, call_id: &str) -> &mut PendingRecording {
        if !self.pending.contains_key(call_id) {
            self.evict_if_needed();
            self.pending_order.push_back(call_id.to_owned());
            self.pending.insert(
                call_id.to_owned(),
                PendingRecording::new(call_id, self.capture_policy),
            );
        }
        self.pending.get_mut(call_id).expect("inserted")
    }

    fn evict_if_needed(&mut self) {
        prune_order_queue(&self.pending, &mut self.pending_order, JSONL_PENDING_MAX);
        while self.pending.len() >= JSONL_PENDING_MAX {
            let Some(old) = pop_next_pending_eviction_id(&self.pending, &mut self.pending_order)
            else {
                break;
            };
            if let Some(entry) = self.pending.remove(&old) {
                self.damaged.note_pending_evicted(&old);
                self.evicted.insert(old, &self.damaged, &self.pending);
                let (_, line) = entry.finalize(false, self.exchange_policy);
                write_serialized_line(&mut self.writer, line, &self.write_error);
            }
        }
    }

    fn try_finalize(&mut self, call_id: &str) {
        if self
            .pending
            .get(call_id)
            .is_some_and(PendingRecording::ready)
            && let Some(entry) = self.pending.remove(call_id)
        {
            prune_order_queue(&self.pending, &mut self.pending_order, JSONL_PENDING_MAX);
            let complete = !self.damaged.take_damaged(call_id);
            let (_, line) = entry.finalize(complete, self.exchange_policy);
            write_serialized_line(&mut self.writer, line, &self.write_error);
        }
    }

    fn write_ready_all(&mut self) {
        let ready_ids: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| p.ready())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ready_ids {
            self.try_finalize(&id);
        }
    }
}

pub(crate) fn writer_loop<W: Write>(
    rx: Receiver<RecordEvent>,
    writer: W,
    capture_policy: CapturePolicy,
    exchange_policy: ExchangePolicyLookup,
    damaged: DamagedCalls,
    write_error: Arc<Mutex<Option<String>>>,
) {
    let mut state = WriterState {
        writer,
        capture_policy,
        exchange_policy,
        pending: HashMap::new(),
        pending_order: VecDeque::new(),
        evicted: EvictedTracker::default(),
        damaged,
        write_error,
    };

    while let Ok(ev) = rx.recv() {
        match ev {
            RecordEvent::CallStarted {
                call_id,
                operation,
                target,
            } => {
                if !state.reject_if_evicted(&call_id) {
                    state
                        .entry_or_init(&call_id)
                        .apply_call_started(operation, target);
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::ModelCall { call_id, call } => {
                if !state.reject_if_evicted(&call_id) {
                    state.entry_or_init(&call_id).upsert_model_call(call);
                }
            }
            RecordEvent::Input {
                call_id,
                operation,
                input,
                provider,
                model_id,
            } => {
                if !state.reject_if_evicted(&call_id) {
                    state
                        .entry_or_init(&call_id)
                        .apply_input(operation, input, &provider, &model_id);
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::Session {
                call_id,
                session_id,
                step,
            } => {
                if !state.reject_if_evicted(&call_id) {
                    state
                        .entry_or_init(&call_id)
                        .apply_session(session_id, step);
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::Exchange { call_id, exchange } => {
                if !state.reject_if_evicted(&call_id) {
                    let inconsistent = state.entry_or_init(&call_id).apply_exchange(exchange);
                    if inconsistent {
                        state.damaged.mark_inconsistent(&call_id);
                    }
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::Outcome { call_id, outcome } => {
                if !state.reject_if_evicted(&call_id) {
                    state.entry_or_init(&call_id).apply_outcome(outcome);
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::TransportClosed { call_id } => {
                if !state.reject_if_evicted(&call_id)
                    && let Some(entry) = state.pending.get_mut(&call_id)
                {
                    entry.recording.transport_closed = true;
                    state.try_finalize(&call_id);
                }
            }
            RecordEvent::Flush { ack } => {
                state.write_ready_all();
                if let Err(e) = state.writer.flush() {
                    note_write_error(&state.write_error, &e);
                }
                let status = match state.write_error.lock().unwrap().as_ref() {
                    Some(msg) => Err(RecordingError::Write(msg.clone())),
                    None => Ok(()),
                };
                let _ = ack.send(status);
            }
        }
    }

    for (_, entry) in state.pending.drain() {
        let (_, line) = entry.finalize(false, state.exchange_policy);
        write_serialized_line(&mut state.writer, line, &state.write_error);
    }
    if let Err(e) = state.writer.flush() {
        note_write_error(&state.write_error, &e);
    }
}

fn write_serialized_line(
    writer: &mut impl Write,
    line: Result<String, serde_json::Error>,
    write_error: &Mutex<Option<String>>,
) {
    match line {
        Ok(mut text) => {
            text.push('\n');
            if let Err(e) = writer
                .write_all(text.as_bytes())
                .and_then(|()| writer.flush())
            {
                note_write_error(write_error, &e);
            }
        }
        Err(e) => note_write_error(write_error, &e),
    }
}

fn note_write_error(slot: &Mutex<Option<String>>, err: &impl std::fmt::Display) {
    let mut guard = slot.lock().unwrap();
    if guard.is_none() {
        *guard = Some(err.to_string());
    }
}
