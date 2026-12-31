//! Recorder operations. The registry keeps the core `Arc<dyn Recorder>` payload
//! and scopes recorder attachment per [`crate::handle::Owner`].
//!
//! Creation requires `{"backend":{"type":"ring","capacity":2048},
//! "capturePolicy":"payload"}` or `"metadata"`, or a `jsonl` backend with `directory`.
//! There is no implicit policy.
//! All other operations accept `{}`; export returns `{"jsonl":"..."}`.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

use aimux_core::decide::DecideOptions;
use aimux_devtools::recording::{
    self, Exchange, JsonlRecorder, ModelCallRecord, OutcomeRecord, Recorder, RecordingError,
    RecordingOperation, RecordingTarget, RingRecorder,
};
use aimux_provider::options::CallOptions;
use aimux_provider_utils::ExchangePolicyLookup;
use aimux_providers::exchange_policy;
use serde::{Deserialize, Serialize};

use crate::dispatch::serialize_result as result;
use crate::dispatch::{CallFuture, Ctx, Handler, Params, Target, decode as params};
use crate::envelope::{BindingError, OpsError, ProtocolError};
use crate::handle::{Entry, HandleId, HandleKind, HandleRegistry};
use crate::op::{Cancellation, OpDescriptor, OpMode, RequestBytePolicy, Scope, TypeRef};

#[derive(Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum CapturePolicy {
    Metadata,
    Payload,
}

impl From<CapturePolicy> for recording::CapturePolicy {
    fn from(policy: CapturePolicy) -> Self {
        match policy {
            CapturePolicy::Metadata => Self::Metadata,
            CapturePolicy::Payload => Self::Payload,
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum BackendConfig {
    Ring { capacity: Option<usize> },
    Jsonl { directory: PathBuf },
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRecorderParams {
    backend: BackendConfig,
    capture_policy: CapturePolicy,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyParams {}

thread_local! {
    static IN_BLOCKING_DROP: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn run_blocking_drop<R>(work: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_BLOCKING_DROP.with(|flag| flag.set(self.0));
        }
    }
    let previous = IN_BLOCKING_DROP.with(|flag| flag.replace(true));
    let _reset = Reset(previous);
    work()
}

fn in_blocking_drop() -> bool {
    IN_BLOCKING_DROP.with(Cell::get)
}

/// Drops `T` inline outside Tokio or inside [`run_blocking_drop`], and offloads
/// the drop to `spawn_blocking` if an in-flight async task on a Tokio worker
/// thread drops the final strong reference.
struct OffloadOnAsyncDrop<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> OffloadOnAsyncDrop<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }

    fn get(&self) -> Option<&T> {
        self.0.as_ref()
    }
}

impl<T: Send + 'static> Drop for OffloadOnAsyncDrop<T> {
    fn drop(&mut self) {
        let Some(inner) = self.0.take() else {
            return;
        };
        if !in_blocking_drop()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn_blocking(move || drop(inner));
            return;
        }
        drop(inner);
    }
}

impl Recorder for OffloadOnAsyncDrop<JsonlRecorder> {
    fn capture_policy(&self) -> recording::CapturePolicy {
        self.get()
            .map_or(recording::CapturePolicy::Payload, Recorder::capture_policy)
    }

    fn exchange_policy_lookup(&self) -> ExchangePolicyLookup {
        self.get()
            .map_or(exchange_policy, Recorder::exchange_policy_lookup)
    }

    fn record_call_started(
        &self,
        call_id: &str,
        operation: RecordingOperation,
        target: &RecordingTarget,
    ) {
        if let Some(inner) = self.get() {
            inner.record_call_started(call_id, operation, target);
        }
    }

    fn record_model_call(&self, call_id: &str, call: &ModelCallRecord) {
        if let Some(inner) = self.get() {
            inner.record_model_call(call_id, call);
        }
    }

    fn record_input(&self, id: &str, options: &CallOptions, provider: &str, model: &str) {
        if let Some(inner) = self.get() {
            inner.record_input(id, options, provider, model);
        }
    }

    fn record_input_with_settings(
        &self,
        id: &str,
        options: &CallOptions,
        settings: &aimux_core::operation::OperationSettings,
        provider: &str,
        model: &str,
    ) {
        if let Some(inner) = self.get() {
            inner.record_input_with_settings(id, options, settings, provider, model);
        }
    }

    fn record_decision_input(
        &self,
        id: &str,
        options: &DecideOptions,
        provider: &str,
        model: &str,
    ) {
        if let Some(inner) = self.get() {
            inner.record_decision_input(id, options, provider, model);
        }
    }

    fn record_session(&self, id: &str, session: &str, step: u32) {
        if let Some(inner) = self.get() {
            inner.record_session(id, session, step);
        }
    }

    fn record_exchange(&self, id: &str, exchange: &Exchange) {
        if let Some(inner) = self.get() {
            inner.record_exchange(id, exchange);
        }
    }

    fn record_outcome(&self, id: &str, outcome: &OutcomeRecord) {
        if let Some(inner) = self.get() {
            inner.record_outcome(id, outcome);
        }
    }

    fn record_transport_closed(&self, id: &str) {
        if let Some(inner) = self.get() {
            inner.record_transport_closed(id);
        }
    }

    fn flush(&self) {
        if let Some(inner) = self.get() {
            inner.flush();
        }
    }

    fn try_flush(&self) -> Result<(), RecordingError> {
        self.get().map_or(Ok(()), Recorder::try_flush)
    }
}

enum Backend {
    Ring(RingRecorder),
    Jsonl(OffloadOnAsyncDrop<JsonlRecorder>),
}

/// Keeps backend diagnostics. Capture policies enforce Schema 3 sanitization.
/// Creating a handle does not attach it; stopping does not flush it.
struct RecorderHandle {
    backend: Backend,
}

impl RecorderHandle {
    fn validate(params: &CreateRecorderParams) -> Result<(), OpsError> {
        let CreateRecorderParams {
            backend,
            capture_policy: CapturePolicy::Metadata | CapturePolicy::Payload,
        } = params;
        if let BackendConfig::Ring { capacity } = backend {
            let capacity = capacity.unwrap_or(recording::DEFAULT_RING_CAPACITY);
            if capacity == 0
                || capacity > isize::MAX as usize / std::mem::size_of::<recording::Recording>()
            {
                return Err(invalid("ring capacity must be positive and fit in memory"));
            }
        }
        Ok(())
    }

    fn new(params: CreateRecorderParams) -> Result<Self, OpsError> {
        Self::validate(&params)?;
        let CreateRecorderParams {
            backend,
            capture_policy,
        } = params;
        let policy: recording::CapturePolicy = capture_policy.into();
        let backend = match backend {
            BackendConfig::Ring { capacity } => {
                let capacity = capacity.unwrap_or(recording::DEFAULT_RING_CAPACITY);
                Backend::Ring(RingRecorder::with_options(
                    capacity,
                    policy,
                    exchange_policy,
                ))
            }
            BackendConfig::Jsonl { directory } => Backend::Jsonl(OffloadOnAsyncDrop::new(
                JsonlRecorder::try_new_with_options(directory, policy, exchange_policy)
                    .map_err(OpsError::Recording)?,
            )),
        };
        Ok(Self { backend })
    }

    fn recorder(&self) -> &dyn Recorder {
        match &self.backend {
            Backend::Ring(recorder) => recorder,
            Backend::Jsonl(recorder) => recorder,
        }
    }

    fn stats(&self) -> RecorderStats {
        match &self.backend {
            Backend::Ring(recorder) => RecorderStats::Ring {
                completed: recorder.len(),
                pending: recorder.pending_count(),
                dropped: recorder.dropped_count(),
                pending_evicted: recorder.pending_evicted_count(),
                inconsistent_call_ids: recorder.inconsistent_call_ids(),
            },
            Backend::Jsonl(recorder) => match recorder.get() {
                Some(recorder) => RecorderStats::Jsonl {
                    path: recorder.path(),
                    dropped: recorder.dropped_count(),
                    inconsistent_call_ids: recorder.inconsistent_call_ids(),
                    last_write_error: recorder.last_write_error(),
                },
                None => RecorderStats::Jsonl {
                    path: PathBuf::new(),
                    dropped: 0,
                    inconsistent_call_ids: Vec::new(),
                    last_write_error: None,
                },
            },
        }
    }

    fn export(&self) -> Result<String, OpsError> {
        match &self.backend {
            Backend::Ring(recorder) => {
                let mut bytes = Vec::new();
                recorder
                    .export_jsonl(&mut bytes)
                    .map_err(|e| OpsError::Recording(RecordingError::Write(e.to_string())))?;
                String::from_utf8(bytes)
                    .map_err(|e| OpsError::Binding(BindingError::result_serialization(&e)))
            }
            Backend::Jsonl(recorder) => {
                let recorder = recorder.get().ok_or_else(|| {
                    OpsError::Recording(RecordingError::Write("recorder closed".into()))
                })?;
                recorder.try_flush().map_err(OpsError::Recording)?;
                std::fs::read_to_string(recorder.path())
                    .map_err(|e| OpsError::Recording(RecordingError::Write(e.to_string())))
            }
        }
    }
}

impl Recorder for RecorderHandle {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn capture_policy(&self) -> recording::CapturePolicy {
        self.recorder().capture_policy()
    }

    fn exchange_policy_lookup(&self) -> ExchangePolicyLookup {
        self.recorder().exchange_policy_lookup()
    }

    fn record_call_started(
        &self,
        call_id: &str,
        operation: RecordingOperation,
        target: &RecordingTarget,
    ) {
        self.recorder()
            .record_call_started(call_id, operation, target);
    }

    fn record_model_call(&self, call_id: &str, call: &ModelCallRecord) {
        self.recorder().record_model_call(call_id, call);
    }

    fn record_input(&self, id: &str, options: &CallOptions, provider: &str, model: &str) {
        self.recorder().record_input(id, options, provider, model);
    }

    fn record_input_with_settings(
        &self,
        id: &str,
        options: &CallOptions,
        settings: &aimux_core::operation::OperationSettings,
        provider: &str,
        model: &str,
    ) {
        self.recorder()
            .record_input_with_settings(id, options, settings, provider, model);
    }

    fn record_decision_input(
        &self,
        id: &str,
        options: &DecideOptions,
        provider: &str,
        model: &str,
    ) {
        self.recorder()
            .record_decision_input(id, options, provider, model);
    }

    fn record_session(&self, id: &str, session: &str, step: u32) {
        self.recorder().record_session(id, session, step);
    }

    fn record_exchange(&self, id: &str, exchange: &Exchange) {
        self.recorder().record_exchange(id, exchange);
    }

    fn record_outcome(&self, id: &str, outcome: &OutcomeRecord) {
        self.recorder().record_outcome(id, outcome);
    }

    fn record_transport_closed(&self, id: &str) {
        self.recorder().record_transport_closed(id);
    }

    fn flush(&self) {
        self.recorder().flush();
    }

    fn try_flush(&self) -> Result<(), RecordingError> {
        self.recorder().try_flush()
    }
}

fn invalid(message: impl Into<String>) -> OpsError {
    OpsError::Protocol(ProtocolError::invalid_params(message))
}

#[derive(Serialize, schemars::JsonSchema)]
struct RecorderHandleResult {
    handle: HandleId,
}

#[derive(Serialize, schemars::JsonSchema)]
struct RecorderExport {
    jsonl: String,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum RecorderStats {
    Ring {
        completed: usize,
        pending: usize,
        dropped: u64,
        pending_evicted: u64,
        inconsistent_call_ids: Vec<String>,
    },
    Jsonl {
        path: PathBuf,
        dropped: u64,
        inconsistent_call_ids: Vec<String>,
        last_write_error: Option<String>,
    },
}

fn recorder_entry(target: Target) -> Result<Arc<dyn Recorder>, OpsError> {
    match target {
        Target::Handle(Entry::Recorder(recorder)) => Ok(recorder),
        target => Err(BindingError::InvalidHandle {
            expected: vec![HandleKind::Recorder],
            actual: match target {
                Target::Global => None,
                Target::Handle(entry) => Some(entry.kind()),
            },
        }
        .into()),
    }
}

fn recorder_handle(recorder: &dyn Recorder) -> Result<&RecorderHandle, OpsError> {
    recorder
        .as_any()
        .and_then(|value| value.downcast_ref())
        .ok_or_else(|| {
            aimux_provider::AiMuxError::UnsupportedFunctionality(
                "recorder backend does not expose diagnostics/export".into(),
            )
            .into()
        })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, OpsError> + Send + 'static,
) -> Result<T, OpsError> {
    tokio::task::spawn_blocking(move || run_blocking_drop(work))
        .await
        .map_err(|error| {
            OpsError::Protocol(ProtocolError::InvalidState(format!(
                "recorder worker failed: {error}"
            )))
        })?
}

fn create(ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params = params(value)?;
        RecorderHandle::validate(&params)?;
        let reservation = HandleRegistry::global().reserve()?;
        blocking(move || {
            let recorder = Arc::new(RecorderHandle::new(params)?);
            let handle =
                HandleRegistry::global().commit(ctx.owner, reservation, Entry::Recorder(recorder));
            result(RecorderHandleResult { handle })
        })
        .await
    })
}

fn attach(ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let recorder = recorder_entry(target)?;
        blocking(move || {
            let previous = HandleRegistry::global().attach_recorder(ctx.owner, recorder);
            drop(previous);
            result(())
        })
        .await
    })
}

fn stop(ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let recorder = recorder_entry(target)?;
        blocking(move || {
            let detached = HandleRegistry::global().detach_recorder_if(ctx.owner, &recorder);
            drop(detached);
            result(())
        })
        .await
    })
}

fn flush(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let recorder = recorder_entry(target)?;
        blocking(move || {
            recorder.try_flush().map_err(OpsError::Recording)?;
            result(())
        })
        .await
    })
}

fn stats(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let recorder = recorder_entry(target)?;
        blocking(move || result(recorder_handle(recorder.as_ref())?.stats())).await
    })
}

fn export(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let recorder = recorder_entry(target)?;
        blocking(move || {
            result(RecorderExport {
                jsonl: recorder_handle(recorder.as_ref())?.export()?,
            })
        })
        .await
    })
}

const fn descriptor(
    name: &'static str,
    global: bool,
    request_type: TypeRef,
    result_type: TypeRef,
    side_effects: bool,
    source_symbols: &'static [&'static str],
) -> OpDescriptor {
    OpDescriptor {
        name,
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: if global { &[] } else { &[HandleKind::Recorder] },
        request_type,
        result_type,
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        side_effects,
        retry_owner: "none",
        source_symbols,
    }
}

pub(crate) static OPS: &[OpDescriptor] = &[
    descriptor(
        "recorder.create",
        true,
        TypeRef::of::<CreateRecorderParams>(),
        TypeRef::of::<RecorderHandleResult>(),
        true,
        &[
            "aimux_devtools::recording::RingRecorder",
            "aimux_devtools::recording::JsonlRecorder",
        ],
    ),
    descriptor(
        "recorder.attach",
        false,
        TypeRef::of::<EmptyParams>(),
        TypeRef::of::<()>(),
        true,
        &["aimux_devtools::devtools::RecorderObserver"],
    ),
    descriptor(
        "recorder.stop",
        false,
        TypeRef::of::<EmptyParams>(),
        TypeRef::of::<()>(),
        true,
        &["aimux_recording_stop"],
    ),
    descriptor(
        "recorder.flush",
        false,
        TypeRef::of::<EmptyParams>(),
        TypeRef::of::<()>(),
        true,
        &["aimux_recording_flush", "aimux_recording_try_flush"],
    ),
    descriptor(
        "recorder.stats",
        false,
        TypeRef::of::<EmptyParams>(),
        TypeRef::of::<RecorderStats>(),
        false,
        &[
            "RingRecorder::len",
            "RingRecorder::dropped_count",
            "JsonlRecorder::last_write_error",
        ],
    ),
    descriptor(
        "recorder.export",
        false,
        TypeRef::of::<EmptyParams>(),
        TypeRef::of::<RecorderExport>(),
        true,
        &["RingRecorder::export_jsonl", "JsonlRecorder::path"],
    ),
];

pub(crate) fn register(registry: &mut Vec<(&'static OpDescriptor, Handler)>) {
    let handlers: [crate::dispatch::CallHandler; 6] = [create, attach, stop, flush, stats, export];
    registry.extend(
        OPS.iter()
            .zip(handlers)
            .map(|(descriptor, handler)| (descriptor, Handler::Call(handler))),
    );
}

#[cfg(test)]
mod tests {
    fn parse_result(json: String) -> serde_json::Value {
        serde_json::from_str(&json).unwrap()
    }

    use super::*;
    use aimux_devtools::recording::{OutcomeStatus, Recording};
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn ring() -> Arc<RecorderHandle> {
        Arc::new(
            RecorderHandle::new(
                params(json!({
                    "backend": {"type": "ring", "capacity": 2}, "capturePolicy": "payload"
                }))
                .unwrap(),
            )
            .unwrap(),
        )
    }

    fn record(recorder: &RecorderHandle, id: &str) {
        let options: CallOptions = serde_json::from_value(json!({
            "prompt": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]
        }))
        .unwrap();
        recorder.record_input(id, &options, "test", "model");
        recorder.record_outcome(
            id,
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                ..Default::default()
            },
        );
        recorder.record_transport_closed(id);
    }

    #[test]
    fn strict_controls_and_explicit_policy() {
        for value in [
            json!({"backend": {"type": "ring"}}),
            json!({"backend": {"type": "ring"}, "capturePolicy": "full"}),
            json!({"backend": {"type": "ring", "unknown": 1}, "capturePolicy": "payload"}),
            json!({"backend": {"type": "ring"}, "capturePolicy": "unknown"}),
            json!({"backend": {"type": "ring"}, "capturePolicy": "payload", "unknown": 1}),
        ] {
            assert!(params::<CreateRecorderParams>(value).is_err());
        }
        assert!(params::<EmptyParams>(json!({"unknown": 1})).is_err());
        for capacity in [0, usize::MAX] {
            assert!(
                RecorderHandle::new(CreateRecorderParams {
                    backend: BackendConfig::Ring {
                        capacity: Some(capacity)
                    },
                    capture_policy: CapturePolicy::Payload,
                })
                .is_err()
            );
        }
        assert!(
            RecorderHandle::new(CreateRecorderParams {
                backend: BackendConfig::Ring { capacity: Some(2) },
                capture_policy: CapturePolicy::Metadata,
            })
            .is_ok()
        );
    }

    #[test]
    fn ring_exports_real_recordings_and_reports_eviction() {
        let recorder = ring();
        assert!(recorder.export().unwrap().is_empty());
        for id in ["first", "second", "third"] {
            record(&recorder, id);
        }
        recorder.try_flush().unwrap();
        let exported = recorder.export().unwrap();
        let records: Vec<Recording> = exported
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].call_id, "second");
        assert!(records.iter().all(|r| r.complete));
        assert_eq!(
            parse_result(result(recorder.stats()).unwrap())["dropped"],
            1
        );
        assert_eq!(
            parse_result(result(recorder.stats()).unwrap())["pending"],
            0
        );
    }

    #[test]
    fn forwards_session_target_and_stream_exchange_completion() {
        let recorder = ring();
        let pending_exchange: Exchange = serde_json::from_value(json!({
            "exchangeId": "0.1.1",
            "phase": "model",
            "modelCall": {"seq": 0, "attempt": 1},
            "exchangeIndex": 1,
            "boundary": "transport-leaf",
            "request": {
                "method": "POST",
                "url": "https://example.test",
                "headers": [],
                "body": {"type": "not-applicable"}
            },
            "chunks": {"type": "not-applicable"},
            "timing": {}
        }))
        .unwrap();
        recorder.record_call_started(
            "stream",
            RecordingOperation::LanguageModel,
            &RecordingTarget {
                model_ref: Some(recording::RecordedModelRef {
                    namespace: "app".into(),
                    key: "work".into(),
                    method: "chat".into(),
                    model_id: "model".into(),
                }),
                model: recording::RecordedModel {
                    provider: "test".into(),
                    model_id: "model".into(),
                },
            },
        );
        recorder.record_session("stream", "session", 2);
        recorder.record_exchange("stream", &pending_exchange);
        record(&recorder, "stream");
        assert_eq!(
            parse_result(result(recorder.stats()).unwrap())["completed"],
            0
        );
        assert_eq!(
            parse_result(result(recorder.stats()).unwrap())["pending"],
            1
        );
        let final_exchange: Exchange = serde_json::from_value(json!({
            "exchangeId": "0.1.1",
            "phase": "model",
            "modelCall": {"seq": 0, "attempt": 1},
            "exchangeIndex": 1,
            "boundary": "transport-leaf",
            "request": {
                "method": "POST",
                "url": "https://example.test",
                "headers": [],
                "body": {"type": "not-applicable"}
            },
            "response": {"status": 200, "headers": []},
            "chunks": {"type": "captured", "value": [{"offsetUs": 1000, "data": "e30="}]},
            "timing": {"responseHeadOffsetUs": 1000, "terminalOffsetUs": 2000},
            "terminal": {"type": "completed", "by": "eof"}
        }))
        .unwrap();
        recorder.record_exchange("stream", &final_exchange);
        let saved: Recording = serde_json::from_str(recorder.export().unwrap().trim()).unwrap();
        assert!(saved.complete);
        assert_eq!(saved.session_id.as_deref(), Some("session"));
        assert_eq!(saved.session_step, Some(2));
        assert_eq!(
            saved.target.model_ref.as_ref().map(|r| r.key.as_str()),
            Some("work")
        );
        assert_eq!(
            saved.exchanges[0].terminal,
            Some(recording::ExchangeTerminal::Completed {
                by: recording::CompletionReason::Eof,
            })
        );
    }

    fn directory() -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "aimux-ops-recorder-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn jsonl_flush_and_export_and_init_failures() {
        let dir = directory();
        let recorder = RecorderHandle::new(CreateRecorderParams {
            backend: BackendConfig::Jsonl {
                directory: dir.clone(),
            },
            capture_policy: CapturePolicy::Payload,
        })
        .unwrap();
        record(&recorder, "persisted");
        recorder.try_flush().unwrap();
        let exported = recorder.export().unwrap();
        let saved: Recording = serde_json::from_str(exported.trim()).unwrap();
        assert_eq!(saved.call_id, "persisted");
        assert!(saved.complete);
        assert_eq!(
            std::fs::read_to_string(dir.join("recordings.jsonl")).unwrap(),
            exported
        );
        std::fs::remove_file(dir.join("recordings.jsonl")).unwrap();
        assert!(
            matches!(
                recorder.export(),
                Err(OpsError::Recording(RecordingError::Write(_)))
            ),
            "A missing recording file must produce an export error"
        );
        drop(recorder);
        let blocked_file = dir.join("blocked-file");
        std::fs::create_dir_all(blocked_file.join("recordings.jsonl")).unwrap();
        assert!(matches!(
            RecorderHandle::new(CreateRecorderParams {
                backend: BackendConfig::Jsonl {
                    directory: blocked_file
                },
                capture_policy: CapturePolicy::Payload,
            }),
            Err(OpsError::Recording(RecordingError::OpenFile { .. }))
        ));
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "occupied").unwrap();
        assert!(matches!(
            RecorderHandle::new(CreateRecorderParams {
                backend: BackendConfig::Jsonl {
                    directory: blocker.join("nested")
                },
                capture_policy: CapturePolicy::Payload,
            }),
            Err(OpsError::Recording(RecordingError::Init { .. }))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn flush_reports_actual_persistence_failure() {
        use std::os::unix::fs::symlink;
        let dir = directory();
        std::fs::create_dir_all(&dir).unwrap();
        symlink("/dev/full", dir.join("recordings.jsonl")).unwrap();
        let recorder = Arc::new(
            RecorderHandle::new(CreateRecorderParams {
                backend: BackendConfig::Jsonl {
                    directory: dir.clone(),
                },
                capture_policy: CapturePolicy::Payload,
            })
            .unwrap(),
        );
        record(&recorder, "cannot-sync");
        let owner = crate::handle::Owner::new_node().unwrap();
        assert!(
            matches!(
                flush(
                    Ctx { owner, abort: None },
                    Target::Handle(Entry::Recorder(recorder.clone())),
                    json!({}).into()
                )
                .await,
                Err(OpsError::Recording(RecordingError::Write(_)))
            ),
            "flushing to /dev/full must report ENOSPC as a recording write error"
        );
        HandleRegistry::global().release_owner(owner);
        assert!(recorder.export().is_err());
        drop(recorder);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn attach_is_explicit_and_stop_only_detaches_its_own_recorder() {
        let owner = crate::handle::Owner::new_node().unwrap();
        let owner_ctx = || Ctx { owner, abort: None };
        let first = ring();
        let second = ring();
        {
            attach(
                owner_ctx(),
                Target::Handle(Entry::Recorder(first.clone())),
                json!({}).into(),
            )
            .await
            .unwrap();
            let snapshot = HandleRegistry::global().owner_recorder(owner).unwrap();
            attach(
                owner_ctx(),
                Target::Handle(Entry::Recorder(second.clone())),
                json!({}).into(),
            )
            .await
            .unwrap();
            stop(
                owner_ctx(),
                Target::Handle(Entry::Recorder(first)),
                json!({}).into(),
            )
            .await
            .unwrap();
            let second_trait: Arc<dyn Recorder> = second.clone();
            assert!(Arc::ptr_eq(
                &HandleRegistry::global().owner_recorder(owner).unwrap(),
                &second_trait
            ));
            stop(
                owner_ctx(),
                Target::Handle(Entry::Recorder(second.clone())),
                json!({}).into(),
            )
            .await
            .unwrap();
            assert!(HandleRegistry::global().owner_recorder(owner).is_none());
            assert!(!Arc::ptr_eq(&snapshot, &second_trait));
            record(&second, "after-stop");
            assert_eq!(
                parse_result(result(second.stats()).unwrap())["completed"],
                1
            );
            assert_eq!(
                parse_result(
                    stats(
                        owner_ctx(),
                        Target::Handle(Entry::Recorder(second.clone())),
                        json!({}).into()
                    )
                    .await
                    .unwrap()
                )["completed"],
                1
            );
            assert!(
                export(
                    owner_ctx(),
                    Target::Handle(Entry::Recorder(second)),
                    json!({"extra": true}).into()
                )
                .await
                .is_err()
            );
        }
        HandleRegistry::global().release_owner(owner);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn offload_on_async_drop_does_not_block_current_thread_worker_and_runs_inline_in_blocking_drop()
     {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct BlockingDrop {
            started: Option<tokio::sync::oneshot::Sender<()>>,
            release: std::sync::mpsc::Receiver<()>,
            done: Arc<AtomicBool>,
        }
        impl Drop for BlockingDrop {
            fn drop(&mut self) {
                if let Some(tx) = self.started.take() {
                    let _ = tx.send(());
                }
                let _ = self.release.recv_timeout(std::time::Duration::from_secs(5));
                self.done.store(true, Ordering::SeqCst);
            }
        }
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let wrapped = OffloadOnAsyncDrop::new(BlockingDrop {
            started: Some(started_tx),
            release: release_rx,
            done: done.clone(),
        });
        drop(wrapped);
        started_rx.await.unwrap();
        assert!(
            !done.load(Ordering::SeqCst),
            "A blocked destructor must allow other tasks on the current thread to run"
        );
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(done.load(Ordering::SeqCst));

        let inline_done = Arc::new(AtomicBool::new(false));
        struct InlineDrop(Arc<AtomicBool>);
        impl Drop for InlineDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        run_blocking_drop(|| drop(OffloadOnAsyncDrop::new(InlineDrop(inline_done.clone()))));
        assert!(
            inline_done.load(Ordering::SeqCst),
            "run_blocking_drop must complete destruction before returning"
        );
    }
}
