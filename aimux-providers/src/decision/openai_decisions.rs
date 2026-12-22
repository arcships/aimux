//! Shared OpenAI `/v1/decisions` wire codec, reused by OpenAI, Azure,
//! vLLM (`protocol: "decisions"`), and OpenAI-compatible endpoints.
use std::collections::{HashMap, HashSet};

use aimux_provider::AiMuxError;
use aimux_provider::ErrorCause;
use aimux_provider::decision_model::*;
use aimux_provider::shared::FileData;
use async_trait::async_trait;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::support::{
    self, DecisionConfig, DecisionImage, DecisionProbabilitySource, inline_image, invalid,
    provider_metadata, response_info, state_file_to_decision_image,
    unsupported_native_call_warnings,
};

/// The OpenAI Decisions API accepts at most this many images per request.
const MAX_IMAGES: usize = 128;

/// Shared model wrapper for providers whose native decision endpoint speaks
/// the OpenAI `/v1/decisions` protocol (`openai`, `azure`).
pub(crate) struct OpenAIDecisionsModel {
    provider_name: String,
    display_name: String,
    config: DecisionConfig,
    model_id: String,
}

impl OpenAIDecisionsModel {
    /// Create a `/v1/decisions` model parameterized by provider identity.
    ///
    /// # Errors
    /// Rejects an empty or whitespace-only model ID.
    pub(crate) fn new(
        provider_name: &str,
        display_name: &str,
        model_id: &str,
        config: DecisionConfig,
    ) -> Result<Self, AiMuxError> {
        if model_id.trim().is_empty() {
            return Err(AiMuxError::invalid_argument(
                "decision model ID cannot be empty",
            ));
        }
        Ok(Self {
            provider_name: provider_name.into(),
            display_name: display_name.into(),
            config,
            model_id: model_id.into(),
        })
    }
}

#[async_trait]
impl DecisionModel for OpenAIDecisionsModel {
    fn provider(&self) -> &str {
        &self.provider_name
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::LANGUAGE_MODEL
    }
    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let provider_options = support::options(options, &self.provider_name)?;
        decide(
            &self.provider_name,
            &self.display_name,
            &self.model_id,
            &self.config,
            options,
            provider_options,
        )
        .await
    }
}

/// Execute one `/v1/decisions` call against `config` using pre-extracted
/// `provider_options` (callers that dispatch by `protocol` strip `"protocol"`
/// before passing the remaining options here).
pub(crate) async fn decide(
    provider: &str,
    display: &str,
    model_id: &str,
    config: &DecisionConfig,
    options: &DecisionCallOptions,
    provider_options: Map<String, Value>,
) -> Result<DecisionResult, AiMuxError> {
    let codec = Codec { provider, display };
    let Request { body, values } = codec.request_body(model_id, options, provider_options)?;
    let url = config.url("/decisions")?;
    support::post(config, options, &url, body, |raw, headers| {
        let data =
            serde_json::from_value(raw.clone()).map_err(|e| AiMuxError::InvalidResponseData {
                message: format!("{display} decisions: {e}"),
                cause: Some(ErrorCause::source(&e)),
            })?;
        codec.convert_response(data, raw, headers, options, &values)
    })
    .await
}

#[derive(Clone, Copy)]
struct Codec<'a> {
    provider: &'a str,
    display: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum NativeValue {
    Text(String),
    Boolean(bool),
}

struct ChoiceMapping {
    label: String,
    value: NativeValue,
    explicit_override: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderOptions {
    safety_identifier: Option<String>,
    #[serde(default)]
    images: Vec<DecisionImage>,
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

struct Request {
    body: Value,
    values: HashMap<String, Vec<ChoiceMapping>>,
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

impl Codec<'_> {
    fn text_input<'a>(
        &self,
        input: Option<&'a DecisionInput>,
    ) -> Result<Option<&'a str>, AiMuxError> {
        match input {
            None => Ok(None),
            Some(DecisionInput::Text(text)) => Ok(Some(text)),
            Some(_) => Err(AiMuxError::UnsupportedFunctionality(format!(
                "{} decisions require text instructions and criteria descriptions",
                self.display
            ))),
        }
    }

    fn required_instructions<'a>(
        &self,
        id: &str,
        input: Option<&'a DecisionInput>,
    ) -> Result<&'a str, AiMuxError> {
        self.text_input(input)?.ok_or_else(|| {
            AiMuxError::invalid_argument(format!(
                "{} decision question {id:?} requires text instructions",
                self.display
            ))
        })
    }

    fn score_level(&self, level: Option<&DecisionInput>) -> Result<Value, AiMuxError> {
        let unsupported = || {
            AiMuxError::UnsupportedFunctionality(format!(
                "{} score levels require text or {{label, description}}",
                self.display
            ))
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
            return Err(AiMuxError::invalid_argument(format!(
                "{} score level label cannot be blank",
                self.display
            )));
        }
        let mut wire = json!({"label": level.label});
        if let Some(description) = level.description {
            wire["description"] = json!(description);
        }
        Ok(wire)
    }

    fn encode_input(
        &self,
        state: &[DecisionModelV4StatePart],
        legacy_images: &[DecisionImage],
    ) -> Result<Value, AiMuxError> {
        let state_file_count = state
            .iter()
            .filter(|part| matches!(part, DecisionModelV4StatePart::File(_)))
            .count();
        if legacy_images.len() + state_file_count > MAX_IMAGES {
            return Err(AiMuxError::invalid_argument("too many decision images"));
        }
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
                return Err(AiMuxError::invalid_argument(format!(
                    "invalid {} image detail",
                    self.display
                )));
            }
            Ok(())
        };
        let mut content = Vec::with_capacity(legacy_images.len() + state.len());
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
                    content
                        .push(json!({"type": "input_text", "text": serde_json::to_string(value)?}));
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
                            return Err(AiMuxError::UnsupportedFunctionality(format!(
                                "{} decisions require inline image data or URLs for file state parts",
                                self.display
                            )));
                        }
                    };
                    let mut wire = json!({"type": "input_image", "image_url": image_url});
                    if let Some(detail) = file
                        .provider_options
                        .as_ref()
                        .and_then(|opts| opts.get(self.provider).or_else(|| opts.get("openai")))
                        .and_then(|p| p.get("detail"))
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

    fn request_body(
        &self,
        model: &str,
        options: &DecisionCallOptions,
        raw_provider_options: Map<String, Value>,
    ) -> Result<Request, AiMuxError> {
        let provider_options: ProviderOptions =
            serde_json::from_value(Value::Object(raw_provider_options)).map_err(|error| {
                AiMuxError::InvalidArgument {
                    message: format!("{} decision options: {error}", self.display),
                    cause: Some(ErrorCause::source(&error)),
                }
            })?;
        let input = self.encode_input(&options.state, &provider_options.images)?;
        for (id, values) in &provider_options.choice_values {
            let Some(DecisionQuestion::Choice { criteria, .. }) = options.questions.get(id) else {
                return Err(AiMuxError::invalid_argument(format!(
                    "{} choiceValues name {id:?}, which is not a choice question",
                    self.display
                )));
            };
            if let Some(label) = values.keys().find(|label| !criteria.contains_key(*label)) {
                return Err(AiMuxError::invalid_argument(format!(
                    "{} choiceValues for {id:?} name an unknown option {label:?}",
                    self.display
                )));
            }
        }
        let mut questions = Vec::with_capacity(options.questions.len());
        let mut values = HashMap::new();
        for (id, question) in &options.questions {
            let mut wire = self.encode_question(
                id,
                question,
                provider_options.choice_values.get(id),
                &mut values,
            )?;
            wire["name"] = json!(id);
            questions.push(wire);
        }
        let mut body = json!({"model": model, "input": input, "questions": questions});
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

    fn encode_question(
        &self,
        id: &str,
        question: &DecisionQuestion,
        overrides: Option<&HashMap<String, NativeValue>>,
        values: &mut HashMap<String, Vec<ChoiceMapping>>,
    ) -> Result<Value, AiMuxError> {
        match question {
            DecisionQuestion::Box { .. } => Err(AiMuxError::UnsupportedFunctionality(format!(
                "{} decisions do not support box questions",
                self.display
            ))),
            DecisionQuestion::Boolean {
                instructions,
                criteria,
            } => {
                if criteria.is_some() {
                    return Err(AiMuxError::UnsupportedFunctionality(format!(
                        "{} predicates do not accept true/false criteria",
                        self.display
                    )));
                }
                let instructions = self.required_instructions(id, instructions.as_ref())?;
                Ok(json!({"type": "predicate", "instructions": instructions}))
            }
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => {
                if !(2..=255).contains(&criteria.len()) {
                    return Err(AiMuxError::invalid_argument(format!(
                        "{} choices require 2–255 options",
                        self.display
                    )));
                }
                let instructions = self.required_instructions(id, instructions.as_ref())?;
                let native: Vec<ChoiceMapping> = criteria
                    .keys()
                    .map(|label| match overrides.and_then(|map| map.get(label)) {
                        Some(value) => ChoiceMapping {
                            label: label.clone(),
                            value: value.clone(),
                            explicit_override: true,
                        },
                        None => ChoiceMapping {
                            label: label.clone(),
                            value: NativeValue::Text(label.clone()),
                            explicit_override: false,
                        },
                    })
                    .collect();
                let mut unique = HashSet::new();
                if !native.iter().all(|entry| unique.insert(&entry.value)) {
                    return Err(AiMuxError::invalid_argument(format!(
                        "question {id:?} has duplicate native values"
                    )));
                }
                let choices = criteria
                    .values()
                    .zip(&native)
                    .map(|(description, mapping)| {
                        let mut choice = json!({"value": mapping.value});
                        if let Some(description) = self.text_input(description.as_ref())? {
                            choice["description"] = json!(description);
                        }
                        Ok(choice)
                    })
                    .collect::<Result<Vec<Value>, AiMuxError>>()?;
                values.insert(id.to_owned(), native);
                Ok(json!({"type": "choice", "instructions": instructions, "choices": choices}))
            }
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => {
                let instructions = self.required_instructions(id, instructions.as_ref())?;
                let levels = criteria
                    .iter()
                    .map(|level| self.score_level(level.as_ref()))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut labels = HashSet::new();
                if levels.iter().any(|level| !labels.insert(&level["label"])) {
                    return Err(AiMuxError::invalid_argument(format!(
                        "duplicate {} score level label",
                        self.display
                    )));
                }
                Ok(json!({"type": "score", "instructions": instructions, "levels": levels}))
            }
        }
    }

    fn convert_response(
        &self,
        data: WireResponse,
        raw: Value,
        headers: HashMap<String, String>,
        request: &DecisionCallOptions,
        values: &HashMap<String, Vec<ChoiceMapping>>,
    ) -> Result<DecisionResult, AiMuxError> {
        let mismatch = || {
            invalid(format!(
                "{} decision answers do not match the request",
                self.display
            ))
        };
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
                    let native = values.get(&wire.name).ok_or_else(mismatch)?;
                    let find = |v: &NativeValue| {
                        native.iter().find(|e| &e.value == v).ok_or_else(mismatch)
                    };
                    let selected = find(&choice)?;
                    let mut distribution = IndexMap::new();
                    for entry in probabilities {
                        let label = find(&entry.value)?.label.clone();
                        if distribution.insert(label, entry.probability).is_some() {
                            return Err(mismatch());
                        }
                    }
                    let mut extra = json!({"confidence": confidence});
                    if selected.explicit_override {
                        extra["value"] = json!(choice);
                    }
                    extras.insert(wire.name.clone(), extra);
                    DecisionAnswer::Choice {
                        choice: selected.label.clone(),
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
                        let level = criteria.get(entry.value).ok_or_else(mismatch)?;
                        let slot = distribution.get_mut(entry.value).ok_or_else(mismatch)?;
                        if self.score_level(level.as_ref())?["label"] != entry.label
                            || slot.replace(entry.probability).is_some()
                        {
                            return Err(mismatch());
                        }
                    }
                    let distribution = distribution
                        .into_iter()
                        .enumerate()
                        .map(|(i, p)| Some((i.to_string(), p?)))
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
        let count = |key: &str| {
            data.usage
                .as_ref()
                .and_then(|u| u[key].as_u64())
                .and_then(|n| u32::try_from(n).ok())
        };
        let usage = data.usage.as_ref().map(|_| DecisionUsage {
            input_tokens: count("input_tokens"),
            output_tokens: count("output_tokens"),
        });
        validate_decision_answers(&request.questions, &answers, None)?;
        Ok(DecisionResult {
            answers,
            rounding: None,
            usage,
            warnings: unsupported_native_call_warnings(request, self.provider),
            provider_metadata: Some(provider_metadata(
                self.provider,
                DecisionProbabilitySource::Native,
                extras,
            )),
            response: Some(response_info(Some(&data.model), headers, raw)),
        })
    }
}
