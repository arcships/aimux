//! Runtime and OpenAI-compatible decision endpoints driven by a static profile table.
use std::collections::HashMap;

use aimux_provider::AiMuxError;
use aimux_provider::ErrorCause;
use aimux_provider::decision_model::*;
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::support::{
    self, DecisionConfig, DecisionImage, DecisionProbabilitySource, ImageRestriction,
    ImageWireFormat, candidate_count, copy_options, encode_images, invalid,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecisionsDialect {
    None,
    OpenAI,
    Sglang,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScoringProtocol {
    None,
    SglangScore,
    VllmGenerativeScoring,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SystemOneEndpoint {
    Standard,
    Cloudflare,
}

/// Request limits checked before HTTP.
#[derive(Clone, Copy)]
struct Limits {
    max_images: Option<usize>,
    max_questions: Option<usize>,
    min_choices: usize,
    max_choices: Option<usize>,
    max_score_levels: Option<usize>,
}

impl Limits {
    const UNBOUNDED: Self = Self::new(None, None, 1, None, None);

    const fn new(
        max_images: Option<usize>,
        max_questions: Option<usize>,
        min_choices: usize,
        max_choices: Option<usize>,
        max_score_levels: Option<usize>,
    ) -> Self {
        Self {
            max_images,
            max_questions,
            min_choices,
            max_choices,
            max_score_levels,
        }
    }
}

/// Declarative per-runtime decision policy; unknown OpenAI-compatible
/// providers fall back to [`GENERIC_PROFILE`].
#[derive(Clone, Copy)]
struct RuntimeDecisionProfile {
    supported_question_types: &'static [DecisionQuestionType],
    limits: Limits,
    systemone_limits: Option<Limits>,
    laya_budget: bool,
    systemone_options: &'static [&'static str],
    image_wire: ImageWireFormat,
    image_restriction: ImageRestriction,
    systemone_endpoint: SystemOneEndpoint,
    body_limit_no_images: Option<usize>,
    body_limit_with_images: Option<usize>,
    check_vllm_skipped: bool,
    detect_x_label_mass: bool,
    extract_abstention: bool,
    decisions_dialect: DecisionsDialect,
    scoring_protocol: ScoringProtocol,
}

const GENERIC_PROFILE: RuntimeDecisionProfile = RuntimeDecisionProfile {
    supported_question_types: DecisionQuestionType::ALL,
    limits: Limits::UNBOUNDED,
    systemone_limits: None,
    laya_budget: false,
    systemone_options: &[],
    image_wire: ImageWireFormat::DataUrl,
    image_restriction: ImageRestriction::None,
    systemone_endpoint: SystemOneEndpoint::Standard,
    body_limit_no_images: None,
    body_limit_with_images: None,
    check_vllm_skipped: false,
    detect_x_label_mass: false,
    extract_abstention: false,
    decisions_dialect: DecisionsDialect::OpenAI,
    scoring_protocol: ScoringProtocol::None,
};

fn profile_for(provider: &str) -> RuntimeDecisionProfile {
    match provider {
        "ollama" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(None, Some(64), 2, None, None),
            systemone_options: &["keep_alive"],
            image_wire: ImageWireFormat::RawBase64,
            decisions_dialect: DecisionsDialect::None,
            ..GENERIC_PROFILE
        },
        "llamacpp" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(None, None, 2, None, Some(10)),
            decisions_dialect: DecisionsDialect::None,
            ..GENERIC_PROFILE
        },
        "localai" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(Some(8), Some(64), 2, None, None),
            systemone_options: &["keep_alive"],
            image_restriction: ImageRestriction::LocalAi,
            body_limit_no_images: Some(64 * 1024),
            body_limit_with_images: Some(16 * 1024 * 1024),
            decisions_dialect: DecisionsDialect::None,
            ..GENERIC_PROFILE
        },
        "laya" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(None, Some(64), 2, Some(100), Some(32)),
            laya_budget: true,
            systemone_options: &[
                "max_len",
                "head_max_len",
                "task",
                "lang",
                "lang_guess",
                "min_confidence",
            ],
            image_wire: ImageWireFormat::Unsupported,
            body_limit_no_images: Some(2 * 1024 * 1024),
            body_limit_with_images: Some(2 * 1024 * 1024),
            extract_abstention: true,
            decisions_dialect: DecisionsDialect::None,
            ..GENERIC_PROFILE
        },
        "vllm" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(None, None, 2, None, None),
            // SystemOne max choices is model/server-dependent (e.g. NemotronForDecision: 256,
            // Kanana-2-v-decide: 1024+); defer choice cap to the server while /v1/decisions
            // retains its 2..=255 protocol schema validation in openai_decisions.rs.
            systemone_limits: Some(Limits::new(None, Some(64), 2, None, Some(10))),
            systemone_options: &[
                "instructions",
                "chat_template_kwargs",
                "cache_salt",
                "joint",
                "audio",
                "videos",
            ],
            check_vllm_skipped: true,
            decisions_dialect: DecisionsDialect::OpenAI,
            scoring_protocol: ScoringProtocol::VllmGenerativeScoring,
            ..GENERIC_PROFILE
        },
        "sglang" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(None, None, 1, None, None),
            systemone_options: &["chat_template_kwargs", "read_kwargs"],
            image_wire: ImageWireFormat::UrlObjectWithDetail,
            detect_x_label_mass: true,
            decisions_dialect: DecisionsDialect::Sglang,
            scoring_protocol: ScoringProtocol::SglangScore,
            ..GENERIC_PROFILE
        },
        "cloudflare" | "cloudflare_workers_ai" => RuntimeDecisionProfile {
            supported_question_types: DecisionQuestionType::LANGUAGE_MODEL,
            limits: Limits::new(Some(4), Some(64), 2, Some(255), Some(10)),
            image_restriction: ImageRestriction::Cloudflare,
            systemone_endpoint: SystemOneEndpoint::Cloudflare,
            body_limit_no_images: Some(13 * 1024 * 1024),
            body_limit_with_images: Some(13 * 1024 * 1024),
            decisions_dialect: DecisionsDialect::None,
            ..GENERIC_PROFILE
        },
        _ => GENERIC_PROFILE,
    }
}

/// Decisions over an OpenAI-compatible runtime or gateway endpoint.
pub(crate) struct RuntimeDecisionModel {
    pub(crate) provider: String,
    pub(crate) config: DecisionConfig,
    pub(crate) model_id: String,
    profile: RuntimeDecisionProfile,
}

impl RuntimeDecisionModel {
    pub(crate) fn new(
        provider: &str,
        model_id: &str,
        config: DecisionConfig,
    ) -> Result<Self, AiMuxError> {
        if model_id.trim().is_empty() {
            return Err(AiMuxError::invalid_argument(
                "decision model ID cannot be empty",
            ));
        }
        Ok(Self {
            provider: provider.into(),
            config,
            model_id: model_id.into(),
            profile: profile_for(provider),
        })
    }

    pub(crate) fn scoring_protocol(&self) -> ScoringProtocol {
        self.profile.scoring_protocol
    }

    pub(crate) fn image_wire(&self) -> ImageWireFormat {
        self.profile.image_wire
    }

    pub(crate) fn image_restriction(&self) -> ImageRestriction {
        self.profile.image_restriction
    }

    fn preflight(
        &self,
        request: &DecisionCallOptions,
        images: &[DecisionImage],
        limits: &Limits,
    ) -> Result<(), AiMuxError> {
        let provider = self.provider();
        if !images.is_empty() && self.profile.image_wire == ImageWireFormat::Unsupported {
            return Err(AiMuxError::UnsupportedFunctionality(format!(
                "{provider} decisions do not accept images"
            )));
        }
        if let Some(max) = limits.max_images.filter(|max| images.len() > *max) {
            return Err(AiMuxError::invalid_argument(format!(
                "{provider} accepts at most {max} decision images"
            )));
        }
        if let Some(max) = limits
            .max_questions
            .filter(|max| request.questions.len() > *max)
        {
            return Err(AiMuxError::invalid_argument(format!(
                "{provider} accepts at most {max} decision questions"
            )));
        }
        for (id, question) in &request.questions {
            let within = match question {
                DecisionQuestion::Choice { criteria, .. } => {
                    criteria.len() >= limits.min_choices
                        && limits.max_choices.is_none_or(|max| criteria.len() <= max)
                }
                DecisionQuestion::Score { criteria, .. } => limits
                    .max_score_levels
                    .is_none_or(|max| criteria.len() <= max),
                DecisionQuestion::Box { .. } | DecisionQuestion::Boolean { .. } => true,
            };
            if !within {
                return Err(AiMuxError::invalid_argument(format!(
                    "question {id:?} exceeds {provider} criteria limits"
                )));
            }
        }
        Ok(())
    }

    fn systemone_request(
        &self,
        request: &DecisionCallOptions,
        wire_state: &Value,
        options: Map<String, Value>,
        images: &[DecisionImage],
    ) -> Result<(String, Value), AiMuxError> {
        let provider = self.provider();
        let mut body = super::systemone::request_body(&self.model_id, wire_state, request)?;
        if self.profile.laya_budget {
            let state_len = match wire_state {
                Value::String(text) => text.chars().count(),
                state => serde_json::to_string(state)?.chars().count(),
            };
            let count: usize = request.questions.values().map(candidate_count).sum();
            if state_len > 50_000 || count > 512 {
                return Err(AiMuxError::invalid_argument(
                    "Laya state exceeds 50,000 characters or questions exceed 512 total options",
                ));
            }
        }
        copy_options(&mut body, options, self.profile.systemone_options)?;
        encode_images(
            provider,
            self.profile.image_wire,
            self.profile.image_restriction,
            images,
            &mut body,
        )?;
        let url = self.systemone_endpoint_url(request, &mut body)?;
        let body_limit = if images.is_empty() {
            self.profile.body_limit_no_images
        } else {
            self.profile.body_limit_with_images
        };
        if body_limit.is_some_and(|limit| body.to_string().len() > limit) {
            return Err(AiMuxError::invalid_argument(format!(
                "{provider} decision request exceeds body limit"
            )));
        }
        Ok((url, body))
    }

    fn systemone_endpoint_url(
        &self,
        request: &DecisionCallOptions,
        body: &mut Value,
    ) -> Result<String, AiMuxError> {
        let base = self.config.base_url()?;
        let base = base.as_str();
        match self.profile.systemone_endpoint {
            SystemOneEndpoint::Cloudflare => {
                let model = self
                    .model_id
                    .strip_prefix("@cf/cloudflare/")
                    .unwrap_or(&self.model_id);
                if !matches!(model, "clef" | "clef-flash" | "clef-omni") {
                    return Err(AiMuxError::UnsupportedFunctionality(
                        "Cloudflare native decisions support clef, clef-flash and clef-omni".into(),
                    ));
                }
                if request.questions.keys().any(|id| {
                    id.is_empty()
                        || id.len() > 100
                        || !id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                }) {
                    return Err(AiMuxError::invalid_argument(
                        "Cloudflare question IDs require 1–100 ASCII letters, digits, _, . or -",
                    ));
                }
                body["model"] = json!(model);
                Ok(format!(
                    "{}/run/@cf/cloudflare/{model}",
                    base.strip_suffix("/v1").unwrap_or(base)
                ))
            }
            SystemOneEndpoint::Standard => Ok(format!("{base}/systemone")),
        }
    }

    fn systemone_response(
        &self,
        request: &DecisionCallOptions,
        raw: Value,
        headers: HashMap<String, String>,
    ) -> Result<DecisionResult, AiMuxError> {
        let provider = self.provider();
        let data = match self.profile.systemone_endpoint {
            SystemOneEndpoint::Cloudflare => {
                if raw.get("success") != Some(&json!(true)) {
                    return Err(invalid("Cloudflare decision request failed"));
                }
                raw.get("result")
                    .cloned()
                    .ok_or_else(|| invalid("Cloudflare omitted result"))?
            }
            SystemOneEndpoint::Standard => raw.clone(),
        };
        if self.profile.check_vllm_skipped {
            let skipped = data["answers"].as_object().and_then(|answers| {
                answers.iter().find_map(|(id, answer)| {
                    let why = data["diagnostics"]["skipped"].get(id)?;
                    answer.is_null().then_some((id, why))
                })
            });
            if let Some((id, why)) = skipped {
                return Err(invalid(format!(
                    "{provider} skipped question {id:?} ({why}); a decision must answer every question"
                )));
            }
        }
        let probability_source = if self.profile.detect_x_label_mass
            && data["answers"].as_object().is_some_and(|answers| {
                answers
                    .values()
                    .any(|answer| answer.get("x_label_mass").is_some())
            }) {
            DecisionProbabilitySource::LogitScoring
        } else {
            DecisionProbabilitySource::Native
        };
        let abstentions: Vec<(String, Value)> = self
            .profile
            .extract_abstention
            .then(|| data["answers"].as_object())
            .flatten()
            .into_iter()
            .flatten()
            .filter_map(|(id, ans)| {
                ans.get("abstention")
                    .filter(|v| !v.is_null())
                    .map(|v| (id.clone(), v.clone()))
            })
            .collect();
        let latency = raw.get("latency_ms").filter(|v| v.is_number()).cloned();
        let mut result = super::systemone::convert_response(
            request,
            serde_json::from_value(data).map_err(|e| AiMuxError::InvalidResponseData {
                message: format!("{provider} SystemOne: {e}"),
                cause: Some(ErrorCause::source(&e)),
            })?,
            raw,
            headers,
            super::systemone::ResponseProfile {
                provider,
                rounding: None,
                probability_source,
            },
        )?;
        let metadata = result
            .provider_metadata
            .get_or_insert_with(Default::default)
            .entry(provider.to_owned())
            .or_default();
        if !abstentions.is_empty()
            && let Some(map) = metadata
                .entry("answers")
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
        {
            for (id, abstention) in abstentions {
                if let Some(entry) = map
                    .entry(id)
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                {
                    entry.insert("abstention".into(), abstention);
                }
            }
        }
        if let Some(latency) = latency {
            metadata.insert("latencyMs".into(), latency);
        }
        Ok(result)
    }
}

#[async_trait]
impl DecisionModel for RuntimeDecisionModel {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        self.profile.supported_question_types
    }
    async fn do_decide(&self, request: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let mut options = support::options(request, self.provider())?;
        let protocol = options.remove("protocol").unwrap_or(json!("systemone"));
        match protocol.as_str() {
            Some("decisions") => match self.profile.decisions_dialect {
                DecisionsDialect::OpenAI => {
                    return super::openai_decisions::decide(
                        self.provider(),
                        self.provider(),
                        &self.model_id,
                        &self.config,
                        request,
                        options,
                    )
                    .await;
                }
                DecisionsDialect::Sglang => {
                    let (wire_state, state_images) =
                        support::extract_state_wire_and_images(&request.state)?;
                    let mut images = support::take_images(&mut options)?;
                    images.extend(state_images);
                    self.preflight(request, &images, &self.profile.limits)?;
                    return super::scoring::sglang_decisions(
                        self,
                        request,
                        &wire_state,
                        options,
                        &images,
                    )
                    .await;
                }
                DecisionsDialect::None => {}
            },
            Some(p)
                if matches!(
                    (p, self.profile.scoring_protocol),
                    ("score", ScoringProtocol::SglangScore)
                        | ("generative_scoring", ScoringProtocol::VllmGenerativeScoring)
                ) =>
            {
                let (_, state_images) = support::extract_state_wire_and_images(&request.state)?;
                let mut images = support::take_images(&mut options)?;
                images.extend(state_images);
                self.preflight(request, &images, &self.profile.limits)?;
                return super::scoring::score(self, request, options, &images).await;
            }
            Some("systemone") => {
                let (wire_state, state_images) =
                    support::extract_state_wire_and_images(&request.state)?;
                let mut images = support::take_images(&mut options)?;
                images.extend(state_images);
                self.preflight(request, &images, &self.profile.limits)?;
                if let Some(sys_limits) = &self.profile.systemone_limits {
                    self.preflight(request, &images, sys_limits)?;
                }
                let (url, body) = self.systemone_request(request, &wire_state, options, &images)?;
                return support::post(&self.config, request, &url, body, |raw, headers| {
                    self.systemone_response(request, raw, headers)
                })
                .await;
            }
            _ => {}
        }
        Err(AiMuxError::UnsupportedFunctionality(format!(
            "{} does not support decision protocol {protocol}",
            self.provider()
        )))
    }
}
