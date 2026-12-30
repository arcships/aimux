//! TypeSafe SystemOne response format.

use std::collections::HashMap;

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::*;
use aimux_provider::shared::SharedProviderMetadata;
use aimux_provider::types::Warning;
use aimux_provider_utils::provider_support::decision::{
    invalid, response_info, systemone::WireUsage,
};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::options::NAMESPACE;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TypeSafeWireAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        probabilities: IndexMap<String, f64>,
        #[serde(default)]
        confidence: Option<f64>,
    },
    Score {
        score: f64,
        #[serde(default)]
        legend: Option<IndexMap<String, Value>>,
        probabilities: IndexMap<String, f64>,
        #[serde(default)]
        confidence: Option<f64>,
    },
    Box {
        #[serde(rename = "box")]
        box_: DecisionBox,
        #[serde(default)]
        confidence: Option<f64>,
    },
}

#[derive(Deserialize)]
pub(super) struct TypeSafeWireResponse {
    #[serde(default)]
    model: Option<String>,
    answers: IndexMap<String, Option<TypeSafeWireAnswer>>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

/// Convert an `@ai-sdk/typesafe-ai` SystemOne response into V4 `DecisionResult`,
/// exposing `providerMetadata.typesafe.{confidence, legend}` and warnings.
pub(super) fn convert_typesafe_response(
    model_id: &str,
    request: &DecisionCallOptions,
    data: TypeSafeWireResponse,
    raw: Value,
    headers: HashMap<String, String>,
    rounding: Option<DecisionRounding>,
    warnings: Vec<Warning>,
) -> Result<DecisionResult, AiMuxError> {
    let provider = "typesafe.decision";
    let mut wire = data.answers;
    let mut answers = IndexMap::new();
    let mut confidence_map = Map::new();
    let mut legend_map = Map::new();

    for (id, question) in &request.questions {
        let answer = wire
            .shift_remove(id)
            .ok_or_else(|| invalid(format!("{provider} omitted the answer to question {id:?}")))?
            .ok_or_else(|| invalid(format!("{provider} returned no answer to question {id:?}")))?;
        let converted = match (question, answer) {
            (DecisionQuestion::Boolean { .. }, TypeSafeWireAnswer::Noul { noul }) => {
                DecisionAnswer::Boolean { probability: noul }
            }
            (
                DecisionQuestion::Choice { .. },
                TypeSafeWireAnswer::Choice {
                    choice,
                    probabilities,
                    confidence,
                },
            ) => {
                if let Some(c) = confidence {
                    confidence_map.insert(id.clone(), json!(c));
                }
                DecisionAnswer::Choice {
                    choice,
                    probabilities: Some(probabilities),
                }
            }
            (
                DecisionQuestion::Score { .. },
                TypeSafeWireAnswer::Score {
                    score,
                    legend,
                    probabilities,
                    confidence,
                },
            ) => {
                if let Some(c) = confidence {
                    confidence_map.insert(id.clone(), json!(c));
                }
                if let Some(legend) = legend {
                    legend_map.insert(id.clone(), json!(legend));
                }
                DecisionAnswer::Score {
                    score,
                    probabilities: Some(probabilities),
                }
            }
            (DecisionQuestion::Box { .. }, TypeSafeWireAnswer::Box { box_, confidence }) => {
                if let Some(c) = confidence {
                    confidence_map.insert(id.clone(), json!(c));
                }
                DecisionAnswer::Box { box_ }
            }
            _ => {
                return Err(invalid(format!(
                    "{provider} answered question {id:?} with the wrong type"
                )));
            }
        };
        answers.insert(id.clone(), converted);
    }
    if let Some(id) = wire.keys().next() {
        return Err(invalid(format!(
            "{provider} answered a question that was not asked: {id:?}"
        )));
    }

    validate_decision_answers(&request.questions, &answers, rounding)?;

    let mut meta = Map::new();
    meta.insert("confidence".into(), Value::Object(confidence_map));
    meta.insert("legend".into(), Value::Object(legend_map));
    let response_model = data
        .model
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(model_id);
    let usage = data.usage.map(DecisionUsage::from).unwrap_or_default();

    Ok(DecisionResult {
        answers,
        rounding,
        usage: Some(usage),
        warnings,
        provider_metadata: Some(SharedProviderMetadata::from([(NAMESPACE.into(), meta)])),
        response: Some(response_info(Some(response_model), headers, raw)),
    })
}
