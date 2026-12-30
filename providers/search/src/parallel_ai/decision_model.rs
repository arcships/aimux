//! Native Parallel Decisions model (`parallel-decision-model.ts`,
//! `POST {baseURL}/decisions`).

use aimux_provider_utils::provider_support::shared::EndpointConfig;
use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionModelV4StatePart, DecisionQuestion,
    DecisionQuestionType, DecisionResult, DecisionUsage, unsupported_question_type_error,
    validate_decision_answers,
};
use aimux_provider::shared::{ResponseInfo, provider_namespace};
use aimux_provider::types::Warning;
use aimux_provider_utils::post_json_to_api;

use super::decision_api::{
    ParallelDecisionResponse, ParallelWireAnswer, parallel_decision_response_handler,
    parallel_failed_response_handler,
};
use super::decision_model_options::{
    NAMESPACE, ParallelDecisionProviderMetadata, parse_parallel_decision_options,
};
use super::model_catalog::PARALLEL_SUPPORTED_QUESTION_TYPES;

const MAX_QUESTIONS: usize = 100;
const MAX_CHOICES: usize = 255;
const MAX_SCORE_LEVELS: usize = 10;

fn invalid_argument(argument: &str, message: &str) -> AiMuxError {
    AiMuxError::invalid_argument(format!(
        "Invalid argument for parameter {argument}: {message}"
    ))
}

/// Parallel question names may contain only ASCII letters, numbers,
/// underscores, and hyphens (`/^[A-Za-z0-9_-]+$/`).
fn is_valid_question_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn validate_questions(
    options: &DecisionCallOptions,
    provider: &str,
    model_id: &str,
) -> Result<(), AiMuxError> {
    let count = options.questions.len();
    if count == 0 || count > MAX_QUESTIONS {
        return Err(invalid_argument(
            "questions",
            "Parallel Decisions supports 1 to 100 questions.",
        ));
    }
    for (id, question) in &options.questions {
        if !is_valid_question_id(id) {
            return Err(invalid_argument(
                "questions",
                "Parallel question names may contain only ASCII letters, numbers, underscores, and hyphens.",
            ));
        }
        match question {
            DecisionQuestion::Box { .. } => {
                return Err(unsupported_question_type_error(
                    id,
                    DecisionQuestionType::Box,
                    provider,
                    model_id,
                ));
            }
            DecisionQuestion::Choice { criteria, .. } => {
                if !(2..=MAX_CHOICES).contains(&criteria.len()) {
                    return Err(invalid_argument(
                        &format!("questions.{id}.criteria"),
                        "Parallel Choice questions require 2 to 255 options.",
                    ));
                }
            }
            DecisionQuestion::Score { criteria, .. } => {
                if !(2..=MAX_SCORE_LEVELS).contains(&criteria.len()) {
                    return Err(invalid_argument(
                        &format!("questions.{id}.criteria"),
                        "Parallel Score questions require 2 to 10 levels.",
                    ));
                }
            }
            DecisionQuestion::Boolean { .. } => {}
        }
    }
    Ok(())
}

/// `toParallelState`: text parts become their text, JSON parts their value;
/// file parts are unsupported. A single part is sent as a scalar, several as
/// an array.
fn to_parallel_state(state: &[DecisionModelV4StatePart]) -> Result<Value, AiMuxError> {
    let mut values = Vec::with_capacity(state.len());
    for part in state {
        match part {
            DecisionModelV4StatePart::Text(text) => values.push(Value::String(text.text.clone())),
            DecisionModelV4StatePart::Json { value } => values.push(value.clone()),
            DecisionModelV4StatePart::File(_) => {
                return Err(AiMuxError::UnsupportedFunctionality(
                    "Parallel Decisions file input".into(),
                ));
            }
        }
    }
    Ok(if values.len() == 1 {
        values.into_iter().next().unwrap_or(Value::Null)
    } else {
        Value::Array(values)
    })
}

/// The wire questions: every Boolean question is sent as `type: "noul"`,
/// with its other fields unchanged.
fn to_parallel_questions(options: &DecisionCallOptions) -> Result<Value, AiMuxError> {
    let mut questions = Map::with_capacity(options.questions.len());
    for (id, question) in &options.questions {
        let mut value = serde_json::to_value(question)?;
        if matches!(question, DecisionQuestion::Boolean { .. })
            && let Value::Object(map) = &mut value
        {
            map.insert("type".to_owned(), Value::String("noul".to_owned()));
        }
        questions.insert(id.clone(), value);
    }
    Ok(Value::Object(questions))
}

fn request_body(
    model_id: &str,
    options: &DecisionCallOptions,
    include_excerpts: Option<bool>,
) -> Result<Value, AiMuxError> {
    let mut body = Map::new();
    body.insert("mode".to_owned(), Value::String(model_id.to_owned()));
    if let Some(include_excerpts) = include_excerpts {
        body.insert("include_excerpts".to_owned(), Value::Bool(include_excerpts));
    }
    body.insert("state".to_owned(), to_parallel_state(&options.state)?);
    body.insert("questions".to_owned(), to_parallel_questions(options)?);
    Ok(Value::Object(body))
}

fn warnings(options: &DecisionCallOptions) -> Vec<Warning> {
    let mut warnings = Vec::new();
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
    if let Some(namespace) = options
        .provider_options
        .as_ref()
        .and_then(|all| all.get(NAMESPACE))
    {
        warnings.extend(
            namespace
                .keys()
                .filter(|key| key.as_str() != "includeExcerpts")
                .map(|key| Warning::Unsupported {
                    feature: format!("providerOptions.{NAMESPACE}.{key}"),
                    details: None,
                }),
        );
    }
    warnings
}

/// A Parallel Decisions model (`POST {baseURL}/decisions`); `provider()` is
/// `"parallel.decision"` unless the provider was given a custom name.
pub struct ParallelDecisionModel {
    model_id: String,
    path: &'static str,
    config: EndpointConfig,
}

impl ParallelDecisionModel {
    pub(crate) fn from_config(
        model_id: String,
        config: EndpointConfig,
        path: &'static str,
    ) -> Self {
        Self {
            model_id,
            path,
            config,
        }
    }
}

#[async_trait]
impl DecisionModel for ParallelDecisionModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        PARALLEL_SUPPORTED_QUESTION_TYPES
    }

    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        validate_questions(options, self.provider(), self.model_id())?;

        let parsed = parse_parallel_decision_options(options.provider_options.as_ref())?;
        let body = request_body(
            self.model_id(),
            options,
            parsed.as_ref().and_then(|options| options.include_excerpts),
        )?;

        if let Some(signal) = &options.abort_signal
            && signal.is_aborted()
        {
            return Err(AiMuxError::from_abort_signal(signal));
        }

        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let output = post_json_to_api(
            exchange.request(exchange.url(self.path), options),
            body,
            parallel_decision_response_handler(),
            parallel_failed_response_handler(),
        )
        .await?;

        if let Some(signal) = &options.abort_signal
            && signal.is_aborted()
        {
            return Err(AiMuxError::from_abort_signal(signal));
        }

        let ParallelDecisionResponse {
            answers: wire_answers,
            citations,
            decision_id,
            mode,
            usage: wire_usage,
        } = output.value;

        if wire_answers.len() != options.questions.len()
            || !options
                .questions
                .keys()
                .all(|id| wire_answers.contains_key(id))
        {
            return Err(AiMuxError::invalid_response_data(
                "Parallel Decisions must return exactly one answer for every question.",
            ));
        }

        let mut answers = IndexMap::with_capacity(wire_answers.len());
        let mut confidence = IndexMap::new();
        let mut legend = IndexMap::new();
        for (id, answer) in &wire_answers {
            match answer {
                ParallelWireAnswer::Noul { noul } => {
                    answers.insert(
                        id.clone(),
                        DecisionAnswer::Boolean {
                            probability: noul.0,
                        },
                    );
                }
                ParallelWireAnswer::Choice {
                    choice,
                    probabilities,
                    confidence: answer_confidence,
                } => {
                    if let Some(value) = answer_confidence {
                        confidence.insert(id.clone(), value.0);
                    }
                    answers.insert(
                        id.clone(),
                        DecisionAnswer::Choice {
                            choice: choice.clone(),
                            probabilities: Some(
                                probabilities
                                    .iter()
                                    .map(|(key, value)| (key.clone(), value.0))
                                    .collect(),
                            ),
                        },
                    );
                }
                ParallelWireAnswer::Score {
                    score,
                    probabilities,
                    legend: answer_legend,
                    confidence: answer_confidence,
                } => {
                    if let Some(value) = answer_confidence {
                        confidence.insert(id.clone(), value.0);
                    }
                    legend.insert(
                        id.clone(),
                        answer_legend
                            .iter()
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect(),
                    );
                    answers.insert(
                        id.clone(),
                        DecisionAnswer::Score {
                            score: *score,
                            probabilities: Some(
                                probabilities
                                    .iter()
                                    .map(|(key, value)| (key.clone(), value.0))
                                    .collect(),
                            ),
                        },
                    );
                }
                ParallelWireAnswer::Refusal {} => {
                    answers.insert(id.clone(), DecisionAnswer::Refusal);
                }
            }
        }
        validate_decision_answers(&options.questions, &answers, None)?;

        let metadata = ParallelDecisionProviderMetadata {
            citations,
            confidence,
            decision_id: decision_id.clone(),
            legend,
            mode,
        };

        Ok(DecisionResult {
            answers,
            rounding: None,
            usage: Some(DecisionUsage {
                input_tokens: Some(wire_usage.input_tokens),
                output_tokens: Some(0),
            }),
            warnings: warnings(options),
            provider_metadata: Some(provider_namespace(
                NAMESPACE,
                serde_json::to_value(&metadata)?,
            )?),
            response: Some(ResponseInfo {
                id: Some(decision_id),
                model_id: Some(self.model_id.clone()),
                headers: Some(output.response_headers),
                body: output.raw_value,
                ..Default::default()
            }),
        })
    }
}
