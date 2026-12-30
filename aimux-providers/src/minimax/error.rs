//! HTTP and `base_resp` errors shared by MiniMax image and video requests.

use aimux_provider::error::{AiMuxError, ApiCallError, ApiCallErrorOrigin};
use aimux_provider_utils::provider_support::shared::json_error_code;
use serde_json::{Value, json};

/// The failed-response handler: `{"type":"error","error":{"type","message",
/// "http_code"}}`, or the older `{"base_resp":{"status_code","status_msg"}}`.
pub(super) fn minimax_failed_response_handler() -> aimux_provider_utils::ResponseHandler<AiMuxError>
{
    aimux_provider_utils::create_json_error_response_handler(|data| {
        let error = data.get("error");
        let base = data.get("base_resp");
        aimux_provider_utils::ProviderErrorParts {
            message: error
                .and_then(|e| e.get("message"))
                .or_else(|| base.and_then(|b| b.get("status_msg")))
                .and_then(Value::as_str)
                .unwrap_or("MiniMax request failed")
                .to_string(),
            provider_code: error
                .and_then(|e| e.get("type"))
                .or_else(|| base.and_then(|b| b.get("status_code")))
                .and_then(json_error_code),
        }
    })
}

/// A failure MiniMax reports in a 2xx `base_resp`: retryable only for its
/// rate-limit code `1002`, and then only when `retry_rate_limit` is set.
pub(super) fn base_resp_error(
    code: i64,
    message: String,
    url: String,
    response_body: Option<String>,
    retry_rate_limit: bool,
) -> AiMuxError {
    AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(200),
        provider_code: Some(code.to_string()),
        response_body,
        is_retryable: retry_rate_limit && code == 1002,
        origin: ApiCallErrorOrigin::HttpResponse,
        ..ApiCallError::new(message, url, json!({}))
    }))
}
