//! Schema 3 call recording, sanitization, completion barrier, and backends
//! (RFC-0048 §3 / §4.1).

mod barrier;
mod error_provenance;
mod exchange;
mod jsonl;
mod jsonl_writer;
mod observer;
mod ring;
mod sanitize;
mod schema;
mod sse_completion;
mod validate;

use std::path::PathBuf;

use aimux_core::decide::DecideOptions;
use aimux_core::operation::OperationSettings;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{ExchangePolicyLookup, baseline_exchange_policy};

pub(crate) use error_provenance::{
    ai_mux_error_name, classify_decision_result, classify_error_detail,
};
pub use exchange::{
    CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest, ExchangeResponse,
    ExchangeTerminal, ExchangeTiming, RecordedExchangePhase, RecordedHeader, ResponseChunk,
    TransportErrorKind, TruncationInfo,
};
pub use jsonl::JsonlRecorder;
pub use observer::RecorderFetchObserver;
pub use ring::{DEFAULT_RING_CAPACITY, RingRecorder};
pub use schema::{
    CapturePolicy, Captured, CapturedSchemaName, ErrorDetail, ForbiddenReason, InputRecord,
    MissingReason, ModelCallRecord, ModelCallRef, OutcomeRecord, OutcomeStatus,
    RECORDING_BODY_BUDGET, RECORDING_IN_FLIGHT_LIMIT, RECORDING_LINE_LIMIT, RECORDING_SCHEMA,
    RecordedModel, RecordedModelRef, RecordedOutcomeError, Recording, RecordingOperation,
    RecordingTarget, Replayability,
};
pub(crate) use validate::{parse_recording_line, validate_recording};

/// Recorder initialization and flush errors.
#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    #[error("recording init failed for {path}: {source}")]
    Init {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to open recording file {path}: {source}")]
    OpenFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to spawn recording writer thread: {source}")]
    Spawn {
        #[source]
        source: std::io::Error,
    },
    #[error("recording writer thread unavailable")]
    WriterGone,
    #[error("recording flush timed out")]
    FlushTimeout,
    #[error("recording write failed: {0}")]
    Write(String),
}

/// Recording sink trait bound per operation via [`crate::devtools::Devtools`]
/// or direct [`RecorderFetchObserver`].
pub trait Recorder: Send + Sync {
    /// Optional backend inspection for adapters; custom recorders may opt out.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Capture policy governing whether inputs, bodies, chunks, and details are persisted.
    fn capture_policy(&self) -> CapturePolicy {
        CapturePolicy::Payload
    }

    /// Provider header/query policy resolver used during recording and replayability checks.
    fn exchange_policy_lookup(&self) -> ExchangePolicyLookup {
        baseline_exchange_policy
    }

    /// Registers operation metadata and optional `modelRef` before preparation or input capture.
    fn record_call_started(
        &self,
        _call_id: &str,
        _operation: RecordingOperation,
        _target: &RecordingTarget,
    ) {
    }

    /// Registers one logical `(seq, attempt)` model call in the call tree.
    fn record_model_call(&self, _call_id: &str, _call: &ModelCallRecord) {}

    /// Records language-model input using task-local operation settings.
    fn record_input(&self, call_id: &str, options: &CallOptions, provider: &str, model_id: &str);

    /// Records language-model input using explicit [`OperationSettings`].
    fn record_input_with_settings(
        &self,
        call_id: &str,
        options: &CallOptions,
        _settings: &OperationSettings,
        provider: &str,
        model_id: &str,
    ) {
        self.record_input(call_id, options, provider, model_id);
    }

    /// Records decision operation input.
    fn record_decision_input(
        &self,
        _call_id: &str,
        _options: &DecideOptions,
        _provider: &str,
        _model_id: &str,
    ) {
    }

    /// Records session grouping metadata (`sessionId`, `sessionStep`).
    fn record_session(&self, _call_id: &str, _session_id: &str, _step: u32) {}

    /// Records or finalizes one transport-leaf HTTP [`Exchange`].
    fn record_exchange(&self, call_id: &str, exchange: &Exchange);

    /// Records the terminal [`OutcomeRecord`] for `call_id`.
    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord);

    /// Signals that no further exchanges will arrive for `call_id`.
    fn record_transport_closed(&self, call_id: &str) {
        let _ = call_id;
    }

    /// Synchronously flushes completed recordings, ignoring I/O errors for infallible callers.
    fn flush(&self);

    /// Synchronously flushes completed recordings and returns any initialization or write error.
    ///
    /// # Errors
    /// Returns [`RecordingError`] if flushing fails or times out.
    fn try_flush(&self) -> Result<(), RecordingError> {
        Ok(())
    }
}
