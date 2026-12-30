//! Native Gemini Decisions model (`POST .../decisions`,
//! ported from `@ai-sdk/google` `google-decision-model.ts`).

use aimux_provider_utils::provider_support::shared::EndpointConfig;
use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::*;
use aimux_provider::shared::{FileBytes, FileData, ResponseInfo};
use aimux_provider::types::Warning;
use aimux_provider_utils::post_json_to_api;
use base64::Engine;

use super::decision_api::{
    GoogleWireAnswer, google_decision_failed_response_handler, google_decision_response_handler,
};
use super::decision_model_options::{
    GoogleDecisionFileInput, encode_file_input, parse_file_part_options,
    parse_google_decision_options,
};
use super::options::Namespace;

const MIN_CRITERIA: usize = 2;
const MAX_CRITERIA: usize = 255;

/// Native Gemini Decisions API model (`POST {base_url}/decisions`).
/// Shared by Google Generative AI (`google.decision`) and Vertex AI (`google.vertex.decision`).
pub struct GoogleDecisionModel {
    model_id: String,
    config: EndpointConfig,
    namespace: Namespace,
}

impl GoogleDecisionModel {
    pub(crate) fn from_config(
        model_id: String,
        config: EndpointConfig,
        namespace: Namespace,
    ) -> Self {
        Self {
            model_id,
            config,
            namespace,
        }
    }
}

fn to_text(input: &DecisionInput) -> Result<String, AiMuxError> {
    match input {
        DecisionInput::Text(text) => Ok(text.clone()),
        DecisionInput::Object(_) | DecisionInput::Array(_) => Ok(serde_json::to_string(input)?),
    }
}

fn encode_questions(
    questions: &DecisionQuestions,
    provider: &str,
    model_id: &str,
) -> Result<Map<String, Value>, AiMuxError> {
    if questions.is_empty() {
        return Err(AiMuxError::invalid_argument(
            "Google Decisions requires at least one question.",
        ));
    }
    let mut encoded = Map::with_capacity(questions.len());
    for (id, question) in questions {
        if matches!(question, DecisionQuestion::Box { .. }) {
            return Err(unsupported_question_type_error(
                id,
                DecisionQuestionType::Box,
                provider,
                model_id,
            ));
        }
        let Some(raw_instructions) = question.instructions() else {
            return Err(AiMuxError::invalid_argument(
                "Google Decisions requires instructions for every question.",
            ));
        };
        let instructions = to_text(raw_instructions)?;
        let value = match question {
            DecisionQuestion::Boolean { criteria, .. } => {
                let mut q = Map::new();
                q.insert("type".into(), json!("noul"));
                q.insert("instructions".into(), json!(instructions));
                if let Some(c) = criteria {
                    let mut wire_criteria = Map::new();
                    if let Some(Some(true_desc)) = &c.true_ {
                        wire_criteria.insert("true_description".into(), json!(to_text(true_desc)?));
                    }
                    if let Some(Some(false_desc)) = &c.false_ {
                        wire_criteria
                            .insert("false_description".into(), json!(to_text(false_desc)?));
                    }
                    q.insert("criteria".into(), Value::Object(wire_criteria));
                }
                Value::Object(q)
            }
            DecisionQuestion::Choice { criteria, .. } => {
                if criteria.len() < MIN_CRITERIA || criteria.len() > MAX_CRITERIA {
                    return Err(AiMuxError::invalid_argument(
                        "Google Decisions requires 2 to 255 options or score levels.",
                    ));
                }
                let mut wire_criteria = Map::with_capacity(criteria.len());
                for (key, desc) in criteria {
                    let v = match desc {
                        None => Value::Null,
                        Some(input) => Value::String(to_text(input)?),
                    };
                    wire_criteria.insert(key.clone(), v);
                }
                json!({
                    "type": "choice",
                    "instructions": instructions,
                    "criteria": wire_criteria,
                })
            }
            DecisionQuestion::Score { criteria, .. } => {
                if criteria.len() < MIN_CRITERIA || criteria.len() > MAX_CRITERIA {
                    return Err(AiMuxError::invalid_argument(
                        "Google Decisions requires 2 to 255 options or score levels.",
                    ));
                }
                let mut levels = Vec::with_capacity(criteria.len());
                for level in criteria {
                    let Some(input) = level else {
                        return Err(AiMuxError::invalid_argument(
                            "Google Decisions requires non-empty score level descriptions.",
                        ));
                    };
                    let text = to_text(input)?;
                    if text.is_empty() {
                        return Err(AiMuxError::invalid_argument(
                            "Google Decisions requires non-empty score level descriptions.",
                        ));
                    }
                    levels.push(text);
                }
                json!({
                    "type": "score",
                    "instructions": instructions,
                    "criteria": levels,
                })
            }
            DecisionQuestion::Box { .. } => {
                return Err(unsupported_question_type_error(
                    id,
                    DecisionQuestionType::Box,
                    provider,
                    model_id,
                ));
            }
        };
        encoded.insert(id.clone(), value);
    }
    Ok(encoded)
}

#[async_trait]
impl DecisionModel for GoogleDecisionModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::LANGUAGE_MODEL
    }

    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        if let Some(signal) = &options.abort_signal
            && signal.is_aborted()
        {
            return Err(AiMuxError::from_abort_signal(signal));
        }

        let request_questions =
            encode_questions(&options.questions, self.provider(), self.model_id())?;
        let parsed_opts =
            parse_google_decision_options(self.namespace, options.provider_options.as_ref())?;

        let mut file_part_warnings = Vec::new();
        let mut input = Vec::with_capacity(options.state.len().max(1) + parsed_opts.files.len());
        if options.state.is_empty() {
            input.push(json!({ "type": "text", "text": "" }));
        } else {
            for part in &options.state {
                match part {
                    DecisionModelV4StatePart::Text(text) => {
                        input.push(json!({ "type": "text", "text": text.text }));
                    }
                    DecisionModelV4StatePart::Json { value } => {
                        input
                            .push(json!({ "type": "text", "text": serde_json::to_string(value)? }));
                    }
                    DecisionModelV4StatePart::File(file) => {
                        let (part_resolution, warnings) = parse_file_part_options(
                            self.namespace,
                            file.provider_options.as_ref(),
                        )?;
                        file_part_warnings.extend(warnings);
                        let (data, url) = match &file.data {
                            FileData::Data {
                                data: FileBytes::Base64(b64),
                            } => (Some(b64.clone()), None),
                            FileData::Data {
                                data: FileBytes::Binary(bytes),
                            } => (
                                Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                                None,
                            ),
                            FileData::Url { url, original_url } => {
                                let uri = if url.starts_with("gs:") {
                                    original_url.as_deref().unwrap_or(url.as_str())
                                } else {
                                    url.as_str()
                                };
                                (None, Some(uri.to_owned()))
                            }
                            FileData::Reference { .. } | FileData::Text { .. } => {
                                return Err(AiMuxError::UnsupportedFunctionality(
                                    "Google Decisions requires inline data or a URL for file state parts.".into(),
                                ));
                            }
                        };
                        let file_input = GoogleDecisionFileInput {
                            media_type: file.media_type.clone(),
                            data,
                            url,
                            resolution: part_resolution,
                        };
                        input.push(encode_file_input(
                            &file_input,
                            parsed_opts.media_resolution,
                        )?);
                    }
                }
            }
        }
        for file in &parsed_opts.files {
            input.push(encode_file_input(file, parsed_opts.media_resolution)?);
        }

        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let body = exchange.transform_body(json!({
            "model": self.model_id,
            "input": input,
            "questions": request_questions,
        }));

        let output = post_json_to_api(
            exchange.request(exchange.url("/decisions"), options),
            body,
            google_decision_response_handler(),
            google_decision_failed_response_handler(),
        )
        .await?;

        if let Some(signal) = &options.abort_signal
            && signal.is_aborted()
        {
            return Err(AiMuxError::from_abort_signal(signal));
        }

        let response = output.value;
        let blocked = response
            .prompt_feedback
            .as_ref()
            .and_then(|pf| pf.block_reason.as_deref())
            .is_some();

        let answers = if blocked {
            options
                .questions
                .keys()
                .map(|id| (id.clone(), DecisionAnswer::Refusal))
                .collect()
        } else {
            let Some(wire_answers) = &response.answers else {
                return Err(AiMuxError::invalid_response_data(
                    "Google Decisions must return exactly one answer for every question.",
                ));
            };
            if wire_answers.len() != options.questions.len()
                || !options
                    .questions
                    .keys()
                    .all(|id| wire_answers.contains_key(id))
            {
                return Err(AiMuxError::invalid_response_data(
                    "Google Decisions must return exactly one answer for every question.",
                ));
            }
            let mut mapped = IndexMap::with_capacity(options.questions.len());
            for (id, question) in &options.questions {
                let Some(wire) = wire_answers.get(id) else {
                    return Err(AiMuxError::invalid_response_data(
                        "Google Decisions must return exactly one answer for every question.",
                    ));
                };
                let converted = match (question, wire) {
                    (DecisionQuestion::Boolean { .. }, GoogleWireAnswer::Noul { noul, .. }) => {
                        DecisionAnswer::Boolean {
                            probability: noul.0,
                        }
                    }
                    (
                        DecisionQuestion::Choice { criteria, .. },
                        GoogleWireAnswer::Choice {
                            choice,
                            probabilities,
                            ..
                        },
                    ) if criteria.contains_key(choice) => DecisionAnswer::Choice {
                        choice: choice.clone(),
                        probabilities: Some(
                            probabilities
                                .iter()
                                .map(|(k, v)| (k.clone(), v.0))
                                .collect(),
                        ),
                    },
                    (
                        DecisionQuestion::Score { criteria, .. },
                        GoogleWireAnswer::Score {
                            score,
                            probabilities,
                            ..
                        },
                    ) if score.is_finite()
                        && *score >= 0.0
                        && *score <= (criteria.len() - 1) as f64 =>
                    {
                        DecisionAnswer::Score {
                            score: *score,
                            probabilities: Some(
                                probabilities
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.0))
                                    .collect(),
                            ),
                        }
                    }
                    _ => {
                        return Err(AiMuxError::invalid_response_data(format!(
                            "Google Decisions returned an invalid answer for question \"{id}\"."
                        )));
                    }
                };
                mapped.insert(id.clone(), converted);
            }
            validate_decision_answers(&options.questions, &mapped, None)?;
            mapped
        };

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
        warnings.extend(parsed_opts.warnings);
        warnings.extend(file_part_warnings);

        let mut confidence = Map::new();
        let mut legend = Map::new();
        if let Some(wire_answers) = &response.answers {
            for (id, answer) in wire_answers {
                match answer {
                    GoogleWireAnswer::Noul {
                        confidence: Some(c),
                        ..
                    }
                    | GoogleWireAnswer::Choice {
                        confidence: Some(c),
                        ..
                    } => {
                        confidence.insert(id.clone(), json!(c.0));
                    }
                    GoogleWireAnswer::Score {
                        confidence: score_conf,
                        legend: score_legend,
                        ..
                    } => {
                        if let Some(c) = score_conf {
                            confidence.insert(id.clone(), json!(c.0));
                        }
                        if let Some(l) = score_legend {
                            legend.insert(id.clone(), json!(l));
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut meta = Map::new();
        if let Some(usage) = &response.usage {
            meta.insert("usage".into(), serde_json::to_value(usage)?);
        }
        if let Some(prompt_feedback) = &response.prompt_feedback {
            meta.insert(
                "promptFeedback".into(),
                serde_json::to_value(prompt_feedback)?,
            );
        }
        meta.insert("confidence".into(), Value::Object(confidence));
        meta.insert("legend".into(), Value::Object(legend));

        let usage = response.usage.map(|u| DecisionUsage {
            input_tokens: u.total_input_tokens,
            output_tokens: u.total_output_tokens,
        });

        Ok(DecisionResult {
            answers,
            rounding: None,
            usage,
            warnings,
            provider_metadata: Some(self.namespace.metadata(Value::Object(meta))),
            response: Some(ResponseInfo {
                model_id: Some(self.model_id.clone()),
                headers: Some(output.response_headers),
                body: output.raw_value,
                ..Default::default()
            }),
        })
    }
}
