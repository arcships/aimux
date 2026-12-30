//! Native Gemini Decisions wire response and error schemas
//! (`google-decision-api.ts`).

use aimux_provider_utils::provider_support::shared::json_error_code;
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use aimux_provider::AiMuxError;
use aimux_provider_utils::{
    ProviderErrorParts, ResponseHandler, create_json_error_response_handler,
    create_json_response_handler,
};

/// A finite probability value in `[0.0, 1.0]`, validated during wire decoding
/// so out-of-range probabilities fail as schema/API call errors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Probability(pub f64);

impl<'de> Deserialize<'de> for Probability {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        if value.is_finite() && (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(serde::de::Error::custom(format!(
                "probability must be a finite number in [0, 1], got {value}"
            )))
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum GoogleWireAnswer {
    Noul {
        noul: Probability,
        #[serde(default)]
        confidence: Option<Probability>,
    },
    Choice {
        choice: String,
        probabilities: IndexMap<String, Probability>,
        #[serde(default)]
        confidence: Option<Probability>,
    },
    Score {
        score: f64,
        probabilities: IndexMap<String, Probability>,
        #[serde(default)]
        confidence: Option<Probability>,
        #[serde(default)]
        legend: Option<IndexMap<String, String>>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GoogleModalityTokenCount {
    pub modality: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GoogleDecisionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens_by_modality: Option<Vec<GoogleModalityTokenCount>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GooglePromptFeedback {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason_message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GoogleDecisionResponse {
    #[serde(default)]
    pub answers: Option<IndexMap<String, GoogleWireAnswer>>,
    #[serde(default)]
    pub usage: Option<GoogleDecisionUsage>,
    #[serde(default)]
    pub prompt_feedback: Option<GooglePromptFeedback>,
}

pub(crate) fn google_decision_response_handler() -> ResponseHandler<GoogleDecisionResponse> {
    create_json_response_handler::<GoogleDecisionResponse>()
}

/// Failed-response handler for Gemini Decisions errors: supports both standard
/// Google RPC errors (`status`) and Decisions-specific string `code` errors.
pub(crate) fn google_decision_failed_response_handler() -> ResponseHandler<AiMuxError> {
    create_json_error_response_handler(|data| {
        let error = data.get("error").unwrap_or(data);
        ProviderErrorParts {
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            provider_code: error
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| error.get("code").and_then(json_error_code)),
        }
    })
}
