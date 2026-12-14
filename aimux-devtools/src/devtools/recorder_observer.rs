//! [`CallObserver`] adapter bridging call-layer lifecycle events and leaf HTTP
//! exchanges into a Schema 3 [`Recorder`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use aimux_core::observation::{
    CallFinishEvent, CallInput, CallInputEvent, CallObserver, CallOutcome, CallStartEvent,
    ModelCallEvent, OperationKind,
};
use aimux_provider_utils::FetchObserver;

use crate::recording::{
    Captured, ModelCallRecord, ModelCallRef, OutcomeRecord, OutcomeStatus, RecordedModel,
    RecordedModelRef, RecordedOutcomeError, Recorder, RecorderFetchObserver, RecordingOperation,
    RecordingTarget, ai_mux_error_name, classify_decision_result, classify_error_detail,
};

struct ActiveRecordedCall {
    operation: RecordingOperation,
    target: RecordingTarget,
    input_recorded: bool,
    pending_model_calls: Vec<ModelCallRecord>,
}

/// [`CallObserver`] adapter bridging call-layer lifecycle events and leaf HTTP
/// exchanges into a Schema 3 [`Recorder`].
pub struct RecorderObserver {
    recorder: Arc<dyn Recorder>,
    fetch_observer: Arc<RecorderFetchObserver>,
    calls: Mutex<HashMap<String, ActiveRecordedCall>>,
}

impl RecorderObserver {
    /// Creates an observer backed by `recorder` with one shared
    /// [`RecorderFetchObserver`].
    #[must_use]
    pub fn new(recorder: Arc<dyn Recorder>) -> Self {
        let fetch_observer = Arc::new(RecorderFetchObserver::for_devtools(Arc::clone(&recorder)));
        Self {
            recorder,
            fetch_observer,
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the underlying [`Recorder`].
    #[must_use]
    pub fn recorder(&self) -> &Arc<dyn Recorder> {
        &self.recorder
    }
}

impl CallObserver for RecorderObserver {
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> {
        Some(Arc::clone(&self.fetch_observer) as Arc<dyn FetchObserver>)
    }

    fn on_call_started(&self, event: &CallStartEvent<'_>) {
        let operation = match event.operation {
            OperationKind::LanguageModel => RecordingOperation::LanguageModel,
            OperationKind::Decision => RecordingOperation::Decision,
            _ => return,
        };
        let provider = event.model.provider.to_string();
        let model_id = event.model.model_id.to_string();
        let target = RecordingTarget {
            model_ref: event.target_ref.map(|r| RecordedModelRef {
                namespace: r.namespace.to_string(),
                key: r.key.to_string(),
                method: r.method.to_string(),
                model_id: r.model_id.to_string(),
            }),
            model: RecordedModel {
                provider: provider.clone(),
                model_id: model_id.clone(),
            },
        };
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        calls.insert(
            event.call_id.to_owned(),
            ActiveRecordedCall {
                operation,
                target,
                input_recorded: false,
                pending_model_calls: Vec::new(),
            },
        );
    }

    fn on_model_call(&self, event: &ModelCallEvent<'_>) {
        let immediate = {
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = calls.get_mut(event.call_id) else {
                return;
            };
            let model = event.model.map_or_else(
                || entry.target.model.clone(),
                |m| RecordedModel {
                    provider: m.provider.to_string(),
                    model_id: m.model_id.to_string(),
                },
            );
            let record = ModelCallRecord {
                seq: event.model_call.seq,
                attempt: event.model_call.attempt,
                parent: event.parent.map(|p| ModelCallRef {
                    seq: p.seq,
                    attempt: p.attempt,
                }),
                step_label: event.step_label.map(str::to_owned),
                model,
            };
            if entry.input_recorded {
                Some(record)
            } else {
                entry.pending_model_calls.push(record);
                None
            }
        };
        if let Some(record) = immediate {
            self.recorder.record_model_call(event.call_id, &record);
        }
    }

    fn on_call_input(&self, event: &CallInputEvent<'_>) {
        if !matches!(
            event.input,
            CallInput::LanguageModel { .. } | CallInput::Decision { .. }
        ) {
            return;
        }
        let Some((operation, target, pending_model_calls)) = ({
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls.get_mut(event.call_id).map(|entry| {
                entry.input_recorded = true;
                let buffered = std::mem::take(&mut entry.pending_model_calls);
                (entry.operation, entry.target.clone(), buffered)
            })
        }) else {
            return;
        };
        let provider = target.model.provider.clone();
        let model_id = target.model.model_id.clone();
        self.recorder
            .record_call_started(event.call_id, operation, &target);
        for record in &pending_model_calls {
            self.recorder.record_model_call(event.call_id, record);
        }
        match &event.input {
            CallInput::LanguageModel { options, settings } => {
                self.recorder.record_input_with_settings(
                    event.call_id,
                    options,
                    settings,
                    &provider,
                    &model_id,
                );
            }
            CallInput::Decision { options } => {
                self.recorder
                    .record_decision_input(event.call_id, options, &provider, &model_id);
            }
            _ => {}
        }
    }

    fn on_call_finished(&self, event: &CallFinishEvent<'_>) {
        let should_record = {
            let calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls
                .get(event.call_id)
                .is_some_and(|entry| entry.input_recorded)
        };
        if !should_record {
            return;
        }
        let capture_policy = self.recorder.capture_policy();
        let outcome = match &event.outcome {
            CallOutcome::LanguageModel {
                finish_reason,
                usage,
            } => OutcomeRecord::success(*finish_reason, usage),
            CallOutcome::Decision { result } => OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: None,
                usage: serde_json::to_value(result.usage).ok(),
                error: None,
                error_detail: Captured::NotApplicable,
                decision_result: classify_decision_result(result, capture_policy),
            },
            CallOutcome::Error { error, usage } => {
                let verified = self.fetch_observer.verified_exchanges(event.call_id);
                OutcomeRecord {
                    status: OutcomeStatus::Error,
                    finish_reason: None,
                    usage: usage.and_then(|u| serde_json::to_value(u).ok()),
                    error: Some(RecordedOutcomeError {
                        name: ai_mux_error_name(error).to_owned(),
                    }),
                    error_detail: classify_error_detail(error, capture_policy, &verified),
                    decision_result: Captured::NotApplicable,
                }
            }
            CallOutcome::Cancelled => OutcomeRecord::cancelled(),
            CallOutcome::Incomplete => OutcomeRecord::incomplete(),
            _ => return,
        };
        self.recorder.record_outcome(event.call_id, &outcome);
    }

    fn on_transport_closed(&self, call_id: &str) {
        let removed = {
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            calls.remove(call_id)
        };
        self.fetch_observer.clear_call(call_id);
        if removed.is_some_and(|entry| entry.input_recorded) {
            self.recorder.record_transport_closed(call_id);
        }
    }
}
