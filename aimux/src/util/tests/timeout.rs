use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::timeout::*;
use crate::retry;
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::options::TimeoutConfiguration;

fn always_retry(_error: &AiMuxError) -> bool {
    true
}

fn unchanged_delay(_error: &AiMuxError, delay: u64) -> u64 {
    delay
}

#[tokio::test]
async fn total_timeout_cancels_the_operation_without_mutating_abort_signal() {
    let timeout = OperationTimeout::new(TimeoutConfiguration {
        total_ms: Some(1),
        ..Default::default()
    })
    .unwrap();
    let result = run(
        std::future::pending::<Result<(), AiMuxError>>(),
        None,
        timeout,
    )
    .await;
    assert!(
        matches!(result, Err(AiMuxError::Timeout(message)) if message == "Total timeout of 1ms exceeded")
    );
}

#[tokio::test]
async fn caller_abort_remains_distinct_from_timeout() {
    let caller = AbortSignal::new();
    let timeout = OperationTimeout::new(TimeoutConfiguration {
        total_ms: Some(60_000),
        ..Default::default()
    })
    .unwrap();
    caller.abort();
    let error = run(
        std::future::pending::<Result<(), AiMuxError>>(),
        Some(&caller),
        timeout,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AiMuxError::Aborted(message) if message == "request aborted"));
}

#[tokio::test]
async fn total_timeout_includes_retry_backoff() {
    let attempts = AtomicUsize::new(0);
    let retry = retry::retry_with_exponential_backoff(
        || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Err::<(), _>(AiMuxError::other("retry")) }
        },
        2,
        60_000,
        2,
        None,
        always_retry,
        unchanged_delay,
    );
    let timeout = OperationTimeout::new(TimeoutConfiguration {
        total_ms: Some(1),
        ..Default::default()
    })
    .unwrap();

    let error = run(retry, None, timeout).await.unwrap_err();

    assert!(
        matches!(error, AiMuxError::Timeout(message) if message == "Total timeout of 1ms exceeded")
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn largest_timeout_durations_never_panic() {
    let configurations = [
        TimeoutConfiguration {
            total_ms: Some(u64::MAX),
            ..Default::default()
        },
        TimeoutConfiguration {
            step_ms: Some(u64::MAX),
            ..Default::default()
        },
        TimeoutConfiguration {
            first_chunk_ms: Some(u64::MAX),
            ..Default::default()
        },
        TimeoutConfiguration {
            chunk_ms: Some(u64::MAX),
            ..Default::default()
        },
    ];

    for configuration in configurations {
        // `Instant` ranges differ by platform, so this value may be
        // representable; the contract is either success or a typed error.
        let result = std::panic::catch_unwind(|| OperationTimeout::new(configuration))
            .expect("timeout validation must not panic");
        assert!(matches!(
            result,
            Ok(_) | Err(AiMuxError::InvalidArgument { .. })
        ));
    }
}
