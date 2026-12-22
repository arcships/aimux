//! Parallel Decisions wire response and error schemas
//! (`parallel-decision-api.ts`).

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use aimux_provider::AiMuxError;
use aimux_provider_utils::{
    ProviderErrorParts, ResponseHandler, create_json_error_response_handler,
    create_json_response_handler,
};

/// A probability value in `[0.0, 1.0]`, validated during wire decoding so
/// out-of-range probabilities fail as schema/API call errors.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(transparent)]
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

/// `z.literal(0)` for `usage.output_tokens`: accepts only the number zero.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ZeroOutputTokens;

impl<'de> Deserialize<'de> for ZeroOutputTokens {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        if value == 0.0 {
            Ok(Self)
        } else {
            Err(serde::de::Error::custom(format!(
                "output_tokens must be 0, got {value}"
            )))
        }
    }
}

/// `string.nullish()`: `None` when the key is absent, `Some(None)` when it is
/// `null`, `Some(Some(value))` when it is a string.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A shared evidence citation (`parallelDecisionResponseSchema.citations`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParallelCitation {
    pub url: String,
    /// Optional and nullable: an absent key stays absent, an explicit `null`
    /// stays `null`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    pub excerpts: Vec<String>,
}

/// One wire answer (`answers.<id>`), discriminated on `type`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum ParallelWireAnswer {
    Noul {
        noul: Probability,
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
        legend: IndexMap<String, String>,
        #[serde(default)]
        confidence: Option<Probability>,
    },
    Refusal {},
}

/// `usage`: `{ input_tokens: int >= 0, output_tokens: 0 }`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ParallelUsage {
    pub input_tokens: u32,
    #[serde(rename = "output_tokens")]
    pub _output_tokens: ZeroOutputTokens,
}

/// The Parallel Decisions response (`parallelDecisionResponseSchema`).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ParallelDecisionResponse {
    pub answers: IndexMap<String, ParallelWireAnswer>,
    pub citations: Vec<ParallelCitation>,
    pub decision_id: String,
    pub mode: String,
    pub usage: ParallelUsage,
}

pub(crate) fn parallel_decision_response_handler() -> ResponseHandler<ParallelDecisionResponse> {
    create_json_response_handler::<ParallelDecisionResponse>()
}

/// Failed-response handler of the Parallel Decisions endpoint:
/// `errorToMessage = error => error.error.message`; a body that does not
/// match `parallelErrorSchema` falls back to the HTTP status text.
pub(crate) fn parallel_failed_response_handler() -> ResponseHandler<AiMuxError> {
    create_json_error_response_handler(|data| {
        let message = data
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ProviderErrorParts {
            message,
            provider_code: None,
        }
    })
}
