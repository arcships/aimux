//! aimux 扩展: the native OpenAI Decisions API (the AI SDK's OpenAI package
//! decides through its Responses model instead).
//!
//! The V4 call options carry what the API takes beyond them in
//! `providerOptions.openai`, camelCase as the OpenAI language models' options
//! are: `images` (inline images before the state), `choiceValues` (native
//! choice values per question and option label; a label is its own value
//! otherwise) and `safetyIdentifier` (sent as `safety_identifier`).
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aimux_provider::AiMuxError;
use aimux_provider::ErrorCause;
use aimux_provider::decision_model::*;
use aimux_provider::shared::FileData;
use async_trait::async_trait;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::decision::support::{
    DecisionConfig, DecisionEndpoint, DecisionImage, DecisionProbabilitySource, inline_image,
    invalid, provider_metadata, response_info, state_file_to_decision_image,
};
use crate::openai::config::OpenAIModelConfig;

/// The OpenAI Decisions API takes at most this many images per request.
const MAX_IMAGES: usize = 128;

/// Native OpenAI Decisions model; [`OpenAIProvider::decision`](super::OpenAIProvider::decision)
/// creates it.
pub struct OpenAIDecisionModel {
    config: DecisionConfig,
    model_id: String,
}

impl OpenAIDecisionModel {
    /// A native Decisions model. The server validates model availability.
    /// # Errors
    /// Rejects an empty ID.
    pub(crate) fn from_config(
        model_id: &str,
        config: OpenAIModelConfig,
    ) -> Result<Self, AiMuxError> {
        if model_id.trim().is_empty() {
            return Err(AiMuxError::invalid_argument(
                "decision model ID cannot be empty",
            ));
        }
        Ok(Self {
            config: Arc::new(config),
            model_id: model_id.into(),
        })
    }
}

/// The decision endpoint of a native OpenAI provider: the model's URL
/// callback, credential and transport.
#[async_trait]
impl DecisionEndpoint for OpenAIModelConfig {
    fn url(&self, path: &str) -> Result<String, AiMuxError> {
        OpenAIModelConfig::url(self, path)
    }

    async fn request(
        &self,
        url: &str,
        options: &DecisionCallOptions,
    ) -> Result<aimux_provider_utils::HttpRequest, AiMuxError> {
        let headers = self.request_headers(options.headers.as_ref()).await?;
        Ok(self.http_request(url.to_string(), headers, options))
    }
}

/// A native choice value: text or a Boolean.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum NativeValue {
    Text(String),
    Boolean(bool),
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderOptions {
    safety_identifier: Option<String>,
    #[serde(default)]
    images: Vec<DecisionImage>,
    /// Question id → option label → native value.
    #[serde(default)]
    choice_values: HashMap<String, HashMap<String, NativeValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScoreLevel {
    label: String,
    #[serde(default)]
    description: Option<String>,
}

fn text(input: Option<&DecisionInput>) -> Result<Option<&str>, AiMuxError> {
    match input {
        None => Ok(None),
        Some(DecisionInput::Text(text)) => Ok(Some(text)),
        Some(_) => Err(AiMuxError::UnsupportedFunctionality(
            "OpenAI decisions require text instructions and criteria descriptions".into(),
        )),
    }
}

fn score_level(level: Option<&DecisionInput>) -> Result<Value, AiMuxError> {
    let unsupported = || {
        AiMuxError::UnsupportedFunctionality(
            "OpenAI score levels require text or {label, description}".into(),
        )
    };
    let level = match level {
        Some(DecisionInput::Text(label)) => ScoreLevel {
            label: label.clone(),
            description: None,
        },
        Some(DecisionInput::Object(object)) => {
            serde_json::from_value(Value::Object(object.clone())).map_err(|_| unsupported())?
        }
        _ => return Err(unsupported()),
    };
    if level.label.trim().is_empty() {
        return Err(AiMuxError::invalid_argument(
            "OpenAI score level label cannot be blank",
        ));
    }
    let mut wire = json!({"label": level.label});
    if let Some(description) = level.description {
        wire["description"] = json!(description);
    }
    Ok(wire)
}

/// The request body, and each choice question's (label, native value) pairs
/// for reading the answers back.
struct Request {
    body: Value,
    values: HashMap<String, Vec<(String, NativeValue)>>,
}

fn request_body(model: &str, options: &DecisionCallOptions) -> Result<Request, AiMuxError> {
    let provider_options: ProviderOptions = match options
        .provider_options
        .as_ref()
        .and_then(|p| p.get("openai"))
    {
        None => ProviderOptions::default(),
        Some(openai) => serde_json::from_value(Value::Object(openai.clone())).map_err(|error| {
            AiMuxError::InvalidArgument {
                message: format!("OpenAI decision options: {error}"),
                cause: Some(ErrorCause::source(&error)),
            }
        })?,
    };
    let state_file_count = options
        .state
        .iter()
        .filter(|part| matches!(part, DecisionModelV4StatePart::File(_)))
        .count();
    if provider_options.images.len() + state_file_count > MAX_IMAGES {
        return Err(AiMuxError::invalid_argument("too many decision images"));
    }
    let input = build_input(&options.state, &provider_options.images)?;
    for (id, values) in &provider_options.choice_values {
        let Some(DecisionQuestion::Choice { criteria, .. }) = options.questions.get(id) else {
            return Err(AiMuxError::invalid_argument(format!(
                "OpenAI choiceValues name {id:?}, which is not a choice question"
            )));
        };
        if let Some(label) = values.keys().find(|label| !criteria.contains_key(*label)) {
            return Err(AiMuxError::invalid_argument(format!(
                "OpenAI choiceValues for {id:?} name an unknown option {label:?}"
            )));
        }
    }
    let mut questions = Vec::with_capacity(options.questions.len());
    let mut values = HashMap::new();
    for (id, question) in &options.questions {
        let mut wire = match question {
            DecisionQuestion::Box { .. } => {
                return Err(AiMuxError::UnsupportedFunctionality(
                    "OpenAI decisions do not support box questions".into(),
                ));
            }
            DecisionQuestion::Boolean {
                instructions,
                criteria,
            } => {
                if criteria.is_some() {
                    return Err(AiMuxError::UnsupportedFunctionality(
                        "OpenAI predicates do not accept true/false criteria".into(),
                    ));
                }
                json!({"type":"predicate", "instructions":text(instructions.as_ref())?})
            }
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => {
                if !(2..=255).contains(&criteria.len()) {
                    return Err(AiMuxError::invalid_argument(
                        "OpenAI choices require 2–255 options",
                    ));
                }
                let overrides = provider_options.choice_values.get(id);
                let native: Vec<(String, NativeValue)> = criteria
                    .keys()
                    .map(|label| {
                        let value = overrides
                            .and_then(|values| values.get(label))
                            .cloned()
                            .unwrap_or_else(|| NativeValue::Text(label.clone()));
                        (label.clone(), value)
                    })
                    .collect();
                let mut unique = HashSet::new();
                if !native.iter().all(|(_, value)| unique.insert(value)) {
                    return Err(AiMuxError::invalid_argument(format!(
                        "question {id:?} has duplicate native values"
                    )));
                }
                let choices = criteria
                    .values()
                    .zip(&native)
                    .map(|(description, (_, value))| {
                        let mut choice = json!({"value": value});
                        if let Some(description) = description {
                            choice["description"] = json!(text(Some(description))?);
                        }
                        Ok(choice)
                    })
                    .collect::<Result<Vec<Value>, AiMuxError>>()?;
                values.insert(id.clone(), native);
                json!({"type":"choice", "instructions":text(instructions.as_ref())?, "choices":choices})
            }
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => {
                let levels = criteria
                    .iter()
                    .map(|level| score_level(level.as_ref()))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut labels = HashSet::new();
                if levels.iter().any(|level| !labels.insert(&level["label"])) {
                    return Err(AiMuxError::invalid_argument(
                        "duplicate OpenAI score level label",
                    ));
                }
                json!({"type":"score", "instructions":text(instructions.as_ref())?, "levels":levels})
            }
        };
        wire["name"] = json!(id);
        questions.push(wire);
    }
    let mut body = json!({"model":model, "input":input, "questions":questions});
    if let Some(identifier) = provider_options.safety_identifier {
        if identifier.chars().count() > 128 {
            return Err(AiMuxError::invalid_argument(
                "safetyIdentifier exceeds 128 characters",
            ));
        }
        body["safety_identifier"] = json!(identifier);
    }
    Ok(Request { body, values })
}

fn build_input(
    state: &[DecisionModelV4StatePart],
    legacy_images: &[DecisionImage],
) -> Result<Value, AiMuxError> {
    if legacy_images.is_empty() {
        match state {
            [] => return Ok(json!("")),
            [DecisionModelV4StatePart::Text(part)] => return Ok(json!(part.text)),
            [DecisionModelV4StatePart::Json { value }] => {
                return Ok(json!(serde_json::to_string(value)?));
            }
            _ => {}
        }
    }

    let validate_detail = |detail: &str| {
        if !matches!(detail, "low" | "high" | "auto" | "original") {
            return Err(AiMuxError::invalid_argument("invalid OpenAI image detail"));
        }
        Ok(())
    };
    let mut content = Vec::new();
    for image in legacy_images {
        let inline = inline_image(image)?;
        let mut part = json!({"type": "input_image", "image_url": inline.data_url});
        if let Some(detail) = &image.detail {
            validate_detail(detail)?;
            part["detail"] = json!(detail);
        }
        content.push(part);
    }
    for part in state {
        match part {
            DecisionModelV4StatePart::Text(part) => {
                content.push(json!({"type": "input_text", "text": part.text}));
            }
            DecisionModelV4StatePart::Json { value } => {
                content.push(json!({"type": "input_text", "text": serde_json::to_string(value)?}));
            }
            DecisionModelV4StatePart::File(file) => {
                if aimux_provider_utils::get_top_level_media_type(&file.media_type) != "image" {
                    return Err(AiMuxError::UnsupportedFunctionality(format!(
                        "'Decision file media type: {}' functionality not supported.",
                        file.media_type
                    )));
                }
                let image_url = match &file.data {
                    FileData::Url { url, .. } => url.clone(),
                    FileData::Data { .. } => {
                        let image = state_file_to_decision_image(file, None)?;
                        inline_image(&image)?.data_url
                    }
                    FileData::Reference { .. } | FileData::Text { .. } => {
                        return Err(AiMuxError::UnsupportedFunctionality(
                            "OpenAI decisions require inline image data or URLs for file state parts"
                                .into(),
                        ));
                    }
                };
                let mut wire = json!({"type": "input_image", "image_url": image_url});
                if let Some(detail) = file
                    .provider_options
                    .as_ref()
                    .and_then(|opts| opts.get("openai"))
                    .and_then(|openai| openai.get("detail"))
                    .and_then(Value::as_str)
                {
                    validate_detail(detail)?;
                    wire["detail"] = json!(detail);
                }
                content.push(wire);
            }
        }
    }
    Ok(json!([{"role": "user", "content": content}]))
}

#[derive(Deserialize)]
struct WireAnswer {
    name: String,
    #[serde(flatten)]
    answer: WireAnswerKind,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireAnswerKind {
    Predicate {
        probability: f64,
    },
    Choice {
        choice: NativeValue,
        confidence: f64,
        probabilities: Vec<ChoiceProbability>,
    },
    Score {
        score: f64,
        confidence: f64,
        probabilities: Vec<ScoreProbability>,
    },
    Refusal,
}

#[derive(Deserialize)]
struct ChoiceProbability {
    value: NativeValue,
    probability: f64,
}

#[derive(Deserialize)]
struct ScoreProbability {
    value: usize,
    label: String,
    probability: f64,
}

#[derive(Deserialize)]
struct WireResponse {
    model: String,
    answers: Vec<WireAnswer>,
    usage: Option<Value>,
}

fn convert_response(
    data: WireResponse,
    raw: Value,
    headers: HashMap<String, String>,
    request: &DecisionCallOptions,
    values: &HashMap<String, Vec<(String, NativeValue)>>,
) -> Result<DecisionResult, AiMuxError> {
    let mismatch = || invalid("OpenAI decision answers do not match the request");
    if data.model.trim().is_empty() || data.answers.len() != request.questions.len() {
        return Err(mismatch());
    }
    let mut by_name = HashMap::new();
    let mut extras = Map::new();
    for wire in data.answers {
        let question = request.questions.get(&wire.name).ok_or_else(mismatch)?;
        let answer = match (question, wire.answer) {
            (_, WireAnswerKind::Refusal) => DecisionAnswer::Refusal,
            (DecisionQuestion::Boolean { .. }, WireAnswerKind::Predicate { probability }) => {
                DecisionAnswer::Boolean { probability }
            }
            (
                DecisionQuestion::Choice { .. },
                WireAnswerKind::Choice {
                    choice,
                    confidence,
                    probabilities,
                },
            ) => {
                let native = &values[&wire.name];
                let label_of = |value: &NativeValue| {
                    native
                        .iter()
                        .find(|(_, native)| native == value)
                        .map(|(label, _)| label.clone())
                        .ok_or_else(mismatch)
                };
                let selected = label_of(&choice)?;
                let mut distribution = IndexMap::new();
                for entry in probabilities {
                    if distribution
                        .insert(label_of(&entry.value)?, entry.probability)
                        .is_some()
                    {
                        return Err(mismatch());
                    }
                }
                let mut extra = json!({"confidence": confidence});
                if let Some(typed) = request
                    .provider_options
                    .as_ref()
                    .and_then(|p| p.get("openai"))
                    .and_then(|openai| openai.get("choiceValues"))
                    .and_then(|values| values.get(&wire.name))
                    && typed.get(&selected).is_some()
                {
                    extra["value"] = json!(choice);
                }
                extras.insert(wire.name.clone(), extra);
                DecisionAnswer::Choice {
                    choice: selected,
                    probabilities: Some(distribution),
                }
            }
            (
                DecisionQuestion::Score { criteria, .. },
                WireAnswerKind::Score {
                    score,
                    confidence,
                    probabilities,
                },
            ) => {
                if probabilities.len() != criteria.len() {
                    return Err(mismatch());
                }
                let mut distribution = vec![None; criteria.len()];
                for entry in probabilities {
                    let Some(level) = criteria.get(entry.value) else {
                        return Err(mismatch());
                    };
                    if score_level(level.as_ref())?["label"] != entry.label
                        || distribution[entry.value]
                            .replace(entry.probability)
                            .is_some()
                    {
                        return Err(mismatch());
                    }
                }
                let distribution = distribution
                    .into_iter()
                    .enumerate()
                    .map(|(index, probability)| Some((index.to_string(), probability?)))
                    .collect::<Option<IndexMap<_, _>>>()
                    .ok_or_else(mismatch)?;
                extras.insert(wire.name.clone(), json!({"confidence": confidence}));
                DecisionAnswer::Score {
                    score,
                    probabilities: Some(distribution),
                }
            }
            _ => return Err(mismatch()),
        };
        if by_name.insert(wire.name, answer).is_some() {
            return Err(mismatch());
        }
    }
    let answers = request
        .questions
        .keys()
        .map(|id| Some((id.clone(), by_name.remove(id)?)))
        .collect::<Option<IndexMap<_, _>>>()
        .ok_or_else(mismatch)?;
    // Usage is observational metadata. Missing or inconsistent counters must
    // not discard valid decisions; unknown counts stay unset.
    let count = |key: &str| {
        data.usage
            .as_ref()
            .and_then(|usage| usage[key].as_u64())
            .and_then(|n| u32::try_from(n).ok())
    };
    let usage = data.usage.as_ref().map(|_| DecisionUsage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
    });
    // Checked here as well as in `decide`, so a wrong answer keeps the
    // exchange's HTTP context.
    validate_decision_answers(&request.questions, &answers, None)?;
    Ok(DecisionResult {
        answers,
        rounding: None,
        usage,
        warnings: Vec::new(),
        provider_metadata: Some(provider_metadata(
            "openai",
            DecisionProbabilitySource::Native,
            extras,
        )),
        response: Some(response_info(Some(&data.model), headers, raw)),
    })
}

#[async_trait]
impl DecisionModel for OpenAIDecisionModel {
    fn provider(&self) -> &str {
        "openai"
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::LANGUAGE_MODEL
    }
    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let Request { body, values } = request_body(&self.model_id, options)?;
        let url = self.config.url("/decisions")?;
        crate::decision::support::post(&self.config, options, &url, body, |raw, headers| {
            let data = serde_json::from_value(raw.clone()).map_err(|e| {
                AiMuxError::InvalidResponseData {
                    message: format!("OpenAI decisions: {e}"),
                    cause: Some(ErrorCause::source(&e)),
                }
            })?;
            convert_response(data, raw, headers, options, &values)
        })
        .await
    }
}
