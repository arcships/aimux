//! One-exchange request transport.
//!
//! Retry and operation/stream timeouts belong to `aimux-core`. This module
//! sends exactly one request through a [`Fetch`] (the request's own, or the
//! process default) and leaves successful/failed body interpretation to the
//! response handlers selected by the provider.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::{Stream, StreamExt, stream::BoxStream};

use aimux_core::recording::{
    HttpExchange, HttpRecord, RecordingContext, ResponseRecord, TimingRecord,
};
use aimux_provider::ErrorCause;
use aimux_provider::{AiMuxError, ApiCallError};

use crate::fetch::{
    Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse, PinnedFetch, RequestCredentials,
    default_fetch,
};
use crate::handle_fetch_error::fetch_error_to_ai_mux_error;
use crate::logging::{body_logging_enabled, redact_body};

/// Redirect ceiling for the manual validated-download loop.
const MAX_REDIRECTS: usize = 10;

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
    pub recording_context: Option<RecordingContext>,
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
    /// Transport for this exchange. `None` resolves [`default_fetch`] when the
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

/// What an exchange does on the server.
///
/// The kind decides two things a provider cannot otherwise express: the
/// default whole-response hang guard (when [`HttpRequest::response_timeout`]
/// is `None`), and whether a failure is retryable once the request may have
/// reached the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExchangeKind {
    /// An ordinary API call: a 30s hang guard, and transport failures and
    /// the hang guard are retryable.
    #[default]
    Standard,
    /// A synchronous generation (an image endpoint that answers when the
    /// image is done): the server starts billable work and may legitimately
    /// hold the connection for minutes. The hang guard defaults to 10
    /// minutes, and once the request may have reached the server (the hang
    /// guard tripped, the transport timed out, the connection broke while
    /// sending or reading the body) the failure is not retryable, so a
    /// generation the server already accepted is not submitted again. A
    /// refused connection and an HTTP status keep their usual retryability.
    Generation,
}

/// [`ExchangeKind::Standard`]'s default hang guard.
pub(crate) const EXCHANGE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// [`ExchangeKind::Generation`]'s default hang guard.
pub(crate) const GENERATION_EXCHANGE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl ExchangeKind {
    /// The hang guard of an exchange of this kind that declares none.
    #[must_use]
    pub fn default_response_timeout(self) -> Duration {
        match self {
            Self::Standard => EXCHANGE_RESPONSE_TIMEOUT,
            Self::Generation => GENERATION_EXCHANGE_RESPONSE_TIMEOUT,
        }
    }

    /// A failure that may come after the request reached the server, with the
    /// retryability this kind allows: a generation is never replayed.
    pub(crate) fn after_send(self, error: AiMuxError) -> AiMuxError {
        match (self, error) {
            (Self::Generation, AiMuxError::ApiCall(mut detail)) if detail.is_retryable => {
                detail.is_retryable = false;
                AiMuxError::ApiCall(detail)
            }
            (_, error) => error,
        }
    }
}

/// The per-operation context of an exchange: the call options' cancellation,
/// and for language-model and decision calls the call id and recording context
/// of the operation the call runs in ([`RecordingContext::current`]).
pub trait ExchangeContext {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal>;
    /// The Core deadline used only to widen a generation's exchange guard.
    /// Providers pass the context through; Core still enforces the deadline.
    fn operation_timeout(&self) -> Option<&aimux_provider::options::TimeoutConfiguration> {
        None
    }
    /// Only language-model `CallOptions` participate in recording; the other
    /// modalities have no call id to correlate on.
    fn call_id(&self) -> Option<String> {
        None
    }
    fn recording_context(&self) -> Option<RecordingContext> {
        None
    }
}

impl ExchangeContext for aimux_provider::options::CallOptions {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
        self.abort_signal.clone()
    }
    fn call_id(&self) -> Option<String> {
        RecordingContext::current().map(|ctx| ctx.call_id)
    }
    fn recording_context(&self) -> Option<RecordingContext> {
        RecordingContext::current()
    }
}

impl ExchangeContext for aimux_provider::decision_model::DecisionCallOptions {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
        self.abort_signal.clone()
    }
    fn call_id(&self) -> Option<String> {
        RecordingContext::current().map(|ctx| ctx.call_id)
    }
    fn recording_context(&self) -> Option<RecordingContext> {
        RecordingContext::current()
    }
}

macro_rules! exchange_context_abort_only {
    ($($ty:path),* $(,)?) => {
        $(impl ExchangeContext for $ty {
            fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
                self.abort_signal.clone()
            }
        })*
    };
}

exchange_context_abort_only!(
    aimux_provider::search_model::SearchCallOptions,
    aimux_provider::video_model::VideoCallOptions,
    aimux_provider::transcription_model::TranscriptionCallOptions,
    aimux_provider::embedding_model::EmbeddingCallOptions,
    aimux_provider::reranking_model::RerankingCallOptions,
    aimux_provider::files_model::UploadFileCallOptions,
);

macro_rules! generation_exchange_context {
    ($($ty:path),* $(,)?) => {
        $(impl ExchangeContext for $ty {
            fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
                self.abort_signal.clone()
            }
            fn operation_timeout(&self) -> Option<&aimux_provider::options::TimeoutConfiguration> {
                self.timeout.as_ref()
            }
        })*
    };
}

generation_exchange_context!(
    aimux_provider::image_model::ImageCallOptions,
    aimux_provider::speech_model::SpeechCallOptions,
);

impl HttpRequest {
    /// Mark a generation using the operation context, without requiring a
    /// provider to inspect Core's timeout settings.
    #[must_use]
    pub fn generation_for(self, options: &impl ExchangeContext) -> Self {
        self.generation(options.operation_timeout())
    }

    /// A plain exchange that inherits the operation's cancellation and
    /// recording context. Downloads of provider-supplied URLs set the guard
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
            recording_context: options.recording_context(),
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
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedRequest {
    method: HttpMethod,
    pub(crate) body: std::sync::Arc<HttpBody>,
    wire_body: std::sync::Arc<std::sync::OnceLock<Result<Bytes, serde_json::Error>>>,
    pub(crate) url: String,
    /// `url` parsed once when the request was prepared. An invalid URL stays
    /// an `Err` here and is reported when the request is sent, as before.
    parsed_url: Result<url::Url, url::ParseError>,
    headers: Vec<(String, String)>,
    pub(crate) header_layers: Option<std::sync::Arc<[crate::HeaderMapOpt]>>,
    pub(crate) abort_signal: Option<aimux_provider::AbortSignal>,
    call_id: Option<String>,
    recording_context: Option<RecordingContext>,
    pub(crate) response_timeout: Option<std::time::Duration>,
    pub(crate) kind: ExchangeKind,
    pub(crate) max_json_response_bytes: Option<usize>,
    pub(crate) validation: Option<DownloadValidation>,
    pub(crate) fetch: Option<FetchFunction>,
    /// [`RequestCredentials::Omit`] once the target is off the credentialed
    /// origin; never switched back.
    credentials: RequestCredentials,
    /// Whether `ai-sdk-provider-utils/<v>` is appended to the `user-agent`
    /// (not [`HttpRequest::omit_provider_utils_user_agent`]).
    provider_utils_user_agent: bool,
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
            Ok(parsed) => sanitize_parsed_url(parsed),
            Err(_) => sanitize_unparseable_url(&self.url),
        }
    }

    /// The URL's host for logs, `"unknown"` when it has none.
    fn host_str(&self) -> &str {
        self.parsed_url
            .as_ref()
            .ok()
            .and_then(url::Url::host_str)
            .unwrap_or("unknown")
    }

    /// Point the request at the next redirect hop.
    fn set_url(&mut self, url: url::Url) {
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
            && !aimux_core::download_guard::same_origin(&self.url, origin)
        {
            aimux_core::download_guard::retain_user_agent(&mut headers);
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
            recording_context: self.recording_context,
            response_timeout: self.response_timeout,
            kind: self.kind,
            max_json_response_bytes: self.max_json_response_bytes,
            validation: self.validate_url.then_some(DownloadValidation {
                trusted_origin: self.trusted_origin,
                credentialed_origin: self.credentialed_origin,
            }),
            fetch: self.fetch,
            credentials,
            provider_utils_user_agent: !self.omit_provider_utils_user_agent,
        }
    }
}

fn api_call_error(request: &PreparedRequest, message: impl Into<String>) -> ApiCallError {
    ApiCallError::new(
        message,
        request.sanitized_url(),
        crate::logging::redact_request_values(&request.body),
    )
}

struct ExchangeGuard<'a> {
    request: &'a PreparedRequest,
    attempt: u32,
    exchange_index: u32,
    started: Instant,
    armed: bool,
}

impl<'a> ExchangeGuard<'a> {
    fn new(
        request: &'a PreparedRequest,
        attempt: u32,
        exchange_index: u32,
        started: Instant,
    ) -> Self {
        Self {
            request,
            attempt,
            exchange_index,
            started,
            armed: true,
        }
    }

    fn fail(&mut self, error: &str) {
        if self.armed {
            record_failed_exchange(
                self.request,
                self.attempt,
                self.exchange_index,
                self.started.elapsed().as_millis() as u64,
                error,
            );
            record_transport_closed(self.request);
            self.armed = false;
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ExchangeGuard<'_> {
    fn drop(&mut self) {
        self.fail("exchange future cancelled");
    }
}

/// Execute exactly one HTTP exchange. Core owns retry and operation timeout.
pub(crate) async fn send_request_once(
    request: &PreparedRequest,
) -> Result<FetchResponse, AiMuxError> {
    let started = Instant::now();
    let (attempt, exchange_index) = request
        .recording_context
        .as_ref()
        .map(RecordingContext::next_exchange)
        .unwrap_or((1, 1));
    let mut exchange = ExchangeGuard::new(request, attempt, exchange_index, started);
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
    if body_logging_enabled()
        && let HttpBody::Json(value) = &*request.body
    {
        tracing::trace!(
            target: "aimux_provider_utils::http",
            body = %redact_body(&value.to_string()),
            "request_body"
        );
    }

    let sent = send_following_redirects(request).await;
    let response = match sent {
        Ok(response) => response,
        Err(error) => {
            exchange.fail(&error.to_string());
            return Err(error);
        }
    };
    exchange.disarm();
    let latency_ms = started.elapsed().as_millis() as u64;
    tracing::debug!(
        target: "aimux_provider_utils::http",
        status = response.status.as_u16(),
        latency_ms,
        "response"
    );
    Ok(observe_response(
        response,
        request,
        started,
        latency_ms,
        attempt,
        exchange_index,
    ))
}

async fn send_one_request(
    fetch: &dyn Fetch,
    request: &PreparedRequest,
) -> Result<FetchResponse, AiMuxError> {
    let mut fetch_request = build_fetch_request(request)?;
    fetch_request.signal = request.abort_signal.clone();
    let sent = match &request.abort_signal {
        Some(signal) => {
            if signal.is_aborted() {
                return Err(AiMuxError::from_abort_signal(signal));
            }
            tokio::select! {
                biased;
                () = signal.cancelled() => return Err(AiMuxError::from_abort_signal(signal)),
                sent = fetch.fetch(fetch_request) => sent,
            }
        }
        None => fetch.fetch(fetch_request).await,
    };
    sent.map_err(|error| {
        // A refused connection never reached the server; a transport timeout
        // or a connection that broke while sending may have.
        let reached_server = !matches!(error, FetchError::Connect(_));
        let error = fetch_error_to_ai_mux_error(
            error,
            &request.sanitized_url(),
            &crate::logging::redact_request_values(&request.body),
        );
        if reached_server {
            request.kind.after_send(error)
        } else {
            error
        }
    })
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

/// Send one exchange, following redirects hop by hop in this layer (a
/// transport never follows one itself). The whole chain is one exchange to
/// the caller, matching how an auto-following client behaves.
///
/// - An ordinary API call follows every redirect, as the AI SDK's `postToApi`
///   does under fetch's default `redirect: "follow"` (provider-utils@5.0.53
///   `post-to-api.ts:98-107`). Once a hop leaves the request's origin, every
///   header except `User-Agent` is dropped and the transport is told
///   `RequestCredentials::Omit`, as `fetchWithValidatedRedirects` does
///   (`fetch-with-validated-redirects.ts:195-206`), so neither a provider key
///   in a custom header nor anything a transport decorator adds (a
///   signature, a bearer token) reaches another origin. Every followed hop
///   goes through the request's transport again, so a signing transport
///   signs the URL it actually sends.
/// - A validated download (`validation` set) re-validates every hop and pins
///   its connection to the DNS answers that passed the guard (see
///   `download_guard`); it follows cross-origin hops with the caller headers
///   stripped. D26: its transport is never provider-injected.
async fn send_following_redirects(request: &PreparedRequest) -> Result<FetchResponse, AiMuxError> {
    let validation = request.validation.as_ref();
    let trusted_origin = validation.and_then(|v| v.trusted_origin.as_deref());
    let mut current = request.clone();
    // Headers never travel past this origin on a redirect; stripping is
    // one-way, so a hop back onto it cannot restore them.
    let credential_anchor = validation
        .and_then(|v| v.credentialed_origin.as_deref())
        .unwrap_or(&request.url);
    let mut pinned = match validation {
        Some(_) => {
            // First-request credential gating already ran in `prepare`; this
            // strips hop-by-hop, forwarding, and metadata-service headers.
            aimux_core::download_guard::sanitize_download_headers(&mut current.headers);
            Some(
                aimux_core::download_guard::validate_download_target(&current.url, trusted_origin)
                    .await?,
            )
        }
        None => None,
    };
    // Resolved per request, so a late change of the process default is
    // honored by providers created before it.
    let api_fetch = request.fetch.clone().unwrap_or_else(default_fetch);
    for redirect_count in 0..=MAX_REDIRECTS {
        let response = match &pinned {
            // Empty pins mean the hop is on the trusted origin.
            // D26: the download hop is never provider-injected; it routes
            // through the default transport's proxy settings.
            Some(pins) => {
                let hop = PinnedFetch::new(
                    pins.clone(),
                    crate::fetch::default_transport().proxy().clone(),
                );
                send_one_request(&hop, &current).await?
            }
            None => send_one_request(api_fetch.as_ref(), &current).await?,
        };
        let status = response.status;
        if !is_redirect_status(status) {
            return Ok(response);
        }
        let Some(location) = response.headers.get(http::header::LOCATION) else {
            return Ok(response);
        };
        let location = location.to_str().map(str::to_owned).map_err(|error| {
            redirect_error(
                request,
                "redirect location is not valid UTF-8",
                status,
                Some(ErrorCause::source(&error)),
            )
        })?;
        let base = current
            .parsed_url
            .as_ref()
            .map_err(|e| AiMuxError::InvalidArgument {
                message: format!("invalid request URL: {e}"),
                cause: Some(ErrorCause::source(e)),
            })?;
        let next_url = base.join(&location).map_err(|e| {
            redirect_error(
                request,
                format!("invalid redirect URL: {e}"),
                status,
                Some(ErrorCause::source(&e)),
            )
        })?;
        // Fetch treats a redirect to a non-HTTP(S) scheme (data:, file:, ...)
        // as a network error; following one would let the redirecting server
        // fabricate a response outside the transport.
        if !matches!(next_url.scheme(), "http" | "https") {
            return Err(redirect_error(
                request,
                format!("redirect to non-HTTP scheme: {}", next_url.scheme()),
                status,
                None,
            ));
        }
        let next = next_url.to_string();
        if redirect_count == MAX_REDIRECTS {
            return Err(redirect_error(request, "too many redirects", status, None));
        }
        // Dropping the unconsumed 3xx body releases its connection before a
        // potentially slow DNS check for the next hop.
        drop(response);
        if pinned.is_some() {
            let hop_trusted =
                aimux_core::download_guard::hop_trusted_origin(trusted_origin, &current.url);
            pinned = Some(
                aimux_core::download_guard::validate_download_target(&next, hop_trusted).await?,
            );
        }
        // Credentials are scoped to the credential anchor, not the previous
        // hop: once a redirect leaves it, headers cannot come back. An API
        // request follows every redirect, like the AI SDK's `postToApi` under
        // fetch's default `redirect: "follow"`, but off the anchor it keeps
        // only `User-Agent`, as `fetchWithValidatedRedirects` does: the fetch
        // spec strips only `Authorization`, and provider keys also travel in
        // custom headers. Signing decorators see `RequestCredentials::Omit`.
        if !aimux_core::download_guard::same_origin(&next, credential_anchor) {
            aimux_core::download_guard::retain_user_agent(&mut current.headers);
            current.credentials = RequestCredentials::Omit;
        }
        if status == http::StatusCode::SEE_OTHER
            || (matches!(
                status,
                http::StatusCode::MOVED_PERMANENTLY | http::StatusCode::FOUND
            ) && matches!(current.method, HttpMethod::Post))
        {
            current.method = HttpMethod::Get;
            current.body = std::sync::Arc::new(HttpBody::Empty);
            current.wire_body = std::sync::Arc::new(std::sync::OnceLock::new());
        }
        current.set_url(next_url);
    }
    unreachable!("redirect loop returns on response or error")
}

/// Whether a media type is `multipart/*`, whose boundary parameter is part of
/// the body it describes.
fn is_multipart(media_type: &str) -> bool {
    media_type
        .trim_start()
        .get(..10)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("multipart/"))
}

/// Materialise one prepared request for a [`Fetch`]: validated URL, final body
/// bytes and an ordered-by-name header map. Headers are *inserted*, so a
/// later entry for the same (case-insensitive) name replaces an earlier one —
/// a request never goes out with duplicate `Authorization` headers.
fn build_fetch_request(request: &PreparedRequest) -> Result<FetchRequest, AiMuxError> {
    let url = request
        .parsed_url
        .clone()
        .map_err(|error| AiMuxError::InvalidArgument {
            message: format!("invalid request URL: {error}"),
            cause: Some(ErrorCause::source(&error)),
        })?;
    let mut headers = if let Some(layers) = &request.header_layers {
        crate::headers::merge_header_layers(layers, |name| {
            (request.credentials != RequestCredentials::Omit
                || name.eq_ignore_ascii_case("user-agent"))
                && (request.validation.is_none()
                    || aimux_core::download_guard::is_download_header_allowed(name))
        })?
    } else {
        http::HeaderMap::new()
    };
    for (name, value) in &request.headers {
        crate::headers::insert_header(&mut headers, name, value)?;
    }
    if request.provider_utils_user_agent {
        let suffix = format!(
            "ai-sdk-provider-utils/{}",
            crate::aisdk_pins::PROVIDER_UTILS
        );
        let current = headers
            .get(http::header::USER_AGENT)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
            .unwrap_or_default();
        let user_agent = crate::headers::user_agent_value(current, &suffix);
        headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::try_from(user_agent).map_err(|error| {
                AiMuxError::InvalidArgument {
                    message: "invalid header value for user-agent".into(),
                    cause: Some(ErrorCause::source(&error)),
                }
            })?,
        );
    }
    match &*request.body {
        HttpBody::Json(_) => {
            if !headers.contains_key(http::header::CONTENT_TYPE) {
                headers.insert(
                    http::header::CONTENT_TYPE,
                    http::HeaderValue::from_static("application/json"),
                );
            }
        }
        HttpBody::Bytes(_, content_type) => {
            let value = http::HeaderValue::try_from(content_type).map_err(|error| {
                AiMuxError::InvalidArgument {
                    message: format!("invalid content type: {content_type}"),
                    cause: Some(ErrorCause::source(&error)),
                }
            })?;
            // A caller's `content-type` wins, as for JSON bodies above and as
            // the AI SDK's `postToApi` leaves the caller's headers alone. A
            // multipart body is the exception: its boundary is generated with
            // the body, so only the body's own media type describes the bytes.
            if is_multipart(content_type) || !headers.contains_key(http::header::CONTENT_TYPE) {
                headers.insert(http::header::CONTENT_TYPE, value);
            }
        }
        HttpBody::Empty => {}
    }
    let body = request.wire_body_bytes()?;
    Ok(FetchRequest {
        method: match request.method {
            HttpMethod::Get => http::Method::GET,
            HttpMethod::Post => http::Method::POST,
        },
        url,
        headers,
        body,
        signal: None,
        timeout: None,
        credentials: request.credentials,
    })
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

fn observe_response(
    response: FetchResponse,
    request: &PreparedRequest,
    started: Instant,
    latency_ms: u64,
    attempt: u32,
    exchange_index: u32,
) -> FetchResponse {
    let status = response.status;
    let recording = request.recording_context.as_ref().map(|context| {
        let redacted_headers = redacted_response_headers(&response.headers);
        let response = ResponseRecord {
            status: status.as_u16(),
            headers: redacted_headers.clone(),
            body: None,
            stream_chunks: Some(0),
            ttfb_ms: Some(latency_ms),
        };
        record_exchange(
            request,
            HttpExchange {
                step: request
                    .recording_context
                    .as_ref()
                    .and_then(RecordingContext::step),
                attempt,
                exchange_index,
                request: to_http_record(request),
                response: Some(response),
                timing: TimingRecord {
                    latency_ms,
                    ttfb_ms: Some(latency_ms),
                },
                error: None,
                finalized: false,
            },
        );
        ResponseRecording {
            context: context.clone(),
            attempt,
            exchange_index,
            status: status.as_u16(),
            headers: redacted_headers,
            ttfb_ms: Some(latency_ms),
            body: ByteAccumulator::new(RECORD_BODY_CAP),
            chunks: 0,
            finalized: false,
        }
    });
    let observed = ObservedBody {
        inner: response.body,
        started,
        chunks: 0,
        done: false,
        recording,
    };
    FetchResponse {
        status,
        headers: response.headers,
        url: response.url,
        body: observed.boxed(),
    }
}

struct ObservedBody {
    inner: BoxStream<'static, Result<Bytes, FetchError>>,
    started: Instant,
    chunks: usize,
    done: bool,
    recording: Option<ResponseRecording>,
}

impl Stream for ObservedBody {
    type Item = Result<Bytes, FetchError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        let result = self.inner.as_mut().poll_next(context);
        match &result {
            Poll::Ready(Some(Ok(bytes))) => {
                self.chunks += 1;
                let chunks = self.chunks;
                if let Some(recording) = &mut self.recording {
                    recording.body.push(bytes);
                    recording.chunks = chunks;
                }
            }
            Poll::Ready(Some(Err(error))) => {
                self.done = true;
                if let Some(recording) = &mut self.recording {
                    recording.finalize(Some(error.to_string()));
                }
            }
            Poll::Ready(None) => {
                self.done = true;
                tracing::debug!(
                    target: "aimux_provider_utils::http",
                    chunks = self.chunks,
                    duration_ms = self.started.elapsed().as_millis() as u64,
                    "response_body_end"
                );
                if let Some(recording) = &mut self.recording {
                    recording.finalize(None);
                }
            }
            Poll::Pending => {}
        }
        result
    }
}

impl Drop for ObservedBody {
    fn drop(&mut self) {
        if !self.done
            && let Some(recording) = &mut self.recording
        {
            recording.finalize(Some("response body abandoned".into()));
        }
    }
}

struct ResponseRecording {
    context: RecordingContext,
    attempt: u32,
    exchange_index: u32,
    status: u16,
    headers: Vec<(String, String)>,
    ttfb_ms: Option<u64>,
    body: ByteAccumulator,
    chunks: usize,
    finalized: bool,
}

impl ResponseRecording {
    fn finalize(&mut self, error: Option<String>) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        self.context.recorder.record_exchange_update(
            &self.context.call_id,
            self.attempt,
            self.exchange_index,
            &ResponseRecord {
                status: self.status,
                headers: self.headers.clone(),
                body: self.body.decode(),
                stream_chunks: Some(self.chunks),
                ttfb_ms: self.ttfb_ms,
            },
            error,
        );
        self.context
            .recorder
            .record_transport_closed(&self.context.call_id);
    }
}

const RECORD_BODY_CAP: usize = 1 << 20;

struct ByteAccumulator {
    bytes: Vec<u8>,
    truncated: bool,
}

impl ByteAccumulator {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity.min(8 * 1024)),
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let remaining = RECORD_BODY_CAP.saturating_sub(self.bytes.len());
        if bytes.len() > remaining {
            self.bytes.extend_from_slice(&bytes[..remaining]);
            self.truncated = true;
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn decode(&self) -> Option<String> {
        if self.bytes.is_empty() {
            return None;
        }
        let mut value = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.truncated {
            while value.ends_with('\u{FFFD}') {
                value.pop();
            }
            value.push_str("…(truncated)");
        }
        Some(value)
    }
}

fn to_http_record(request: &PreparedRequest) -> HttpRecord {
    use aimux_core::recording::is_sensitive_key;
    // The wire fast path keeps provider layers separate from explicit
    // headers. Reconstruct the pre-transport header list for the recording,
    // including failed exchanges where no wire HeaderMap was built.
    let layered = request
        .header_layers
        .as_deref()
        .map(|layers| {
            let layers: Vec<_> = layers.iter().collect();
            crate::normalize_headers(crate::combine_headers(&layers))
        })
        .unwrap_or_default();
    let headers = layered
        .iter()
        .filter(|(name, _)| request.credentials != RequestCredentials::Omit || name == "user-agent")
        .chain(&request.headers)
        .map(|(name, value)| {
            (
                name.clone(),
                if is_sensitive_key(name) {
                    "[REDACTED]".into()
                } else {
                    value.clone()
                },
            )
        })
        .collect();
    let body = match &*request.body {
        HttpBody::Json(value) => crate::logging::redact_error_context_to_string(value),
        HttpBody::Bytes(bytes, _) => Some(String::from_utf8_lossy(bytes).into_owned()),
        HttpBody::Empty => None,
    }
    .map(|mut body| {
        if body.len() > RECORD_BODY_CAP {
            let end = truncate_utf8(&body, RECORD_BODY_CAP).len();
            body.truncate(end);
        }
        body
    });
    HttpRecord {
        method: request.method.as_str().into(),
        url: request.sanitized_url(),
        headers,
        body,
    }
}

fn record_exchange(request: &PreparedRequest, exchange: HttpExchange) {
    if let Some(context) = &request.recording_context {
        context
            .recorder
            .record_exchange(&context.call_id, &exchange);
    }
}

fn record_transport_closed(request: &PreparedRequest) {
    if let Some(context) = &request.recording_context {
        context.recorder.record_transport_closed(&context.call_id);
    }
}

fn record_failed_exchange(
    request: &PreparedRequest,
    attempt: u32,
    exchange_index: u32,
    latency_ms: u64,
    error: &str,
) {
    record_exchange(
        request,
        HttpExchange {
            step: request
                .recording_context
                .as_ref()
                .and_then(RecordingContext::step),
            attempt,
            exchange_index,
            request: to_http_record(request),
            response: None,
            timing: TimingRecord {
                latency_ms,
                ttfb_ms: None,
            },
            error: Some(error.to_owned()),
            finalized: true,
        },
    );
}

fn redacted_response_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    crate::extract_response_headers::extract_response_header_pairs(headers)
}

fn truncate_utf8(value: &str, maximum: usize) -> &str {
    if value.len() <= maximum {
        return value;
    }
    let mut end = maximum;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn request_body_size(request: &PreparedRequest) -> u64 {
    match &*request.body {
        HttpBody::Json(_) => request
            .wire_body_bytes()
            .map(|bytes| bytes.len() as u64)
            .unwrap_or_default(),
        HttpBody::Bytes(bytes, _) => bytes.len() as u64,
        HttpBody::Empty => 0,
    }
}

/// The request URL as logs, errors and recordings show it: without the query
/// (API keys travel there) and without the `user:password@` userinfo.
pub(crate) fn sanitized_request_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => sanitize_parsed_url(&parsed),
        Err(_) => sanitize_unparseable_url(url),
    }
}

fn sanitize_parsed_url(parsed: &url::Url) -> String {
    if parsed.query().is_none() && parsed.username().is_empty() && parsed.password().is_none() {
        return parsed.as_str().to_owned();
    }
    let mut clean = parsed.clone();
    clean.set_query(None);
    // Both fail only for URLs that cannot carry userinfo at all.
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.into()
}

fn sanitize_unparseable_url(url: &str) -> String {
    let without_query = url.split('?').next().unwrap_or(url);
    // Unparseable: drop anything up to the last '@' of the authority.
    if let Some((scheme, rest)) = without_query.split_once("://") {
        let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
        if let Some(at) = authority.rfind('@') {
            return format!("{scheme}://{}", &rest[at + 1..]);
        }
    }
    without_query.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{HttpBody, HttpMethod, HttpRequest, RequestCredentials, sanitized_request_url};

    /// AI SDK `credentialedOrigin`: the caller headers go only to that
    /// origin. Anywhere else only the `user-agent` is sent, with the
    /// credentials omitted, from the first request on (fal's video status
    /// poll, #441).
    #[test]
    fn prepare_sends_caller_headers_only_to_the_credentialed_origin() {
        let origin = "https://queue.fal.run/fal-ai/luma-dream-machine";
        let prepare = |url: &str| {
            HttpRequest {
                url: url.into(),
                headers: vec![
                    ("authorization".into(), "Key test-api-key".into()),
                    ("user-agent".into(), "ai-sdk/fal/3.0.54".into()),
                ],
                validate_url: true,
                trusted_origin: Some(origin.into()),
                credentialed_origin: Some(origin.into()),
                ..HttpRequest::default()
            }
            .prepare(HttpMethod::Get, HttpBody::Empty)
        };

        let same_origin = prepare("https://queue.fal.run/fal-ai/luma-dream-machine/requests/1");
        assert_eq!(same_origin.headers.len(), 2);
        assert_eq!(same_origin.credentials, RequestCredentials::Include);

        let other_origin = prepare("https://elsewhere.example/requests/1");
        assert_eq!(
            other_origin.headers,
            vec![("user-agent".to_string(), "ai-sdk/fal/3.0.54".to_string())]
        );
        assert_eq!(other_origin.credentials, RequestCredentials::Omit);
    }

    #[test]
    fn sanitized_request_url_drops_userinfo_and_query() {
        assert_eq!(
            sanitized_request_url("https://user:secret@api.example.com/v1/chat?key=sk-1"),
            "https://api.example.com/v1/chat"
        );
        assert_eq!(
            sanitized_request_url("https://token@api.example.com/v1"),
            "https://api.example.com/v1"
        );
        // Unparseable (space in the host): userinfo is still dropped.
        assert_eq!(
            sanitized_request_url("https://user:secret@bad host/v1?key=sk-1"),
            "https://bad host/v1"
        );
        assert_eq!(
            sanitized_request_url("https://api.example.com/v1/chat?key=sk-1"),
            "https://api.example.com/v1/chat"
        );
    }

    /// The URL parsed when the request is prepared gives the same sanitized
    /// text as parsing it again, and an invalid URL is still only reported
    /// when the request is built for the transport.
    #[test]
    fn prepared_request_sanitizes_from_the_url_parsed_once() {
        for url in [
            "https://user:secret@api.example.com/v1/chat?key=sk-1",
            "https://token@api.example.com/v1",
            "https://user:secret@bad host/v1?key=sk-1",
            "https://api.example.com/v1/chat?key=sk-1",
            "https://API.example.com",
            "https://api.example.com/v1/chat",
        ] {
            let prepared = HttpRequest {
                url: url.into(),
                ..HttpRequest::default()
            }
            .prepare(HttpMethod::Get, HttpBody::Empty);
            assert_eq!(
                prepared.sanitized_url(),
                sanitized_request_url(url),
                "{url}"
            );
        }
        let invalid = HttpRequest {
            url: "https://user:secret@bad host/v1?key=sk-1".into(),
            ..HttpRequest::default()
        }
        .prepare(HttpMethod::Get, HttpBody::Empty);
        assert_eq!(invalid.host_str(), "unknown");
        let error = super::build_fetch_request(&invalid).expect_err("invalid URL");
        assert!(
            matches!(&error, aimux_provider::AiMuxError::InvalidArgument { message, .. }
                if message.starts_with("invalid request URL: ")),
            "{error:?}"
        );
    }

    #[test]
    fn prepared_request_caches_and_shares_wire_body_bytes_across_builds_and_clones() {
        let req = super::HttpRequest {
            url: "https://api.example.com/v1/chat/completions".into(),
            ..Default::default()
        };
        let payload = serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "x".repeat(16 * 1024)}],
        });
        let prepared = req.prepare(super::HttpMethod::Post, super::HttpBody::Json(payload));
        let size = super::request_body_size(&prepared);
        let fetch_req_1 = super::build_fetch_request(&prepared).unwrap();
        let cloned = prepared.clone();
        let fetch_req_2 = super::build_fetch_request(&cloned).unwrap();

        assert!(std::sync::Arc::ptr_eq(&prepared.body, &cloned.body));
        assert_eq!(size, fetch_req_1.body.len() as u64);
        assert_eq!(
            fetch_req_1.body.as_ptr(),
            fetch_req_2.body.as_ptr(),
            "wire Bytes buffer must be serialized once and shared via O(1) Bytes::clone"
        );
    }
}
