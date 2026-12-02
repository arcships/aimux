//! Pluggable HTTP transport: the Rust shape of the AI SDK's `FetchFunction`.
//!
//! Every provider exchange ends in one [`Fetch::fetch`] call. A provider (or
//! its settings) may carry a [`FetchFunction`], as the AI SDK's `fetch`
//! setting: a mock, a signing decorator such as
//! [`crate::sigv4_fetch::SigV4Fetch`], or a [`ReqwestFetch`] with its own
//! [`ProxyConfig`]. When none is set the exchange uses [`default_fetch`],
//! resolved *per request* (never frozen when a provider is created), so the
//! process default can change after a provider exists, as replacing
//! `globalThis.fetch` does in JavaScript.
//!
//! This module owns the real network leaf: [`ReqwestFetch`] (its own
//! connection pool per tokio runtime, its own proxy routing) and
//! [`PinnedFetch`] (a single non-redirecting hop connected only to
//! pre-validated addresses, used by the SSRF download guard). Leaf observation
//! wraps this boundary via [`crate::ObservedFetch`] and [`crate::DiagnosticScope`];
//! response handlers, recording persistence, and retry stay above this layer.

mod reqwest_transport;
pub use reqwest_transport::{PinnedFetch, ReqwestFetch};

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use http::{HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

use aimux_provider::{AbortSignal, SourceError};

/// Proxy routing of one transport: a [`ReqwestFetch`], a [`PinnedFetch`]
/// hop, or the WebSocket connector. With every field empty, HTTP follows the
/// `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` environment, as
/// reqwest does, and the WebSocket connector connects directly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProxyConfig {
    pub http_url: Option<String>,
    pub https_url: Option<String>,
    pub all_url: Option<String>,
    pub no_proxy: Option<String>,
}

/// One outbound HTTP request, fully materialised: body bytes are final
/// (multipart already encoded), so a decorator can sign or inspect exactly
/// what goes on the wire.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Bytes,
    /// Caller cancellation. The helper layer already drops the in-flight
    /// future when this fires; transports may additionally use it to cancel
    /// work they spawned.
    pub signal: Option<AbortSignal>,
    /// Whole-exchange bound, when the caller wants the transport itself to
    /// enforce one. The helper layer enforces its own response deadline and
    /// leaves this `None`.
    pub timeout: Option<Duration>,
    /// Whether credential decorators may authenticate this request.
    pub credentials: RequestCredentials,
}

/// Whether a credential decorator may authenticate a request, after the
/// `credentials` member of the WHATWG fetch `RequestInit`.
///
/// The helper layer sets [`RequestCredentials::Omit`] once a redirect leaves
/// the origin the credentials belong to. Caller headers are already reduced
/// to `User-Agent` by then; a decorator that adds credentials itself, such as
/// [`crate::sigv4_fetch::SigV4Fetch`], must forward the request untouched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RequestCredentials {
    /// Decorators authenticate the request.
    #[default]
    Include,
    /// Decorators add no credentials.
    Omit,
}

impl FetchRequest {
    /// A request with no headers, no body and no bounds.
    #[must_use]
    pub fn new(method: Method, url: Url) -> Self {
        Self {
            method,
            url,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            signal: None,
            timeout: None,
            credentials: RequestCredentials::Include,
        }
    }
}

/// A response whose body has not been read yet.
pub struct FetchResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// The URL this response came from.
    pub url: Url,
    pub body: BoxStream<'static, Result<Bytes, FetchError>>,
}

impl FetchResponse {
    /// A response whose whole body is already in memory (mocks, tests).
    #[must_use]
    pub fn from_bytes(status: StatusCode, headers: HeaderMap, url: Url, body: Bytes) -> Self {
        Self {
            status,
            headers,
            url,
            body: futures::stream::once(async move { Ok(body) }).boxed(),
        }
    }

    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The response headers.
    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The declared `Content-Length`, when present and well-formed.
    #[must_use]
    pub fn content_length(&self) -> Option<u64> {
        self.headers
            .get(http::header::CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse()
            .ok()
    }

    /// Consume the response into its body stream.
    pub fn bytes_stream(self) -> BoxStream<'static, Result<Bytes, FetchError>> {
        self.body
    }
}

impl fmt::Debug for FetchResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

/// A transport-level failure: no HTTP response was produced, or the body
/// stream broke. HTTP error statuses are *not* errors here — they come back
/// as a [`FetchResponse`] and are interpreted by the response handlers.
///
/// Each failure keeps the transport's error with its whole `source()` chain
/// (for a refused connection, the OS error at the bottom of reqwest's chain),
/// which becomes the `cause` of the resulting `ApiCallError`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// The connection could not be established.
    #[error(transparent)]
    Connect(SourceError),
    /// The transport's own timeout fired.
    #[error("request timed out")]
    Timeout,
    /// The caller's [`AbortSignal`] fired.
    #[error("request aborted")]
    Aborted,
    /// The connection failed while sending the request or reading the body.
    #[error(transparent)]
    Io(SourceError),
    /// Anything else, including requests the transport refuses to build.
    #[error(transparent)]
    Other(SourceError),
}

impl FetchError {
    /// Whether an operation retry may help. Connection, timeout and I/O
    /// failures are transient; an abort is the caller's decision and `Other`
    /// (a malformed request, a broken transport) will fail the same way again.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Connect(_) | Self::Timeout | Self::Io(_))
    }
}

/// The transport contract: one request in, one response out. A transport does
/// not follow redirects: a `3xx` is returned as it is and the helper layer
/// (`http.rs`) decides, hop by hop, whether and with which headers to follow.
#[async_trait]
pub trait Fetch: Send + Sync + 'static {
    /// Perform one HTTP exchange.
    ///
    /// # Errors
    ///
    /// Returns a [`FetchError`] when no response could be produced.
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError>;

    /// Whether this transport (or an inner transport it delegates to) already
    /// carries a leaf observation point ([`crate::ObservedFetch`]).
    fn is_observed(&self) -> bool {
        false
    }

    /// Whether this transport signs requests with AWS SigV4 (so `authorization`,
    /// `host`, and `x-amz-*` headers must be protected against caller overrides).
    fn protects_sigv4_headers(&self) -> bool {
        false
    }

    /// Additional transport-owned authentication or dispatch headers (such as
    /// `SigV4AuthFetch`'s `api_key_header`, e.g. `x-api-key`) that callers must
    /// not override on a [`crate::NativeEndpoint`].
    fn protected_header_names(&self) -> Vec<http::HeaderName> {
        Vec::new()
    }
}

impl fmt::Debug for dyn Fetch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dyn Fetch")
    }
}

/// A shareable transport, as carried by provider settings and requests.
pub type FetchFunction = Arc<dyn Fetch>;

struct DefaultTransport {
    transport: Arc<ReqwestFetch>,
    observed: FetchFunction,
    frozen: AtomicBool,
    configured: bool,
}

impl DefaultTransport {
    fn new(transport: ReqwestFetch) -> Self {
        let transport = Arc::new(transport);
        let observed: FetchFunction = Arc::new(crate::ObservedFetch::new(transport.clone()));
        Self {
            transport,
            observed,
            frozen: AtomicBool::new(false),
            configured: false,
        }
    }

    fn replace(&mut self, transport: ReqwestFetch) {
        let transport = Arc::new(transport);
        self.observed = Arc::new(crate::ObservedFetch::new(transport.clone()));
        self.transport = transport;
    }
}

static DEFAULT_TRANSPORT: OnceLock<RwLock<DefaultTransport>> = OnceLock::new();

fn default_transport_slot() -> &'static RwLock<DefaultTransport> {
    DEFAULT_TRANSPORT.get_or_init(|| RwLock::new(DefaultTransport::new(ReqwestFetch::default())))
}

/// The process default transport, acquired at request time. Acquisition freezes
/// startup proxy configuration for HTTP, WebSocket and guarded downloads alike.
#[must_use]
pub fn default_fetch() -> FetchFunction {
    let slot = default_transport_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.frozen.store(true, Ordering::Relaxed);
    slot.observed.clone()
}

/// The process default transport as a [`Fetch`], looked up on every request,
/// as upstream reads `globalThis.fetch` per call. A transport decorator
/// wraps it when the provider was given no `fetch` (the AWS SigV4 layers of
/// Amazon Bedrock and Anthropic on AWS).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessDefaultFetch;

#[async_trait]
impl Fetch for ProcessDefaultFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        default_fetch().fetch(request).await
    }

    fn is_observed(&self) -> bool {
        true
    }
}

pub(crate) fn default_transport() -> Arc<ReqwestFetch> {
    let slot = default_transport_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Publish the freeze before releasing the read lock. Configuration
    // takes the write lock, so it cannot interleave with this acquisition.
    slot.frozen.store(true, Ordering::Relaxed);
    slot.transport.clone()
}

/// Explicit native replacement of the process default transport. In-flight
/// requests retain their transport; startup configuration stays frozen once used.
pub fn set_default_transport(transport: ReqwestFetch) {
    let mut slot = default_transport_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.replace(transport);
    slot.configured = true;
}

/// Configure the startup proxy; repeating the active configuration is idempotent.
/// # Errors
/// Returns an error if a different configuration is requested after acquisition.
pub fn configure_startup_proxy(config: ProxyConfig) -> Result<(), StartupProxyFrozen> {
    let mut slot = default_transport_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.transport.proxy() != &config {
        if slot.frozen.load(Ordering::Relaxed) {
            return Err(StartupProxyFrozen);
        }
        slot.replace(ReqwestFetch::new(config));
    }
    slot.configured = true;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("startup proxy is frozen")]
pub struct StartupProxyFrozen;

/// Inspect startup state without acquiring or freezing the transport.
#[must_use]
pub fn startup_proxy_state() -> (bool, bool) {
    let slot = default_transport_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (slot.configured, slot.frozen.load(Ordering::Relaxed))
}
