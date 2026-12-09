//! Immutable transport correlation value types (`ModelCallAttempt`, `ExchangePhase`,
//! `DiagnosticModel`, `ExchangeMeta`).

use std::sync::Arc;

/// Identifies one logical model-call attempt within an operation (`(seq, attempt)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelCallAttempt {
    /// Logical model call sequence (`0` for root; `1, 2, ...` for composite or batch/poll steps).
    pub seq: u64,
    /// 1-based retry attempt within `seq`.
    pub attempt: u32,
}

/// Phase of an HTTP exchange relative to the enclosing operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExchangePhase {
    Prepare,
    #[default]
    Model,
    Auxiliary,
}

/// Provider/model identity visible to transport observers (RFC-0048 §3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiagnosticModel {
    pub provider: Arc<str>,
    pub model_id: Arc<str>,
}

impl DiagnosticModel {
    #[must_use]
    pub fn new(provider: impl Into<Arc<str>>, model_id: impl Into<Arc<str>>) -> Self {
        Self {
            provider: provider.into(),
            model_id: model_id.into(),
        }
    }
}

/// Immutable correlation snapshot captured at leaf HTTP exchange start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeMeta {
    pub call_id: Arc<str>,
    pub parent_call_id: Option<Arc<str>>,
    pub operation: Option<Arc<str>>,
    pub phase: ExchangePhase,
    pub model_call: ModelCallAttempt,
    pub parent: Option<ModelCallAttempt>,
    pub step_label: Option<Arc<str>>,
    pub model: Option<DiagnosticModel>,
    /// 1-based exchange index within `model_call`.
    pub exchange_index: u32,
}

impl ExchangeMeta {
    /// Formats `"<seq>.<attempt>.<exchange_index>"` (RFC-0048 §3 `exchangeId`).
    #[must_use]
    pub fn exchange_id(&self) -> String {
        format!(
            "{}.{}.{}",
            self.model_call.seq, self.model_call.attempt, self.exchange_index
        )
    }
}
