//! The Hugging Face Responses language model (`huggingface-responses-language-model.ts`):
//! request body, `doGenerate`, `doStream` and the response parsing.

use aimux_provider::tool::RawToolCall;
use aimux_provider::tool::ToolResult;
use aimux_provider_utils::provider_support::shared::EndpointConfig;
use aimux_provider_utils::provider_support::stream::{
    Controller, Emit, StreamContext, strict_guard,
};
use std::collections::HashMap;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Map, Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::error::ApiCallError;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::options::{CallOptions, ResponseFormat};
use aimux_provider::result::{
    GenerateContent, GenerateResult, ReasoningOutput, Source, StreamResult,
};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified, Warning};

use aimux_provider_utils::{Transformer, pipe_through};

use super::convert_responses_usage::convert_usage;
use super::convert_to_responses_messages::convert_to_huggingface_responses_messages;
use super::map_responses_finish_reason::map_finish_reason;
use super::responses_language_model_options as options;
use super::responses_prepare_tools::prepare_responses_tools_slice;
use crate::huggingface::error::huggingface_failed_response_handler;

fn huggingface_successful_response_handler() -> aimux_provider_utils::ResponseHandler<Value> {
    aimux_provider_utils::ResponseHandler::new_with_source(|input, body_source| async move {
        let status = input.response.status().as_u16();
        let url = input.url.clone();
        // Parsed once: nothing reads a second `raw_value` copy of the body.
        let output = aimux_provider_utils::create_json_bytes_response_handler::<Value>()
            .handle_with_source(input, Some(body_source.clone()))
            .await?;
        let output = aimux_provider_utils::ResponseHandlerOutput {
            value: output.value.0,
            raw_value: None,
            response_headers: output.response_headers,
        };
        if let Some(error) = output.value.get("error").filter(|value| !value.is_null()) {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Hugging Face request failed");
            return Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                status_code: Some(status),
                provider_code: error
                    .get("code")
                    .or_else(|| error.get("type"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                response_body: Some(output.value.to_string()),
                response_headers: Some(output.response_headers.clone()),
                origin: aimux_provider::ApiCallErrorOrigin::HttpResponse,
                ..ApiCallError::new(message, url, body_source.materialize())
            })));
        }
        Ok(output)
    })
}

/// An in-stream error event, read like upstream
/// `createHuggingFaceResponsesStreamError`: only `error` and `response.failed`
/// events, with a string message.
struct HuggingFaceStreamError<'a> {
    message: &'a str,
    event_type: &'a str,
    code: Option<String>,
    details: &'a Value,
}

impl<'a> HuggingFaceStreamError<'a> {
    fn parse(event: &'a Value) -> Option<Self> {
        let event_type = event.get("type").and_then(Value::as_str)?;
        let details = match event_type {
            "response.failed" => event.get("response")?.get("error")?,
            "error" => event
                .get("error")
                .filter(|error| error.is_object())
                .unwrap_or(event),
            _ => return None,
        };
        let message = details.get("message").and_then(Value::as_str)?;
        let code = details.get("code").and_then(|code| match code {
            Value::String(code) => Some(code.clone()),
            Value::Number(code) => Some(code.to_string()),
            _ => None,
        });
        Some(Self {
            message,
            event_type,
            code,
            details,
        })
    }

    /// The finish reason's `raw`: the code, else the event type.
    fn raw_finish_reason(&self) -> String {
        self.code
            .clone()
            .unwrap_or_else(|| self.event_type.to_string())
    }

    fn into_error(
        self,
        event: &Value,
        url: &str,
        request_body_values: Value,
        response_headers: HashMap<String, String>,
    ) -> AiMuxError {
        let status_code = self
            .details
            .get("status")
            .or_else(|| self.details.get("code"))
            .and_then(Value::as_u64)
            .and_then(|status| u16::try_from(status).ok())
            .filter(|status| (400..=599).contains(status));
        let provider_code = Some(self.raw_finish_reason());
        aimux_provider_utils::create_provider_stream_error(
            aimux_provider_utils::ProviderStreamError {
                message: self.message.to_owned(),
                provider_code,
                status_code,
                is_retryable: None,
                data: event.clone(),
            },
            event,
            url,
            request_body_values,
            response_headers,
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Model
// ─────────────────────────────────────────────────────────────────────────────

/// A Hugging Face Responses API language model.
///
/// Created via [`crate::huggingface::HuggingFaceProvider::responses`].
pub struct HuggingFaceResponsesModel {
    model_id: String,
    config: EndpointConfig,
}

impl HuggingFaceResponsesModel {
    pub(crate) fn from_config(model_id: String, config: EndpointConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl LanguageModel for HuggingFaceResponsesModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    /// HTTP(S) image URLs go to the API as they are
    /// (huggingface-responses-language-model.ts:67-69); other URLs are
    /// downloaded by the operation.
    async fn supported_urls(&self) -> SupportedUrls {
        let http = regex::Regex::new(r"^https?://.*$").expect("static pattern");
        SupportedUrls(std::iter::once(("image/*".to_string(), vec![http])).collect())
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let request = build_request_body_with_warnings(&self.model_id, options, false)?;
        let body = exchange.transform_body(request.body);

        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(exchange.url("/responses"), options),
            body.clone(),
            huggingface_successful_response_handler(),
            huggingface_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;

        let response: Value = resp.value;

        let content = build_generate_content(&response)?;
        let finish_reason = parse_finish_reason(&response);
        let usage = convert_usage(response.get("usage"));

        let response_id = response
            .get("id")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);
        let created_at = response
            .get("created_at")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let model = response
            .get("model")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);

        Ok(GenerateResult {
            structured_output_text: None,
            content,
            finish_reason,
            usage,
            warnings: request.warnings,
            provider_metadata: Some(options::huggingface_metadata(
                json!({ "responseId": response_id }),
            )),
            response: Some(aimux_provider::shared::ResponseInfo {
                headers: Some(response_headers),
                body: Some(response),
                ..aimux_provider_utils::create_language_model_response_metadata(
                    response_id,
                    model,
                    Some(created_at as f64),
                )
                .into()
            }),
            request: Some(aimux_provider::shared::RequestInfo { body: Some(body) }),
        })
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let request = build_request_body_with_warnings(&self.model_id, options, true)?;
        let body = exchange.transform_body(request.body);
        let endpoint = exchange.url("/responses");

        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(endpoint.clone(), options),
            body.clone(),
            aimux_provider_utils::create_event_source_response_handler::<Value>(),
            huggingface_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;
        let mut sse_stream = resp.value;
        let first_event = match sse_stream.next().await {
            Some(Err(error @ AiMuxError::ApiCall(_))) => return Err(error),
            first_event => first_event,
        };
        if let Some(Ok(event)) = first_event.as_ref()
            && let Some(error) = HuggingFaceStreamError::parse(event)
        {
            return Err(error.into_error(event, &endpoint, body.clone(), response_headers.clone()));
        }
        let stream = pipe_through(
            futures::stream::iter(first_event).chain(sse_stream),
            HuggingFaceResponsesStream {
                ctx: StreamContext {
                    warnings: request.warnings.clone(),
                    url: endpoint,
                    request_body: body.clone(),
                    response_headers: response_headers.clone(),
                    strict: options.strict_stream == Some(true),
                    ..StreamContext::default()
                },
                terminal_seen: false,
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Interrupted,
                    raw: None,
                },
                response_id: None,
                usage_raw: None,
                finished: false,
            },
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

/// The `TransformStream` of the Hugging Face Responses `doStream`.
struct HuggingFaceResponsesStream {
    /// A `response.completed`, `response.incomplete`, `response.failed` or
    /// `error` event arrived (strict stream mode).
    terminal_seen: bool,
    /// Raw chunks are never forwarded.
    ctx: StreamContext,
    finish_reason: FinishReason,
    response_id: Option<String>,
    usage_raw: Option<Value>,
    /// Set by an error chunk: later chunks are ignored, the stream still
    /// finishes.
    finished: bool,
}

impl Transformer for HuggingFaceResponsesStream {
    type Input = Result<Value, AiMuxError>;
    type Output = StreamPart;

    fn start(&mut self, controller: &mut Controller) {
        self.ctx.start(controller);
    }

    fn transform(&mut self, event: Result<Value, AiMuxError>, controller: &mut Controller) {
        if matches!(
            event
                .as_ref()
                .ok()
                .and_then(|event| event.get("type"))
                .and_then(Value::as_str),
            Some("response.completed" | "response.incomplete" | "response.failed" | "error")
        ) {
            self.terminal_seen = true;
        }
        self.transform_event(event, controller);
        if self.finished {
            // An error event ends the response: the rest of the body is not
            // read and the stream finishes now.
            self.finish(controller);
            controller.terminate();
        }
    }

    fn flush(mut self, controller: &mut Controller) {
        if self.ctx.fail_without_terminal(
            self.terminal_seen,
            "a response.completed, response.incomplete or response.failed event",
            controller,
        ) {
            return;
        }
        self.finish(controller);
    }
}

impl HuggingFaceResponsesStream {
    /// Handle one parsed SSE event.
    fn transform_event(&mut self, event: Result<Value, AiMuxError>, controller: &mut Controller) {
        let Self {
            ref mut finish_reason,
            ref mut response_id,
            ref mut usage_raw,
            ..
        } = *self;
        match event {
            Ok(parsed) => {
                if let Some(error) = HuggingFaceStreamError::parse(&parsed) {
                    *finish_reason = FinishReason {
                        unified: FinishReasonUnified::Error,
                        raw: Some(error.raw_finish_reason()),
                    };
                    let error = error.into_error(
                        &parsed,
                        &self.ctx.url,
                        self.ctx.request_body.clone(),
                        self.ctx.response_headers.clone(),
                    );
                    controller.enqueue(StreamPart::Error { error });
                    self.finished = true;
                    return;
                }
                let chunk_type = parsed.get("type").and_then(|v| v.as_str()).unwrap_or("");

                match chunk_type {
                    "response.created" => {
                        if let Some(resp) = parsed.get("response") {
                            *response_id = resp
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(std::string::ToString::to_string);
                            let created_at = resp
                                .get("created_at")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(0);
                            let model = resp
                                .get("model")
                                .and_then(|v| v.as_str())
                                .map(std::string::ToString::to_string);
                            controller.enqueue(StreamPart::ResponseMetadata(
                                aimux_provider_utils::create_language_model_response_metadata(
                                    response_id.clone(),
                                    model,
                                    Some(created_at as f64),
                                ),
                            ));
                        }
                    }

                    "response.output_item.added" => {
                        if let Some(item) = parsed.get("item") {
                            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            match item_type {
                                "message" => {
                                    let role =
                                        item.get("role").and_then(|v| v.as_str()).unwrap_or("");
                                    if role == "assistant" {
                                        let id = item
                                            .get("id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        controller.enqueue(StreamPart::TextStart {
                                            id: id.clone(),
                                            provider_metadata: Some(options::huggingface_metadata(
                                                json!({ "itemId": id }),
                                            )),
                                        });
                                    }
                                }
                                "function_call" => {
                                    let call_id = item
                                        .get("call_id")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    let name = item
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    controller.tool_input_start(call_id, name);
                                }
                                "reasoning" => {
                                    let id = item
                                        .get("id")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    controller.enqueue(StreamPart::ReasoningStart {
                                        id: id.clone(),
                                        provider_metadata: Some(options::huggingface_metadata(
                                            json!({ "itemId": id }),
                                        )),
                                    });
                                }
                                _ => {}
                            }
                        }
                    }

                    "response.output_item.done" => {
                        if let Some(item) = parsed.get("item") {
                            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            match item_type {
                                "message" => {
                                    let role =
                                        item.get("role").and_then(|v| v.as_str()).unwrap_or("");
                                    if role == "assistant" {
                                        let id = item
                                            .get("id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        controller.text_end(id);
                                    }
                                }
                                "function_call" => {
                                    let call_id = item
                                        .get("call_id")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    let name = item
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    let arguments = item
                                        .get("arguments")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("{}");
                                    let input = arguments.to_string();

                                    controller.tool_input_end(call_id.clone());
                                    controller.enqueue(StreamPart::ToolCall(RawToolCall {
                                        tool_call_id: call_id.clone(),
                                        tool_name: name.clone(),
                                        input,
                                        provider_executed: None,
                                        dynamic: None,
                                        provider_metadata: None,
                                    }));

                                    if let Some(output) = non_empty_output(item) {
                                        controller.enqueue(StreamPart::ToolResult(ToolResult {
                                            tool_call_id: call_id,
                                            tool_name: name.clone(),
                                            result: Value::String(output.to_string()),
                                            is_error: None,
                                            preliminary: None,
                                            dynamic: None,
                                            provider_metadata: None,
                                        }));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    "response.output_text.delta" => {
                        let item_id = parsed
                            .get("item_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let delta = parsed
                            .get("delta")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        controller.text_delta(item_id, delta);
                    }

                    "response.reasoning_text.delta" => {
                        let item_id = parsed
                            .get("item_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let delta = parsed
                            .get("delta")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        controller.reasoning_delta(item_id, delta);
                    }

                    "response.reasoning_text.done" => {
                        let item_id = parsed
                            .get("item_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        controller.reasoning_end(item_id);
                    }

                    "response.completed" => {
                        if let Some(resp) = parsed.get("response") {
                            *response_id = resp
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(std::string::ToString::to_string);

                            let incomplete_reason = resp
                                .get("incomplete_details")
                                .and_then(|d| d.get("reason"))
                                .and_then(|r| r.as_str());

                            *finish_reason = FinishReason {
                                unified: map_finish_reason(incomplete_reason.unwrap_or("stop")),
                                raw: incomplete_reason.map(std::string::ToString::to_string),
                            };

                            if let Some(usage) = resp.get("usage")
                                && !usage.is_null()
                            {
                                *usage_raw = Some(usage.clone());
                            }
                        }
                    }

                    _ => {
                        // Unknown chunk type — ignore (matches the TS
                        // fallback schema which silently drops unknowns).
                    }
                }
            }
            Err(error) => {
                // A clean end without the provider's completion signal is
                // interrupted; an error before one is an error.
                if finish_reason.unified == FinishReasonUnified::Interrupted {
                    *finish_reason = FinishReason {
                        unified: FinishReasonUnified::Error,
                        raw: None,
                    };
                }
                if error.is_recoverable_stream_error() {
                    controller.enqueue_error(error);
                } else {
                    controller.error(error);
                }
            }
        }
    }

    /// Emit `Finish`: at the end of the body, or right after an error
    /// event.
    fn finish(&mut self, controller: &mut Controller) {
        let usage = convert_usage(self.usage_raw.as_ref());

        controller.enqueue(StreamPart::Finish {
            finish_reason: self.finish_reason.clone(),
            usage,
            provider_metadata: Some(options::huggingface_metadata(
                json!({ "responseId": self.response_id }),
            )),
        });
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Request body construction
// ─────────────────────────────────────────────────────────────────────────────

/// Result of building a request body (body + accumulated warnings).
pub struct RequestBodyResult {
    pub body: Value,
    pub warnings: Vec<Warning>,
}

/// Build the Hugging Face Responses request body from [`CallOptions`].
///
/// Mirrors the TS `getArgs` + `doGenerate`/`doStream` body assembly. The
/// `stream` flag controls the `stream` field in the body.
///
/// # Errors
///
/// Propagates prompt-conversion errors from
/// `convert_to_huggingface_responses_messages`, and `InvalidArgument`
/// "invalid huggingface provider options" when `providerOptions.huggingface`
/// does not match `huggingfaceLanguageModelResponsesOptions`.
pub fn build_request_body_with_warnings(
    model_id: &str,
    options: &CallOptions,
    stream: bool,
) -> Result<RequestBodyResult, AiMuxError> {
    let mut warnings = Vec::new();

    // Unsupported settings → warnings.
    if options.top_k.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "topK".into(),
            details: None,
        });
    }
    if options.seed.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "seed".into(),
            details: None,
        });
    }
    if options.presence_penalty.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "presencePenalty".into(),
            details: None,
        });
    }
    if options.frequency_penalty.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "frequencyPenalty".into(),
            details: None,
        });
    }
    if options.stop_sequences.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "stopSequences".into(),
            details: None,
        });
    }

    let (input, message_warnings) = convert_to_huggingface_responses_messages(&options.prompt)?;
    warnings.extend(message_warnings);

    // Parse provider options (providerOptions.huggingface.*).
    let hf_options = options::huggingface_options(options.provider_options.as_ref())?;
    let metadata = hf_options.metadata.map(|metadata| json!(metadata));
    let instructions = hf_options.instructions;
    let strict_json_schema = hf_options.strict_json_schema.unwrap_or(false);
    let reasoning_effort = hf_options.reasoning_effort;

    // Prepare tools.
    let (tools, tool_choice, tool_warnings) =
        prepare_responses_tools_slice(options.tools.as_deref(), options.tool_choice.as_ref());
    warnings.extend(tool_warnings);

    // Assemble the body. Key insertion order follows the TS `baseArgs` object
    // literal so snapshots / strict comparisons match (serde_json preserves
    // insertion order via the `preserve_order` feature).
    let mut body = Map::new();
    body.insert("model".into(), json!(model_id));
    body.insert("input".into(), input);

    if let Some(t) = options.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(tp) = options.top_p {
        body.insert("top_p".into(), json!(tp));
    }
    if let Some(max) = options.max_output_tokens {
        body.insert("max_output_tokens".into(), json!(max));
    }

    // Structured output (text.format).
    if let Some(ResponseFormat::Json {
        schema,
        name,
        description,
    }) = &options.response_format
        && let Some(schema) = schema
    {
        let mut format = Map::new();
        format.insert("type".into(), json!("json_schema"));
        format.insert("strict".into(), json!(strict_json_schema));
        format.insert(
            "name".into(),
            json!(name.clone().unwrap_or_else(|| "response".to_string())),
        );
        if let Some(desc) = description {
            format.insert("description".into(), json!(desc));
        }
        format.insert("schema".into(), schema.clone());
        body.insert("text".into(), json!({ "format": Value::Object(format) }));
    }

    if let Some(metadata) = metadata {
        body.insert("metadata".into(), metadata);
    }
    if let Some(instructions) = instructions {
        body.insert("instructions".into(), json!(instructions));
    }

    if let Some(tools) = tools {
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(tool_choice) = tool_choice {
        body.insert("tool_choice".into(), tool_choice);
    }

    if let Some(effort) = reasoning_effort {
        body.insert("reasoning".into(), json!({ "effort": effort }));
    }

    body.insert("stream".into(), json!(stream));

    Ok(RequestBodyResult {
        body: Value::Object(body),
        warnings,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Response parsing
// ─────────────────────────────────────────────────────────────────────────────

/// Build the `GenerateContent` vector from a Responses API JSON body.
///
/// Mirrors the TS `doGenerate` output-array processing.
fn build_generate_content(response: &Value) -> Result<Vec<GenerateContent>, AiMuxError> {
    let mut content = Vec::new();
    let mut source_id_counter = 0u32;

    let empty_vec: Vec<Value> = Vec::new();
    let output = response
        .get("output")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty_vec);

    for part in output {
        let part_type = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match part_type {
            "message" => {
                let content_parts = part
                    .get("content")
                    .and_then(|v| v.as_array())
                    .unwrap_or(&empty_vec);
                for cp in content_parts {
                    let text = cp.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let item_id = part.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    content.push(GenerateContent::Text {
                        text: text.to_string(),
                        provider_metadata: Some(options::huggingface_metadata(
                            json!({ "itemId": item_id }),
                        )),
                    });

                    // Process annotations → source parts.
                    if let Some(annotations) = cp.get("annotations").and_then(|v| v.as_array()) {
                        for ann in annotations {
                            let url = ann.get("url").and_then(|v| v.as_str()).unwrap_or("");
                            let title = ann.get("title").and_then(|v| v.as_str());
                            content.push(GenerateContent::Source(Source::Url {
                                id: format!("id-{source_id_counter}"),
                                url: url.to_string(),
                                title: title.map(std::string::ToString::to_string),
                                provider_metadata: None,
                            }));
                            source_id_counter += 1;
                        }
                    }
                }
            }

            "reasoning" => {
                let content_parts = part
                    .get("content")
                    .and_then(|v| v.as_array())
                    .unwrap_or(&empty_vec);
                for cp in content_parts {
                    let text = cp.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let item_id = part.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    content.push(GenerateContent::Reasoning(ReasoningOutput {
                        text: text.to_string(),
                        provider_metadata: Some(options::huggingface_metadata(
                            json!({ "itemId": item_id }),
                        )),
                    }));
                }
            }

            "function_call" => {
                let call_id = part.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
                let name = part.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let arguments = part
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let input = arguments.to_string();
                content.push(GenerateContent::ToolCall(RawToolCall {
                    tool_call_id: call_id.to_string(),
                    tool_name: name.to_string(),
                    input,
                    provider_executed: None,
                    dynamic: None,
                    provider_metadata: None,
                }));

                if let Some(output) = non_empty_output(part) {
                    content.push(GenerateContent::ToolResult(ToolResult {
                        tool_call_id: call_id.to_string(),
                        tool_name: name.to_string(),
                        result: Value::String(output.to_string()),
                        is_error: None,
                        preliminary: None,
                        dynamic: None,
                        provider_metadata: None,
                    }));
                }
            }

            "mcp_call" => {
                let id = part.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let name = part.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let arguments = part
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let input = arguments.to_string();
                content.push(GenerateContent::ToolCall(RawToolCall {
                    tool_call_id: id.to_string(),
                    tool_name: name.to_string(),
                    input,
                    provider_executed: Some(true),
                    dynamic: None,
                    provider_metadata: None,
                }));

                if let Some(output) = non_empty_output(part) {
                    content.push(GenerateContent::ToolResult(ToolResult {
                        tool_call_id: id.to_string(),
                        tool_name: name.to_string(),
                        result: Value::String(output.to_string()),
                        is_error: None,
                        preliminary: None,
                        dynamic: None,
                        provider_metadata: None,
                    }));
                }
            }

            "mcp_list_tools" => {
                let id = part.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let server_label = part.get("server_label").cloned().unwrap_or(Value::Null);
                content.push(GenerateContent::ToolCall(RawToolCall {
                    tool_call_id: id.to_string(),
                    tool_name: "list_tools".to_string(),
                    input: json!({ "server_label": server_label }).to_string(),
                    provider_executed: Some(true),
                    dynamic: None,
                    provider_metadata: None,
                }));

                if let Some(tools) = part.get("tools").filter(|v| !v.is_null()) {
                    content.push(GenerateContent::ToolResult(ToolResult {
                        tool_call_id: id.to_string(),
                        tool_name: "list_tools".to_string(),
                        result: json!({ "tools": tools }),
                        is_error: None,
                        preliminary: None,
                        dynamic: None,
                        provider_metadata: None,
                    }));
                }
            }

            _ => {}
        }
    }

    Ok(content)
}

/// `part.output` when JavaScript reads it as true (`if (part.output)`): a
/// non-empty string.
fn non_empty_output(part: &Value) -> Option<&str> {
    part.get("output")
        .and_then(Value::as_str)
        .filter(|output| !output.is_empty())
}

/// Parse the finish reason from a Responses API JSON body.
fn parse_finish_reason(response: &Value) -> FinishReason {
    let incomplete_reason = response
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(|r| r.as_str());

    FinishReason {
        unified: map_finish_reason(incomplete_reason.unwrap_or("stop")),
        raw: incomplete_reason.map(std::string::ToString::to_string),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────
