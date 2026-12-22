//! Logit-scoring decision adapters: SGLang native `/v1/decisions`, SGLang
//! `/v1/score`, and vLLM `/generative_scoring`.
//!
//! Pre-encoded scoring options are camelCase as the public JSON is
//! (`modelRevision`, `tokenizerRevision`, `promptFormatVersion`,
//! `encoded.<id>.{promptTokenIds, labelTokenIds}`); the vendor request keeps
//! the vendor's field names.
use std::collections::{BTreeMap, HashMap, HashSet};

use aimux_provider::AiMuxError;
use aimux_provider::ErrorCause;
use aimux_provider::decision_model::*;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::runtime::{RuntimeDecisionModel, ScoringProtocol};
use super::support::{
    DecisionImage, DecisionProbabilitySource, candidate_count, copy_options, encode_images,
    invalid, post, provider_metadata, response_info, unsupported_native_call_warnings,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EncodedQuestion {
    prompt_token_ids: Vec<u32>,
    label_token_ids: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    encoded: BTreeMap<String, EncodedQuestion>,
    /// Provenance supplied by the encoder; no claim that aimux verified deployment.
    model_revision: String,
    tokenizer_revision: String,
    prompt_format_version: String,
    temperature: Option<f64>,
}

/// V4 answers from one candidate distribution per question, in request order.
pub(crate) fn result_from_distributions(
    request: &DecisionCallOptions,
    distributions: Vec<Vec<f64>>,
    model: &str,
    provider: &str,
    raw: Value,
    headers: HashMap<String, String>,
) -> Result<DecisionResult, AiMuxError> {
    if model.trim().is_empty() || distributions.len() != request.questions.len() {
        return Err(invalid(
            "decision scoring response has wrong model or row count",
        ));
    }
    let mut answers = IndexMap::new();
    for ((id, question), probabilities) in request.questions.iter().zip(distributions) {
        let answer = match question {
            DecisionQuestion::Boolean { .. } => {
                if probabilities.len() != 2
                    || probabilities
                        .iter()
                        .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
                    || (probabilities.iter().sum::<f64>() - 1.0).abs()
                        > f64::from(f32::EPSILON) * 2.0
                {
                    return Err(invalid(
                        "Boolean scoring requires a normalized yes/no distribution",
                    ));
                }
                DecisionAnswer::Boolean {
                    probability: probabilities[0],
                }
            }
            DecisionQuestion::Box { .. } => {
                return Err(invalid("box questions are not scored"));
            }
            DecisionQuestion::Choice { criteria, .. } => {
                if probabilities.len() != criteria.len() {
                    return Err(invalid("choice scoring row has wrong number of candidates"));
                }
                let best = probabilities
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))
                    .ok_or_else(|| invalid("empty distribution"))?
                    .0;
                DecisionAnswer::Choice {
                    choice: criteria
                        .get_index(best)
                        .map(|(label, _)| label.clone())
                        .unwrap_or_default(),
                    probabilities: Some(criteria.keys().cloned().zip(probabilities).collect()),
                }
            }
            DecisionQuestion::Score { .. } => DecisionAnswer::Score {
                score: probabilities
                    .iter()
                    .enumerate()
                    .map(|(i, p)| i as f64 * p)
                    .sum(),
                probabilities: Some(
                    probabilities
                        .into_iter()
                        .enumerate()
                        .map(|(i, p)| (i.to_string(), p))
                        .collect(),
                ),
            },
        };
        answers.insert(id.clone(), answer);
    }
    let tokens = |key: &str| {
        raw["usage"]
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| n.try_into().ok())
    };
    let usage = raw
        .get("usage")
        .filter(|usage| !usage.is_null())
        .map(|_| DecisionUsage {
            input_tokens: tokens("prompt_tokens"),
            output_tokens: tokens("completion_tokens"),
        });
    validate_decision_answers(&request.questions, &answers, None)?;
    Ok(DecisionResult {
        answers,
        rounding: None,
        usage,
        warnings: unsupported_native_call_warnings(request, provider),
        provider_metadata: Some(provider_metadata(
            provider,
            DecisionProbabilitySource::LogitScoring,
            Map::new(),
        )),
        response: Some(response_info(Some(model), headers, raw)),
    })
}

/// Execute SGLang's native `/v1/decisions` protocol.
pub(crate) async fn sglang_decisions(
    model: &RuntimeDecisionModel,
    request: &DecisionCallOptions,
    wire_state: &Value,
    options: Map<String, Value>,
    images: &[DecisionImage],
) -> Result<DecisionResult, AiMuxError> {
    let body = sglang_request(model, request, wire_state, options, images)?;
    let url = format!("{}/decisions", model.config.base_url()?);
    post(&model.config, request, &url, body, |raw, headers| {
        sglang_response(request, raw, headers)
    })
    .await
}

fn sglang_request(
    model: &RuntimeDecisionModel,
    request: &DecisionCallOptions,
    wire_state: &Value,
    options: Map<String, Value>,
    images: &[DecisionImage],
) -> Result<Value, AiMuxError> {
    let mut questions = Vec::with_capacity(request.questions.len());
    for (id, question) in &request.questions {
        let wire = match question {
            DecisionQuestion::Boolean {
                instructions,
                criteria,
            } => {
                let mut wire = json!({"id": id, "type": "yes_no", "question": instructions});
                if let Some(criteria) = criteria {
                    if let Some(Some(yes)) = &criteria.true_ {
                        wire["yes"] = serde_json::to_value(yes)?;
                    }
                    if let Some(Some(no)) = &criteria.false_ {
                        wire["no"] = serde_json::to_value(no)?;
                    }
                }
                wire
            }
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => {
                if criteria.len() < 2 {
                    return Err(AiMuxError::invalid_argument(
                        "SGLang decisions choices require at least 2 options",
                    ));
                }
                let options: Vec<_> = criteria
                    .iter()
                    .map(|(label, description)| {
                        let mut option = json!({"name": label});
                        if let Some(description) = description {
                            option["description"] = serde_json::to_value(description)?;
                        }
                        Ok(option)
                    })
                    .collect::<Result<Vec<_>, AiMuxError>>()?;
                json!({"id": id, "type": "choice", "question": instructions, "options": options})
            }
            DecisionQuestion::Box { .. } => {
                return Err(AiMuxError::invalid_argument(
                    "SGLang decisions do not support box questions",
                ));
            }
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => json!({"id": id, "type": "score", "question": instructions, "levels": criteria}),
        };
        questions.push(wire);
    }
    let mut body = json!({"model": model.model_id, "input": wire_state, "questions": questions});
    copy_options(
        &mut body,
        options,
        &[
            "temperature",
            "chat_template_kwargs",
            "prompt_format_version",
            "return_prompt_token_ids",
            "read_kwargs",
        ],
    )?;
    encode_images(
        model.provider(),
        model.image_wire(),
        model.image_restriction(),
        images,
        &mut body,
    )?;
    Ok(body)
}

fn sglang_response(
    request: &DecisionCallOptions,
    raw: Value,
    headers: HashMap<String, String>,
) -> Result<DecisionResult, AiMuxError> {
    let answers = raw["answers"]
        .as_object()
        .ok_or_else(|| invalid("missing SGLang answers"))?;
    if answers.len() != request.questions.len() {
        return Err(invalid("SGLang answer IDs do not match request"));
    }
    let mut distributions = Vec::with_capacity(request.questions.len());
    for (id, question) in &request.questions {
        let answer = answers
            .get(id)
            .ok_or_else(|| invalid("missing SGLang answer"))?;
        let (kind, labels): (&str, Vec<String>) = match question {
            DecisionQuestion::Box { .. } => {
                return Err(invalid("SGLang answers do not support box questions"));
            }
            DecisionQuestion::Boolean { .. } => ("yes_no", vec!["yes".into(), "no".into()]),
            DecisionQuestion::Choice { criteria, .. } => {
                ("choice", criteria.keys().cloned().collect())
            }
            DecisionQuestion::Score { criteria, .. } => (
                "score",
                (0..criteria.len()).map(|i| i.to_string()).collect(),
            ),
        };
        if answer["type"] != kind {
            return Err(invalid("wrong SGLang answer type"));
        }
        let p = answer["probabilities"]
            .as_object()
            .ok_or_else(|| invalid("missing SGLang probabilities"))?;
        if p.len() != labels.len() {
            return Err(invalid("wrong SGLang probability count"));
        }
        distributions.push(
            labels
                .iter()
                .map(|label| {
                    p.get(label)
                        .and_then(Value::as_f64)
                        .ok_or_else(|| invalid("missing SGLang candidate probability"))
                })
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    let model = raw["model"].as_str().unwrap_or_default().to_owned();
    let server = raw["answers"].clone();
    let mut result =
        result_from_distributions(request, distributions, &model, "sglang", raw, headers)?;
    for (id, answer) in &mut result.answers {
        match answer {
            DecisionAnswer::Choice { choice, .. } => {
                server
                    .get(id)
                    .and_then(|v| v.get("choice"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("missing SGLang choice"))?
                    .clone_into(choice);
            }
            DecisionAnswer::Score { score, .. } => {
                *score = server
                    .get(id)
                    .and_then(|v| v.get("score"))
                    .and_then(Value::as_f64)
                    .ok_or_else(|| invalid("missing SGLang score"))?;
            }
            DecisionAnswer::Box { .. }
            | DecisionAnswer::Refusal
            | DecisionAnswer::Boolean { .. } => {}
        }
    }
    validate_decision_answers(&request.questions, &result.answers, None)?;
    Ok(result)
}

pub(crate) async fn score(
    model: &RuntimeDecisionModel,
    request: &DecisionCallOptions,
    options: Map<String, Value>,
    images: &[DecisionImage],
) -> Result<DecisionResult, AiMuxError> {
    let options: Options = serde_json::from_value(Value::Object(options)).map_err(|e| {
        AiMuxError::InvalidArgument {
            message: format!("candidate scoring options: {e}"),
            cause: Some(ErrorCause::source(&e)),
        }
    })?;
    if !images.is_empty() {
        return Err(AiMuxError::UnsupportedFunctionality("pre-encoded scoring accepts text token IDs only; use the runtime's native decision endpoint for images".into()));
    }
    if [
        &options.model_revision,
        &options.tokenizer_revision,
        &options.prompt_format_version,
    ]
    .iter()
    .any(|s| s.trim().is_empty())
    {
        return Err(AiMuxError::invalid_argument(
            "candidate scoring requires modelRevision, tokenizerRevision and promptFormatVersion provenance",
        ));
    }
    let temperature = options.temperature.unwrap_or(1.0);
    if !temperature.is_finite()
        || temperature <= 0.0
        || (model.scoring_protocol() == ScoringProtocol::VllmGenerativeScoring
            && temperature != 1.0)
    {
        return Err(AiMuxError::invalid_argument(
            "scoring temperature must be positive; vLLM generative_scoring only supports 1",
        ));
    }
    if options.encoded.len() != request.questions.len() {
        return Err(AiMuxError::invalid_argument(
            "encoded questions must exactly match decision question IDs",
        ));
    }
    let mut encoded = Vec::new();
    for (id, question) in &request.questions {
        let entry = options
            .encoded
            .get(id)
            .ok_or_else(|| AiMuxError::invalid_argument(format!("missing encoding for {id}")))?;
        let count = candidate_count(question);
        if entry.prompt_token_ids.is_empty()
            || entry.label_token_ids.len() != count
            || entry.label_token_ids.iter().collect::<HashSet<_>>().len() != count
        {
            return Err(AiMuxError::invalid_argument(
                "each encoding requires a nonempty prompt and one distinct token ID per candidate",
            ));
        }
        encoded.push(entry);
    }
    let base = model.config.base_url()?;
    let base = base.as_str();
    if model.scoring_protocol() == ScoringProtocol::SglangScore {
        let body = json!({"model": model.model_id, "query": [], "items": encoded.iter().map(|e| &e.prompt_token_ids).collect::<Vec<_>>(), "label_token_ids": encoded.iter().map(|e| &e.label_token_ids).collect::<Vec<_>>(), "apply_softmax": true, "temperature": temperature, "return_token_logprobs": true});
        return post(
            &model.config,
            request,
            &format!("{base}/score"),
            body,
            |raw, headers| {
                let scores: Vec<Vec<f64>> =
                    serde_json::from_value(raw["scores"].clone()).map_err(|e| {
                        AiMuxError::InvalidResponseData {
                            message: format!("SGLang score matrix: {e}"),
                            cause: Some(ErrorCause::source(&e)),
                        }
                    })?;
                let response_model = raw["model"].as_str().unwrap_or_default().to_owned();
                result_from_distributions(
                    request,
                    scores,
                    &response_model,
                    model.provider(),
                    raw,
                    headers,
                )
            },
        )
        .await;
    }

    let url = format!(
        "{}/generative_scoring",
        base.strip_suffix("/v1").unwrap_or(base)
    );
    let mut distributions = Vec::new();
    let mut exchanges = Vec::new();
    let mut response_model: Option<String> = None;
    let mut input_tokens = Some(0_u32);
    let mut output_tokens = Some(0_u32);
    for entry in encoded {
        let mut distribution = Vec::new();
        for index in 0..entry.label_token_ids.len() {
            let mut labels = entry.label_token_ids.clone();
            labels.rotate_left(index);
            let body = json!({"model": model.model_id, "query": [], "items": [entry.prompt_token_ids], "label_token_ids": labels, "apply_softmax": true, "add_special_tokens": false});
            let (probability, raw, headers) =
                post(&model.config, request, &url, body, |raw, headers| {
                    let data = raw["data"]
                        .as_array()
                        .ok_or_else(|| invalid("vLLM scoring omitted data"))?;
                    let [first] = data.as_slice() else {
                        return Err(invalid("vLLM scoring returned wrong item indices"));
                    };
                    if first["index"] != 0 {
                        return Err(invalid("vLLM scoring returned wrong item indices"));
                    }
                    let probability = first["score"]
                        .as_f64()
                        .filter(|p| (0.0..=1.0).contains(p))
                        .ok_or_else(|| invalid("vLLM scoring returned invalid probability"))?;
                    let actual = raw["model"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| invalid("vLLM scoring omitted model"))?;
                    if response_model.as_deref().is_some_and(|m| m != actual) {
                        return Err(invalid("vLLM model changed between candidate reads"));
                    }
                    response_model = Some(actual.into());
                    Ok((probability, raw, headers))
                })
                .await?;
            let usage = &raw["usage"];
            input_tokens = add_usage(input_tokens, usage.get("prompt_tokens"));
            output_tokens = add_usage(output_tokens, usage.get("completion_tokens"));
            distribution.push(probability);
            exchanges.push(json!({"headers": headers, "body": raw}));
        }
        distributions.push(distribution);
    }
    let raw = json!({"exchanges": exchanges, "usage": {"prompt_tokens": input_tokens, "completion_tokens": output_tokens}});
    result_from_distributions(
        request,
        distributions,
        response_model.as_deref().unwrap_or_default(),
        model.provider(),
        raw,
        HashMap::new(),
    )
}

fn add_usage(total: Option<u32>, value: Option<&Value>) -> Option<u32> {
    total?.checked_add(value?.as_u64()?.try_into().ok()?)
}
