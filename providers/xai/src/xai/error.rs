//! The xAI error and response handlers (`xai-error.ts`): the failed-response
//! handler, stream error events, and the JSON error bodies xAI sends with a
//! successful status.

use aimux_provider::error::AiMuxError;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(crate) fn xai_failed_response_handler() -> aimux_provider_utils::ResponseHandler<AiMuxError> {
    aimux_provider_utils::create_json_error_response_handler(|data| {
        if let (Some(code), Some(message)) = (
            data.get("code").and_then(Value::as_str),
            data.get("error").and_then(Value::as_str),
        ) {
            return aimux_provider_utils::ProviderErrorParts {
                message: format!("{code}: {message}"),
                provider_code: Some(code.to_owned()),
            };
        }
        let error = data.get("error").unwrap_or(data);
        aimux_provider_utils::ProviderErrorParts {
            message: error
                .as_str()
                .or_else(|| error.get("message").and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned(),
            provider_code: error
                .get("code")
                .or_else(|| error.get("type"))
                .and_then(|value| match value {
                    Value::String(value) => Some(value.clone()),
                    Value::Number(value) => Some(value.to_string()),
                    _ => None,
                }),
        }
    })
}

pub(crate) fn xai_stream_error(
    event: &Value,
    url: &str,
    request_body_values: Value,
    response_headers: std::collections::HashMap<String, String>,
) -> AiMuxError {
    let error = event
        .get("error")
        .or_else(|| {
            event
                .get("response")
                .and_then(|response| response.get("error"))
        })
        .unwrap_or(event);
    let message = error
        .as_str()
        .or_else(|| error.get("message").and_then(Value::as_str))
        .or_else(|| event.get("message").and_then(Value::as_str))
        .unwrap_or("xAI stream failed");
    let status_code = event
        .get("status")
        .or_else(|| event.get("code"))
        .or_else(|| error.get("status"))
        .or_else(|| error.get("code"))
        .and_then(|value| match value {
            Value::String(value)
                if value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                value.parse::<u16>().ok()
            }
            Value::Number(value) => value.as_u64().and_then(|status| u16::try_from(status).ok()),
            _ => None,
        })
        .filter(|status| (400..=599).contains(status));
    let provider_code = event
        .get("code")
        .or_else(|| error.get("code"))
        .or_else(|| error.get("type"))
        .and_then(|value| match value {
            Value::String(value) => Some(value.clone()),
            Value::Number(value) => Some(value.to_string()),
            _ => None,
        });
    let status_code = status_code.or(match provider_code.as_deref() {
        Some("rate_limit_exceeded" | "rate_limit_error" | "insufficient_quota") => Some(429),
        Some("api_error" | "internal_server_error" | "server_error") => Some(500),
        Some("overloaded_error" | "service_unavailable") => Some(503),
        Some("timeout" | "timeout_error") => Some(504),
        Some("authentication_error" | "invalid_api_key") => Some(401),
        Some("permission_error") => Some(403),
        Some("not_found_error" | "model_not_found") => Some(404),
        Some("bad_request" | "context_length_exceeded" | "invalid_request_error") => Some(400),
        _ => None,
    });
    let is_retryable = (provider_code.as_deref() == Some("insufficient_quota")).then_some(false);
    aimux_provider_utils::create_provider_stream_error(
        aimux_provider_utils::ProviderStreamError {
            message: message.to_owned(),
            provider_code,
            status_code,
            is_retryable,
            data: event.clone(),
        },
        event,
        url,
        request_body_values,
        response_headers,
    )
}

pub(crate) fn xai_successful_response_handler<T>() -> aimux_provider_utils::ResponseHandler<T>
where
    T: DeserializeOwned + Send + 'static,
{
    aimux_provider_utils::ResponseHandler::new_with_source(|input, body_source| async move {
        let status = input.response.status().as_u16();
        let url = input.url.clone();
        let output = aimux_provider_utils::create_json_response_handler::<Value>()
            .handle_with_source(input, Some(body_source.clone()))
            .await?;
        let headers = output.response_headers.clone();
        let raw = output.value;
        if let Some(error) = raw.get("error").filter(|value| !value.is_null()) {
            let message = error
                .as_str()
                .or_else(|| error.get("message").and_then(Value::as_str))
                .unwrap_or("xAI request failed");
            let provider_code = raw
                .get("code")
                .or_else(|| error.get("code"))
                .or_else(|| error.get("type"))
                .and_then(|value| match value {
                    Value::String(value) => Some(value.clone()),
                    Value::Number(value) => Some(value.to_string()),
                    _ => None,
                });
            return Err(AiMuxError::ApiCall(Box::new(
                aimux_provider::ApiCallError {
                    status_code: Some(status),
                    provider_code,
                    response_body: Some(raw.to_string()),
                    response_headers: Some(headers),
                    origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
                    ..aimux_provider::ApiCallError::new(message, url, body_source.materialize())
                },
            )));
        }
        // Borrow `raw` instead of `from_value(raw.clone())`: the whole body is
        // already a `Value` here and is handed back as `raw_value`, so the
        // clone was a second full tree resident at peak.
        let value = serde::Deserialize::deserialize(&raw).map_err(|error: serde_json::Error| {
            AiMuxError::ApiCall(Box::new(aimux_provider::ApiCallError {
                status_code: Some(status),
                response_body: Some(raw.to_string()),
                response_headers: Some(headers.clone()),
                cause: Some(aimux_provider::ErrorCause::source(&error)),
                origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
                ..aimux_provider::ApiCallError::new(
                    format!("Invalid JSON response: {error}"),
                    url,
                    body_source.materialize(),
                )
            }))
        })?;
        Ok(aimux_provider_utils::ResponseHandlerOutput {
            value,
            raw_value: Some(raw),
            response_headers: output.response_headers,
        })
    })
}

/// `response.completed` repeats every output item, including base64 image
/// generation results, so it can be much larger than the default maximum event
/// size. The limit is about the maximum length of a string in V8.
pub(crate) const MAX_RESPONSES_EVENT_SIZE: usize = 512 * 1024 * 1024;

/// The SSE `data` frames of `input`, decoded with `max_event_size` as the limit
/// of one event.
fn event_frames_with_max_event_size(
    input: aimux_provider_utils::ResponseHandlerInput,
    body_source: aimux_provider_utils::RequestBodySource,
    max_event_size: usize,
) -> (
    std::collections::HashMap<String, String>,
    impl futures::Stream<Item = Result<String, AiMuxError>> + Send + 'static,
) {
    use futures::StreamExt as _;

    let output_headers = aimux_provider_utils::extract_response_headers::extract_response_headers(
        input.response.headers(),
    );
    let stream_headers = output_headers.clone();
    let url = input.url;
    let signal = input.abort_signal;
    let redacted_body = body_source.into_redacted_arc();
    let sse = aimux_provider_utils::SseStream::with_max_event_size(
        input.response.bytes_stream(),
        max_event_size,
    );
    let stream = async_stream::stream! {
        futures::pin_mut!(sse);
        loop {
            let item = match signal.as_ref() {
                Some(signal) => tokio::select! {
                    biased;
                    () = signal.cancelled() => {
                        yield Err(AiMuxError::from_abort_signal(signal));
                        break;
                    }
                    item = sse.next() => item,
                },
                None => sse.next().await,
            };
            let Some(item) = item else {
                break;
            };
            match item {
                Ok(event) if event.data == "[DONE]" => break,
                Ok(event) => yield Ok(event.data),
                Err(aimux_provider_utils::SseError::Stream(error)) => {
                    yield Err(AiMuxError::ApiCall(Box::new(aimux_provider::ApiCallError {
                        response_headers: Some(stream_headers.clone()),
                        is_retryable: true,
                        cause: Some(aimux_provider::ErrorCause::source(error.as_ref())),
                        origin: aimux_provider::ApiCallErrorOrigin::Transport,
                        ..aimux_provider::ApiCallError::new(
                            error.to_string(),
                            url.clone(),
                            (*redacted_body).clone(),
                        )
                    })));
                    break;
                }
                Err(error) => {
                    yield Err(AiMuxError::ApiCall(Box::new(aimux_provider::ApiCallError {
                        response_headers: Some(stream_headers.clone()),
                        is_retryable: false,
                        cause: Some(aimux_provider::ErrorCause::source(&error)),
                        origin: aimux_provider::ApiCallErrorOrigin::StreamEvent,
                        ..aimux_provider::ApiCallError::new(
                            error.to_string(),
                            url.clone(),
                            (*redacted_body).clone(),
                        )
                    })));
                    break;
                }
            }
        }
    };
    (output_headers, stream)
}

/// xAI occasionally returns a JSON error document with a successful status
/// where an SSE response was requested. Classify that response before handing
/// the body to the typed event-source decoder, which reads events of up to
/// [`MAX_RESPONSES_EVENT_SIZE`] bytes.
pub(crate) fn xai_event_source_response_handler<T>()
-> aimux_provider_utils::ResponseHandler<futures::stream::BoxStream<'static, Result<T, AiMuxError>>>
where
    T: DeserializeOwned + Send + 'static,
{
    aimux_provider_utils::ResponseHandler::new_with_source(|input, body_source| async move {
        let is_json = input
            .response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("application/json"));
        if !is_json {
            use futures::StreamExt as _;

            let (output_headers, stream) =
                event_frames_with_max_event_size(input, body_source, MAX_RESPONSES_EVENT_SIZE);
            let value: futures::stream::BoxStream<'static, Result<T, AiMuxError>> =
                Box::pin(stream.map(|item| {
                    item.and_then(|data| aimux_provider_utils::parse_sse_json::<T>(&data))
                }));
            return Ok(aimux_provider_utils::ResponseHandlerOutput {
                value,
                raw_value: None,
                response_headers: output_headers,
            });
        }

        let status = input.response.status().as_u16();
        let url = input.url.clone();
        let output = aimux_provider_utils::create_json_response_handler::<Value>()
            .handle_with_source(input, Some(body_source.clone()))
            .await?;
        let headers = output.response_headers;
        let raw = output.value;
        let error = raw.get("error").filter(|value| !value.is_null());
        let message = error
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("message").and_then(Value::as_str))
            })
            .unwrap_or("Expected an event stream but received JSON");
        let provider_code = raw
            .get("code")
            .or_else(|| error.and_then(|value| value.get("code")))
            .or_else(|| error.and_then(|value| value.get("type")))
            .and_then(|value| match value {
                Value::String(value) => Some(value.clone()),
                Value::Number(value) => Some(value.to_string()),
                _ => None,
            });
        Err(AiMuxError::ApiCall(Box::new(
            aimux_provider::ApiCallError {
                status_code: Some(status),
                provider_code,
                response_body: Some(raw.to_string()),
                response_headers: Some(headers),
                origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
                ..aimux_provider::ApiCallError::new(message, url, body_source.materialize())
            },
        )))
    })
    .streaming()
}

#[cfg(test)]
mod tests {
    use super::*;

    use bytes::Bytes;
    use futures::StreamExt as _;

    fn input(body: &str) -> aimux_provider_utils::ResponseHandlerInput {
        let response = aimux_provider_utils::FetchResponse::from_bytes(
            reqwest::StatusCode::OK,
            reqwest::header::HeaderMap::new(),
            reqwest::Url::parse("https://api.x.ai/v1/responses").unwrap(),
            Bytes::from(body.to_owned()),
        );
        aimux_provider_utils::ResponseHandlerInput {
            url: "https://api.x.ai/v1/responses".to_owned(),
            request_body_values: serde_json::json!({}),
            response,
            abort_signal: None,
            max_json_response_bytes: None,
        }
    }

    fn frames(
        body: &str,
        max_event_size: usize,
    ) -> impl futures::Stream<Item = Result<String, AiMuxError>> + Send + 'static {
        let (_, stream) = event_frames_with_max_event_size(
            input(body),
            aimux_provider_utils::RequestBodySource::Redacted(std::sync::Arc::new(
                serde_json::json!({}),
            )),
            max_event_size,
        );
        stream
    }

    /// The Responses endpoint reads events up to 512 MiB, because
    /// `response.completed` repeats every output item.
    #[tokio::test]
    async fn the_responses_handler_accepts_events_above_the_default_limit() {
        let event = format!(
            "data: {{\"value\":\"{}\"}}\n\n",
            "x".repeat(65 * 1024 * 1024)
        );
        let mut stream = Box::pin(frames(&event, MAX_RESPONSES_EVENT_SIZE));
        let frame = stream.next().await.expect("one frame").expect("a frame");
        assert!(frame.contains(&"x".repeat(1024)));
    }

    /// An event above the limit fails the stream with the size error.
    #[tokio::test]
    async fn an_event_above_the_limit_fails_the_stream() {
        let mut stream = Box::pin(frames("data: {\"value\":\"xx\"}\n\n", 8));
        let error = stream
            .next()
            .await
            .expect("one error")
            .expect_err("the event is too large");
        let AiMuxError::ApiCall(error) = error else {
            panic!("expected an ApiCall error");
        };
        assert!(!error.is_retryable);
        assert!(error.message.contains("exceeded the maximum size"));
    }
}
