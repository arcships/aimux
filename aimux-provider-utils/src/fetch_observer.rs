//! Leaf-level HTTP transport observation (`FetchObserver` and `ObservedFetch`,
//! RFC-0044 §4 / RFC-0048 §4.1 & Q1).
//!
//! [`ObservedFetch`] wraps the innermost leaf [`Fetch`] — strictly *after*
//! request-mutating decorators such as `SigV4Fetch`, `SigV4AuthFetch`,
//! `UserAgentFetch`, and `BearerTokenFetch`, and right *before* the wire
//! transport leaf (`ReqwestFetch`, `PinnedFetch`, user-injected `Fetch`, or
//! future `ReplayFetch`).
//!
//! Design guarantees:
//! - Zero-copy fast path: when no [`DiagnosticScope`] is active or its observer
//!   slice is empty, requests and responses pass straight through untouched.
//! - Stream correlation safety: [`ExchangeMeta`] and the observer slice are
//!   captured at request start and owned by the response body wrapper; polling
//!   or dropping the stream on another task never reads task-local state.
//! - Closed lifecycle: every `on_request_started` is paired with exactly one
//!   `on_exchange_finished`, including on transport error, mid-flight cancel,
//!   redirect hop drop, and early consumer drop.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{Stream, StreamExt, stream::BoxStream};

use aimux_provider::AbortSignal;

use crate::diagnostic_scope::{DiagnosticScope, ExchangeMeta, ScopeCloseGuard};
use crate::fetch::{
    Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse, ProcessDefaultFetch,
};

/// Coarse classification of a transport error, aligned with [`FetchError`] and
/// RFC-0048 §3 / §5.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchErrorKind {
    Connect,
    Timeout,
    Aborted,
    Io,
    Other,
}

impl FetchErrorKind {
    #[must_use]
    pub fn from_fetch_error(error: &FetchError) -> Self {
        match error {
            FetchError::Connect(_) => Self::Connect,
            FetchError::Timeout => Self::Timeout,
            FetchError::Aborted => Self::Aborted,
            FetchError::Io(_) => Self::Io,
            FetchError::Other(_) => Self::Other,
        }
    }
}

/// Terminal state of an observed HTTP exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchExchangeTerminal {
    /// The response body stream reached EOF cleanly.
    Eof,
    /// The exchange failed before receiving a response, while reading the
    /// body stream, or because the request's [`AbortSignal`] fired.
    ///
    /// `message` is unverified diagnostic text for logging and transitional
    /// adapters; schema-3 recorders persist only `kind` (RFC-0048 §3 / §9).
    Error {
        kind: FetchErrorKind,
        message: String,
    },
    /// The in-flight request future or response body stream was dropped before
    /// reaching EOF or an explicit transport/abort error.
    Abandoned,
}

/// Borrowed view of the finalized wire request handed to the leaf [`Fetch`].
#[derive(Debug, Clone, Copy)]
pub struct ObservedRequest<'a> {
    pub method: &'a http::Method,
    pub url: &'a url::Url,
    pub headers: &'a http::HeaderMap,
    pub body: &'a Bytes,
}

/// Borrowed view of the response head returned by the leaf [`Fetch`].
#[derive(Debug, Clone, Copy)]
pub struct ObservedResponseHead<'a> {
    pub status: http::StatusCode,
    pub headers: &'a http::HeaderMap,
    pub url: &'a url::Url,
    /// Elapsed time from request start to response head arrival.
    pub head_offset: Duration,
}

/// Pure transport-leaf observation hook (RFC-0044 §4, RFC-0048 §4.1).
///
/// Installed in [`DiagnosticScope`] and invoked by [`ObservedFetch`] right
/// outside the innermost leaf [`Fetch`]. Implementations must stay
/// non-blocking and infallible.
pub trait FetchObserver: Send + Sync + 'static {
    /// Invoked immediately before the leaf transport sends `request`.
    fn on_request_started(&self, _meta: &ExchangeMeta, _request: ObservedRequest<'_>) {}

    /// Invoked once the leaf transport returns response status and headers.
    fn on_response_head(&self, _meta: &ExchangeMeta, _response: ObservedResponseHead<'_>) {}

    /// Invoked for each body chunk yielded by the response stream, in order,
    /// with `offset` measured from `on_request_started`.
    fn on_response_chunk(&self, _meta: &ExchangeMeta, _offset: Duration, _chunk: &Bytes) {}

    /// Invoked **exactly once** when the exchange finishes (EOF, transport
    /// error, cancellation, or early drop).
    fn on_exchange_finished(
        &self,
        _meta: &ExchangeMeta,
        _offset: Duration,
        _terminal: &FetchExchangeTerminal,
    ) {
    }
}

/// Leaf [`Fetch`] wrapper that notifies active [`DiagnosticScope`] observers.
pub struct ObservedFetch {
    inner: FetchFunction,
}

impl ObservedFetch {
    #[must_use]
    pub(crate) fn new(inner: FetchFunction) -> Self {
        Self { inner }
    }
}

impl fmt::Debug for ObservedFetch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObservedFetch").finish_non_exhaustive()
    }
}

#[async_trait]
impl Fetch for ObservedFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        observe_exchange(self.inner.as_ref(), request).await
    }

    fn is_observed(&self) -> bool {
        true
    }

    fn protects_sigv4_headers(&self) -> bool {
        self.inner.protects_sigv4_headers()
    }

    fn protected_header_names(&self) -> Vec<http::HeaderName> {
        self.inner.protected_header_names()
    }
}

/// Idempotently wraps `inner` in [`ObservedFetch`], returning `inner` unchanged
/// if [`Fetch::is_observed`] is already `true`.
#[must_use]
pub fn observe_fetch(inner: FetchFunction) -> FetchFunction {
    if inner.is_observed() {
        inner
    } else {
        Arc::new(ObservedFetch::new(inner))
    }
}

/// Resolves an optional leaf transport into an observed leaf: wraps `Some(f)`
/// via [`observe_fetch`], or returns [`ProcessDefaultFetch`] (which lazily
/// delegates to the already-observed [`crate::default_fetch`]) when `None`.
#[must_use]
pub fn observe_leaf(fetch: Option<FetchFunction>) -> FetchFunction {
    match fetch {
        Some(inner) => observe_fetch(inner),
        None => Arc::new(ProcessDefaultFetch),
    }
}

/// Executes one exchange through `leaf`, bypassing all observation overhead
/// when no [`DiagnosticScope`] with active observers is in scope.
pub(crate) async fn observe_exchange(
    leaf: &dyn Fetch,
    request: FetchRequest,
) -> Result<FetchResponse, FetchError> {
    let Some(scope) = DiagnosticScope::current() else {
        return leaf.fetch(request).await;
    };
    if !scope.has_observers() {
        return leaf.fetch(request).await;
    }
    observe_exchange_with_scope(leaf, request, &scope).await
}

async fn observe_exchange_with_scope(
    leaf: &dyn Fetch,
    request: FetchRequest,
    scope: &DiagnosticScope,
) -> Result<FetchResponse, FetchError> {
    let meta = scope.next_exchange_meta();
    let observers = scope.observers_arc();
    let close_guard = scope.close_guard_arc();
    let started = Instant::now();
    let signal = request.signal.clone();

    let observed_request = ObservedRequest {
        method: &request.method,
        url: &request.url,
        headers: &request.headers,
        body: &request.body,
    };
    for observer in observers.iter() {
        observer.on_request_started(&meta, observed_request);
    }

    let mut guard = InFlightExchangeGuard {
        meta: Some(meta),
        observers: Some(observers),
        close_guard,
        started,
        signal,
    };

    match leaf.fetch(request).await {
        Ok(response) => {
            let head_offset = started.elapsed();
            let observed_head = ObservedResponseHead {
                status: response.status,
                headers: &response.headers,
                url: &response.url,
                head_offset,
            };
            if let (Some(meta), Some(observers)) = (&guard.meta, &guard.observers) {
                for observer in observers.iter() {
                    observer.on_response_head(meta, observed_head);
                }
            }
            let (meta, observers, close_guard, signal) = guard.disarm();
            let observed_body = ObservedBodyStream {
                inner: response.body,
                meta,
                observers,
                close_guard,
                started,
                signal,
                finished: false,
            };
            Ok(FetchResponse {
                status: response.status,
                headers: response.headers,
                url: response.url,
                body: observed_body.boxed(),
            })
        }
        Err(error) => {
            guard.finish(FetchExchangeTerminal::Error {
                kind: FetchErrorKind::from_fetch_error(&error),
                message: error.to_string(),
            });
            Err(error)
        }
    }
}

type ObserverSlice = Arc<[Arc<dyn FetchObserver>]>;

struct InFlightExchangeGuard {
    meta: Option<ExchangeMeta>,
    observers: Option<ObserverSlice>,
    close_guard: Option<Arc<ScopeCloseGuard>>,
    started: Instant,
    signal: Option<AbortSignal>,
}

impl InFlightExchangeGuard {
    fn disarm(
        &mut self,
    ) -> (
        ExchangeMeta,
        ObserverSlice,
        Option<Arc<ScopeCloseGuard>>,
        Option<AbortSignal>,
    ) {
        (
            self.meta.take().expect("guard disarmed once"),
            self.observers.take().expect("guard disarmed once"),
            self.close_guard.take(),
            self.signal.take(),
        )
    }

    fn finish(&mut self, terminal: FetchExchangeTerminal) {
        let close_guard = self.close_guard.take();
        if let (Some(meta), Some(observers)) = (self.meta.take(), self.observers.take()) {
            let offset = self.started.elapsed();
            for observer in observers.iter() {
                observer.on_exchange_finished(&meta, offset, &terminal);
            }
        }
        drop(close_guard);
    }
}

impl Drop for InFlightExchangeGuard {
    fn drop(&mut self) {
        if self.meta.is_some() {
            let terminal = if self.signal.as_ref().is_some_and(AbortSignal::is_aborted) {
                FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::Aborted,
                    message: "request aborted".to_owned(),
                }
            } else {
                FetchExchangeTerminal::Abandoned
            };
            self.finish(terminal);
        }
    }
}

struct ObservedBodyStream {
    inner: BoxStream<'static, Result<Bytes, FetchError>>,
    meta: ExchangeMeta,
    observers: ObserverSlice,
    close_guard: Option<Arc<ScopeCloseGuard>>,
    started: Instant,
    signal: Option<AbortSignal>,
    finished: bool,
}

impl ObservedBodyStream {
    fn finish(&mut self, terminal: FetchExchangeTerminal) {
        let close_guard = self.close_guard.take();
        if !self.finished {
            self.finished = true;
            let offset = self.started.elapsed();
            for observer in self.observers.iter() {
                observer.on_exchange_finished(&self.meta, offset, &terminal);
            }
        }
        drop(close_guard);
    }
}

impl Stream for ObservedBodyStream {
    type Item = Result<Bytes, FetchError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.finished {
            return Poll::Ready(None);
        }
        let result = self.inner.as_mut().poll_next(cx);
        match &result {
            Poll::Ready(Some(Ok(bytes))) => {
                let offset = self.started.elapsed();
                for observer in self.observers.iter() {
                    observer.on_response_chunk(&self.meta, offset, bytes);
                }
            }
            Poll::Ready(Some(Err(error))) => {
                self.finish(FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::from_fetch_error(error),
                    message: error.to_string(),
                });
            }
            Poll::Ready(None) => {
                self.finish(FetchExchangeTerminal::Eof);
            }
            Poll::Pending => {}
        }
        result
    }
}

impl Drop for ObservedBodyStream {
    fn drop(&mut self) {
        if !self.finished {
            let terminal = if self.signal.as_ref().is_some_and(AbortSignal::is_aborted) {
                FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::Aborted,
                    message: "request aborted".to_owned(),
                }
            } else {
                FetchExchangeTerminal::Abandoned
            };
            self.finish(terminal);
        }
    }
}
