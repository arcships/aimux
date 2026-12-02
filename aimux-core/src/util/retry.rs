//! Operation-level retry, aligned with the AI SDK retry utilities.

use std::future::Future;
use std::time::Duration;

use rand::Rng;

use aimux_provider::AbortSignal;
use aimux_provider::error::{AiMuxError, RetryError, RetryErrorReason};
use aimux_provider_utils::DiagnosticScope;

/// Default maximum number of retries after the initial attempt.
pub(super) const DEFAULT_MAX_RETRIES: u32 = 2;
/// Default delay before the first retry, in milliseconds.
pub(super) const DEFAULT_INITIAL_DELAY_MS: u64 = 2_000;
/// Default multiplier applied to the delay after each retry.
pub(super) const DEFAULT_BACKOFF_FACTOR: u32 = 2;

/// A prepared operation retry function and its resolved retry count.
///
/// This is the Rust representation of the AI SDK's
/// `prepareRetries()` result: `{ maxRetries, retry }`.
#[derive(Debug, Clone)]
pub(crate) struct PreparedRetries {
    /// The effective maximum after applying the default.
    pub max_retries: u32,
    pub(super) initial_delay_ms: u64,
    pub(super) backoff_factor: u64,
    abort_signal: Option<AbortSignal>,
}

/// Bind the call-level retry count, applying [`DEFAULT_MAX_RETRIES`] when the
/// caller gave none. The delay and backoff factor are the fixed
/// [`DEFAULT_INITIAL_DELAY_MS`] / [`DEFAULT_BACKOFF_FACTOR`] constants: retry
/// is a call-level concern with no provider-level settings.
#[must_use]
pub(crate) fn prepare_retries(
    max_retries: Option<u32>,
    abort: Option<AbortSignal>,
) -> PreparedRetries {
    PreparedRetries {
        max_retries: max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
        initial_delay_ms: DEFAULT_INITIAL_DELAY_MS,
        backoff_factor: u64::from(DEFAULT_BACKOFF_FACTOR),
        abort_signal: abort,
    }
}

impl PreparedRetries {
    /// Retry a complete operation using API-call retryability and response hints.
    ///
    /// # Errors
    ///
    /// Returns the operation error, retry exhaustion, or caller cancellation.
    pub async fn retry<F, Fut, T>(&self, operation: F) -> Result<T, AiMuxError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, AiMuxError>>,
    {
        retry_with_exponential_backoff_respecting_retry_headers(
            operation,
            self.max_retries,
            self.initial_delay_ms,
            self.backoff_factor,
            self.abort_signal.as_ref(),
        )
        .await
    }
}

async fn retry_with_exponential_backoff_respecting_retry_headers<F, Fut, T>(
    operation: F,
    max_retries: u32,
    initial_delay_ms: u64,
    backoff_factor: u64,
    abort_signal: Option<&AbortSignal>,
) -> Result<T, AiMuxError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, AiMuxError>>,
{
    retry_with_exponential_backoff(
        operation,
        max_retries,
        initial_delay_ms,
        backoff_factor,
        abort_signal,
        |error: &AiMuxError| matches!(error, AiMuxError::ApiCall(detail) if detail.is_retryable),
        |error: &AiMuxError, exponential_delay| {
            retry_delay_with_jitter(error, exponential_delay, |maximum| {
                rand::thread_rng().gen_range(0..=maximum)
            })
        },
    )
    .await
}

/// Generic exponential retry primitive. The caller supplies retry
/// classification and delay selection.
///
/// # Errors
///
/// Returns the operation error, retry exhaustion, or caller cancellation.
pub(crate) async fn retry_with_exponential_backoff<F, Fut, T, ShouldRetry, GetDelay>(
    mut operation: F,
    max_retries: u32,
    initial_delay_ms: u64,
    backoff_factor: u64,
    abort_signal: Option<&AbortSignal>,
    mut should_retry: ShouldRetry,
    mut get_delay_ms: GetDelay,
) -> Result<T, AiMuxError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, AiMuxError>>,
    ShouldRetry: FnMut(&AiMuxError) -> bool,
    GetDelay: FnMut(&AiMuxError, u64) -> u64,
{
    let mut errors = Vec::new();
    let mut exponential_delay = initial_delay_ms;
    let base_scope = DiagnosticScope::current();

    loop {
        let attempt_scope = base_scope.as_ref().map(DiagnosticScope::next_attempt);
        let attempt_future = async {
            match abort_signal {
                Some(signal) => {
                    if signal.is_aborted() {
                        return Err(AiMuxError::from_abort_signal(signal));
                    }
                    tokio::select! {
                        biased;
                        () = signal.cancelled() => Err(AiMuxError::from_abort_signal(signal)),
                        result = async { operation().await } => result,
                    }
                }
                None => operation().await,
            }
        };
        let result = match attempt_scope {
            Some(scope) => DiagnosticScope::scope(Some(scope), attempt_future).await,
            None => attempt_future.await,
        };

        match result {
            Ok(value) => return Ok(value),
            Err(error @ (AiMuxError::Aborted(_) | AiMuxError::Timeout(_))) => {
                return Err(error);
            }
            // A safe inner exchange may exhaust its own retries inside a
            // larger non-idempotent operation. Pass that exhaustion through
            // so the enclosing operation is not submitted again.
            Err(error @ AiMuxError::Retry(_)) => return Err(error),
            Err(error) if max_retries == 0 => return Err(error),
            Err(error) => {
                tracing::warn!(
                    target: "aimux_core::retry",
                    attempt = errors.len() + 1,
                    error = %error,
                    "operation attempt failed"
                );
                errors.push(error);
                let try_number = errors.len() as u32;

                if try_number > max_retries {
                    tracing::error!(
                        target: "aimux_core::retry",
                        attempts = errors.len(),
                        error = %errors.last().expect("retry history is non-empty"),
                        "operation retry exhausted"
                    );
                    return Err(AiMuxError::Retry(RetryError {
                        reason: RetryErrorReason::MaxRetriesExceeded,
                        errors,
                    }));
                }

                let error = errors.last().expect("attempt error was just appended");
                if should_retry(error) {
                    let retry_delay = get_delay_ms(error, exponential_delay);
                    delay(Duration::from_millis(retry_delay), abort_signal).await?;
                    exponential_delay = exponential_delay.saturating_mul(backoff_factor);
                    continue;
                }

                if try_number == 1 {
                    tracing::error!(
                        target: "aimux_core::retry",
                        error = %error,
                        "operation failed without retry"
                    );
                    return Err(errors.pop().expect("the first attempt error exists"));
                }

                tracing::error!(
                    target: "aimux_core::retry",
                    attempts = errors.len(),
                    error = %error,
                    "operation stopped on non-retryable error"
                );
                return Err(AiMuxError::Retry(RetryError {
                    reason: RetryErrorReason::ErrorNotRetryable,
                    errors,
                }));
            }
        }
    }
}

/// Abort-aware delay between attempts (also used by video poll pacing).
///
/// # Errors
///
/// Returns [`AiMuxError::Aborted`] when the caller cancels during the delay.
pub(crate) async fn delay(
    duration: Duration,
    abort_signal: Option<&AbortSignal>,
) -> Result<(), AiMuxError> {
    match abort_signal {
        Some(signal) => {
            tokio::select! {
                biased;
                () = signal.cancelled() => Err(AiMuxError::from_abort_signal(signal)),
                () = tokio::time::sleep(duration) => Ok(()),
            }
        }
        None => {
            tokio::time::sleep(duration).await;
            Ok(())
        }
    }
}

pub(super) fn retry_header_delay(error: &AiMuxError, exponential_delay: u64) -> Option<u64> {
    let parsed = u64::try_from(error.retry_after_hint()?).ok()?;

    (parsed < 60_000 || parsed < exponential_delay).then_some(parsed)
}

pub(super) fn retry_delay_with_jitter(
    error: &AiMuxError,
    exponential_delay: u64,
    jitter: impl FnOnce(u64) -> u64,
) -> u64 {
    retry_header_delay(error, exponential_delay)
        .unwrap_or_else(|| jitter(exponential_delay).min(exponential_delay))
}
