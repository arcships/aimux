use super::options::GOOGLE;
use aimux_provider::{
    error::AiMuxError,
    language_model::LanguageModel,
    language_model_message::{
        AssistantPart, FilePart, LanguageModelMessage, ToolPart, ToolResultContent,
        ToolResultOutput, UserPart,
    },
    options::{CallOptions, LanguageModelV4ToolChoice, ResponseFormat},
    result::{GenerateResult, StreamResult},
    shared::{FileBytes, FileData, SharedProviderOptions, StreamResponseInfo},
    stream_part::StreamPart,
    tool::{RawToolCall, Tool},
    types::{FinishReason, FinishReasonUnified, ProviderMetadata, Usage, Warning},
};
use aimux_provider_utils::{
    FetchFunction, HttpRequest, create_raw_event_source_response_handler, post_json_to_api,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap};

/// A streaming, stateless Gemini Interactions model charged against the signed-in user's plan.
pub struct GooglePerUserQuotaModel {
    pub(super) model: String,
    pub(super) url: String,
    pub(super) user_agent: String,
    pub(super) fetch: Option<FetchFunction>,
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    system_instruction: String,
    input: Vec<Step<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Function<'a>>,
    generation_config: Generation,
}

#[derive(Serialize)]
struct Generation {
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_summaries: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
}

#[derive(Serialize)]
struct Function<'a> {
    r#type: &'static str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    parameters: &'a Value,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Step<'a> {
    UserInput {
        content: Vec<Content<'a>>,
    },
    ModelOutput {
        content: Vec<Content<'a>>,
    },
    Thought {
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<&'a str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        summary: Vec<Content<'a>>,
    },
    FunctionCall {
        id: &'a str,
        name: &'a str,
        arguments: &'a Value,
    },
    FunctionResult {
        call_id: &'a str,
        name: &'a str,
        result: Output<'a>,
        is_error: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content<'a> {
    Text {
        text: &'a str,
    },
    Image {
        mime_type: &'a str,
        data: &'a FileBytes,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum Output<'a> {
    Text(Cow<'a, str>),
    Json(&'a Value),
    Parts(Vec<Content<'a>>),
}

fn file(part: &FilePart) -> Result<Content<'_>, AiMuxError> {
    match &part.data {
        FileData::Data { data } if part.media_type.starts_with("image/") => Ok(Content::Image {
            mime_type: &part.media_type,
            data,
        }),
        _ => Err(AiMuxError::invalid_prompt(
            "Google AI Ultra requires inline image data",
        )),
    }
}

fn signature(options: &Option<SharedProviderOptions>) -> Option<&str> {
    options
        .as_ref()?
        .get(GOOGLE)?
        .get("thoughtSignature")?
        .as_str()
}

impl<'a> Request<'a> {
    fn new(model: &'a str, options: &'a CallOptions) -> Result<Self, AiMuxError> {
        let mut instructions = Vec::new();
        let mut input = Vec::new();
        for message in &options.prompt {
            match message {
                LanguageModelMessage::System { content, .. } => instructions.push(content.as_str()),
                LanguageModelMessage::User { content, .. } => {
                    let parts = content
                        .iter()
                        .map(|p| match p {
                            UserPart::Text(t) => Ok(Content::Text { text: &t.text }),
                            UserPart::File(f) => file(f),
                        })
                        .collect::<Result<_, _>>()?;
                    input.push(Step::UserInput { content: parts });
                }
                LanguageModelMessage::Assistant { content, .. } => {
                    let mut signed = false;
                    for part in content {
                        match part {
                            AssistantPart::Text(t) => input.push(Step::ModelOutput {
                                content: vec![Content::Text { text: &t.text }],
                            }),
                            AssistantPart::Reasoning(t) => {
                                let sig = signature(&t.provider_options);
                                signed |= sig.is_some();
                                input.push(Step::Thought {
                                    signature: sig,
                                    summary: if t.text.is_empty() {
                                        vec![]
                                    } else {
                                        vec![Content::Text { text: &t.text }]
                                    },
                                });
                            }
                            AssistantPart::ToolCall(call) => {
                                if !signed {
                                    input.push(Step::Thought {
                                        signature: Some(
                                            signature(&call.provider_options)
                                                .unwrap_or("skip_thought_signature_validator"),
                                        ),
                                        summary: vec![],
                                    });
                                    signed = true;
                                }
                                input.push(Step::FunctionCall {
                                    id: &call.tool_call_id,
                                    name: &call.tool_name,
                                    arguments: &call.input,
                                });
                            }
                            _ => {
                                return Err(AiMuxError::invalid_prompt(
                                    "Unsupported Google AI Ultra assistant content",
                                ));
                            }
                        }
                    }
                }
                LanguageModelMessage::Tool { content, .. } => {
                    for part in content {
                        let ToolPart::ToolResult(call) = part else {
                            return Err(AiMuxError::invalid_prompt(
                                "Unsupported Google AI Ultra approval message",
                            ));
                        };
                        let (result, is_error) = match &call.output {
                            ToolResultOutput::Text { value, .. } => {
                                (Output::Text(value.as_str().into()), false)
                            }
                            ToolResultOutput::ErrorText { value, .. } => {
                                (Output::Text(value.as_str().into()), true)
                            }
                            ToolResultOutput::Json { value, .. } => (Output::Json(value), false),
                            ToolResultOutput::ErrorJson { value, .. } => {
                                (Output::Json(value), true)
                            }
                            ToolResultOutput::ExecutionDenied { reason, .. } => (
                                Output::Text(
                                    reason.as_deref().unwrap_or("Execution denied").into(),
                                ),
                                true,
                            ),
                            ToolResultOutput::Content { value, is_error } => {
                                let parts: Vec<_> = value
                                    .iter()
                                    .map(|p| match p {
                                        ToolResultContent::Text(t) => {
                                            Ok(Content::Text { text: &t.text })
                                        }
                                        ToolResultContent::File(f) => file(f),
                                        _ => Err(AiMuxError::invalid_prompt(
                                            "Unsupported Google AI Ultra tool output",
                                        )),
                                    })
                                    .collect::<Result<_, _>>()?;
                                let result = if parts
                                    .iter()
                                    .all(|part| matches!(part, Content::Text { .. }))
                                {
                                    Output::Text(
                                        parts
                                            .iter()
                                            .filter_map(|part| match part {
                                                Content::Text { text } => Some(*text),
                                                _ => None,
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                            .into(),
                                    )
                                } else {
                                    Output::Parts(parts)
                                };
                                (result, is_error.unwrap_or(false))
                            }
                        };
                        input.push(Step::FunctionResult {
                            call_id: &call.tool_call_id,
                            name: &call.tool_name,
                            result,
                            is_error,
                        });
                    }
                }
            }
        }
        let tools: Vec<_> = options
            .tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|tool| {
                let Tool::Function(f) = tool else {
                    return Err(AiMuxError::invalid_argument(
                        "Google AI Ultra expects local function tools",
                    ));
                };
                Ok(Function {
                    r#type: "function",
                    name: &f.name,
                    description: f.description.as_deref(),
                    parameters: &f.input_schema,
                })
            })
            .collect::<Result<_, _>>()?;
        let thinking_level = options
            .provider_options
            .as_ref()
            .and_then(|p| p.get(GOOGLE))
            .and_then(|p| p.get("thinkingConfig"))
            .and_then(|p| p.get("thinkingLevel"))
            .and_then(Value::as_str);
        let tool_choice = match &options.tool_choice {
            _ if tools.is_empty() => None,
            Some(LanguageModelV4ToolChoice::Auto) => Some("auto"),
            Some(LanguageModelV4ToolChoice::None) => Some("none"),
            Some(LanguageModelV4ToolChoice::Required) => Some("any"),
            Some(LanguageModelV4ToolChoice::Tool { .. }) => {
                return Err(AiMuxError::invalid_argument(
                    "Named tool choice is unsupported on the plan route",
                ));
            }
            None => None,
        };
        Ok(Self {
            model,
            store: false,
            stream: true,
            system_instruction: instructions.join("\n\n"),
            input,
            tools,
            generation_config: Generation {
                max_output_tokens: options.max_output_tokens,
                temperature: options.temperature,
                top_p: options.top_p,
                top_k: options.top_k,
                thinking_level: thinking_level.map(str::to_ascii_lowercase),
                thinking_summaries: thinking_level.map(|_| "auto"),
                tool_choice,
            },
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "event_type")]
enum Event {
    #[serde(rename = "step.start")]
    Start { index: u32, step: Start },
    #[serde(rename = "step.delta")]
    Delta { index: u32, delta: Delta },
    #[serde(rename = "step.stop")]
    Stop { index: u32 },
    #[serde(rename = "interaction.completed")]
    Complete { interaction: Completion },
    #[serde(rename = "error")]
    Error { error: ApiError },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Start {
    ModelOutput,
    Thought {
        signature: Option<String>,
    },
    FunctionCall {
        id: String,
        name: String,
    },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    Text {
        text: String,
    },
    ThoughtSummary {
        content: Text,
    },
    ThoughtSignature {
        signature: String,
    },
    #[serde(rename = "arguments_delta")]
    Arguments {
        arguments: String,
    },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
struct Text {
    text: String,
}
#[derive(Deserialize)]
struct ApiError {
    message: String,
}
#[derive(Deserialize)]
struct Completion {
    status: String,
    usage: Option<TokenUsage>,
}
#[derive(Deserialize)]
struct TokenUsage {
    total_input_tokens: Option<u64>,
    total_output_tokens: Option<u64>,
    total_cached_tokens: Option<u64>,
    total_thought_tokens: Option<u64>,
}
impl From<TokenUsage> for Usage {
    fn from(t: TokenUsage) -> Self {
        Usage {
            input_tokens: aimux_provider::types::InputTokenUsage::from_inclusive_total(
                t.total_input_tokens,
                t.total_cached_tokens,
                None,
            ),
            output_tokens: aimux_provider::types::OutputTokenUsage {
                total: t
                    .total_output_tokens
                    .map(|n| n.saturating_add(t.total_thought_tokens.unwrap_or(0))),
                text: t.total_output_tokens,
                reasoning: t.total_thought_tokens,
            },
            raw: None,
        }
    }
}

enum Block {
    Text,
    Thought(String),
    Call(RawToolCall),
    Other,
}

#[async_trait::async_trait]
impl LanguageModel for GooglePerUserQuotaModel {
    fn provider(&self) -> &str {
        "google-ai-ultra"
    }
    fn model_id(&self) -> &str {
        &self.model
    }
    async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        Err(AiMuxError::invalid_argument(
            "Google AI Ultra plan requires streaming",
        ))
    }
    async fn do_stream(&self, opts: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let bearer = opts
            .headers
            .as_ref()
            .and_then(|headers| {
                headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            })
            .map(|(_, v)| v)
            .filter(|v| {
                v.strip_prefix("Bearer ")
                    .is_some_and(|t| !t.trim().is_empty())
            })
            .ok_or_else(|| {
                AiMuxError::invalid_argument("Google AI Ultra requires a plan credential")
            })?;
        let headers = vec![
            ("Authorization".into(), bearer.clone()),
            ("User-Agent".into(), self.user_agent.clone()),
            ("Accept".into(), "text/event-stream".into()),
        ];
        let mut req = HttpRequest::new(&self.url, headers, opts).generation_for(opts);
        req.fetch = self.fetch.clone();
        let body = serde_json::to_value(Request::new(&self.model, opts)?)
            .map_err(|_| AiMuxError::invalid_prompt("Invalid Google AI Ultra request"))?;
        let response = post_json_to_api(
            req,
            body,
            create_raw_event_source_response_handler(),
            super::google_failed_response_handler(),
        )
        .await?;
        let mut frames = response.value;
        let warnings = [
            ("stopSequences", opts.stop_sequences.is_some()),
            ("presencePenalty", opts.presence_penalty.is_some()),
            ("frequencyPenalty", opts.frequency_penalty.is_some()),
            ("seed", opts.seed.is_some()),
            (
                "responseFormat",
                matches!(opts.response_format, Some(ResponseFormat::Json { .. })),
            ),
        ]
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| Warning::Unsupported {
            feature: name.into(),
            details: None,
        })
        .collect();
        let stream = async_stream::try_stream! {
            yield StreamPart::StreamStart { warnings };
            let mut blocks = HashMap::new();
            let mut calls = Vec::new();
            let mut completed = false;
            while let Some(frame) = frames.next().await {
                let event: Event = serde_json::from_str(&frame?).map_err(|_| {
                    AiMuxError::invalid_argument("Malformed Gemini Interactions stream event")
                })?;
                match event {
                    Event::Start { index, step } => {
                        if blocks.contains_key(&index) {
                            Err(AiMuxError::invalid_argument("Duplicate Gemini step"))?;
                        }
                        let id = index.to_string();
                        let block = match step {
                            Start::ModelOutput => {
                                yield StreamPart::TextStart {
                                    id,
                                    provider_metadata: None,
                                };
                                Block::Text
                            }
                            Start::Thought { signature } => {
                                yield StreamPart::ReasoningStart {
                                    id,
                                    provider_metadata: None,
                                };
                                Block::Thought(signature.unwrap_or_default())
                            }
                            Start::FunctionCall { id, name } => {
                                yield StreamPart::ToolInputStart {
                                    id: id.clone(),
                                    tool_name: name.clone(),
                                    provider_executed: None,
                                    dynamic: None,
                                    title: None,
                                    provider_metadata: None,
                                };
                                Block::Call(RawToolCall {
                                    tool_call_id: id,
                                    tool_name: name,
                                    input: String::new(),
                                    provider_executed: None,
                                    dynamic: None,
                                    provider_metadata: None,
                                })
                            }
                            Start::Other => Block::Other,
                        };
                        blocks.insert(index, block);
                    }
                    Event::Delta { index, delta } => {
                        let block = blocks
                            .get_mut(&index)
                            .ok_or_else(|| AiMuxError::invalid_argument("Gemini delta without a step"))?;
                        let id = index.to_string();
                        match (block, delta) {
                            (Block::Text, Delta::Text { text }) => {
                                yield StreamPart::TextDelta {
                                    id,
                                    delta: text,
                                    provider_metadata: None,
                                }
                            }
                            (Block::Thought(_), Delta::ThoughtSummary { content }) => {
                                yield StreamPart::ReasoningDelta {
                                    id,
                                    delta: content.text,
                                    provider_metadata: None,
                                }
                            }
                            (Block::Thought(sig), Delta::ThoughtSignature { signature }) => {
                                sig.push_str(&signature)
                            }
                            (Block::Call(call), Delta::Arguments { arguments }) => {
                                call.input.push_str(&arguments);
                                yield StreamPart::ToolInputDelta {
                                    id: call.tool_call_id.clone(),
                                    delta: arguments,
                                    provider_metadata: None,
                                };
                            }
                            (Block::Other, _) | (_, Delta::Other) => {}
                            _ => Err(AiMuxError::invalid_argument(
                                "Gemini delta does not match its step",
                            ))?,
                        }
                    }
                    Event::Stop { index } => {
                        let id = index.to_string();
                        match blocks
                            .remove(&index)
                            .ok_or_else(|| AiMuxError::invalid_argument("Gemini stop without a step"))?
                        {
                            Block::Text => {
                                yield StreamPart::TextEnd {
                                    id,
                                    provider_metadata: None,
                                }
                            }
                            Block::Thought(sig) => {
                                let metadata = (!sig.is_empty()).then(|| {
                                    ProviderMetadata::from_iter([(
                                        GOOGLE.into(),
                                        serde_json::Map::from_iter([(
                                            "thoughtSignature".into(),
                                            Value::String(sig),
                                        )]),
                                    )])
                                });
                                yield StreamPart::ReasoningEnd {
                                    id,
                                    provider_metadata: metadata,
                                };
                            }
                            Block::Call(mut call) => {
                                if call.input.is_empty() {
                                    call.input = "{}".into();
                                }
                                if !serde_json::from_str::<Value>(&call.input).is_ok_and(|v| v.is_object())
                                {
                                    Err(AiMuxError::invalid_argument(
                                        "Invalid Gemini function arguments",
                                    ))?;
                                }
                                yield StreamPart::ToolInputEnd {
                                    id: call.tool_call_id.clone(),
                                    provider_metadata: None,
                                };
                                calls.push(call);
                            }
                            Block::Other => {}
                        }
                    }
                    Event::Complete { interaction } => {
                        if !blocks.is_empty() {
                            Err(AiMuxError::invalid_argument(
                                "Gemini completed with unfinished steps",
                            ))?;
                        }
                        let reason = match interaction.status.as_str() {
                            "completed" if calls.is_empty() => FinishReasonUnified::Stop,
                            "completed" | "requires_action" => FinishReasonUnified::ToolCalls,
                            "incomplete" => FinishReasonUnified::Length,
                            _ => Err(AiMuxError::invalid_argument(
                                "Google AI Ultra interaction failed",
                            ))?,
                        };
                        if matches!(reason, FinishReasonUnified::ToolCalls) {
                            for call in calls.drain(..) {
                                yield StreamPart::ToolCall(call);
                            }
                        }
                        yield StreamPart::Finish {
                            finish_reason: FinishReason {
                                unified: reason,
                                raw: Some(interaction.status),
                            },
                            usage: interaction.usage.map(Into::into).unwrap_or_default(),
                            provider_metadata: None,
                        };
                        completed = true;
                        break;
                    }
                    Event::Error { error } => Err(AiMuxError::invalid_argument(error.message))?,
                    Event::Other => {}
                }
            }
            if !completed {
                Err(AiMuxError::invalid_argument(
                    "Google AI Ultra stream ended without interaction.completed",
                ))?;
            }
        };
        Ok(StreamResult {
            stream: Box::pin(stream),
            request: None,
            response: Some(StreamResponseInfo {
                headers: Some(response.response_headers),
                body: None,
            }),
        })
    }
}
