//! Schema 3 input, decision-result, and error provenance classification
//! (RFC-0048 §3).

use std::collections::HashMap;

use aimux_core::decide::{DecideOptions, DecideResult};
use aimux_core::operation::OperationSettings;
use aimux_provider::error::{AiMuxError, ApiCallError};
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{json_would_redact, sanitize_url_str};

use crate::recording::observer::VerifiedExchange;
use crate::recording::schema::{
    CapturePolicy, Captured, ErrorDetail, ForbiddenReason, InputRecord,
};

/// Maps `AiMuxError` to its canonical AI SDK wire error name.
#[must_use]
pub(crate) fn ai_mux_error_name(error: &AiMuxError) -> &'static str {
    match error {
        AiMuxError::ApiCall(_) => "AI_APICallError",
        AiMuxError::Retry(_) => "AI_RetryError",
        AiMuxError::JsonParse { .. } => "AI_JSONParseError",
        AiMuxError::NoOutputGenerated { .. } => "AI_NoOutputGeneratedError",
        AiMuxError::InvalidResponseData { .. } => "AI_InvalidResponseDataError",
        AiMuxError::TypeValidation { .. } => "AI_TypeValidationError",
        AiMuxError::ToolCallNotFoundForApproval { .. } => "AI_ToolCallNotFoundForApprovalError",
        AiMuxError::NoSuchTool { .. } => "AI_NoSuchToolError",
        AiMuxError::InvalidToolInput { .. } => "AI_InvalidToolInputError",
        AiMuxError::ToolCallRepair { .. } => "AI_ToolCallRepairError",
        AiMuxError::InvalidArgument { .. } => "AI_InvalidArgumentError",
        AiMuxError::InvalidPrompt { .. } => "AI_InvalidPromptError",
        AiMuxError::LoadApiKey { .. } => "AI_LoadAPIKeyError",
        AiMuxError::LoadSetting { .. } => "AI_LoadSettingError",
        AiMuxError::TokenExpired(_) => "AI_TokenExpiredError",
        AiMuxError::UnsupportedFunctionality(_) => "AI_UnsupportedFunctionalityError",
        AiMuxError::NoSuchModel { .. } => "AI_NoSuchModelError",
        AiMuxError::NoSuchProvider { .. } => "AI_NoSuchProviderError",
        AiMuxError::MissingToolResults { .. } => "AI_MissingToolResultsError",
        AiMuxError::ToolChoiceViolation(_) => "AI_ToolChoiceViolationError",
        AiMuxError::Timeout(_) => "TimeoutError",
        AiMuxError::Aborted(_) => "AbortError",
        AiMuxError::Other { .. } => "AI_Error",
    }
}

/// Classifies language-model input under `capture_policy` without storing a redacted copy.
#[must_use]
pub(crate) fn classify_call_input(
    options: &CallOptions,
    settings: &OperationSettings,
    capture_policy: CapturePolicy,
) -> Captured<InputRecord> {
    if capture_policy == CapturePolicy::Metadata {
        return Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy,
        };
    }
    let Ok(mut value) = serde_json::to_value(options) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::Unparsed,
        };
    };
    if let (serde_json::Value::Object(map), Ok(serde_json::Value::Object(settings_map))) =
        (&mut value, serde_json::to_value(settings))
    {
        map.extend(settings_map);
    }
    let prompt_sensitive = serde_json::to_value(&options.prompt)
        .map(|v| json_would_redact(&v))
        .unwrap_or(true);
    if prompt_sensitive || json_would_redact(&value) {
        return Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField,
        };
    }
    Captured::Captured {
        value: InputRecord {
            prompt: options.prompt.clone(),
            options: value,
        },
    }
}

/// Classifies decision input under `capture_policy` without storing a redacted copy.
#[must_use]
pub(crate) fn classify_decision_input(
    options: &DecideOptions,
    capture_policy: CapturePolicy,
) -> Captured<InputRecord> {
    if capture_policy == CapturePolicy::Metadata {
        return Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy,
        };
    }
    let Ok(value) = serde_json::to_value(options) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::Unparsed,
        };
    };
    if json_would_redact(&value) {
        return Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField,
        };
    }
    Captured::Captured {
        value: InputRecord {
            prompt: Vec::new(),
            options: value,
        },
    }
}

/// Classifies a successful decision result under `capture_policy`.
#[must_use]
pub(crate) fn classify_decision_result(
    result: &DecideResult,
    capture_policy: CapturePolicy,
) -> Captured<serde_json::Value> {
    if capture_policy == CapturePolicy::Metadata {
        return Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy,
        };
    }
    let Ok(value) = serde_json::to_value(result) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::Unparsed,
        };
    };
    if json_would_redact(&value) {
        return Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField,
        };
    }
    Captured::Captured { value }
}

/// Verifies `error` against already-captured exchange provenance before persistence.
#[must_use]
pub(crate) fn classify_error_detail(
    error: &AiMuxError,
    capture_policy: CapturePolicy,
    exchanges: &[VerifiedExchange],
) -> Captured<ErrorDetail> {
    if capture_policy == CapturePolicy::Metadata {
        return Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy,
        };
    }
    let Some(sanitized) = verify_registered_error(error, exchanges) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::UnverifiedText,
        };
    };
    let Ok(value) = serde_json::to_value(&sanitized) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::UnverifiedText,
        };
    };
    if json_would_redact(&value) {
        return Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField,
        };
    }
    let message = match &sanitized {
        AiMuxError::ApiCall(api) => api.message.clone(),
        other => other.to_string(),
    };
    Captured::Captured {
        value: ErrorDetail { message, value },
    }
}

fn verify_registered_error(
    error: &AiMuxError,
    exchanges: &[VerifiedExchange],
) -> Option<AiMuxError> {
    match error {
        AiMuxError::ApiCall(api) => {
            verify_api_call_error(api, exchanges).map(|e| AiMuxError::ApiCall(Box::new(e)))
        }
        AiMuxError::Retry(retry) if !retry.errors.is_empty() => {
            let mut verified = Vec::with_capacity(retry.errors.len());
            for child in &retry.errors {
                verified.push(verify_registered_error(child, exchanges)?);
            }
            Some(AiMuxError::Retry(aimux_provider::error::RetryError {
                reason: retry.reason,
                errors: verified,
            }))
        }
        _ => None,
    }
}

fn verify_api_call_error(
    api: &ApiCallError,
    exchanges: &[VerifiedExchange],
) -> Option<ApiCallError> {
    let status_code = api.status_code?;
    if api.cause.is_some() || json_would_redact(&api.request_body_values) {
        return None;
    }
    let matching = exchanges.iter().rev().find(|ex| {
        ex.status == Some(status_code)
            && (ex.sanitized_url == api.url || sanitize_url_str(&ex.sanitized_url) == api.url)
            && ex.response_text.is_some()
            && (ex.request_body_captured
                || api.request_body_values.is_null()
                || api.request_body_values == serde_json::json!({}))
    })?;
    let resp_text = matching.response_text.as_deref()?;
    if let Some(body) = &api.response_body
        && !resp_text.contains(body.as_str())
    {
        return None;
    }
    if !api.message.is_empty() && !resp_text.contains(api.message.as_str()) {
        return None;
    }
    if let Some(data) = &api.data
        && json_would_redact(data)
    {
        return None;
    }
    let mut sanitized = api.clone();
    sanitized.url = matching.sanitized_url.clone();
    if sanitized.response_headers.is_some() {
        let filtered: HashMap<String, String> = matching
            .response_headers
            .iter()
            .filter_map(|h| {
                h.value
                    .as_ref()
                    .map(|v| (h.name.to_ascii_lowercase(), v.clone()))
            })
            .collect();
        sanitized.response_headers = Some(filtered);
    }
    Some(sanitized)
}
