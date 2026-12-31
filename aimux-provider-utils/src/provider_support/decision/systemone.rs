//! Shared SystemOne wire codec. Provider policy stays in each adapter.
//!
//! The SystemOne wire is the V4 decision shape under other names: a question
//! map keyed by id, Choice criteria keyed by label, Score criteria as an
//! ordered list, `box` for Box, and `noul` for Boolean.
use std::collections::HashMap;

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::*;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::support::{
    DecisionProbabilitySource, invalid, provider_metadata, response_info,
    unsupported_native_call_warnings,
};

pub struct ResponseProfile<'a> {
    pub provider: &'a str,
    pub rounding: Option<DecisionRounding>,
    pub probability_source: DecisionProbabilitySource,
}

fn insert_instructions(
    body: &mut Map<String, Value>,
    instructions: &Option<DecisionInput>,
) -> Result<(), AiMuxError> {
    if let Some(instructions) = instructions {
        body.insert("instructions".into(), serde_json::to_value(instructions)?);
    }
    Ok(())
}

pub(super) fn request_body(
    model_id: &str,
    state: &Value,
    options: &DecisionCallOptions,
) -> Result<Value, AiMuxError> {
    request_body_with_state(model_id, state.clone(), None, &options.questions)
}

pub fn request_body_with_state(
    model_id: &str,
    state: Value,
    assets: Option<Map<String, Value>>,
    decision_questions: &DecisionQuestions,
) -> Result<Value, AiMuxError> {
    let mut questions = Map::new();
    for (id, question) in decision_questions {
        let mut body = Map::new();
        match question {
            DecisionQuestion::Boolean {
                instructions,
                criteria,
            } => {
                let has_criteria_description = criteria.as_ref().is_some_and(|criteria| {
                    matches!(criteria.true_, Some(Some(_)))
                        || matches!(criteria.false_, Some(Some(_)))
                });
                if instructions.is_none() && !has_criteria_description {
                    return Err(AiMuxError::invalid_argument(format!(
                        "SystemOne boolean question {id:?} requires instructions or at least one non-null criteria description"
                    )));
                }
                body.insert("type".into(), json!("noul"));
                insert_instructions(&mut body, instructions)?;
                if let Some(criteria) = criteria {
                    body.insert("criteria".into(), serde_json::to_value(criteria)?);
                }
            }
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => {
                body.insert("type".into(), json!("choice"));
                insert_instructions(&mut body, instructions)?;
                body.insert("criteria".into(), serde_json::to_value(criteria)?);
            }
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => {
                body.insert("type".into(), json!("score"));
                insert_instructions(&mut body, instructions)?;
                body.insert("criteria".into(), serde_json::to_value(criteria)?);
            }
            DecisionQuestion::Box { instructions } => {
                body.insert("type".into(), json!("box"));
                insert_instructions(&mut body, instructions)?;
            }
        }
        questions.insert(id.clone(), Value::Object(body));
    }
    let mut root = Map::new();
    root.insert("model".into(), json!(model_id));
    root.insert("state".into(), state);
    if let Some(assets) = assets
        && !assets.is_empty()
    {
        root.insert("assets".into(), Value::Object(assets));
    }
    root.insert("questions".into(), Value::Object(questions));
    Ok(Value::Object(root))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        probabilities: IndexMap<String, f64>,
        confidence: f64,
    },
    /// The wire's `legend` repeats the request's levels by index.
    Score {
        score: f64,
        legend: IndexMap<String, Option<DecisionInput>>,
        probabilities: IndexMap<String, f64>,
        confidence: f64,
    },
    Box {
        #[serde(rename = "box")]
        box_: DecisionBox,
        #[serde(default)]
        confidence: Option<f64>,
    },
}

#[derive(Deserialize)]
pub struct WireResponse {
    model: String,
    /// A `null` answer has no value (vLLM reports skipped questions so).
    answers: IndexMap<String, Option<WireAnswer>>,
    usage: WireUsage,
}

#[derive(Deserialize)]
pub struct WireUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl From<WireUsage> for DecisionUsage {
    fn from(usage: WireUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
        }
    }
}

/// One V4 answer per requested question, from the wire's answer map.
pub fn convert_response(
    request: &DecisionCallOptions,
    data: WireResponse,
    raw: Value,
    headers: HashMap<String, String>,
    profile: ResponseProfile<'_>,
) -> Result<DecisionResult, AiMuxError> {
    let provider = profile.provider;
    if data.model.trim().is_empty() {
        return Err(invalid(format!("{provider} omitted response model")));
    }
    let mut wire = data.answers;
    let mut answers = IndexMap::new();
    let mut extras = Map::new();
    let mut confidences = Map::new();
    let mut legends = Map::new();
    for (id, question) in &request.questions {
        let answer = wire
            .shift_remove(id)
            .ok_or_else(|| invalid(format!("{provider} omitted the answer to question {id:?}")))?
            .ok_or_else(|| invalid(format!("{provider} returned no answer to question {id:?}")))?;
        let answer = match (question, answer) {
            (DecisionQuestion::Boolean { .. }, WireAnswer::Noul { noul }) => {
                DecisionAnswer::Boolean { probability: noul }
            }
            (
                DecisionQuestion::Choice { .. },
                WireAnswer::Choice {
                    choice,
                    probabilities,
                    confidence,
                },
            ) => {
                extras.insert(id.clone(), json!({"confidence": confidence}));
                confidences.insert(id.clone(), json!(confidence));
                DecisionAnswer::Choice {
                    choice,
                    probabilities: Some(probabilities),
                }
            }
            (
                DecisionQuestion::Score { criteria, .. },
                WireAnswer::Score {
                    score,
                    legend,
                    probabilities,
                    confidence,
                },
            ) => {
                // The server must have read the levels the request sent, in
                // order; its distribution is keyed by their indices.
                if legend.len() != criteria.len()
                    || criteria
                        .iter()
                        .enumerate()
                        .any(|(index, level)| legend.get(&index.to_string()) != Some(level))
                {
                    return Err(invalid(format!(
                        "{provider} score {id:?} legend does not match the requested levels"
                    )));
                }
                extras.insert(id.clone(), json!({"confidence": confidence}));
                confidences.insert(id.clone(), json!(confidence));
                legends.insert(id.clone(), serde_json::to_value(&legend)?);
                DecisionAnswer::Score {
                    score,
                    probabilities: Some(probabilities),
                }
            }
            (DecisionQuestion::Box { .. }, WireAnswer::Box { box_, confidence }) => {
                if let Some(confidence) = confidence {
                    extras.insert(id.clone(), json!({"confidence": confidence}));
                    confidences.insert(id.clone(), json!(confidence));
                }
                DecisionAnswer::Box { box_ }
            }
            _ => {
                return Err(invalid(format!(
                    "{provider} answered question {id:?} with the wrong type"
                )));
            }
        };
        answers.insert(id.clone(), answer);
    }
    if let Some(id) = wire.keys().next() {
        return Err(invalid(format!(
            "{provider} answered a question that was not asked: {id:?}"
        )));
    }
    // Checked here as well as in `decide`, so a wrong answer keeps the
    // exchange's HTTP context.
    validate_decision_answers(&request.questions, &answers, profile.rounding)?;
    let mut metadata = provider_metadata(provider, profile.probability_source, extras);
    if let Some(provider_meta) = metadata.get_mut(provider) {
        if !confidences.is_empty() {
            provider_meta.insert("confidence".into(), Value::Object(confidences));
        }
        if !legends.is_empty() {
            provider_meta.insert("legend".into(), Value::Object(legends));
        }
    }
    Ok(DecisionResult {
        answers,
        rounding: profile.rounding,
        usage: Some(data.usage.into()),
        warnings: unsupported_native_call_warnings(request, provider),
        provider_metadata: Some(metadata),
        response: Some(response_info(Some(&data.model), headers, raw)),
    })
}
