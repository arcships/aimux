//! Canonical untrusted URL download and hop-by-hop redirect loop
//! (RFC-0044 §4.3; upstream `fetch-untrusted-url.ts` and
//! `fetch-with-validated-redirects.ts`).
//!
//! Both operation-level downloads (`aimux-core`, via [`download_untrusted_url`])
//! and provider exchanges (`http.rs`, via `send_following_redirects` +
//! `read_response_with_size_limit`) execute the single `0..=10` redirect loop,
//! cross-origin header stripping, leaf `ObservedFetch`, and shared bounded body
//! reader, keeping the three RFC-0044 §4.3 policy axes orthogonal:
//! 1. [`DownloadConnectionPolicy`] (direct `no_proxy()` vs default transport proxy)
//! 2. [`DownloadUserAgentPolicy`] (fixed `User-Agent` vs request header)
//! 3. Caller error mapping (`UntrustedDownloadError` / `RedirectLoopError`)

use std::future::Future;
use std::sync::Arc;

use aimux_provider::{AbortSignal, AiMuxError, ErrorCause};

use crate::download_guard;
use crate::fetch::{Fetch, FetchError, FetchResponse, PinnedFetch, RequestCredentials};
use crate::fetch_observer::{ObservedFetch, observe_leaf};
use crate::http::{
    HttpBody, HttpMethod, HttpRequest, PreparedRequest, PreparedUserAgent, build_fetch_request,
};
use crate::read_response_with_size_limit::{
    DEFAULT_MAX_DOWNLOAD_SIZE, ReadBodyError, ReadBodyFailure, read_body_with_size_limit,
};
use crate::redaction::sanitize_url;

/// Redirect ceiling shared by all exchanges and untrusted URL downloads.
pub const MAX_DOWNLOAD_REDIRECTS: usize = 10;

/// Connection routing policy for untrusted URL downloads (RFC-0044 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadConnectionPolicy {
    /// Connect directly (`no_proxy()`) only to addresses validated by
    /// [`crate::download_guard`]. Used by operation-level downloads.
    Direct,
    /// Route through the process default transport's [`crate::ProxyConfig`]
    /// (D26). Used by provider downloads of provider-returned URLs.
    DefaultTransportProxy,
}

/// User-Agent policy for untrusted URL downloads (RFC-0044 §4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadUserAgentPolicy {
    /// Send a fixed `User-Agent` header on every hop without appending
    /// `ai-sdk-provider-utils/<version>`.
    Fixed(String),
    /// Preserve the request's own `User-Agent` header and retain only
    /// `User-Agent` across cross-origin redirects.
    RequestHeader,
}

/// Structured error returned by [`download_untrusted_url`] so each caller maps
/// failures to its own [`AiMuxError`] contract without leaking error formatting
/// across layers (RFC-0044 §4.3).
#[derive(Debug)]
pub enum UntrustedDownloadError {
    /// URL syntax, scheme, disallowed host, non-public address, DNS failure,
    /// or invalid request header.
    InvalidTarget(AiMuxError),
    /// Caller cancelled via [`AbortSignal`].
    Aborted(AiMuxError),
    /// Transport failure during connect, send, or body read. The underlying
    /// `reqwest::Error` has already had its URL stripped.
    Transport(FetchError),
    /// Redirect `Location` header is not valid UTF-8.
    InvalidRedirectLocation {
        status: http::StatusCode,
        source: http::header::ToStrError,
    },
    /// Redirect `Location` could not be resolved against the current URL.
    InvalidRedirectUrl {
        status: http::StatusCode,
        source: url::ParseError,
    },
    /// Redirect pointed to a non-HTTP(S) scheme.
    NonHttpRedirectScheme {
        status: http::StatusCode,
        scheme: String,
        sanitized_target: String,
    },
    /// Redirect downgraded HTTPS to HTTP.
    HttpsDowngrade {
        status: http::StatusCode,
        sanitized_target: String,
    },
    /// Redirect chain exceeded [`MAX_DOWNLOAD_REDIRECTS`].
    TooManyRedirects {
        status: http::StatusCode,
        max_redirects: usize,
    },
    /// Final response returned a non-2xx HTTP status.
    HttpStatus { status: http::StatusCode },
    /// Response body (declared `Content-Length` or streamed bytes) exceeded `max_bytes`.
    SizeLimitExceeded { max_bytes: usize },
}

/// Request and policy bundle for [`download_untrusted_url`].
///
/// Public callers cannot exempt origins or attach arbitrary headers here;
/// `trusted_origin` and `credentialed_origin` stay internal to provider
/// exchanges in [`crate::http::HttpRequest`].
#[derive(Debug, Clone)]
pub struct UntrustedDownloadRequest {
    pub url: String,
    pub abort_signal: Option<AbortSignal>,
    pub max_bytes: Option<usize>,
    pub connection: DownloadConnectionPolicy,
    pub user_agent: DownloadUserAgentPolicy,
}

/// Buffered result of [`download_untrusted_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedDownloadResponse {
    pub data: Vec<u8>,
    pub media_type: Option<String>,
}

/// Internal redirect-loop error shared with `http.rs` so provider exchanges
/// match exhaustively without dead status/size-limit arms.
pub(crate) enum RedirectLoopError {
    InvalidTarget(AiMuxError),
    Aborted(AiMuxError),
    Transport(FetchError),
    InvalidRedirectLocation {
        status: http::StatusCode,
        source: http::header::ToStrError,
    },
    InvalidRedirectUrl {
        status: http::StatusCode,
        source: url::ParseError,
    },
    NonHttpRedirectScheme {
        status: http::StatusCode,
        scheme: String,
        sanitized_target: String,
    },
    HttpsDowngrade {
        status: http::StatusCode,
        sanitized_target: String,
    },
    TooManyRedirects {
        status: http::StatusCode,
        max_redirects: usize,
    },
}

impl From<RedirectLoopError> for UntrustedDownloadError {
    fn from(error: RedirectLoopError) -> Self {
        match error {
            RedirectLoopError::InvalidTarget(e) => Self::InvalidTarget(e),
            RedirectLoopError::Aborted(e) => Self::Aborted(e),
            RedirectLoopError::Transport(e) => Self::Transport(e),
            RedirectLoopError::InvalidRedirectLocation { status, source } => {
                Self::InvalidRedirectLocation { status, source }
            }
            RedirectLoopError::InvalidRedirectUrl { status, source } => {
                Self::InvalidRedirectUrl { status, source }
            }
            RedirectLoopError::NonHttpRedirectScheme {
                status,
                scheme,
                sanitized_target,
            } => Self::NonHttpRedirectScheme {
                status,
                scheme,
                sanitized_target,
            },
            RedirectLoopError::HttpsDowngrade {
                status,
                sanitized_target,
            } => Self::HttpsDowngrade {
                status,
                sanitized_target,
            },
            RedirectLoopError::TooManyRedirects {
                status,
                max_redirects,
            } => Self::TooManyRedirects {
                status,
                max_redirects,
            },
        }
    }
}

/// Download an untrusted URL into memory with SSRF validation, pinned per-hop
/// connections, leaf `FetchObserver` instrumentation, cross-origin header
/// stripping, and bounded body reads (default 2 GiB).
///
/// # Errors
///
/// Returns [`UntrustedDownloadError`] describing any guard rejection, abort,
/// redirect failure, transport failure, non-2xx status, or size-limit breach.
pub async fn download_untrusted_url(
    request: UntrustedDownloadRequest,
) -> Result<UntrustedDownloadResponse, UntrustedDownloadError> {
    download_untrusted_with_origins(request, Vec::new(), None, None).await
}

pub(crate) async fn download_untrusted_with_origins(
    request: UntrustedDownloadRequest,
    headers: Vec<(String, String)>,
    trusted_origin: Option<String>,
    credentialed_origin: Option<String>,
) -> Result<UntrustedDownloadResponse, UntrustedDownloadError> {
    let max_bytes = request.max_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD_SIZE);
    let abort_signal = request.abort_signal.clone();
    let mut prepared = HttpRequest {
        url: request.url,
        headers,
        abort_signal: request.abort_signal,
        validate_url: true,
        trusted_origin,
        credentialed_origin,
        ..HttpRequest::default()
    }
    .prepare(HttpMethod::Get, HttpBody::Empty);

    if let Some(validation) = prepared.validation.as_mut() {
        validation.connection = request.connection;
    }
    prepared.user_agent = match request.user_agent {
        DownloadUserAgentPolicy::Fixed(ua) => PreparedUserAgent::Fixed(ua),
        DownloadUserAgentPolicy::RequestHeader => PreparedUserAgent::RequestHeader {
            append_provider_utils: false,
        },
    };

    let response = send_following_redirects(&prepared).await?;

    let status = response.status();
    if !status.is_success() {
        return Err(UntrustedDownloadError::HttpStatus { status });
    }

    let media_type = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    match read_body_with_size_limit(response, max_bytes, abort_signal.as_ref()).await {
        Ok(data) => Ok(UntrustedDownloadResponse { data, media_type }),
        Err(failure) => match *failure {
            ReadBodyFailure {
                kind: ReadBodyError::Aborted(error),
                ..
            } => Err(UntrustedDownloadError::Aborted(error)),
            ReadBodyFailure {
                kind: ReadBodyError::SizeLimitExceeded { max_bytes },
                ..
            } => Err(UntrustedDownloadError::SizeLimitExceeded { max_bytes }),
            ReadBodyFailure {
                kind: ReadBodyError::Stream(error),
                ..
            } => Err(UntrustedDownloadError::Transport(error)),
        },
    }
}

fn is_redirect_status(status: http::StatusCode) -> bool {
    matches!(
        status,
        http::StatusCode::MOVED_PERMANENTLY
            | http::StatusCode::FOUND
            | http::StatusCode::SEE_OTHER
            | http::StatusCode::TEMPORARY_REDIRECT
            | http::StatusCode::PERMANENT_REDIRECT
    )
}

async fn race_abort_target<T>(
    abort_signal: Option<&AbortSignal>,
    future: impl Future<Output = Result<T, AiMuxError>>,
) -> Result<T, RedirectLoopError> {
    match abort_signal {
        Some(signal) => {
            if signal.is_aborted() {
                return Err(RedirectLoopError::Aborted(AiMuxError::from_abort_signal(
                    signal,
                )));
            }
            tokio::select! {
                biased;
                () = signal.cancelled() => Err(RedirectLoopError::Aborted(
                    AiMuxError::from_abort_signal(signal),
                )),
                result = future => result.map_err(RedirectLoopError::InvalidTarget),
            }
        }
        None => future.await.map_err(RedirectLoopError::InvalidTarget),
    }
}

async fn send_one_hop(
    fetch: &dyn Fetch,
    request: &PreparedRequest,
) -> Result<FetchResponse, RedirectLoopError> {
    let mut fetch_request =
        build_fetch_request(request).map_err(RedirectLoopError::InvalidTarget)?;
    fetch_request.signal = request.abort_signal.clone();
    let sent = match &request.abort_signal {
        Some(signal) => {
            if signal.is_aborted() {
                return Err(RedirectLoopError::Aborted(AiMuxError::from_abort_signal(
                    signal,
                )));
            }
            tokio::select! {
                biased;
                () = signal.cancelled() => {
                    return Err(RedirectLoopError::Aborted(
                        AiMuxError::from_abort_signal(signal),
                    ));
                }
                sent = fetch.fetch(fetch_request) => sent,
            }
        }
        None => fetch.fetch(fetch_request).await,
    };
    sent.map_err(RedirectLoopError::Transport)
}

/// Send one exchange, following redirects hop by hop in this layer (a
/// transport never follows one itself).
///
/// - When `request.validation` is set, every hop is validated via
///   [`download_guard::validate_download_target`] and pinned via
///   [`PinnedFetch`] according to [`DownloadConnectionPolicy`]; every hop runs
///   through [`ObservedFetch`] so [`crate::DiagnosticScope`] counts each hop.
/// - When `request.validation` is `None`, every hop goes through the request's
///   observed leaf transport (`request.fetch` or process default).
/// - On any cross-origin hop relative to `credential_anchor`, caller headers
///   except `User-Agent` are stripped and `credentials` becomes
///   [`RequestCredentials::Omit`].
pub(crate) async fn send_following_redirects(
    request: &PreparedRequest,
) -> Result<FetchResponse, RedirectLoopError> {
    if let Some(signal) = &request.abort_signal
        && signal.is_aborted()
    {
        return Err(RedirectLoopError::Aborted(AiMuxError::from_abort_signal(
            signal,
        )));
    }
    let validation = request.validation.as_ref();
    let trusted_origin = validation.and_then(|v| v.trusted_origin.as_deref());
    let mut current = request.clone();
    let credential_anchor = validation
        .and_then(|v| v.credentialed_origin.as_deref())
        .unwrap_or(&request.url);
    let mut pinned = match validation {
        Some(val) => {
            download_guard::sanitize_download_headers(&mut current.headers);
            let pins = race_abort_target(
                current.abort_signal.as_ref(),
                download_guard::validate_download_target(&current.url, trusted_origin),
            )
            .await?;
            Some((pins, val.connection))
        }
        None => None,
    };
    let api_fetch = observe_leaf(request.fetch.clone());
    for redirect_count in 0..=MAX_DOWNLOAD_REDIRECTS {
        let response = match &pinned {
            Some((pins, connection)) => {
                let leaf = match connection {
                    DownloadConnectionPolicy::Direct => PinnedFetch::direct(pins.clone()),
                    DownloadConnectionPolicy::DefaultTransportProxy => PinnedFetch::new(
                        pins.clone(),
                        crate::fetch::default_transport().proxy().clone(),
                    ),
                };
                let hop = ObservedFetch::new(Arc::new(leaf));
                send_one_hop(&hop, &current).await?
            }
            None => send_one_hop(api_fetch.as_ref(), &current).await?,
        };
        let status = response.status;
        if !is_redirect_status(status) {
            return Ok(response);
        }
        let Some(location) = response.headers.get(http::header::LOCATION) else {
            return Ok(response);
        };
        let location = location
            .to_str()
            .map(str::to_owned)
            .map_err(|source| RedirectLoopError::InvalidRedirectLocation { status, source })?;
        let base = current.parsed_url.as_ref().map_err(|e| {
            RedirectLoopError::InvalidTarget(AiMuxError::InvalidArgument {
                message: format!("invalid request URL: {e}"),
                cause: Some(ErrorCause::source(e)),
            })
        })?;
        let next_url = base
            .join(&location)
            .map_err(|source| RedirectLoopError::InvalidRedirectUrl { status, source })?;
        if !matches!(next_url.scheme(), "http" | "https") {
            return Err(RedirectLoopError::NonHttpRedirectScheme {
                status,
                scheme: next_url.scheme().to_owned(),
                sanitized_target: sanitize_url(&next_url),
            });
        }
        if base.scheme() == "https" && next_url.scheme() == "http" {
            return Err(RedirectLoopError::HttpsDowngrade {
                status,
                sanitized_target: sanitize_url(&next_url),
            });
        }
        let next = next_url.to_string();
        if redirect_count == MAX_DOWNLOAD_REDIRECTS {
            return Err(RedirectLoopError::TooManyRedirects {
                status,
                max_redirects: MAX_DOWNLOAD_REDIRECTS,
            });
        }
        drop(response);
        if let Some((pins, _)) = &mut pinned {
            let hop_trusted = download_guard::hop_trusted_origin(trusted_origin, &current.url);
            *pins = race_abort_target(
                current.abort_signal.as_ref(),
                download_guard::validate_download_target(&next, hop_trusted),
            )
            .await?;
        }
        if !download_guard::same_origin(&next, credential_anchor) {
            download_guard::retain_user_agent(&mut current.headers);
            current.credentials = RequestCredentials::Omit;
        }
        if status == http::StatusCode::SEE_OTHER
            || (matches!(
                status,
                http::StatusCode::MOVED_PERMANENTLY | http::StatusCode::FOUND
            ) && matches!(current.method, HttpMethod::Post))
        {
            current.method = HttpMethod::Get;
            current.body = Arc::new(HttpBody::Empty);
            current.wire_body = Arc::new(std::sync::OnceLock::new());
        }
        current.set_url(next_url);
    }
    unreachable!("redirect loop returns on response or error")
}
