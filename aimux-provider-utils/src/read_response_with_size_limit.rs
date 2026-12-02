//! Bounded response reads.

use bytes::Bytes;
use futures::StreamExt;

use aimux_provider::{AiMuxError, ApiCallError, ErrorCause};

use crate::fetch::{FetchError, FetchResponse};

/// Default maximum buffered response size for binary downloads (2 GiB,
/// matching AI SDK).
pub const DEFAULT_MAX_DOWNLOAD_SIZE: usize = 2 * 1024 * 1024 * 1024;

/// Default maximum buffered response size for a successful JSON body (64
/// MiB). AI SDK reuses its 2 GiB download bound for JSON bodies too, but a
/// JSON success response is held simultaneously as raw bytes, a parsed
/// `serde_json::Value`, and a deserialized struct — a 2 GiB cap lets a single
/// response balloon to several times that in resident memory. This bound is
/// per-request configurable via `HttpRequest::max_json_response_bytes`.
pub(crate) const DEFAULT_MAX_JSON_RESPONSE_SIZE: usize = 64 * 1024 * 1024;

/// Read a response incrementally and fail before unbounded allocation.
///
/// # Errors
///
/// Returns an API-call error when the body exceeds `max_bytes` or cannot be
/// read, and an abort error when the caller cancels.
pub async fn read_response_with_size_limit(
    response: FetchResponse,
    url: &str,
    request_body_values: &serde_json::Value,
    max_bytes: usize,
    abort_signal: Option<&aimux_provider::AbortSignal>,
) -> Result<Bytes, AiMuxError> {
    read_response_with_size_limit_lazy(
        response,
        url,
        || request_body_values.clone(),
        max_bytes,
        abort_signal,
    )
    .await
}

pub(crate) enum ReadBodyError {
    SizeLimitExceeded { max_bytes: usize },
    Stream(FetchError),
    Aborted(AiMuxError),
}

pub(crate) struct ReadBodyFailure {
    pub(crate) kind: ReadBodyError,
    pub(crate) status: u16,
    pub(crate) headers: http::HeaderMap,
}

/// Shared bounded body reader used by both provider response handlers and
/// untrusted URL downloads (single size-limit check and chunk loop).
pub(crate) async fn read_body_with_size_limit(
    response: FetchResponse,
    max_bytes: usize,
    abort_signal: Option<&aimux_provider::AbortSignal>,
) -> Result<Vec<u8>, Box<ReadBodyFailure>> {
    let status = response.status().as_u16();
    if let Some(signal) = abort_signal
        && signal.is_aborted()
    {
        return Err(Box::new(ReadBodyFailure {
            kind: ReadBodyError::Aborted(AiMuxError::from_abort_signal(signal)),
            status,
            headers: response.headers,
        }));
    }
    if let Some(length) = response.content_length()
        && length > max_bytes as u64
    {
        return Err(Box::new(ReadBodyFailure {
            kind: ReadBodyError::SizeLimitExceeded { max_bytes },
            status,
            headers: response.headers,
        }));
    }

    let FetchResponse {
        headers,
        body: mut stream,
        ..
    } = response;
    let mut bytes = Vec::new();
    loop {
        let next = match abort_signal {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => {
                    return Err(Box::new(ReadBodyFailure {
                        kind: ReadBodyError::Aborted(AiMuxError::from_abort_signal(signal)),
                        status,
                        headers,
                    }));
                }
                next = stream.next() => next,
            },
            None => stream.next().await,
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                return Err(Box::new(ReadBodyFailure {
                    kind: ReadBodyError::Stream(error),
                    status,
                    headers,
                }));
            }
        };
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(Box::new(ReadBodyFailure {
                kind: ReadBodyError::SizeLimitExceeded { max_bytes },
                status,
                headers,
            }));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Read a response incrementally and lazily construct `request_body_values`
/// only when an error is returned.
///
/// # Errors
///
/// Returns an API-call error when the body exceeds `max_bytes` or cannot be
/// read, and an abort error when the caller cancels.
pub async fn read_response_with_size_limit_lazy(
    response: FetchResponse,
    url: &str,
    request_body_values: impl FnOnce() -> serde_json::Value,
    max_bytes: usize,
    abort_signal: Option<&aimux_provider::AbortSignal>,
) -> Result<Bytes, AiMuxError> {
    let extract_headers = crate::extract_response_headers::extract_response_headers;
    match read_body_with_size_limit(response, max_bytes, abort_signal).await {
        Ok(bytes) => Ok(Bytes::from(bytes)),
        Err(failure) => match *failure {
            ReadBodyFailure {
                kind: ReadBodyError::Aborted(error),
                ..
            } => Err(error),
            ReadBodyFailure {
                kind: ReadBodyError::SizeLimitExceeded { max_bytes },
                status,
                headers,
            } => Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                status_code: Some(status),
                response_headers: Some(extract_headers(&headers)),
                is_retryable: aimux_provider::error::is_retryable_status(status),
                origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
                ..ApiCallError::new(
                    format!("Response exceeded maximum size of {max_bytes} bytes"),
                    url,
                    request_body_values(),
                )
            }))),
            ReadBodyFailure {
                kind: ReadBodyError::Stream(error),
                headers,
                ..
            } => Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                status_code: None,
                response_headers: Some(extract_headers(&headers)),
                is_retryable: true,
                cause: Some(ErrorCause::source(&error)),
                origin: aimux_provider::ApiCallErrorOrigin::Transport,
                ..ApiCallError::new(
                    format!("Failed to read response body: {error}"),
                    url,
                    request_body_values(),
                )
            }))),
        },
    }
}

/// Best-effort read of an error body: keep the first `max_bytes`, mark
/// truncation instead of failing, and surface what was collected even when
/// the connection dies mid-read. The provider's error text is diagnosis
/// evidence — replacing it with a size-limit error would destroy the actual
/// failure reason.
///
/// # Errors
///
/// Returns an abort error when the caller cancels; never fails on read or
/// size problems.
pub(crate) async fn read_error_body_truncated(
    response: FetchResponse,
    max_bytes: usize,
    abort_signal: Option<&aimux_provider::AbortSignal>,
) -> Result<(Vec<u8>, bool), AiMuxError> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    let mut truncated = false;
    loop {
        let next = match abort_signal {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => return Err(AiMuxError::from_abort_signal(signal)),
                next = stream.next() => next,
            },
            None => stream.next().await,
        };
        let Some(chunk) = next else {
            break;
        };
        // A dead connection mid-error-body: surface what we have.
        let Ok(chunk) = chunk else {
            break;
        };
        let remaining = max_bytes.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            // Stop reading: draining an unbounded error body is a DoS vector.
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, truncated))
}
