use indexmap::IndexMap;

use super::{DecisionAnswer, DecisionQuestion, DecisionQuestions, DecisionRounding};
use crate::error::AiMuxError;

fn invalid_input(parameter: &str, message: &str) -> AiMuxError {
    AiMuxError::invalid_argument(format!(
        "Invalid argument for parameter {parameter}: {message}"
    ))
}

/// Reject a request no model can answer
/// (`ai@7.1.1 src/decide/validate-decision.ts:68-135`). The state,
/// instructions and descriptions are validated JSON inputs by type (and
/// `ai@7.1.1` explicitly allows an empty `state: []` parts array); Boolean
/// criteria cannot carry other keys; what remains is the question map,
/// criteria sizes, and requiring instructions or a non-null criterion on
/// Boolean questions.
///
/// # Errors
///
/// `InvalidArgument` with the upstream message.
pub fn validate_decision_input(questions: &DecisionQuestions) -> Result<(), AiMuxError> {
    if questions.is_empty() {
        return Err(invalid_input(
            "questions",
            "must be a nonempty question map",
        ));
    }
    for (id, question) in questions {
        let parameter = format!("questions.{id}");
        match question {
            DecisionQuestion::Choice { criteria, .. } if criteria.is_empty() => {
                return Err(invalid_input(
                    &parameter,
                    "choice criteria must be a nonempty option map",
                ));
            }
            DecisionQuestion::Score { criteria, .. } if criteria.is_empty() => {
                return Err(invalid_input(
                    &parameter,
                    "score criteria must contain at least one ordered level",
                ));
            }
            DecisionQuestion::Boolean {
                instructions: None,
                criteria,
            } if !criteria.as_ref().is_some_and(|criteria| {
                matches!(criteria.true_, Some(Some(_))) || matches!(criteria.false_, Some(Some(_)))
            }) =>
            {
                return Err(invalid_input(
                    &parameter,
                    "boolean questions require instructions or at least one non-null criterion",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Absolute tolerance for sums and means; provider output is never
/// renormalized (`ai@7.0.128 src/decide/validate-decision.ts:8-9`).
const TOLERANCE: f64 = 1e-6;

fn invalid_answer(message: String) -> AiMuxError {
    AiMuxError::invalid_response_data(message)
}

fn is_probability(value: f64) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn validate_distribution(
    distribution: &IndexMap<String, f64>,
    keys: &[String],
    id: &str,
    rounding_error: f64,
) -> Result<(), AiMuxError> {
    if distribution.len() != keys.len()
        || !keys.iter().all(|key| distribution.contains_key(key))
        || !distribution.values().all(|p| is_probability(*p))
    {
        return Err(invalid_answer(format!(
            "Question \"{id}\" must have a complete distribution of finite probabilities in [0, 1]."
        )));
    }
    let sum: f64 = distribution.values().sum();
    if (sum - 1.0).abs() > TOLERANCE + keys.len() as f64 * rounding_error {
        return Err(invalid_answer(format!(
            "Question \"{id}\" probabilities must sum to 1 within the declared rounding precision."
        )));
    }
    Ok(())
}

fn rounding_error(decimals: Option<u32>) -> Result<f64, AiMuxError> {
    match decimals {
        None => Ok(0.0),
        Some(decimals @ 0..=15) => Ok(0.5 * 10_f64.powi(-(decimals as i32))),
        Some(_) => Err(invalid_answer(
            "Decision rounding decimals must be integers between 0 and 15.".into(),
        )),
    }
}

/// Check the answers against the questions
/// (`ai@7.0.128 src/decide/validate-decision.ts:176-298`): exactly one
/// answer of the right type per question, choices among the options and of
/// maximal probability, scores within the rubric and equal to the
/// distribution's mean, probabilities in `[0, 1]` and summing to 1, each
/// within the declared rounding.
///
/// # Errors
///
/// `InvalidResponseData` with the upstream message.
pub fn validate_decision_answers(
    questions: &DecisionQuestions,
    answers: &IndexMap<String, DecisionAnswer>,
    rounding: Option<DecisionRounding>,
) -> Result<(), AiMuxError> {
    let rounding = rounding.unwrap_or_default();
    let probability_error = rounding_error(rounding.probability_decimals)?;
    let score_error = rounding_error(rounding.score_decimals)?;
    if answers.len() != questions.len() || !questions.keys().all(|id| answers.contains_key(id)) {
        return Err(invalid_answer(
            "Decision must return exactly one answer for every question.".into(),
        ));
    }
    for (id, question) in questions {
        // A refusal is valid for any question type.
        if matches!(answers[id], DecisionAnswer::Refusal) {
            continue;
        }
        match (question, &answers[id]) {
            (
                DecisionQuestion::Choice { criteria, .. },
                DecisionAnswer::Choice {
                    choice,
                    probabilities,
                },
            ) => {
                if !criteria.contains_key(choice) {
                    return Err(invalid_answer(format!(
                        "Question \"{id}\" selected an unknown option."
                    )));
                }
                if let Some(probabilities) = probabilities {
                    let keys: Vec<String> = criteria.keys().cloned().collect();
                    validate_distribution(probabilities, &keys, id, probability_error)?;
                    let selected = probabilities[choice];
                    if probabilities
                        .values()
                        .any(|p| *p > selected + TOLERANCE + 2.0 * probability_error)
                    {
                        return Err(invalid_answer(format!(
                            "Question \"{id}\" did not select a highest-probability option."
                        )));
                    }
                }
            }
            (
                DecisionQuestion::Score { criteria, .. },
                DecisionAnswer::Score {
                    score,
                    probabilities,
                },
            ) => {
                let max = criteria.len() - 1;
                if !score.is_finite() || *score < 0.0 || *score > max as f64 {
                    return Err(invalid_answer(format!(
                        "Question \"{id}\" score must be in [0, {max}]."
                    )));
                }
                if let Some(probabilities) = probabilities {
                    let keys: Vec<String> = (0..criteria.len()).map(|i| i.to_string()).collect();
                    validate_distribution(probabilities, &keys, id, probability_error)?;
                    let mean: f64 = keys
                        .iter()
                        .enumerate()
                        .map(|(index, key)| index as f64 * probabilities[key])
                        .sum();
                    let mean_rounding_error: f64 = (0..criteria.len())
                        .map(|index| index as f64 * probability_error)
                        .sum();
                    if (mean - score).abs() > TOLERANCE + mean_rounding_error + score_error {
                        return Err(invalid_answer(format!(
                            "Question \"{id}\" score must equal the probability-weighted mean within the declared rounding precision."
                        )));
                    }
                }
            }
            (DecisionQuestion::Box { .. }, DecisionAnswer::Box { box_ }) => {
                let edges = [box_.top, box_.bottom, box_.left, box_.right];
                if !edges.iter().all(|edge| is_probability(*edge))
                    || box_.left >= box_.right
                    || box_.top >= box_.bottom
                {
                    return Err(invalid_answer(format!(
                        "Question \"{id}\" must return box edges in [0, 1] with left < right and top < bottom."
                    )));
                }
            }
            (DecisionQuestion::Boolean { .. }, DecisionAnswer::Boolean { probability }) => {
                if !is_probability(*probability) {
                    return Err(invalid_answer(format!(
                        "Question \"{id}\" must return P(true) as a finite probability in [0, 1]."
                    )));
                }
            }
            _ => {
                return Err(invalid_answer(format!(
                    "Question \"{id}\" returned an answer with the wrong type."
                )));
            }
        }
    }
    Ok(())
}
