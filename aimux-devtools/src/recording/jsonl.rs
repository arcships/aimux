//! Dedicated-thread bounded JSONL recorder front-end (Schema 3, RFC-0048 §3).

use std::collections::HashSet;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aimux_core::decide::DecideOptions;
use aimux_core::operation::OperationSettings;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{ExchangePolicyLookup, baseline_exchange_policy};

use crate::recording::error_provenance::{classify_call_input, classify_decision_input};
use crate::recording::exchange::Exchange;
use crate::recording::jsonl_writer::{DamagedCalls, RecordEvent, writer_loop};
use crate::recording::schema::{
    CapturePolicy, ModelCallRecord, OutcomeRecord, RecordingOperation, RecordingTarget,
};
use crate::recording::{Recorder, RecordingError};

/// Bounded event queue capacity per RFC-0041 §4.2 / RFC-0048 §3.
const JSONL_CHANNEL_CAPACITY: usize = 4096;

/// Non-blocking JSONL recorder writing one Schema 3 [`crate::recording::Recording`] per line.
pub struct JsonlRecorder {
    tx: Option<SyncSender<RecordEvent>>,
    dir: PathBuf,
    capture_policy: CapturePolicy,
    exchange_policy: ExchangePolicyLookup,
    thread: Option<std::thread::JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    pending_evicted: Arc<AtomicU64>,
    lossy: Arc<Mutex<HashSet<String>>>,
    inconsistent: Arc<Mutex<HashSet<String>>>,
    write_error: Arc<Mutex<Option<String>>>,
}

impl JsonlRecorder {
    /// Creates a JSONL recorder in `dir` with default `CapturePolicy::Payload` and baseline header policy.
    ///
    /// # Errors
    /// Returns [`RecordingError`] if `dir` cannot be created, `recordings.jsonl` cannot be opened, or the writer thread cannot be spawned.
    pub fn try_new(dir: impl Into<PathBuf>) -> Result<Self, RecordingError> {
        Self::try_new_with_options(dir, CapturePolicy::Payload, baseline_exchange_policy)
    }

    /// Creates a JSONL recorder in `dir` with explicit capture and exchange policies.
    ///
    /// # Errors
    /// Returns [`RecordingError`] if `dir` cannot be created, `recordings.jsonl` cannot be opened, or the writer thread cannot be spawned.
    pub fn try_new_with_options(
        dir: impl Into<PathBuf>,
        capture_policy: CapturePolicy,
        exchange_policy: ExchangePolicyLookup,
    ) -> Result<Self, RecordingError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|source| RecordingError::Init {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join("recordings.jsonl");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| RecordingError::OpenFile {
                path: path.clone(),
                source,
            })?;
        let writer = BufWriter::new(file);
        let (tx, rx) = sync_channel::<RecordEvent>(JSONL_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let pending_evicted = Arc::new(AtomicU64::new(0));
        let inconsistent = Arc::new(Mutex::new(HashSet::new()));
        let lossy = Arc::new(Mutex::new(HashSet::new()));
        let damaged = DamagedCalls::new(
            Arc::clone(&inconsistent),
            Arc::clone(&lossy),
            Arc::clone(&dropped),
            Arc::clone(&pending_evicted),
        );
        let write_error = Arc::new(Mutex::new(None));
        let writer_error = Arc::clone(&write_error);
        let handle = std::thread::Builder::new()
            .name("aimux-recording".into())
            .spawn(move || {
                writer_loop(
                    rx,
                    writer,
                    capture_policy,
                    exchange_policy,
                    damaged,
                    writer_error,
                )
            })
            .map_err(|source| RecordingError::Spawn { source })?;
        Ok(Self {
            tx: Some(tx),
            dir,
            capture_policy,
            exchange_policy,
            thread: Some(handle),
            dropped,
            pending_evicted,
            lossy,
            inconsistent,
            write_error,
        })
    }

    /// Infallible Rust constructor returning a disabled no-op recorder on I/O failure.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self::try_new(dir.clone()).unwrap_or_else(|_| Self::disabled(dir))
    }

    fn disabled(dir: PathBuf) -> Self {
        Self {
            tx: None,
            dir,
            capture_policy: CapturePolicy::Payload,
            exchange_policy: baseline_exchange_policy,
            thread: None,
            dropped: Arc::new(AtomicU64::new(0)),
            pending_evicted: Arc::new(AtomicU64::new(0)),
            lossy: Arc::new(Mutex::new(HashSet::new())),
            inconsistent: Arc::new(Mutex::new(HashSet::new())),
            write_error: Arc::new(Mutex::new(None)),
        }
    }

    fn send_ev(&self, ev: RecordEvent) {
        if let Some(tx) = &self.tx
            && let Err(err) = tx.try_send(ev)
        {
            let (TrySendError::Full(ev) | TrySendError::Disconnected(ev)) = err;
            if let Some(call_id) = ev.call_id()
                && let Ok(mut set) = self.lossy.lock()
            {
                set.insert(call_id.to_owned());
            }
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn pending_evicted_count(&self) -> u64 {
        self.pending_evicted.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn lossy_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lossy.lock().unwrap().iter().cloned().collect();
        v.sort();
        v
    }

    #[must_use]
    pub fn inconsistent_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.inconsistent.lock().unwrap().iter().cloned().collect();
        v.sort();
        v
    }

    /// Flushes all pending completed recordings to disk and waits for acknowledgement.
    ///
    /// # Errors
    /// Returns [`RecordingError`] if the writer thread stopped, timed out, or hit an I/O write error.
    pub fn try_flush(&self) -> Result<(), RecordingError> {
        let Some(tx) = &self.tx else {
            return Err(self
                .write_error
                .lock()
                .unwrap()
                .as_ref()
                .map_or(RecordingError::WriterGone, |msg| {
                    RecordingError::Write(msg.clone())
                }));
        };
        let (ack_tx, ack_rx) = sync_channel::<Result<(), RecordingError>>(0);
        tx.send(RecordEvent::Flush { ack: ack_tx })
            .map_err(|_| RecordingError::WriterGone)?;
        match ack_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(status) => status,
            Err(_) => Err(RecordingError::FlushTimeout),
        }
    }

    #[must_use]
    pub fn last_write_error(&self) -> Option<String> {
        self.write_error.lock().unwrap().clone()
    }

    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join("recordings.jsonl")
    }
}

impl Drop for JsonlRecorder {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Recorder for JsonlRecorder {
    fn capture_policy(&self) -> CapturePolicy {
        self.capture_policy
    }

    fn exchange_policy_lookup(&self) -> ExchangePolicyLookup {
        self.exchange_policy
    }

    fn record_call_started(
        &self,
        call_id: &str,
        operation: RecordingOperation,
        target: &RecordingTarget,
    ) {
        self.send_ev(RecordEvent::CallStarted {
            call_id: call_id.to_owned(),
            operation,
            target: target.clone(),
        });
    }

    fn record_model_call(&self, call_id: &str, call: &ModelCallRecord) {
        self.send_ev(RecordEvent::ModelCall {
            call_id: call_id.to_owned(),
            call: call.clone(),
        });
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
        self.send_ev(RecordEvent::Input {
            call_id: call_id.to_owned(),
            operation: RecordingOperation::LanguageModel,
            input: classify_call_input(options, settings, self.capture_policy),
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
        });
    }

    fn record_decision_input(
        &self,
        call_id: &str,
        options: &DecideOptions,
        provider: &str,
        model_id: &str,
    ) {
        self.send_ev(RecordEvent::Input {
            call_id: call_id.to_owned(),
            operation: RecordingOperation::Decision,
            input: classify_decision_input(options, self.capture_policy),
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
        });
    }

    fn record_session(&self, call_id: &str, session_id: &str, step: u32) {
        self.send_ev(RecordEvent::Session {
            call_id: call_id.to_owned(),
            session_id: session_id.to_owned(),
            step,
        });
    }

    fn record_exchange(&self, call_id: &str, exchange: &Exchange) {
        self.send_ev(RecordEvent::Exchange {
            call_id: call_id.to_owned(),
            exchange: exchange.clone(),
        });
    }

    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord) {
        self.send_ev(RecordEvent::Outcome {
            call_id: call_id.to_owned(),
            outcome: outcome.clone(),
        });
    }

    fn record_transport_closed(&self, call_id: &str) {
        self.send_ev(RecordEvent::TransportClosed {
            call_id: call_id.to_owned(),
        });
    }

    fn flush(&self) {
        let _ = JsonlRecorder::try_flush(self);
    }

    fn try_flush(&self) -> Result<(), RecordingError> {
        JsonlRecorder::try_flush(self)
    }
}
