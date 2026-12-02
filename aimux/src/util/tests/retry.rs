use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::retry::*;
use aimux_provider::AbortSignal;
use aimux_provider::ApiCallError;
use aimux_provider::error::{AiMuxError, RetryError, RetryErrorReason};

fn api_error(retryable: bool) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        is_retryable: retryable,
        ..ApiCallError::new("retry", "https://example.test", serde_json::json!({}))
    }))
}

fn api_error_with_headers(status: u16, headers: &[(&str, &str)]) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(status),
        response_headers: Some(
            headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<HashMap<_, _>>(),
        ),
        is_retryable: true,
        ..ApiCallError::new("retry", "https://example.test", serde_json::json!({}))
    }))
}

fn should_retry(error: &AiMuxError) -> bool {
    error.is_retryable()
}

fn unchanged_delay(_error: &AiMuxError, delay: u64) -> u64 {
    delay
}

#[tokio::test]
async fn prepared_retries_resolves_the_default_and_binds_abort() {
    assert_eq!(prepare_retries(None, None).max_retries, 2);

    let signal = AbortSignal::new();
    signal.abort();
    let retries = prepare_retries(Some(4), Some(signal));
    let attempts = AtomicUsize::new(0);

    let error = retries
        .retry(|| {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Ok::<(), AiMuxError>(()) }
        })
        .await
        .unwrap_err();

    assert_eq!(retries.max_retries, 4);
    assert!(matches!(error, AiMuxError::Aborted(_)));
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
}

#[test]
fn prepared_retries_use_the_fixed_delay_and_backoff() {
    let retries = prepare_retries(Some(4), None);

    assert_eq!(retries.max_retries, 4);
    assert_eq!(retries.initial_delay_ms, DEFAULT_INITIAL_DELAY_MS);
    assert_eq!(retries.backoff_factor, u64::from(DEFAULT_BACKOFF_FACTOR));
    assert_eq!(prepare_retries(None, None).max_retries, DEFAULT_MAX_RETRIES);
    assert_eq!(prepare_retries(Some(0), None).max_retries, 0);
}

#[tokio::test]
async fn first_non_retryable_error_is_not_wrapped() {
    let error = retry_with_exponential_backoff(
        || async { Err::<(), _>(AiMuxError::invalid_argument("bad")) },
        2,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AiMuxError::InvalidArgument { .. }));
}

#[tokio::test]
async fn zero_retries_returns_the_original_error() {
    let attempts = AtomicUsize::new(0);
    let error = retry_with_exponential_backoff(
        || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Err::<(), _>(api_error(true)) }
        },
        0,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AiMuxError::ApiCall(_)));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn exhausted_attempts_preserve_the_complete_history() {
    let attempts = AtomicUsize::new(0);
    let error = retry_with_exponential_backoff(
        || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Err::<(), _>(api_error(true)) }
        },
        2,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();
    let AiMuxError::Retry(error) = error else {
        panic!("expected retry error")
    };
    assert_eq!(error.reason, RetryErrorReason::MaxRetriesExceeded);
    assert_eq!(error.errors.len(), 3);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn later_non_retryable_error_preserves_both_attempts() {
    let attempts = AtomicUsize::new(0);
    let error = retry_with_exponential_backoff(
        || {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            async move { Err::<(), _>(api_error(attempt == 0)) }
        },
        2,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();
    let AiMuxError::Retry(error) = error else {
        panic!("expected retry error")
    };
    assert_eq!(error.reason, RetryErrorReason::ErrorNotRetryable);
    assert_eq!(error.errors.len(), 2);
}

#[tokio::test]
async fn retry_error_is_never_nested() {
    let inner = RetryError {
        reason: RetryErrorReason::MaxRetriesExceeded,
        errors: vec![api_error(true), api_error(true)],
    };
    let error = retry_with_exponential_backoff(
        || {
            let error = inner.clone();
            async move { Err::<(), _>(AiMuxError::Retry(error)) }
        },
        2,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();

    assert!(matches!(error, AiMuxError::Retry(_)));
    let AiMuxError::Retry(error) = error else {
        unreachable!()
    };
    assert!(
        error
            .errors
            .iter()
            .all(|error| !matches!(error, AiMuxError::Retry(_)))
    );
}

#[tokio::test]
async fn timeout_and_abort_are_never_wrapped() {
    for source in [
        AiMuxError::Timeout("Total timeout of 1ms exceeded".into()),
        AiMuxError::Aborted("request aborted".into()),
    ] {
        let expected = source.to_string();
        let error = retry_with_exponential_backoff(
            || {
                let source = source.clone();
                async move { Err::<(), _>(source) }
            },
            2,
            0,
            2,
            None,
            should_retry,
            unchanged_delay,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert!(!matches!(error, AiMuxError::Retry(_)));
    }
}

#[tokio::test]
async fn max_retries_check_precedes_final_retryability() {
    let attempts = AtomicUsize::new(0);
    let error = retry_with_exponential_backoff(
        || {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            async move { Err::<(), _>(api_error(attempt < 2)) }
        },
        2,
        0,
        2,
        None,
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();
    let AiMuxError::Retry(error) = error else {
        panic!("expected retry error")
    };
    assert_eq!(error.reason, RetryErrorReason::MaxRetriesExceeded);
    assert_eq!(error.errors.len(), 3);
}

#[test]
fn retry_headers_are_exact_and_only_exponential_delay_is_jittered() {
    let milliseconds = api_error_with_headers(503, &[("retry-after-ms", "1500")]);
    assert_eq!(retry_header_delay(&milliseconds, 2_000), Some(1_500));
    assert_eq!(
        retry_delay_with_jitter(&milliseconds, 2_000, |_| panic!("hint must not jitter")),
        1_500
    );

    let seconds = api_error_with_headers(503, &[("retry-after", "1.25")]);
    assert_eq!(retry_header_delay(&seconds, 2_000), Some(1_250));

    let unreasonable = api_error_with_headers(503, &[("retry-after-ms", "120000")]);
    assert_eq!(retry_header_delay(&unreasonable, 2_000), None);
    assert_eq!(retry_header_delay(&unreasonable, u64::MAX), Some(120_000));
    assert_eq!(retry_delay_with_jitter(&unreasonable, 2_000, |_| 0), 0);
    assert_eq!(
        retry_delay_with_jitter(&unreasonable, 2_000, |max| max),
        2_000
    );

    let nan_then_seconds =
        api_error_with_headers(503, &[("retry-after-ms", "NaN"), ("retry-after", "1")]);
    // A parsed non-finite preferred value blocks fallback (RFC-0039 §6.2).
    assert_eq!(retry_header_delay(&nan_then_seconds, 2_000), None);
}

#[tokio::test]
async fn abort_during_backoff_returns_abort_without_history() {
    let signal = AbortSignal::new();
    let abort_after_attempt = signal.clone();
    let error = retry_with_exponential_backoff(
        || async { Err::<(), _>(api_error(true)) },
        2,
        60_000,
        2,
        Some(&signal),
        move |_error: &AiMuxError| {
            abort_after_attempt.abort();
            true
        },
        unchanged_delay,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AiMuxError::Aborted(message) if message == "request aborted"));
}

#[tokio::test]
async fn pre_aborted_signal_does_not_start_an_attempt() {
    let signal = AbortSignal::new();
    signal.abort();
    let attempts = AtomicUsize::new(0);

    let error = retry_with_exponential_backoff(
        || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Ok::<(), AiMuxError>(()) }
        },
        2,
        0,
        2,
        Some(&signal),
        should_retry,
        unchanged_delay,
    )
    .await
    .unwrap_err();

    assert!(matches!(error, AiMuxError::Aborted(message) if message == "request aborted"));
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn abort_during_attempt_drops_the_attempt_future() {
    struct DropMarker(Arc<AtomicUsize>);

    impl Drop for DropMarker {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let signal = AbortSignal::new();
    let dropped = Arc::new(AtomicUsize::new(0));
    let marker = dropped.clone();
    let future = retry_with_exponential_backoff(
        move || {
            let marker = DropMarker(marker.clone());
            async move {
                let _marker = marker;
                std::future::pending::<Result<(), AiMuxError>>().await
            }
        },
        2,
        0,
        2,
        Some(&signal),
        should_retry,
        unchanged_delay,
    );
    tokio::pin!(future);
    assert!(matches!(
        futures::poll!(future.as_mut()),
        std::task::Poll::Pending
    ));

    signal.abort();
    let error = future.await.unwrap_err();

    assert!(matches!(error, AiMuxError::Aborted(message) if message == "request aborted"));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

/// `@ai-sdk/provider-utils@5.0.53` `retry-with-exponential-backoff.ts:97`
/// takes `getErrorMessage(error)` for both texts (`:103`, `:138`): the
/// error's message, without an HTTP status or a variant label.
#[test]
fn retry_error_messages_match_the_ai_sdk() {
    let max = RetryError {
        reason: RetryErrorReason::MaxRetriesExceeded,
        errors: vec![api_error(true), api_error(true), api_error(true)],
    };
    assert_eq!(
        max.to_string(),
        "Failed after 3 attempts. Last error: retry"
    );

    let non_retryable = RetryError {
        reason: RetryErrorReason::ErrorNotRetryable,
        errors: vec![api_error(true), api_error(false)],
    };
    assert_eq!(
        non_retryable.to_string(),
        "Failed after 2 attempts with non-retryable error: 'retry'"
    );

    // The status is a field of the error, never part of the message.
    let with_status = RetryError {
        reason: RetryErrorReason::MaxRetriesExceeded,
        errors: vec![api_error_with_headers(429, &[])],
    };
    assert_eq!(
        with_status.to_string(),
        "Failed after 1 attempts. Last error: retry"
    );
}

#[tokio::test]
async fn retry_advances_diagnostic_scope_attempt_and_resets_exchange_counter() {
    use aimux_provider_utils::{DiagnosticModel, DiagnosticScope};

    let observed = std::sync::Mutex::new(Vec::new());
    let root = DiagnosticScope::without_observers("call-retry")
        .child("router[0]:p/m", DiagnosticModel::new("p", "m"));
    let result = DiagnosticScope::scope(
        Some(root),
        retry_with_exponential_backoff(
            || async {
                let scope = DiagnosticScope::current().expect("scope active during attempt");
                let first = scope.next_exchange_meta();
                let second = scope.next_exchange_meta();
                observed.lock().unwrap().push((
                    first.model_call.seq,
                    first.model_call.attempt,
                    first.exchange_index,
                    second.exchange_index,
                ));
                if first.model_call.attempt < 3 {
                    Err(api_error(true))
                } else {
                    Ok("ok")
                }
            },
            3,
            0,
            1,
            None,
            should_retry,
            unchanged_delay,
        ),
    )
    .await;

    assert_eq!(result.unwrap(), "ok");
    assert_eq!(
        *observed.lock().unwrap(),
        vec![(1, 1, 1, 2), (1, 2, 1, 2), (1, 3, 1, 2)]
    );
}
