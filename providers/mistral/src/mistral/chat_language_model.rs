//! Mistral language model — implements `LanguageModel` trait.
//!
//! Mirrors the TS `mistral-chat-language-model.ts`. Key differences from the
//! OpenAI model:
//! - `content` in responses can be a string or an array of typed parts
//!   (text, thinking, image_url). Thinking parts are extracted as reasoning
//!   in streaming mode.
//! - Streamed tool calls are assembled by the shared `ChatToolCalls`.
//! - Usage supports `num_cached_tokens` / `prompt_tokens_details.cached_tokens`.
//! - Finish reasons include `model_length`.

use aimux_provider::tool::{RawToolCall, Tool};
use aimux_provider_utils::provider_support::shared::EndpointConfig;
use aimux_provider_utils::provider_support::stream::{
    ChatStreamTerminalState, ChatToolCalls, Controller, Emit, FINISH_ERROR, FINISH_INTERRUPTED,
    FINISH_OTHER, SseStreamEnd, StreamContext, StrictChatFlush, ToolCallDelta, strict_guard,
};

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::{CallOptions, LanguageModelV4ToolChoice, ResponseFormat};
use aimux_provider::result::{GenerateContent, GenerateResult, ReasoningOutput, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, ReasoningEffort, Usage, Warning};

use aimux_provider_utils::{
    SseFrame, Transformer, inject_json_instruction_into_messages, pipe_through,
};

use super::api_types::{ChatCompletionResponse, StreamChunk};
use super::convert_to_chat_messages::convert_prompt_to_mistral_messages;
use super::convert_usage::convert_usage;
use super::map_finish_reason::parse_finish_reason;
use super::prepare_tools::prepare_tools;

/// A Mistral language model.
pub struct MistralModel {
    model_id: String,
    config: EndpointConfig,
    generate_id: Arc<dyn Fn() -> String + Send + Sync>,
}

impl MistralModel {
    pub(crate) fn from_config(
        model_id: String,
        config: EndpointConfig,
        generate_id_fn: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    ) -> Self {
        Self {
            model_id,
            config,
            generate_id: generate_id_fn
                .unwrap_or_else(|| Arc::new(aimux_provider_utils::generate_id)),
        }
    }
}

// ── Content extraction helpers ───────────────────────────────────────────────

/// Extract text content from a Mistral `content` field (string or array).
///
/// When the content is an array, only `text` parts are joined; `thinking`,
/// `image_url`, and `reference` parts are skipped.
fn extract_text_content(content: &Option<Value>) -> Option<String> {
    match content {
        None => None,
        Some(Value::String(s)) => {
            if s.is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        Some(Value::Array(arr)) => {
            let text: String = arr
                .iter()
                .filter_map(|part| {
                    if part.get("type").and_then(|t| t.as_str()) == Some("text") {
                        part.get("text")
                            .and_then(|t| t.as_str())
                            .map(std::string::ToString::to_string)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("");
            if text.is_empty() { None } else { Some(text) }
        }
        _ => None,
    }
}

/// Extract the text chunks of one thinking part.
fn extract_reasoning_part(part: &Value) -> Option<String> {
    if part.get("type").and_then(Value::as_str) != Some("thinking") {
        return None;
    }
    let text: String = part
        .get("thinking")?
        .as_array()?
        .iter()
        .filter(|chunk| chunk.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|chunk| chunk.get("text").and_then(Value::as_str))
        .collect();
    (!text.is_empty()).then_some(text)
}

// ── LanguageModel impl ───────────────────────────────────────────────────────

#[async_trait]
impl LanguageModel for MistralModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    async fn supported_urls(&self) -> aimux_provider::language_model::SupportedUrls {
        self.config.supported_urls(&self.model_id)
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let mut warnings = request_warnings(options, &self.model_id);
        let body = exchange.transform_body(build_request_body(
            &self.model_id,
            options,
            false,
            &mut warnings,
        )?);
        let endpoint = exchange.url("/chat/completions");
        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(endpoint.clone(), options),
            body.clone(),
            aimux_provider_utils::create_json_response_handler(),
            super::error::mistral_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;
        let data: ChatCompletionResponse = resp.value;

        let choice = data
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| AiMuxError::invalid_response_data("no choices in response"))?;

        // Build content array.
        let mut content = Vec::new();

        if let Some(Value::Array(parts)) = &choice.message.content {
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("thinking") => {
                        if let Some(text) = extract_reasoning_part(part) {
                            content.push(GenerateContent::Reasoning(ReasoningOutput {
                                text,
                                provider_metadata: None,
                            }));
                        }
                    }
                    Some("text") => {
                        if let Some(text) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            content.push(GenerateContent::Text {
                                text: text.to_string(),
                                provider_metadata: None,
                            });
                        }
                    }
                    _ => {}
                }
            }
        } else if let Some(text) = extract_text_content(&choice.message.content) {
            content.push(GenerateContent::Text {
                text,
                provider_metadata: None,
            });
        }

        // Tool calls.
        if let Some(tool_calls) = choice.message.tool_calls {
            for tc in tool_calls {
                let input = tc.function.arguments;
                content.push(GenerateContent::ToolCall(RawToolCall {
                    tool_call_id: tc.id,
                    tool_name: tc.function.name,
                    input,
                    provider_executed: None,
                    dynamic: None,
                    provider_metadata: None,
                }));
            }
        }

        let finish_reason = choice
            .finish_reason
            .as_deref()
            .map(parse_finish_reason)
            .unwrap_or(FINISH_OTHER);

        let usage = convert_usage(&data.usage);

        Ok(GenerateResult {
            structured_output_text: None,
            content,
            finish_reason,
            usage,
            warnings,
            provider_metadata: None,
            response: Some(aimux_provider::shared::ResponseInfo {
                headers: Some(response_headers),
                body: resp.raw_value,
                ..aimux_provider_utils::create_language_model_response_metadata(
                    data.id,
                    data.model,
                    data.created.map(|secs| secs as f64),
                )
                .into()
            }),
            request: Some(aimux_provider::shared::RequestInfo { body: Some(body) }),
        })
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let mut warnings = request_warnings(options, &self.model_id);
        let body = exchange.transform_body(build_request_body(
            &self.model_id,
            options,
            true,
            &mut warnings,
        )?);
        let endpoint = exchange.url("/chat/completions");
        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(endpoint.clone(), options),
            body.clone(),
            aimux_provider_utils::create_framed_event_source_response_handler::<Value>(),
            super::error::mistral_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;

        let stream = pipe_through(
            resp.value,
            MistralChatStream::new(StreamContext {
                generate_id: self.generate_id.clone(),
                ..StreamContext::new(options, warnings, endpoint, &body, &response_headers)
            }),
        );

        Ok(strict_guard(
            StreamResult {
                stream: Box::pin(stream),
                request: Some(aimux_provider::shared::RequestInfo { body: Some(body) }),
                response: Some(aimux_provider::shared::StreamResponseInfo {
                    headers: Some(response_headers),
                    body: None,
                }),
            },
            options,
        ))
    }
}

/// The id of the (single) text block of a streamed response.
const TEXT_ID: &str = "0";

/// The `TransformStream` of the Mistral chat model's `doStream`.
#[derive(Default)]
struct MistralChatStream {
    /// Its id generator names reasoning blocks and id-less tool calls.
    ctx: StreamContext,
    tool_calls: ChatToolCalls,
    text_started: bool,
    /// The open reasoning block.
    reasoning_id: Option<String>,
    has_output: bool,
    sse_end: SseStreamEnd,
    final_usage: Usage,
    final_finish_reason: Option<FinishReason>,
    response_metadata_emitted: bool,
    /// An error part was enqueued: strict stream mode does not add a second
    /// error for the missing finish_reason.
    stream_errored: bool,
}

/// A chat stream with an empty request context and tool-call ids from
/// `generate_id`, for tests that drive it chunk by chunk.
#[cfg(feature = "test-support")]
pub fn chat_test_stream(
    generate_id: Arc<dyn Fn() -> String + Send + Sync>,
) -> impl Transformer<Input = Result<Value, AiMuxError>, Output = StreamPart> {
    aimux_provider_utils::provider_support::stream::testing::value_stream(MistralChatStream::new(
        StreamContext {
            generate_id,
            ..StreamContext::default()
        },
    ))
}

impl MistralChatStream {
    fn new(ctx: StreamContext) -> Self {
        Self {
            tool_calls: ChatToolCalls::new(ctx.generate_id.clone()),
            ctx,
            ..Self::default()
        }
    }

    /// Handle one parsed SSE `data:` payload.
    fn transform_chunk(&mut self, parsed: Value, controller: &mut Controller) {
        self.ctx.raw(&parsed, controller);

        if let Some(err_obj) = parsed.get("error").filter(|error| !error.is_null()) {
            self.stream_errored = true;
            controller.enqueue(StreamPart::Error {
                error: super::error::mistral_stream_error(
                    err_obj,
                    &self.ctx.url,
                    self.ctx.request_body.clone(),
                    self.ctx.response_headers.clone(),
                ),
            });
            return;
        }

        let chunk: StreamChunk = match serde_json::from_value(parsed) {
            Ok(c) => c,
            Err(e) => {
                self.stream_errored = true;
                controller.enqueue(StreamPart::Error { error: e.into() });
                return;
            }
        };

        // Emit ResponseMetadata from the first valid chunk.
        if !self.response_metadata_emitted {
            self.response_metadata_emitted = true;
            controller.enqueue(StreamPart::ResponseMetadata(
                aimux_provider_utils::create_language_model_response_metadata(
                    chunk.id.clone(),
                    chunk.model.clone(),
                    chunk.created.map(|secs| secs as f64),
                ),
            ));
        }

        // Update usage.
        if let Some(usage) = &chunk.usage {
            self.final_usage = convert_usage(usage);
        }

        // Upstream processes only the first choice.
        let Some(choice) = chunk.choices.into_iter().next() else {
            return;
        };

        // Reasoning content (from thinking parts in array content).
        for reasoning_delta in choice
            .delta
            .content
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(extract_reasoning_part)
        {
            if !reasoning_delta.is_empty() {
                self.has_output = true;
            }
            if self.reasoning_id.is_none() {
                // End any active text before starting reasoning.
                if self.text_started {
                    controller.text_end(TEXT_ID);
                    self.text_started = false;
                }
                let rid = (self.ctx.generate_id)();
                self.reasoning_id = Some(rid.clone());
                controller.reasoning_start(rid);
            }
            if let Some(ref rid) = self.reasoning_id {
                controller.reasoning_delta(rid.clone(), reasoning_delta);
            }
        }

        // Text content.
        if let Some(text_delta) = extract_text_content(&choice.delta.content)
            && !text_delta.is_empty()
        {
            self.has_output = true;
            if !self.text_started {
                // End reasoning before starting text.
                if let Some(rid) = self.reasoning_id.take() {
                    controller.reasoning_end(rid);
                }
                controller.text_start(TEXT_ID);
                self.text_started = true;
            }
            controller.text_delta(TEXT_ID, text_delta);
        }

        // Tool calls: assembled by the shared tracker.
        if let Some(tool_call_deltas) = choice.delta.tool_calls {
            for dtc in &tool_call_deltas {
                let delta = ToolCallDelta {
                    index: dtc.index,
                    id: dtc.id.as_deref(),
                    name: dtc.function.name.as_deref(),
                    arguments: dtc.function.arguments.as_deref(),
                    ..ToolCallDelta::default()
                };
                // A new call without a function name is invalid response
                // data, as in the AI SDK; the stream ends.
                if !self.tool_calls.delta(delta, controller) {
                    return;
                }
            }
        }

        // Finish reason.
        if let Some(reason) = choice.finish_reason {
            self.final_finish_reason = Some(parse_finish_reason(&reason));
        }
    }
}

impl Transformer for MistralChatStream {
    type Input = Result<SseFrame<Value>, AiMuxError>;
    type Output = StreamPart;

    fn start(&mut self, controller: &mut Controller) {
        self.ctx.start(controller);
    }

    fn transform(
        &mut self,
        event: Result<SseFrame<Value>, AiMuxError>,
        controller: &mut Controller,
    ) {
        match event {
            Ok(SseFrame::Data(parsed)) => self.transform_chunk(parsed, controller),
            Ok(SseFrame::Done) => self.sse_end = SseStreamEnd::Done,
            Ok(SseFrame::TruncatedFrame) => self.sse_end = SseStreamEnd::TruncatedFrame,
            Err(error) => {
                let recoverable = error.is_recoverable_stream_error();
                self.stream_errored = true;
                if recoverable {
                    self.ctx.raw(&Value::Null, controller);
                }
                controller.enqueue(StreamPart::Error { error });
                if !recoverable {
                    controller.terminate();
                }
            }
        }
    }

    fn flush(mut self, controller: &mut Controller) {
        if self.ctx.check_chat_stream_terminal(
            ChatStreamTerminalState {
                terminal_seen: self.final_finish_reason.is_some() || self.stream_errored,
                sse_end: self.sse_end,
                has_output: self.has_output,
                has_tool_calls: !self.tool_calls.is_empty(),
                has_incomplete_tool_arguments: self.tool_calls.has_incomplete_arguments(),
            },
            controller,
        ) == StrictChatFlush::Failed
        {
            return;
        }
        // Close any remaining open segments.
        if self.text_started {
            controller.text_end(TEXT_ID);
        }
        if let Some(rid) = self.reasoning_id.take() {
            controller.reasoning_end(rid);
        }

        self.tool_calls.finish(controller);

        controller.enqueue(StreamPart::Finish {
            // A clean end without the provider's completion signal is
            // interrupted; an errored stream without one is an error.
            finish_reason: match self.final_finish_reason {
                Some(reason) => reason,
                None if self.stream_errored => FINISH_ERROR,
                None => FINISH_INTERRUPTED,
            },
            usage: self.final_usage,
            provider_metadata: None,
        });
    }
}

// ── Request body ────────────────────────────────────────────────────────────

/// Convert `CallOptions` to a Mistral request body.
///
/// # Errors
/// Rejects invalid provider options and unsupported prompt parts.
pub fn build_request_body(
    model_id: &str,
    options: &CallOptions,
    stream: bool,
    warnings: &mut Vec<Warning>,
) -> Result<Value, AiMuxError> {
    let provider_options =
        super::chat_language_model_options::chat_options(options.provider_options.as_ref())?;
    let provider_options = provider_options.as_ref();
    let structured_outputs = provider_options
        .and_then(|o| o.structured_outputs)
        .unwrap_or(true);
    // Mistral's JSON object mode needs the instruction in the prompt
    // (@ai-sdk/mistral@4.0.55 mistral-chat-language-model.ts:171-181).
    let messages = match &options.response_format {
        Some(ResponseFormat::Json { schema, .. }) if !structured_outputs || schema.is_none() => {
            convert_prompt_to_mistral_messages(
                &inject_json_instruction_into_messages(
                    &options.prompt,
                    schema.as_ref(),
                    None,
                    None,
                ),
                warnings,
            )?
        }
        _ => convert_prompt_to_mistral_messages(&options.prompt, warnings)?,
    };

    let mut body = json!({
        "model": model_id,
        "messages": messages,
    });

    if stream {
        body["stream"] = json!(true);
    }

    if let Some(max_tokens) = options.max_output_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if let Some(temp) = options.temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(top_p) = options.top_p {
        body["top_p"] = json!(top_p);
    }
    if let Some(ref stop) = options.stop_sequences {
        body["stop"] = json!(stop);
    }
    if let Some(seed) = options.seed {
        body["random_seed"] = json!(seed);
    }
    if let Some(fp) = options.frequency_penalty {
        body["frequency_penalty"] = json!(fp);
    }
    if let Some(pp) = options.presence_penalty {
        body["presence_penalty"] = json!(pp);
    }

    // Response format — Mistral uses json_schema / json_object.
    if let Some(ref rf) = options.response_format {
        match rf {
            ResponseFormat::Text => {}
            ResponseFormat::Json {
                schema,
                name,
                description,
            } => {
                if schema.is_some() && structured_outputs {
                    let mut schema_obj = json!({});
                    if let Some(s) = schema {
                        schema_obj["schema"] = s.clone();
                    }
                    schema_obj["name"] =
                        json!(name.clone().unwrap_or_else(|| "response".to_string()));
                    if let Some(d) = description {
                        schema_obj["description"] = json!(d);
                    }
                    schema_obj["strict"] = json!(
                        provider_options
                            .and_then(|o| o.strict_json_schema)
                            .unwrap_or(false)
                    );
                    body["response_format"] = json!({
                        "type": "json_schema",
                        "json_schema": schema_obj,
                    });
                } else {
                    body["response_format"] = json!({ "type": "json_object" });
                }
            }
        }
    }

    if let Some(provider_options) = provider_options {
        if let Some(safe_prompt) = provider_options.safe_prompt {
            body["safe_prompt"] = json!(safe_prompt);
        }
        if let Some(limit) = &provider_options.document_image_limit {
            body["document_image_limit"] = json!(limit);
        }
        if let Some(limit) = &provider_options.document_page_limit {
            body["document_page_limit"] = json!(limit);
        }
        if let Some(key) = &provider_options.prompt_cache_key {
            body["prompt_cache_key"] = json!(key);
        }
    }
    if supports_reasoning_effort(model_id) {
        // The warnings of this mapping are reported by `request_warnings`.
        if let Some(effort) =
            resolve_reasoning_effort(model_id, options, provider_options, &mut Vec::new())
        {
            body["reasoning_effort"] = effort;
        }
    }

    // Preserve the empty tools array when the supplied tools are all unsupported.
    if let Some(tools) = options.tools.as_ref().filter(|tools| !tools.is_empty()) {
        let function_tools = Some(
            tools
                .iter()
                .filter_map(|t| match t {
                    Tool::Function(ft) => Some(ft.clone()),
                    Tool::Provider(_) => None,
                })
                .collect(),
        );
        let mut prepared = prepare_tools(&function_tools, options.tool_choice.as_ref());
        if prepared.tools.is_none() {
            prepared.tools = Some(Vec::new());
            prepared.tool_choice = options.tool_choice.as_ref().map(|choice| {
                json!(match choice {
                    LanguageModelV4ToolChoice::Auto => "auto",
                    LanguageModelV4ToolChoice::None => "none",
                    _ => "any",
                })
            });
        }
        body["tools"] = json!(prepared.tools);
        if let Some(choice) = prepared.tool_choice {
            body["tool_choice"] = choice;
        }
        if let Some(parallel) = provider_options.and_then(|o| o.parallel_tool_calls) {
            body["parallel_tool_calls"] = json!(parallel);
        }
    }
    Ok(body)
}

/// `resolvedReasoningEffort` of mistral-chat-language-model.ts for a model
/// that supports reasoning effort: the `reasoningEffort` provider option, else
/// the top-level reasoning level mapped to Mistral's efforts.
fn resolve_reasoning_effort(
    model_id: &str,
    options: &CallOptions,
    provider_options: Option<&super::chat_language_model_options::MistralChatOptions>,
    warnings: &mut Vec<Warning>,
) -> Option<Value> {
    let provider_options_effort = provider_options
        .and_then(|options| options.reasoning_effort)
        .map(super::chat_language_model_options::MistralReasoningEffort::as_str);
    // GLM-5.3 models accept only low, high and max, and cannot disable
    // reasoning (omitting the effort uses max); the other models accept none
    // and high.
    let effort_map: &[(ReasoningEffort, &str)] = if supports_low_high_max(model_id) {
        &[
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ]
    } else {
        &[
            (ReasoningEffort::None, "none"),
            (ReasoningEffort::High, "high"),
        ]
    };
    aimux_provider_utils::map_reasoning_to_provider_effort(
        options.reasoning.unwrap_or_default(),
        effort_map,
        provider_options_effort,
        warnings,
    )
    .map(|effort| json!(effort))
}

/// The models that accept only `low`, `high` and `max` reasoning effort.
fn supports_low_high_max(model_id: &str) -> bool {
    matches!(
        model_id,
        "mistral-5-flash"
            | "mistral-5-nano"
            | "zai-glm-5"
            | "zai-glm-5-3"
            | "zai-glm-5-3-flash"
            | "zai-glm-latest"
    )
}

fn supports_reasoning_effort(model_id: &str) -> bool {
    matches!(
        model_id,
        "glm-5-2"
            | "labs-leanstral-1-5"
            | "labs-leanstral-1-5-1"
            | "magistral-medium-latest"
            | "magistral-small-latest"
            | "mistral-5-flash"
            | "mistral-5-nano"
            | "mistral-medium"
            | "mistral-medium-2604"
            | "mistral-medium-3"
            | "mistral-medium-3-5"
            | "mistral-medium-3.5"
            | "mistral-medium-latest"
            | "mistral-small-2603"
            | "mistral-small-latest"
            | "mistral-vibe-cli-fast"
            | "mistral-vibe-cli-latest"
            | "mistral-vibe-cli-with-tools"
            | "zai-glm-5"
            | "zai-glm-5-2"
            | "zai-glm-5-3"
            | "zai-glm-5-3-flash"
            | "zai-glm-latest"
    )
}

/// The warnings emitted while preparing an upstream Mistral request.
#[must_use]
pub fn request_warnings(options: &CallOptions, model_id: &str) -> Vec<Warning> {
    let mut warnings = Vec::new();
    if options.top_k.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "topK".into(),
            details: None,
        });
    }
    if supports_reasoning_effort(model_id) {
        // An invalid namespace fails the request body; its warnings are
        // computed as if it were absent.
        let provider_options =
            super::chat_language_model_options::chat_options(options.provider_options.as_ref())
                .ok()
                .flatten();
        resolve_reasoning_effort(model_id, options, provider_options.as_ref(), &mut warnings);
    } else if options.reasoning.is_some_and(ReasoningEffort::is_custom) {
        warnings.push(Warning::Unsupported {
            feature: "reasoning".into(),
            details: Some("This model does not support reasoning configuration.".into()),
        });
    }
    for tool in options.tools.as_deref().unwrap_or_default() {
        if let Tool::Provider(tool) = tool {
            warnings.push(Warning::Unsupported {
                feature: format!("provider-defined tool {}", tool.id),
                details: None,
            });
        }
    }
    warnings
}
