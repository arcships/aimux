//! One-exchange request transport.
//!
//! Retry and operation/stream timeouts belong to `aimux-core`. This module
//! sends exactly one request through a [`crate::Fetch`] (the request's own, or the
//! process default) and leaves successful/failed body interpretation to the
//! response handlers selected by the provider.

mod build_request;
mod exchange_context;
pub(crate) use build_request::{build_fetch_request, request_body_size};
pub use exchange_context::{ExchangeContext, ExchangeKind};

use std::time::{Duration, Instant};

use bytes::Bytes;

use aimux_provider::ErrorCause;
use aimux_provider::{AiMuxError, ApiCallError};

use crate::download_guard;
use crate::fetch::{FetchError, FetchFunction, FetchResponse, RequestCredentials};
use crate::fetch_untrusted_url::{
    DownloadConnectionPolicy, RedirectLoopError, send_following_redirects,
};
use crate::handle_fetch_error::fetch_error_to_ai_mux_error;
use crate::redaction::{
    body_logging_enabled, redact_body, redact_request_values, sanitize_unparseable_url,
    sanitize_url, sanitize_url_str,
};

/// Explicit raw request body used only by `post_to_api`.
#[derive(Debug, Clone)]
pub enum HttpBody {
    Json(serde_json::Value),
    Bytes(Vec<u8>, String),
    Empty,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Metadata shared by `post_json_to_api`, `post_form_data_to_api`,
/// `post_to_api`, and `get_from_api`. Method and body are fixed by the helper
/// signature rather than supplied as runtime fields.
#[derive(Debug, Clone, Default)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub abort_signal: Option<aimux_provider::AbortSignal>,
    pub call_id: Option<String>,
    /// Per-exchange whole-response hang guard. `None` uses the default of
    /// [`HttpRequest::kind`] (30s, or 10 minutes for
    /// [`ExchangeKind::Generation`]); a provider whose endpoint legitimately
    /// holds the connection longer (e.g. Replicate `prefer: wait`) declares
    /// its own bound here. Streaming exchanges are exempt regardless.
    pub response_timeout: Option<std::time::Duration>,
    /// What the exchange does on the server: it selects the default hang
    /// guard and whether a failure after the request may have reached the
    /// server is retryable. See [`ExchangeKind`].
    pub kind: ExchangeKind,
    /// Per-request override of the successful-JSON-body size cap (default 64 MiB).
    /// Only consulted by [`crate::response_handler::create_json_response_handler`];
    /// binary downloads keep the separate, larger
    /// `DEFAULT_MAX_DOWNLOAD_SIZE` bound regardless of this field.
    pub max_json_response_bytes: Option<usize>,
    /// AI SDK `validateUrl`: set for URLs taken from provider responses
    /// (generated assets, polling and result URLs). The exchange then goes
    /// through the SSRF download guard — target and every DNS answer
    /// validated and pinned, redirects followed manually with each hop
    /// re-validated.
    pub validate_url: bool,
    /// AI SDK `trustedOrigin`: a developer-configured origin (normally the
    /// provider's `base_url`) whose same-origin URLs are exempt from the
    /// address blocklist, so self-hosted deployments serving assets from
    /// their own (possibly private) origin keep working. Reachability only —
    /// never about headers, and never derived from response data.
    pub trusted_origin: Option<String>,
    /// AI SDK `credentialedOrigin`: caller headers (which may carry the
    /// provider API key) are sent only while the target is same-origin with
    /// this value — from the first request and on every redirect hop. `None`
    /// means the caller gates its own headers (e.g. BFL's host allowlist).
    pub credentialed_origin: Option<String>,
    /// Transport for this exchange. `None` resolves [`crate::default_fetch`] when the
    /// request is sent. Ignored when `validate_url` is set: downloads of
    /// provider-supplied URLs always use the SSRF guard's pinned transport,
    /// never a provider-injected one.
    pub fetch: Option<FetchFunction>,
    /// Send the `user-agent` as given (or none), without the
    /// `ai-sdk-provider-utils/<v>` part that the AI SDK's `postToApi` and
    /// `getFromApi` append (post-to-api.ts:100-104, get-from-api.ts:77-81).
    /// For an exchange the AI SDK makes with a plain `fetch` call or with
    /// `downloadBlob` (google-files.ts:84-126, download-blob.ts:111-114).
    pub omit_provider_utils_user_agent: bool,
}

impl HttpRequest {
    /// Mark a generation using the operation context, without requiring a
    /// provider to inspect Core's timeout settings.
    #[must_use]
    pub fn generation_for(self, options: &impl ExchangeContext) -> Self {
        self.generation(options.operation_timeout())
    }

    /// A plain exchange that inherits the operation's cancellation and
    /// diagnostic call id. Downloads of provider-supplied URLs set the guard
    /// fields explicitly instead.
    #[must_use]
    pub fn new(
        url: impl Into<String>,
        headers: Vec<(String, String)>,
        options: &impl ExchangeContext,
    ) -> Self {
        Self {
            url: url.into(),
            headers,
            abort_signal: options.abort_signal(),
            call_id: options.call_id(),
            ..Self::default()
        }
    }

    /// Mark this exchange as an [`ExchangeKind::Generation`], with a hang
    /// guard no tighter than the operation's own deadline: when the call's
    /// `timeout` sets `totalMs` / `stepMs` and that bound is longer than the
    /// guard in force (the declared [`HttpRequest::response_timeout`], else
    /// the kind's default), the guard is widened to it, so the Core deadline
    /// rather than the exchange ends a call the caller allowed to run long.
    #[must_use]
    pub fn generation(
        mut self,
        operation_timeout: Option<&aimux_provider::options::TimeoutConfiguration>,
    ) -> Self {
        self.kind = ExchangeKind::Generation;
        let operation_bound = operation_timeout
            .and_then(|timeout| match (timeout.total_ms, timeout.step_ms) {
                (Some(total), Some(step)) => Some(total.min(step)),
                (total, step) => total.or(step),
            })
            .map(Duration::from_millis);
        let in_force = self
            .response_timeout
            .unwrap_or_else(|| self.kind.default_response_timeout());
        if let Some(bound) = operation_bound
            && bound > in_force
        {
            self.response_timeout = Some(bound);
        }
        self
    }
}

/// SSRF guard configuration carried by a validated exchange
/// (`HttpRequest.validate_url`).
#[derive(Debug, Clone)]
pub(crate) struct DownloadValidation {
    pub(crate) trusted_origin: Option<String>,
    pub(crate) credentialed_origin: Option<String>,
    pub(crate) connection: DownloadConnectionPolicy,
}

#[derive(Debug, Clone)]
pub(crate) enum PreparedUserAgent {
    Fixed(String),
    RequestHeader { append_provider_utils: bool },
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedRequest {
    pub(crate) method: HttpMethod,
    pub(crate) body: std::sync::Arc<HttpBody>,
    pub(crate) wire_body: std::sync::Arc<std::sync::OnceLock<Result<Bytes, serde_json::Error>>>,
    pub(crate) url: String,
    /// `url` parsed once when the request was prepared. An invalid URL stays
    /// an `Err` here and is reported when the request is sent, as before.
    pub(crate) parsed_url: Result<url::Url, url::ParseError>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) header_layers: Option<std::sync::Arc<[crate::HeaderMapOpt]>>,
    pub(crate) abort_signal: Option<aimux_provider::AbortSignal>,
    call_id: Option<String>,
    pub(crate) response_timeout: Option<std::time::Duration>,
    pub(crate) kind: ExchangeKind,
    pub(crate) max_json_response_bytes: Option<usize>,
    pub(crate) validation: Option<DownloadValidation>,
    pub(crate) fetch: Option<FetchFunction>,
    /// [`RequestCredentials::Omit`] once the target is off the credentialed
    /// origin; never switched back.
    pub(crate) credentials: RequestCredentials,
    pub(crate) user_agent: PreparedUserAgent,
}

impl PreparedRequest {
    /// Materialize and cache the wire `Bytes` for `self.body` at most once per
    /// `PreparedRequest` (and across clones/redirect hops), returning a cheap
    /// reference-counted `Bytes` clone on subsequent calls.
    pub(crate) fn wire_body_bytes(&self) -> Result<Bytes, AiMuxError> {
        match self.wire_body.get_or_init(|| match &*self.body {
            HttpBody::Json(value) => serde_json::to_vec(value).map(Bytes::from),
            HttpBody::Bytes(bytes, _) => Ok(Bytes::copy_from_slice(bytes)),
            HttpBody::Empty => Ok(Bytes::new()),
        }) {
            Ok(bytes) => Ok(bytes.clone()),
            Err(error) => Err(AiMuxError::InvalidArgument {
                message: format!("request body is not serializable: {error}"),
                cause: Some(aimux_provider::ErrorCause::source(error)),
            }),
        }
    }

    /// [`sanitized_request_url`] of this request's URL, without parsing it
    /// again.
    pub(crate) fn sanitized_url(&self) -> String {
        match &self.parsed_url {
            Ok(parsed) => sanitize_url(parsed),
            Err(_) => sanitize_unparseable_url(&self.url),
        }
    }

    /// The URL's host for logs, `"unknown"` when it has none.
    pub(crate) fn host_str(&self) -> &str {
        self.parsed_url
            .as_ref()
            .ok()
            .and_then(url::Url::host_str)
            .unwrap_or("unknown")
    }

    /// Point the request at the next redirect hop.
    pub(crate) fn set_url(&mut self, url: url::Url) {
        self.url = url.as_str().to_owned();
        self.parsed_url = Ok(url);
    }
}

impl HttpRequest {
    pub(crate) fn prepare(self, method: HttpMethod, body: HttpBody) -> PreparedRequest {
        // AI SDK gates credentialed headers independently of validateUrl:
        // when the target is off the credentialed origin they never leave,
        // whichever transport the exchange takes.
        let mut headers = self.headers;
        let mut credentials = RequestCredentials::Include;
        if let Some(origin) = self.credentialed_origin.as_deref()
            && !download_guard::same_origin(&self.url, origin)
        {
            download_guard::retain_user_agent(&mut headers);
            credentials = RequestCredentials::Omit;
        }
        PreparedRequest {
            method,
            body: std::sync::Arc::new(body),
            wire_body: std::sync::Arc::new(std::sync::OnceLock::new()),
            parsed_url: url::Url::parse(&self.url),
            url: self.url,
            headers,
            header_layers: None,
            abort_signal: self.abort_signal,
            call_id: self.call_id,
            response_timeout: self.response_timeout,
            kind: self.kind,
            max_json_response_bytes: self.max_json_response_bytes,
            validation: self.validate_url.then_some(DownloadValidation {
                trusted_origin: self.trusted_origin,
                credentialed_origin: self.credentialed_origin,
                connection: DownloadConnectionPolicy::DefaultTransportProxy,
            }),
            fetch: self.fetch,
            credentials,
            user_agent: PreparedUserAgent::RequestHeader {
                append_provider_utils: !self.omit_provider_utils_user_agent,
            },
        }
    }
}

fn api_call_error(request: &PreparedRequest, message: impl Into<String>) -> ApiCallError {
    ApiCallError::new(
        message,
        request.sanitized_url(),
        redact_request_values(&request.body),
    )
}

/// Execute exactly one HTTP exchange. Core owns retry and operation timeout.
pub(crate) async fn send_request_once(
    request: &PreparedRequest,
) -> Result<FetchResponse, AiMuxError> {
    let started = Instant::now();
    tracing::debug!(
        target: "aimux_provider_utils::http",
        method = request.method.as_str(),
        url = %request.sanitized_url(),
        host = %request.host_str(),
        body_size = request_body_size(request),
        header_count = request.headers.len() + request.header_layers.as_deref().unwrap_or_default().iter().map(crate::HeaderMapOpt::len).sum::<usize>(),
        call_id = request.call_id.as_deref().unwrap_or(""),
        "request"
    );
    if tracing::enabled!(target: "aimux_provider_utils::http", tracing::Level::TRACE)
        && body_logging_enabled()
        && let HttpBody::Json(value) = &*request.body
    {
        tracing::trace!(
            target: "aimux_provider_utils::http",
            body = %redact_body(&value.to_string()),
            "request_body"
        );
    }

    let response = send_following_redirects(request)
        .await
        .map_err(|error| map_provider_redirect_error(request, error))?;
    let latency_ms = started.elapsed().as_millis() as u64;
    tracing::debug!(
        target: "aimux_provider_utils::http",
        status = response.status.as_u16(),
        latency_ms,
        "response"
    );
    Ok(response)
}

fn redirect_error(
    request: &PreparedRequest,
    message: impl Into<String>,
    status: http::StatusCode,
    cause: Option<ErrorCause>,
) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(status.as_u16()),
        cause,
        origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
        ..api_call_error(request, message)
    }))
}

fn map_provider_redirect_error(request: &PreparedRequest, error: RedirectLoopError) -> AiMuxError {
    match error {
        RedirectLoopError::InvalidTarget(error) | RedirectLoopError::Aborted(error) => error,
        RedirectLoopError::Transport(error) => {
            // A refused connection never reached the server; a transport timeout
            // or a connection that broke while sending may have.
            let reached_server = !matches!(error, FetchError::Connect(_));
            let error = fetch_error_to_ai_mux_error(
                error,
                &request.sanitized_url(),
                &redact_request_values(&request.body),
            );
            if reached_server {
                request.kind.after_send(error)
            } else {
                error
            }
        }
        RedirectLoopError::InvalidRedirectLocation { status, source } => redirect_error(
            request,
            "redirect location is not valid UTF-8",
            status,
            Some(ErrorCause::source(&source)),
        ),
        RedirectLoopError::InvalidRedirectUrl { status, source } => redirect_error(
            request,
            format!("invalid redirect URL: {source}"),
            status,
            Some(ErrorCause::source(&source)),
        ),
        RedirectLoopError::NonHttpRedirectScheme { status, scheme, .. } => redirect_error(
            request,
            format!("redirect to non-HTTP scheme: {scheme}"),
            status,
            None,
        ),
        RedirectLoopError::HttpsDowngrade {
            status,
            sanitized_target,
        } => redirect_error(
            request,
            format!("redirect from HTTPS to HTTP was blocked: {sanitized_target}"),
            status,
            None,
        ),
        RedirectLoopError::TooManyRedirects { status, .. } => {
            redirect_error(request, "too many redirects", status, None)
        }
    }
}

/// Abort-aware provider polling delay. This is not the operation retry delay;
/// Core owns exponential backoff.
///
/// # Errors
///
/// Returns [`AiMuxError::Aborted`] if the caller cancels during the delay.
pub async fn sleep_or_abort(
    duration: Duration,
    abort_signal: Option<&aimux_provider::AbortSignal>,
) -> Result<(), AiMuxError> {
    match abort_signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(AiMuxError::from_abort_signal(signal)),
            () = tokio::time::sleep(duration) => Ok(()),
        },
        None => {
            tokio::time::sleep(duration).await;
            Ok(())
        }
    }
}

/// The request URL as logs, errors and recordings show it: without the query
/// (API keys travel there) and without the `user:password@` userinfo.
pub(crate) fn sanitized_request_url(url: &str) -> String {
    sanitize_url_str(url)
}
