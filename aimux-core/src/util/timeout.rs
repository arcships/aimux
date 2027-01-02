//! Core-owned operation deadlines and caller cancellation.

use std::future::{Future, pending};

use tokio::time::Instant;

use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::options::TimeoutConfiguration;

/// Deadlines shared by the establishment and streaming phases of one model
/// operation. No timer task is spawned: the future currently driving the
/// operation observes the deadline directly — for a returned stream that is
/// the pump task in `generate::stream_text`, so deadlines measure provider
/// output arrival rather than consumer polling.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OperationTimeout {
    total: Option<TimeoutDeadline>,
    step: Option<TimeoutDeadline>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TimeoutDeadline {
    pub(crate) at: Instant,
    label: &'static str,
    duration_ms: u64,
}

impl TimeoutDeadline {
    #[cfg(feature = "generate-text")]
    pub(crate) fn from_now(label: &'static str, duration_ms: u64) -> Result<Self, AiMuxError> {
        Self::after(Instant::now(), label, duration_ms)
    }

    fn after(start: Instant, label: &'static str, duration_ms: u64) -> Result<Self, AiMuxError> {
        let at = start
            .checked_add(std::time::Duration::from_millis(duration_ms))
            .ok_or_else(|| {
                AiMuxError::invalid_argument(format!(
                    "{label} timeout of {duration_ms}ms exceeds the supported range"
                ))
            })?;
        Ok(Self {
            at,
            label,
            duration_ms,
        })
    }

    #[must_use]
    pub(crate) fn error(self) -> AiMuxError {
        AiMuxError::Timeout(format!(
            "{} timeout of {}ms exceeded",
            self.label, self.duration_ms
        ))
    }
}

impl OperationTimeout {
    pub(crate) fn new(configuration: TimeoutConfiguration) -> Result<Self, AiMuxError> {
        let now = Instant::now();
        let total = configuration
            .total_ms
            .map(|duration_ms| TimeoutDeadline::after(now, "Total", duration_ms))
            .transpose()?;
        let step = configuration
            .step_ms
            .map(|duration_ms| TimeoutDeadline::after(now, "Step", duration_ms))
            .transpose()?;

        // Validate streaming-only durations here as well, before a provider
        // operation starts. Their actual deadlines begin at stream-specific
        // points and are constructed again with the same checked helper.
        if let Some(duration_ms) = configuration.first_chunk_ms {
            TimeoutDeadline::after(now, "First chunk", duration_ms)?;
        }
        if let Some(duration_ms) = configuration.chunk_ms {
            TimeoutDeadline::after(now, "Chunk", duration_ms)?;
        }

        Ok(Self { total, step })
    }

    /// The first active operation deadline. Aimux currently has one model
    /// step, so total and step begin together.
    #[must_use]
    pub(crate) fn deadline(self) -> Option<TimeoutDeadline> {
        match (self.total, self.step) {
            (Some(total), Some(step)) if step.at < total.at => Some(step),
            (Some(total), _) => Some(total),
            (None, step) => step,
        }
    }
}

/// Run an operation while directly observing caller cancellation and its
/// total/step deadline. Dropping `operation` cancels the in-flight Rust HTTP
/// future; timeout is not represented by mutating an AbortSignal.
pub(crate) async fn run<T>(
    operation: impl Future<Output = Result<T, AiMuxError>>,
    abort_signal: Option<&AbortSignal>,
    timeout: OperationTimeout,
) -> Result<T, AiMuxError> {
    run_until(operation, abort_signal, timeout.deadline()).await
}

/// The earlier of two optional deadlines.
#[cfg(feature = "generate-text")]
pub(crate) fn min_deadline(
    a: Option<TimeoutDeadline>,
    b: Option<TimeoutDeadline>,
) -> Option<TimeoutDeadline> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.at < a.at { b } else { a }),
        (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
        (None, None) => None,
    }
}

/// [`run`] with an explicit deadline, for callers that race additional
/// phase-specific deadlines (the stream setup phase also observes
/// `first_chunk_ms`).
pub(crate) async fn run_until<T>(
    operation: impl Future<Output = Result<T, AiMuxError>>,
    abort_signal: Option<&AbortSignal>,
    deadline: Option<TimeoutDeadline>,
) -> Result<T, AiMuxError> {
    tokio::select! {
        biased;
        () = wait_for_abort(abort_signal) => {
            Err(AiMuxError::Aborted("request aborted".into()))
        }
        () = wait_for_deadline(deadline) => {
            Err(deadline.expect("deadline future only resolves for a deadline").error())
        }
        result = operation => result,
    }
}

pub(crate) async fn wait_for_abort(signal: Option<&AbortSignal>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => pending().await,
    }
}

pub(crate) async fn wait_for_deadline(deadline: Option<TimeoutDeadline>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.at).await,
        None => pending().await,
    }
}
