//! TypeSafe / Jev decision models over the SystemOne wire protocol.

use aimux_provider_utils::provider_support::shared::json_error_code;
use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::Value;

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::*;
use aimux_provider::types::Warning;
use aimux_provider_utils::{
    FetchFunction, HeaderMapOpt, HttpRequest, MultipartForm, ProviderErrorParts, ResponseHandler,
    combine_headers, create_json_error_response_handler, create_json_response_handler,
    normalize_headers, post_form_data_to_api, post_json_to_api,
};

use super::decision_api::{TypeSafeWireResponse, convert_typesafe_response};
use super::options::{parse_provider_options, prepare_images_and_state};
use super::provider::{JevConfig, TypeSafeEndpoint};
use aimux_provider_utils::provider_support::decision::systemone::{
    ResponseProfile, WireResponse, convert_response, request_body_with_state,
};

/// Failed-response handler covering both `@ai-sdk/typesafe-ai` error envelopes
/// (`message`, `error` string or `{message}`, `detail`, `error_type`) and
/// legacy `error.{type,code}` provider code extraction.
pub(crate) fn typesafe_failed_response_handler() -> ResponseHandler<AiMuxError> {
    create_json_error_response_handler(|data| {
        let message = data
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| match data.get("error") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Object(obj)) => obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                _ => None,
            })
            .or_else(|| match data.get("detail") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(v) if !v.is_null() => Some(v.to_string()),
                _ => None,
            })
            .or_else(|| {
                data.get("error_type")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "TypeSafe request failed".to_owned());

        let error_obj = data.get("error").filter(|v| v.is_object()).unwrap_or(data);
        let provider_code = error_obj
            .get("type")
            .or_else(|| error_obj.get("code"))
            .or_else(|| data.get("error_type"))
            .and_then(json_error_code);

        ProviderErrorParts {
            message,
            provider_code,
        }
    })
}

/// TypeSafe rounds probabilities and scores to two decimals.
const TYPESAFE_ROUNDING: DecisionRounding = DecisionRounding {
    probability_decimals: Some(2),
    score_decimals: Some(2),
};

/// TypeSafe's criteria limits, checked before any request.
const MAX_CHOICES: usize = 255;
const MAX_SCORE_LEVELS: usize = 10;

fn validate_typesafe_questions(questions: &DecisionQuestions) -> Result<(), AiMuxError> {
    for (id, question) in questions {
        match question {
            DecisionQuestion::Choice { criteria, .. } => {
                if criteria.is_empty() || criteria.len() > MAX_CHOICES {
                    return Err(AiMuxError::invalid_argument(format!(
                        "question {id:?} exceeds TypeSafe criteria limits"
                    )));
                }
            }
            DecisionQuestion::Score { criteria, .. } => {
                if criteria.is_empty()
                    || criteria.len() > MAX_SCORE_LEVELS
                    || criteria.iter().any(Option::is_none)
                {
                    return Err(AiMuxError::invalid_argument(format!(
                        "question {id:?} exceeds TypeSafe criteria limits"
                    )));
                }
            }
            DecisionQuestion::Box { .. } | DecisionQuestion::Boolean { .. } => {}
        }
    }
    Ok(())
}

struct PreparedCall {
    body: Value,
    form: Option<MultipartForm>,
    danger_headers: HeaderMapOpt,
    warnings: Vec<Warning>,
}

fn prepare_call(model_id: &str, options: &DecisionCallOptions) -> Result<PreparedCall, AiMuxError> {
    validate_typesafe_questions(&options.questions)?;

    let parsed = parse_provider_options(options.provider_options.as_ref())?;
    let mut warnings = parsed.warnings;
    if options.max_output_tokens.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "maxOutputTokens".into(),
            details: None,
        });
    }
    if options.reasoning.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "reasoning".into(),
            details: None,
        });
    }

    let prepared_state = prepare_images_and_state(&options.state, &parsed.images)?;
    let has_images = !prepared_state.image_parts.is_empty();
    let has_box = options
        .questions
        .values()
        .any(|q| matches!(q, DecisionQuestion::Box { .. }));

    let body = request_body_with_state(
        model_id,
        prepared_state.state,
        has_images.then_some(prepared_state.assets),
        &options.questions,
    )?;

    let mut danger_headers = HeaderMapOpt::new();
    if has_images || has_box {
        danger_headers.insert("TypeSafe-Danger-Zone-Images".into(), Some("true".into()));
    }
    if parsed.long_context {
        danger_headers.insert(
            "TypeSafe-Danger-Zone-Long-Context".into(),
            Some("true".into()),
        );
    }

    let form = if has_images {
        let mut form = MultipartForm::new();
        let json_bytes = serde_json::to_vec(&body)?;
        form.file("request", "request.json", "application/json", &json_bytes)?;
        for part in &prepared_state.image_parts {
            form.file(&part.name, &part.filename, &part.media_type, &part.bytes)?;
        }
        Some(form)
    } else {
        None
    };

    Ok(PreparedCall {
        body,
        form,
        danger_headers,
        warnings,
    })
}

fn build_headers(
    base: &HeaderMapOpt,
    danger: &HeaderMapOpt,
    call_headers: Option<&HashMap<String, String>>,
) -> Vec<(String, String)> {
    let call: HeaderMapOpt = call_headers
        .map(|h| {
            h.iter()
                .map(|(k, v)| (k.clone(), Some(v.clone())))
                .collect()
        })
        .unwrap_or_default();
    normalize_headers(combine_headers(&[base, danger, &call]))
}

async fn send_request<T: serde::de::DeserializeOwned + Send + 'static>(
    endpoint: &str,
    headers: Vec<(String, String)>,
    fetch: Option<FetchFunction>,
    options: &DecisionCallOptions,
    body: &Value,
    form: Option<MultipartForm>,
) -> Result<aimux_provider_utils::ResponseHandlerOutput<T>, AiMuxError> {
    let mut http_request = HttpRequest::new(endpoint, headers, options);
    http_request.fetch = fetch;
    match form {
        Some(form_data) => {
            post_form_data_to_api(
                http_request,
                form_data,
                create_json_response_handler::<T>(),
                typesafe_failed_response_handler(),
            )
            .await
        }
        None => {
            post_json_to_api(
                http_request,
                body.clone(),
                create_json_response_handler::<T>(),
                typesafe_failed_response_handler(),
            )
            .await
        }
    }
}

pub struct JevDecisionModel {
    config: JevConfig,
    model_id: String,
}

impl JevDecisionModel {
    pub(super) fn from_config(config: JevConfig, model_id: String) -> Self {
        Self { config, model_id }
    }
}

#[async_trait]
impl DecisionModel for JevDecisionModel {
    fn provider(&self) -> &str {
        "jev"
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::ALL
    }

    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let prepared = prepare_call(&self.model_id, options)?;
        let endpoint = self.config.resolve_endpoint()?;
        let api_key = self.config.resolve_api_key().await?;
        let mut base = HeaderMapOpt::new();
        for (k, v) in &self.config.headers {
            base.insert(k.clone(), Some(v.clone()));
        }
        if !api_key.is_empty() {
            base.insert("Authorization".into(), Some(format!("Bearer {api_key}")));
        }
        let headers = build_headers(&base, &prepared.danger_headers, options.headers.as_ref());
        let response = send_request::<WireResponse>(
            &endpoint,
            headers,
            self.config.fetch.clone(),
            options,
            &prepared.body,
            prepared.form,
        )
        .await?;
        let raw = response.raw_value.unwrap_or(Value::Null);
        let response_headers = response.response_headers;
        let result = convert_response(
            options,
            response.value,
            raw.clone(),
            response_headers.clone(),
            ResponseProfile {
                provider: self.provider(),
                rounding: Some(TYPESAFE_ROUNDING),
                probability_source: self.config.probability_source,
            },
        )
        .map(|mut res| {
            res.warnings = prepared.warnings;
            res
        });
        result.map_err(|error| {
            aimux_provider_utils::invalid_response_api_call(
                &error,
                200,
                &endpoint,
                prepared.body,
                raw,
                response_headers,
            )
        })
    }
}

/// Official `@ai-sdk/typesafe-ai` decision model (`provider() == "typesafe.decision"`).
pub struct TypeSafeAiDecisionModel {
    endpoint: TypeSafeEndpoint,
    model_id: String,
}

impl TypeSafeAiDecisionModel {
    pub(super) fn from_endpoint(endpoint: TypeSafeEndpoint, model_id: String) -> Self {
        Self { endpoint, model_id }
    }
}

#[async_trait]
impl DecisionModel for TypeSafeAiDecisionModel {
    fn provider(&self) -> &str {
        "typesafe.decision"
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::ALL
    }

    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let prepared = prepare_call(&self.model_id, options)?;
        let url = self.endpoint.resolve_url()?;
        let base = self.endpoint.resolve_headers().await?;
        let headers = build_headers(&base, &prepared.danger_headers, options.headers.as_ref());
        let response = send_request::<TypeSafeWireResponse>(
            &url,
            headers,
            self.endpoint.fetch(),
            options,
            &prepared.body,
            prepared.form,
        )
        .await?;
        let raw = response.raw_value.unwrap_or(Value::Null);
        let response_headers = response.response_headers;
        let result = convert_typesafe_response(
            &self.model_id,
            options,
            response.value,
            raw.clone(),
            response_headers.clone(),
            Some(TYPESAFE_ROUNDING),
            prepared.warnings,
        );
        result.map_err(|error| {
            aimux_provider_utils::invalid_response_api_call(
                &error,
                200,
                &url,
                prepared.body,
                raw,
                response_headers,
            )
        })
    }
}
