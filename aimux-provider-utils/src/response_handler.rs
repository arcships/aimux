//! Successful and failed response handlers, aligned with AI SDK.

use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use futures::{StreamExt, stream::BoxStream};
use serde::de::DeserializeOwned;

use aimux_provider::{AiMuxError, ApiCallError, ErrorCause};

use crate::extract_response_headers::extract_response_headers;
use crate::fetch::FetchResponse;
use crate::http::HttpBody;
use crate::parse_json_event_stream::{SseError, SseStream};
use crate::read_response_with_size_limit::{
    DEFAULT_MAX_DOWNLOAD_SIZE, DEFAULT_MAX_JSON_RESPONSE_SIZE, read_response_with_size_limit_lazy,
};

tokio::task_local! {
    static CURRENT_BODY_SOURCE: RequestBodySource;
    static PROVIDER_RESPONSE_BODY: bool;
}

/// The active generation operation's response-body retention preference, or
/// `None` for direct provider calls outside a scoped generation operation.
#[doc(hidden)]
#[must_use]
pub fn provider_response_body_preference() -> Option<bool> {
    PROVIDER_RESPONSE_BODY.try_with(|include| *include).ok()
}

/// Runs `future` with [`provider_response_body_preference`] set to `retain_body`.
#[doc(hidden)]
pub async fn scope_response_body_preference<F: Future>(retain_body: bool, future: F) -> F::Output {
    PROVIDER_RESPONSE_BODY.scope(retain_body, future).await
}

fn current_request_body_source() -> Option<RequestBodySource> {
    CURRENT_BODY_SOURCE.try_with(Clone::clone).ok()
}

/// Shared lazy source for a redacted request body used in error context.
#[derive(Debug, Clone)]
pub enum RequestBodySource {
    HttpBody(std::sync::Arc<HttpBody>),
    Redacted(std::sync::Arc<serde_json::Value>),
}

impl RequestBodySource {
    /// Materialize the redacted `serde_json::Value` for an error payload.
    #[must_use]
    pub fn materialize(&self) -> serde_json::Value {
        match self {
            Self::HttpBody(body) => crate::redaction::redact_request_values(body),
            Self::Redacted(value) => (**value).clone(),
        }
    }

    /// Convert into a shared redacted `Arc<serde_json::Value>`, releasing any
    /// underlying unredacted `HttpBody` (and redacting `HttpBody::Json` in
    /// place when uniquely owned so large Base64/image strings are freed
    /// immediately before a response stream is consumed).
    #[must_use]
    pub fn into_redacted_arc(self) -> std::sync::Arc<serde_json::Value> {
        match self {
            Self::HttpBody(arc_body) => {
                let redacted = match std::sync::Arc::try_unwrap(arc_body) {
                    Ok(HttpBody::Json(value)) => crate::redaction::redact_error_context(value),
                    Ok(other) => crate::redaction::redact_request_values(&other),
                    Err(shared) => crate::redaction::redact_request_values(&shared),
                };
                std::sync::Arc::new(redacted)
            }
            Self::Redacted(value) => value,
        }
    }

    /// Convert into [`Self::Redacted`] so streaming response handlers never
    /// retain the raw unredacted [`HttpBody`] across the lifetime of the stream.
    #[must_use]
    pub fn into_stream_source(self) -> Self {
        Self::Redacted(self.into_redacted_arc())
    }
}

/// Input supplied to one response handler.
pub struct ResponseHandlerInput {
    pub url: String,
    pub request_body_values: serde_json::Value,
    pub response: FetchResponse,
    pub abort_signal: Option<aimux_provider::AbortSignal>,
    /// Per-request override of the successful-JSON-body size cap, forwarded
    /// from `HttpRequest::max_json_response_bytes`. Only
    /// [`create_json_response_handler`] consults this; other handlers ignore
    /// it.
    pub max_json_response_bytes: Option<usize>,
}

/// A parsed value plus response metadata.
#[derive(Debug)]
pub struct ResponseHandlerOutput<T> {
    pub value: T,
    pub raw_value: Option<serde_json::Value>,
    pub response_headers: std::collections::HashMap<String, String>,
}

type HandlerFuture<T> =
    Pin<Box<dyn Future<Output = Result<ResponseHandlerOutput<T>, AiMuxError>> + Send>>;
type HandlerFn<T> =
    dyn FnOnce(ResponseHandlerInput, Option<RequestBodySource>) -> HandlerFuture<T> + Send;

/// Provider-specific fields extracted from a failed response body.
pub struct ProviderErrorParts {
    pub message: String,
    pub provider_code: Option<String>,
}

/// One-shot async response handler. Exactly one of the successful/failed
/// handlers passed to an API call is consumed.
pub struct ResponseHandler<T> {
    handler: Box<HandlerFn<T>>,
    /// Whether the handler keeps the response body open as a stream. A
    /// streaming exchange must not be bounded by the per-exchange response
    /// timeout in `call_to_api`.
    streaming: bool,
    lazy_request_body: bool,
}

impl<T> ResponseHandler<T> {
    /// Create a handler from an async closure.
    pub fn new<F, Fut>(handler: F) -> Self
    where
        F: FnOnce(ResponseHandlerInput) -> Fut + Send + 'static,
        Fut: Future<Output = Result<ResponseHandlerOutput<T>, AiMuxError>> + Send + 'static,
    {
        Self {
            handler: Box::new(move |input, _source| Box::pin(handler(input))),
            streaming: false,
            lazy_request_body: false,
        }
    }

    /// Create a handler that receives a lazy [`RequestBodySource`] instead of
    /// eagerly materializing `request_body_values` before the handler runs.
    pub fn new_with_source<F, Fut>(handler: F) -> Self
    where
        F: FnOnce(ResponseHandlerInput, RequestBodySource) -> Fut + Send + 'static,
        Fut: Future<Output = Result<ResponseHandlerOutput<T>, AiMuxError>> + Send + 'static,
    {
        Self {
            handler: Box::new(move |mut input, source| {
                let source = source
                    .or_else(current_request_body_source)
                    .unwrap_or_else(|| {
                        RequestBodySource::Redacted(std::sync::Arc::new(std::mem::take(
                            &mut input.request_body_values,
                        )))
                    });
                Box::pin(handler(input, source))
            }),
            streaming: false,
            lazy_request_body: true,
        }
    }

    /// Mark the handler as streaming: it hands the response body onward as a
    /// stream instead of reading it to completion, so the per-exchange
    /// response timeout must not cover body consumption.
    #[must_use]
    pub fn streaming(mut self) -> Self {
        self.streaming = true;
        self
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.streaming
    }

    pub(crate) fn uses_lazy_request_body(&self) -> bool {
        self.lazy_request_body
    }

    /// Consume the handler and process one response.
    ///
    /// # Errors
    ///
    /// Returns the handler's contextual API, parse, or caller-abort failure.
    pub async fn handle(
        self,
        input: ResponseHandlerInput,
    ) -> Result<ResponseHandlerOutput<T>, AiMuxError> {
        (self.handler)(input, None).await
    }

    /// Consume the handler with an explicit lazy [`RequestBodySource`].
    ///
    /// # Errors
    ///
    /// Returns the handler's contextual API, parse, or caller-abort failure.
    pub async fn handle_with_source(
        self,
        input: ResponseHandlerInput,
        source: Option<RequestBodySource>,
    ) -> Result<ResponseHandlerOutput<T>, AiMuxError> {
        let streaming = self.streaming;
        match source {
            Some(src) => {
                let src = if streaming {
                    src.into_stream_source()
                } else {
                    src
                };
                CURRENT_BODY_SOURCE
                    .scope(src.clone(), (self.handler)(input, Some(src)))
                    .await
            }
            None => (self.handler)(input, None).await,
        }
    }
}

async fn read_json_response_body(
    input: ResponseHandlerInput,
    body_source: &RequestBodySource,
) -> Result<
    (
        u16,
        std::collections::HashMap<String, String>,
        String,
        Bytes,
    ),
    AiMuxError,
> {
    let ResponseHandlerInput {
        url,
        response,
        abort_signal,
        max_json_response_bytes,
        ..
    } = input;
    let status = response.status().as_u16();
    let headers = extract_response_headers(response.headers());
    let max_bytes = max_json_response_bytes.unwrap_or(DEFAULT_MAX_JSON_RESPONSE_SIZE);
    let read_source = body_source.clone();
    let body = read_response_with_size_limit_lazy(
        response,
        &url,
        move || read_source.materialize(),
        max_bytes,
        abort_signal.as_ref(),
    )
    .await?;
    Ok((status, headers, url, body))
}

#[cold]
#[inline(never)]
fn invalid_json_response_error(
    error: &serde_json::Error,
    status: u16,
    headers: std::collections::HashMap<String, String>,
    url: String,
    body: &[u8],
    body_source: &RequestBodySource,
) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(status),
        response_body: Some(String::from_utf8_lossy(body).into_owned()),
        response_headers: Some(headers),
        cause: Some(ErrorCause::source(error)),
        origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
        ..ApiCallError::new(
            format!("Invalid JSON response: {error}"),
            url,
            body_source.materialize(),
        )
    }))
}

/// Parse a successful JSON response using the endpoint's response type.
///
/// The body is size-limited to 64 MiB (or
/// `HttpRequest::max_json_response_bytes`, when the caller overrides it) —
/// deliberately smaller than the binary-download bound, since a JSON success
/// body is deserialized straight into `T` and held alongside the raw bytes.
#[must_use]
pub fn create_json_response_handler<T>() -> ResponseHandler<T>
where
    T: DeserializeOwned + Send + 'static,
{
    create_json_response_handler_with_body(true)
}

/// Parse a successful response into `T`, retaining its full JSON body only
/// when the caller needs it. `T` should capture any raw subtrees it needs.
#[doc(hidden)]
#[must_use]
pub fn create_json_response_handler_with_body<T>(retain_body: bool) -> ResponseHandler<T>
where
    T: DeserializeOwned + Send + 'static,
{
    ResponseHandler::new_with_source(move |input, body_source| async move {
        let (value, body, headers) = read_json_response::<T>(input, body_source).await?;
        // `raw_value` (needed by callers such as `Usage.raw`) is a
        // best-effort second parse: `T`'s successful deserialization already
        // proves `body` is valid JSON, so this cannot fail in a way that
        // changes the outcome. A caller whose `T` is already a
        // `serde_json::Value` uses [`create_json_bytes_response_handler`]
        // instead and skips it.
        let raw_value = retain_body
            .then(|| serde_json::from_slice(&body).ok())
            .flatten();
        Ok(ResponseHandlerOutput {
            value,
            raw_value,
            response_headers: headers,
        })
    })
}

/// Parse a successful JSON response once into `T` and return it with the
/// response body as it arrived, leaving `raw_value` unset.
///
/// For callers that deserialize into a `serde_json::Value` themselves, or
/// that need the body text only to report an in-band error: the body is
/// parsed once instead of twice, and its bytes are shared, not copied.
/// Size limit and errors are those of [`create_json_response_handler`].
#[must_use]
pub fn create_json_bytes_response_handler<T>() -> ResponseHandler<(T, Bytes)>
where
    T: DeserializeOwned + Send + 'static,
{
    ResponseHandler::new_with_source(|input, body_source| async move {
        let (value, body, headers) = read_json_response::<T>(input, body_source).await?;
        Ok(ResponseHandlerOutput {
            value: (value, body),
            raw_value: None,
            response_headers: headers,
        })
    })
}

/// Read a size-limited JSON success body and deserialize it straight into
/// `T` (not through an intermediate `serde_json::Value`), returning the
/// value, the body bytes and the response headers.
async fn read_json_response<T>(
    input: ResponseHandlerInput,
    body_source: RequestBodySource,
) -> Result<(T, Bytes, std::collections::HashMap<String, String>), AiMuxError>
where
    T: DeserializeOwned,
{
    let (status, headers, url, body) = read_json_response_body(input, &body_source).await?;
    let value = serde_json::from_slice::<T>(&body).map_err(|error| {
        invalid_json_response_error(&error, status, headers.clone(), url, &body, &body_source)
    })?;
    Ok((value, body, headers))
}

/// Public error bodies are capped at this size: `ApiCallError` crosses the
/// FFI as a serialized string and is persisted by recordings, so the body
/// must stay bounded.
const ERROR_BODY_PUBLIC_CAP: usize = 64 * 1024;

/// Parse bound for error bodies: enough headroom that an oversize-but-valid
/// provider error JSON still reaches the mapper (a body truncated mid-JSON
/// can never parse), while staying bounded — draining an unbounded error
/// body is a DoS vector.
const ERROR_BODY_PARSE_CAP: usize = 1024 * 1024;

/// Decode an error body for the public `response_body`, enforcing
/// [`ERROR_BODY_PUBLIC_CAP`] *after* lossy UTF-8 decoding: U+FFFD expands an
/// invalid byte to 3 bytes, so capping raw bytes alone can still produce a
/// ~192 KiB string.
fn error_body_string(body: &[u8], read_truncated: bool) -> String {
    let mut value = String::from_utf8_lossy(body).into_owned();
    let mut truncated = read_truncated;
    if value.len() > ERROR_BODY_PUBLIC_CAP {
        let mut end = ERROR_BODY_PUBLIC_CAP;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
        truncated = true;
    }
    if truncated {
        // A cut can land inside a replacement run; drop partial noise before
        // the marker.
        while value.ends_with('\u{FFFD}') {
            value.pop();
        }
        value.push_str("…(truncated)");
    }
    value
}

/// A successful JSON response failed provider-specific validation.
///
/// Callers may hold the original request after the transport has returned.
/// Apply the same URL sanitization and structured-context bounds as transport
/// errors; keep bounded raw response evidence and the observed HTTP status.
/// `error` is the validation failure: its text is the message and the error
/// itself the `cause`.
#[must_use]
pub fn invalid_response_api_call(
    error: &(dyn std::error::Error + 'static),
    status_code: u16,
    url: &str,
    request_body_values: serde_json::Value,
    response_body: serde_json::Value,
    response_headers: std::collections::HashMap<String, String>,
) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(status_code),
        response_body: Some(error_body_string(
            response_body.to_string().as_bytes(),
            false,
        )),
        response_headers: Some(response_headers),
        data: Some(crate::redaction::redact_error_context(response_body)),
        cause: Some(ErrorCause::source(error)),
        origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
        ..ApiCallError::new(
            error.to_string(),
            crate::http::sanitized_request_url(url),
            crate::redaction::redact_error_context(request_body_values),
        )
    }))
}

fn create_json_error_response_handler_dyn(
    error_to_message_and_code: Box<dyn Fn(&serde_json::Value) -> ProviderErrorParts + Send>,
) -> ResponseHandler<AiMuxError> {
    ResponseHandler::new_with_source(move |input, body_source| async move {
        let status = input.response.status().as_u16();
        let status_text = input
            .response
            .status()
            .canonical_reason()
            .unwrap_or_default()
            .to_string();
        let headers = extract_response_headers(input.response.headers());
        // Best-effort, truncating read: an oversize or dying error body must
        // not replace the provider's actual error message.
        let (body, truncated) = crate::read_response_with_size_limit::read_error_body_truncated(
            input.response,
            ERROR_BODY_PARSE_CAP,
            input.abort_signal.as_ref(),
        )
        .await?;
        let response_body = error_body_string(&body, truncated);
        let parsed_data = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let parts = parsed_data
            .as_ref()
            .map(&*error_to_message_and_code)
            .unwrap_or_else(|| ProviderErrorParts {
                message: status_text.clone(),
                provider_code: None,
            });
        let message = if parts.message.trim().is_empty() {
            status_text
        } else {
            parts.message
        };
        let error = AiMuxError::ApiCall(Box::new(ApiCallError {
            status_code: Some(status),
            provider_code: parts.provider_code,
            response_body: Some(response_body),
            response_headers: Some(headers.clone()),
            data: parsed_data.map(crate::redaction::redact_error_context),
            is_retryable: aimux_provider::error::is_retryable_status(status),
            origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
            ..ApiCallError::new(message, input.url, body_source.materialize())
        }));
        Ok(ResponseHandlerOutput {
            value: error,
            raw_value: None,
            response_headers: headers,
        })
    })
}

/// Parse an error JSON and map its data to a provider message and code.
#[must_use]
pub fn create_json_error_response_handler<F>(
    error_to_message_and_code: F,
) -> ResponseHandler<AiMuxError>
where
    F: Fn(&serde_json::Value) -> ProviderErrorParts + Send + 'static,
{
    create_json_error_response_handler_dyn(Box::new(error_to_message_and_code))
}

/// Read a successful response as bytes.
#[must_use]
pub fn create_binary_response_handler() -> ResponseHandler<Bytes> {
    ResponseHandler::new_with_source(|input, body_source| async move {
        let ResponseHandlerInput {
            url,
            response,
            abort_signal,
            ..
        } = input;
        let headers = extract_response_headers(response.headers());
        let value = read_response_with_size_limit_lazy(
            response,
            &url,
            move || body_source.materialize(),
            DEFAULT_MAX_DOWNLOAD_SIZE,
            abort_signal.as_ref(),
        )
        .await?;
        Ok(ResponseHandlerOutput {
            value,
            raw_value: None,
            response_headers: headers,
        })
    })
}

#[cold]
#[inline(never)]
fn event_json_parse_error(data: &str, error: serde_json::Error) -> AiMuxError {
    match AiMuxError::from(error) {
        AiMuxError::JsonParse { message, cause } => AiMuxError::JsonParse {
            message: format!("JSON parsing failed: Text: {data}.\nError message: {message}"),
            cause,
        },
        other => other,
    }
}

/// One SSE `data:` field, as the AI SDK's `parseJsonEventStream` reads it
/// (`safeParseJSON`): text that is not JSON is a JSON parse error naming the
/// text, in the AI SDK's `JSONParseError` message
/// (`@ai-sdk/provider` `src/errors/json-parse-error.ts:16-19`).
#[doc(hidden)]
pub fn parse_sse_json<'a, T: serde::Deserialize<'a>>(data: &'a str) -> Result<T, AiMuxError> {
    serde_json::from_str(data).map_err(|error| event_json_parse_error(data, error))
}

/// One frame from a framed SSE response stream, preserving stream-ending
/// provenance (`[DONE]` vs truncated trailing `data:` frame vs clean EOF).
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseFrame<T> {
    /// A parsed SSE `data:` payload.
    Data(T),
    /// An explicit `data: [DONE]` sentinel frame.
    Done,
    /// EOF reached while a non-empty `data:` frame remained buffered without
    /// a terminating blank line.
    TruncatedFrame,
}

fn raw_framed_event_source_stream(
    input: ResponseHandlerInput,
    body_source: RequestBodySource,
) -> (
    std::collections::HashMap<String, String>,
    impl futures::Stream<Item = Result<SseFrame<String>, AiMuxError>> + Send + 'static,
) {
    let headers = extract_response_headers(input.response.headers());
    let output_headers = headers.clone();
    let url = input.url;
    let signal = input.abort_signal;
    let redacted_body = body_source.into_redacted_arc();
    let body_url = url.clone();
    let body_request_values = redacted_body.clone();
    let body = input.response.bytes_stream().map(move |result| {
        result.map_err(|error| {
            AiMuxError::ApiCall(Box::new(ApiCallError {
                response_headers: Some(headers.clone()),
                is_retryable: true,
                cause: Some(ErrorCause::source(&error)),
                origin: aimux_provider::ApiCallErrorOrigin::Transport,
                ..ApiCallError::new(
                    error.to_string(),
                    body_url.clone(),
                    (*body_request_values).clone(),
                )
            }))
        })
    });

    let stream_headers = output_headers.clone();
    let stream_url = url;
    let stream_request_values = redacted_body;
    let stream = async_stream::stream! {
        let (events, pending_data) = SseStream::new_with_truncation_flag(body);
        futures::pin_mut!(events);
        let mut terminated = false;
        loop {
            let item = match signal.as_ref() {
                Some(signal) => tokio::select! {
                    biased;
                    () = signal.cancelled() => {
                        yield Err(AiMuxError::from_abort_signal(signal));
                        terminated = true;
                        break;
                    }
                    item = events.next() => item,
                },
                None => events.next().await,
            };
            let Some(item) = item else {
                break;
            };
            match item {
                // `data: [DONE]` is OpenAI's terminal frame ("the stream
                // terminated by a `data: [DONE]` message", openai-openapi
                // `CreateChatCompletionRequest.stream`). End here rather
                // than wait for the body to close: a server that keeps
                // the connection open after it would otherwise hold the
                // caller's last `next()` forever. The AI SDK skips the
                // frame and waits for EOF (`parse-json-event-stream.ts`).
                Ok(event) if event.data == "[DONE]" => {
                    yield Ok(SseFrame::Done);
                    terminated = true;
                    break;
                }
                Ok(event) => yield Ok(SseFrame::Data(event.data)),
                Err(SseError::Stream(error)) => {
                    // Preserve response transport failures as ApiCallError
                    // items, eligible for retry before output is emitted.
                    yield Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                        response_headers: Some(stream_headers.clone()),
                        is_retryable: true,
                        cause: Some(ErrorCause::source(error.as_ref())),
                        origin: aimux_provider::ApiCallErrorOrigin::Transport,
                        ..ApiCallError::new(
                            error.to_string(),
                            stream_url.clone(),
                            (*stream_request_values).clone(),
                        )
                    })));
                    terminated = true;
                    break;
                }
                Err(error) => {
                    // The SSE decoder ends after this error. Reporting a
                    // recoverable JsonParse would let providers treat that
                    // EOF as success and flush incomplete output/tool calls.
                    yield Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                        response_headers: Some(stream_headers.clone()),
                        is_retryable: false,
                        cause: Some(ErrorCause::source(&error)),
                        origin: aimux_provider::ApiCallErrorOrigin::StreamEvent,
                        ..ApiCallError::new(
                            error.to_string(),
                            stream_url.clone(),
                            (*stream_request_values).clone(),
                        )
                    })));
                    terminated = true;
                    break;
                }
            }
        }
        if !terminated && pending_data.load(std::sync::atomic::Ordering::Acquire) {
            yield Ok(SseFrame::TruncatedFrame);
        }
    };
    (output_headers, stream)
}

fn raw_event_source_stream(
    input: ResponseHandlerInput,
    body_source: RequestBodySource,
) -> (
    std::collections::HashMap<String, String>,
    impl futures::Stream<Item = Result<String, AiMuxError>> + Send + 'static,
) {
    let (output_headers, framed) = raw_framed_event_source_stream(input, body_source);
    let stream = framed.filter_map(|item| async move {
        match item {
            Ok(SseFrame::Data(data)) => Some(Ok(data)),
            Ok(SseFrame::Done | SseFrame::TruncatedFrame) => None,
            Err(error) => Some(Err(error)),
        }
    });
    (output_headers, stream)
}

/// Stream framed SSE payloads so consumers can distinguish `data: [DONE]`
/// from a truncated trailing frame or bare EOF while borrowing from each raw
/// `data:` string during deserialization.
#[doc(hidden)]
#[must_use]
pub fn create_raw_framed_event_source_response_handler()
-> ResponseHandler<BoxStream<'static, Result<SseFrame<String>, AiMuxError>>> {
    ResponseHandler::new_with_source(|input, body_source| async move {
        let (response_headers, stream) = raw_framed_event_source_stream(input, body_source);
        Ok(ResponseHandlerOutput {
            value: Box::pin(stream) as BoxStream<'static, Result<SseFrame<String>, AiMuxError>>,
            raw_value: None,
            response_headers,
        })
    })
    .streaming()
}

/// Stream framed SSE payloads deserialized as `T`, preserving `data: [DONE]`
/// and truncated trailing frame provenance.
#[doc(hidden)]
#[must_use]
pub fn create_framed_event_source_response_handler<T>()
-> ResponseHandler<BoxStream<'static, Result<SseFrame<T>, AiMuxError>>>
where
    T: DeserializeOwned + Send + 'static,
{
    ResponseHandler::new_with_source(|input, body_source| async move {
        let (output_headers, stream) = raw_framed_event_source_stream(input, body_source);
        let value: BoxStream<'static, Result<SseFrame<T>, AiMuxError>> =
            Box::pin(stream.map(|item| match item {
                Ok(SseFrame::Data(data)) => parse_sse_json::<T>(&data).map(SseFrame::Data),
                Ok(SseFrame::Done) => Ok(SseFrame::Done),
                Ok(SseFrame::TruncatedFrame) => Ok(SseFrame::TruncatedFrame),
                Err(error) => Err(error),
            }));
        Ok(ResponseHandlerOutput {
            value,
            raw_value: None,
            response_headers: output_headers,
        })
    })
    .streaming()
}

/// Stream the owned SSE data strings so the consuming transformer can borrow
/// from each frame while deserializing it.
#[doc(hidden)]
#[must_use]
pub fn create_raw_event_source_response_handler()
-> ResponseHandler<BoxStream<'static, Result<String, AiMuxError>>> {
    ResponseHandler::new_with_source(|input, body_source| async move {
        let (response_headers, stream) = raw_event_source_stream(input, body_source);
        Ok(ResponseHandlerOutput {
            value: Box::pin(stream) as BoxStream<'static, Result<String, AiMuxError>>,
            raw_value: None,
            response_headers,
        })
    })
    .streaming()
}

/// Parse an SSE response and deserialize each `data:` field as `T`.
///
/// A `data: [DONE]` event ends the stream; nothing after it is read.
/// Invalid JSON in a complete event remains a recoverable frame error. SSE
/// decoding failures terminate the byte stream and are non-retryable API errors.
#[must_use]
pub fn create_event_source_response_handler<T>()
-> ResponseHandler<BoxStream<'static, Result<T, AiMuxError>>>
where
    T: DeserializeOwned + Send + 'static,
{
    ResponseHandler::new_with_source(|input, body_source| async move {
        let (output_headers, stream) = raw_event_source_stream(input, body_source);
        let value: BoxStream<'static, Result<T, AiMuxError>> =
            Box::pin(stream.map(|item| item.and_then(|data| parse_sse_json::<T>(&data))));
        Ok(ResponseHandlerOutput {
            value,
            raw_value: None,
            response_headers: output_headers,
        })
    })
    .streaming()
}

/// Build an error using only status, headers and body.
#[must_use]
pub fn create_status_code_error_response_handler() -> ResponseHandler<AiMuxError> {
    ResponseHandler::new_with_source(|input, body_source| async move {
        let status = input.response.status().as_u16();
        let message = input
            .response
            .status()
            .canonical_reason()
            .unwrap_or_default()
            .to_string();
        let headers = extract_response_headers(input.response.headers());
        // Same best-effort contract as the JSON error handler: an oversize
        // or dying body must not replace the provider's actual error text
        // with a size-limit failure.
        let (body, truncated) = crate::read_response_with_size_limit::read_error_body_truncated(
            input.response,
            ERROR_BODY_PUBLIC_CAP,
            input.abort_signal.as_ref(),
        )
        .await?;
        let error = AiMuxError::ApiCall(Box::new(ApiCallError {
            status_code: Some(status),
            response_body: Some(error_body_string(&body, truncated)),
            response_headers: Some(headers.clone()),
            is_retryable: aimux_provider::error::is_retryable_status(status),
            origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
            ..ApiCallError::new(message, input.url, body_source.materialize())
        }));
        Ok(ResponseHandlerOutput {
            value: error,
            raw_value: None,
            response_headers: headers,
        })
    })
}
