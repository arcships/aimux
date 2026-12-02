//! Materializes a [`PreparedRequest`] into a wire [`FetchRequest`].

use aimux_provider::{AiMuxError, ErrorCause};

use crate::download_guard;
use crate::fetch::{FetchRequest, RequestCredentials};

use super::{HttpBody, HttpMethod, PreparedRequest, PreparedUserAgent};

/// Whether a media type is `multipart/*`, whose boundary parameter is part of
/// the body it describes.
fn is_multipart(media_type: &str) -> bool {
    media_type
        .trim_start()
        .get(..10)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("multipart/"))
}

/// Materialise one prepared request for a [`crate::fetch::Fetch`]: validated
/// URL, final body bytes and an ordered-by-name header map. Headers are
/// *inserted*, so a later entry for the same (case-insensitive) name replaces
/// an earlier one — a request never goes out with duplicate `Authorization`
/// headers.
pub(crate) fn build_fetch_request(request: &PreparedRequest) -> Result<FetchRequest, AiMuxError> {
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
                    || download_guard::is_download_header_allowed(name))
        })?
    } else {
        http::HeaderMap::new()
    };
    for (name, value) in &request.headers {
        crate::headers::insert_header(&mut headers, name, value)?;
    }
    match &request.user_agent {
        PreparedUserAgent::Fixed(user_agent) => {
            headers.insert(
                http::header::USER_AGENT,
                http::HeaderValue::try_from(user_agent.as_str()).map_err(|error| {
                    AiMuxError::InvalidArgument {
                        message: "invalid header value for user-agent".into(),
                        cause: Some(ErrorCause::source(&error)),
                    }
                })?,
            );
        }
        PreparedUserAgent::RequestHeader {
            append_provider_utils: true,
        } => {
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
        PreparedUserAgent::RequestHeader {
            append_provider_utils: false,
        } => {}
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

pub(crate) fn request_body_size(request: &PreparedRequest) -> u64 {
    match &*request.body {
        HttpBody::Json(_) => request
            .wire_body_bytes()
            .map(|bytes| bytes.len() as u64)
            .unwrap_or_default(),
        HttpBody::Bytes(bytes, _) => bytes.len() as u64,
        HttpBody::Empty => 0,
    }
}
