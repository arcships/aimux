//! Structured replay error taxonomy (RFC-0048 §5.1 / §7).

/// Replay loading, eligibility, matching, and execution errors.
///
/// Variant declaration order matches the `aimux-ops` `recording` error codes `106..=116`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    #[error("unsupported recording schema {found}: only schema 3 is supported")]
    UnsupportedRecordingSchema { found: u32 },
    #[error("invalid recording fixture at line {line}: {message}")]
    InvalidFixture { line: usize, message: String },
    #[error("replay not possible: {}", reasons.join(", "))]
    ReplayNotPossible { reasons: Vec<String> },
    #[error("offline construction unavailable for provider '{provider}'")]
    OfflineConstructionUnavailable { provider: String },
    #[error("replay miss: {summary}")]
    ReplayMiss { summary: String },
    #[error("replay ambiguous across exchanges: {}", exchange_ids.join(", "))]
    ReplayAmbiguous { exchange_ids: Vec<String> },
    #[error("replay out of order at exchange {exchange_id}")]
    ReplayOutOfOrder { exchange_id: String },
    #[error("replay unused exchanges: {}", exchange_ids.join(", "))]
    ReplayUnusedExchange { exchange_ids: Vec<String> },
    #[error("replay cancelled")]
    ReplayCancelled,
    #[error("replay resource limit exceeded: {what}")]
    ReplayResourceLimit { what: String },
    #[error("replay read past recorded end of exchange {exchange_id}")]
    ReplayBeyondRecording { exchange_id: String },
}

impl ReplayError {
    /// Stable error variant identifier exposed in ops envelopes (`error.name`).
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedRecordingSchema { .. } => "UnsupportedRecordingSchema",
            Self::InvalidFixture { .. } => "InvalidFixture",
            Self::ReplayNotPossible { .. } => "ReplayNotPossible",
            Self::OfflineConstructionUnavailable { .. } => "OfflineConstructionUnavailable",
            Self::ReplayMiss { .. } => "ReplayMiss",
            Self::ReplayAmbiguous { .. } => "ReplayAmbiguous",
            Self::ReplayOutOfOrder { .. } => "ReplayOutOfOrder",
            Self::ReplayUnusedExchange { .. } => "ReplayUnusedExchange",
            Self::ReplayCancelled => "ReplayCancelled",
            Self::ReplayResourceLimit { .. } => "ReplayResourceLimit",
            Self::ReplayBeyondRecording { .. } => "ReplayBeyondRecording",
        }
    }
}
