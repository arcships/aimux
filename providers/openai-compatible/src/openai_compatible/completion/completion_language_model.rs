//! The text-completion model (`{name}.completion`,
//! `openai-compatible-completion-language-model.ts`).

use aimux_provider::AiMuxError;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::options::{CallOptions, ResponseFormat};
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::shared::{RequestInfo, ResponseInfo, StreamResponseInfo};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, Warning};
use aimux_provider_utils::provider_support::stream::{
    Controller, Emit, FINISH_ERROR, FINISH_OTHER, StreamContext, strict_guard,
};
use aimux_provider_utils::{
    HttpRequest, Transformer, optional_field, parse_provider_options, pipe_through,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::openai_compatible::CompatModelConfig;
use crate::openai_compatible::chat::parse_finish_reason;
use crate::openai_compatible::utils::to_camel_case;

use super::convert_completion_usage::usage;
use super::convert_to_completion_prompt::completion_prompt;
use super::get_response_metadata::metadata;

/// `openaiCompatibleLanguageModelCompletionOptions`
/// (`openai-compatible-completion-language-model-options.ts`): a zod object
/// of `.optional()` fields, so unknown keys are dropped and an explicit
/// `null` is rejected.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompletionOptions {
    #[serde(default, deserialize_with = "optional_field")]
    echo: Option<bool>,
    /// `z.record(z.string(), z.number())`, in the order given.
    #[serde(default, deserialize_with = "optional_field")]
    logit_bias: Option<IndexMap<String, serde_json::Number>>,
    #[serde(default, deserialize_with = "optional_field")]
    suffix: Option<String>,
    #[serde(default, deserialize_with = "optional_field")]
    user: Option<String>,
}

impl CompletionOptions {
    /// `parseProviderOptions({ provider, providerOptions, schema })`.
    fn parse(
        provider: &str,
        provider_options: Option<&aimux_provider::shared::SharedProviderOptions>,
    ) -> Result<Option<Self>, AiMuxError> {
        parse_provider_options(provider, provider_options)
    }

    /// `Object.assign(self, later)`: every field `later` sets wins.
    fn assign(self, later: Self) -> Self {
        Self {
            echo: later.echo.or(self.echo),
            logit_bias: later.logit_bias.or(self.logit_bias),
            suffix: later.suffix.or(self.suffix),
            user: later.user.or(self.user),
        }
    }
}

/// A language model for the `/completions` endpoint.
#[derive(Clone)]
pub struct OpenAICompatibleCompletionModel {
    model_id: String,
    pub(in crate::openai_compatible) config: CompatModelConfig,
}

impl OpenAICompatibleCompletionModel {
    pub(crate) fn from_config(model_id: String, config: CompatModelConfig) -> Self {
        Self { model_id, config }
    }

    /// Both provider namespaces contribute request fields. The camelCase key takes precedence.
    fn arguments(&self, options: &CallOptions) -> Result<(Value, Vec<Warning>), AiMuxError> {
        let mut warnings = Vec::new();
        for (present, feature) in [
            (options.top_k.is_some(), "topK"),
            (
                options
                    .tools
                    .as_ref()
                    .is_some_and(|tools| !tools.is_empty()),
                "tools",
            ),
            (options.tool_choice.is_some(), "toolChoice"),
        ] {
            if present {
                warnings.push(Warning::Unsupported {
                    feature: feature.into(),
                    details: None,
                });
            }
        }
        if matches!(options.response_format, Some(ResponseFormat::Json { .. })) {
            warnings.push(Warning::Unsupported {
                feature: "responseFormat".into(),
                details: Some("JSON response format is not supported.".into()),
            });
        }
        let name = self.provider().split('.').next().unwrap_or_default().trim();
        let camel = to_camel_case(name);
        let all = options.provider_options.as_ref();
        if camel != name && all.is_some_and(|all| all.contains_key(name)) {
            warnings.push(Warning::Deprecated {
                setting: format!("providerOptions key '{name}'"),
                message: format!("Use '{camel}' instead."),
            });
        }
        let mut completion = CompletionOptions::default();
        for namespace in [name, camel.as_str()] {
            if let Some(parsed) = CompletionOptions::parse(namespace, all)? {
                completion = completion.assign(parsed);
            }
        }
        let mut provider_options = Map::new();
        for namespace in [name, camel.as_str()] {
            if let Some(values) = all.and_then(|all| all.get(namespace)) {
                provider_options.extend(values.clone());
            }
        }
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model_id));
        if let Some(echo) = completion.echo {
            body.insert("echo".into(), json!(echo));
        }
        if let Some(logit_bias) = completion.logit_bias {
            body.insert("logit_bias".into(), json!(logit_bias));
        }
        if let Some(suffix) = completion.suffix {
            body.insert("suffix".into(), json!(suffix));
        }
        if let Some(user) = completion.user {
            body.insert("user".into(), json!(user));
        }
        for (key, value) in [
            ("max_tokens", json!(options.max_output_tokens)),
            ("temperature", json!(options.temperature)),
            ("top_p", json!(options.top_p)),
            ("frequency_penalty", json!(options.frequency_penalty)),
            ("presence_penalty", json!(options.presence_penalty)),
            ("seed", json!(options.seed)),
        ] {
            if !value.is_null() {
                body.insert(key.into(), value);
            }
        }
        body.extend(provider_options);
        body.insert("prompt".into(), json!(completion_prompt(options)?));
        let mut stop = vec!["\nuser:".to_string()];
        stop.extend(options.stop_sequences.iter().flatten().cloned());
        body.insert("stop".into(), json!(stop));
        Ok((Value::Object(body), warnings))
    }

    async fn request(&self, options: &CallOptions) -> Result<HttpRequest, AiMuxError> {
        let headers = self
            .config
            .request_headers(options.headers.as_ref())
            .await?;
        self.config.http_request("/completions", headers, options)
    }
}

#[derive(Deserialize)]
pub(super) struct CompletionResponse {
    pub(super) id: Option<String>,
    pub(super) created: Option<i64>,
    pub(super) model: Option<String>,
    choices: Vec<CompletionChoice>,
    usage: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
struct CompletionChoice {
    text: String,
    finish_reason: Option<String>,
}

fn parse_response(value: Value, streaming: bool) -> Result<CompletionResponse, AiMuxError> {
    let invalid = || AiMuxError::invalid_response_data("invalid completion response");
    if let Some(usage) = value.get("usage").filter(|value| !value.is_null())
        && !["prompt_tokens", "completion_tokens", "total_tokens"]
            .iter()
            .all(|key| usage.get(key).is_some_and(Value::is_number))
    {
        return Err(invalid());
    }
    let choices = value
        .get("choices")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    for choice in choices {
        let valid_finish = if streaming {
            choice.get("index").is_some_and(Value::is_number)
        } else {
            choice.get("finish_reason").is_some_and(Value::is_string)
        };
        if !valid_finish {
            return Err(invalid());
        }
    }
    Ok(serde_json::from_value(value)?)
}

#[async_trait]
impl LanguageModel for OpenAICompatibleCompletionModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    async fn supported_urls(&self) -> SupportedUrls {
        SupportedUrls::default()
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let (body, warnings) = self.arguments(options)?;
        let response = aimux_provider_utils::post_json_to_api(
            self.request(options).await?,
            body.clone(),
            aimux_provider_utils::create_json_response_handler::<Value>(),
            self.config.failed_response_handler(),
        )
        .await?;
        let mut parsed = parse_response(response.value, false)?;
        let metadata = metadata(&parsed);
        let choice = parsed
            .choices
            .drain(..)
            .next()
            .ok_or_else(|| AiMuxError::invalid_response_data("no choices in response"))?;
        let finish_reason = choice
            .finish_reason
            .as_deref()
            .map(parse_finish_reason)
            .unwrap_or(FINISH_OTHER);
        Ok(GenerateResult {
            structured_output_text: None,
            content: if !choice.text.is_empty() {
                vec![GenerateContent::Text {
                    text: choice.text,
                    provider_metadata: None,
                }]
            } else {
                vec![]
            },
            finish_reason,
            usage: usage(parsed.usage),
            warnings,
            provider_metadata: None,
            request: Some(RequestInfo { body: Some(body) }),
            response: Some(ResponseInfo {
                id: metadata.id,
                timestamp: metadata.timestamp,
                model_id: metadata.model_id,
                headers: Some(response.response_headers),
                body: response.raw_value,
            }),
        })
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let (mut body, warnings) = self.arguments(options)?;
        body["stream"] = json!(true);
        if self.config.chat.include_usage {
            body["stream_options"] = json!({ "include_usage": true });
        }
        let request = self.request(options).await?;
        let error_url = request.url.clone();
        let response = aimux_provider_utils::post_json_to_api(
            request,
            body.clone(),
            aimux_provider_utils::create_event_source_response_handler::<Value>(),
            self.config.failed_response_handler(),
        )
        .await?;
        let events = response.value;
        let response_headers = response.response_headers;
        let stream = pipe_through(
            events,
            OpenAICompatibleCompletionStream {
                ctx: StreamContext::new(options, warnings, error_url, &body, &response_headers),
                provider_options_name: self.config.provider_options_name().to_owned(),
                ..OpenAICompatibleCompletionStream::default()
            },
        );
        Ok(strict_guard(
            StreamResult {
                stream: Box::pin(stream),
                request: Some(RequestInfo { body: Some(body) }),
                response: Some(StreamResponseInfo {
                    headers: Some(response_headers),
                    body: None,
                }),
            },
            options,
        ))
    }
}

/// The `TransformStream` of `OpenAICompatibleCompletionLanguageModel.doStream`.
#[derive(Default)]
struct OpenAICompatibleCompletionStream {
    ctx: StreamContext,
    /// The provider options name the error frames are reported under.
    provider_options_name: String,
    started: bool,
    /// `other` until a chunk says otherwise.
    finish_reason: Option<FinishReason>,
    usage: Option<Map<String, Value>>,
}

impl OpenAICompatibleCompletionStream {
    fn report_error(&mut self, error: AiMuxError, controller: &mut Controller) {
        self.finish_reason = Some(FINISH_ERROR);
        controller.enqueue(StreamPart::Error { error });
    }
}

impl Transformer for OpenAICompatibleCompletionStream {
    type Input = Result<Value, AiMuxError>;
    type Output = StreamPart;

    fn start(&mut self, controller: &mut Controller) {
        self.ctx.start(controller);
    }

    fn transform(&mut self, event: Result<Value, AiMuxError>, controller: &mut Controller) {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                let recoverable = error.is_recoverable_stream_error();
                self.report_error(error, controller);
                if !recoverable {
                    controller.terminate();
                }
                return;
            }
        };
        self.ctx.raw(&event, controller);
        if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
            // The AI SDK forwards the stream error payload unchanged.
            // @ai-sdk/openai-compatible@3.0.62 src/completion/openai-compatible-completion-language-model.ts:320-325
            let error = crate::openai_compatible::chat::stream_error(
                &self.provider_options_name,
                error,
                &self.ctx.url,
                self.ctx.request_body.clone(),
                self.ctx.response_headers.clone(),
            );
            return self.report_error(error, controller);
        }
        let parsed: CompletionResponse = match parse_response(event, true) {
            Ok(parsed) => parsed,
            Err(error) => return self.report_error(error, controller),
        };
        if !self.started {
            self.started = true;
            controller.enqueue(StreamPart::ResponseMetadata(metadata(&parsed)));
            controller.text_start("0");
        }
        if parsed.usage.is_some() {
            self.usage = parsed.usage;
        }
        if let Some(choice) = parsed.choices.into_iter().next() {
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(parse_finish_reason(&reason));
            }
            controller.text_delta("0", choice.text);
        }
    }

    fn flush(self, controller: &mut Controller) {
        if self.ctx.fail_without_terminal(
            self.finish_reason.is_some(),
            "a finish_reason",
            controller,
        ) {
            return;
        }
        if self.started {
            controller.text_end("0");
        }
        controller.enqueue(StreamPart::Finish {
            finish_reason: self.finish_reason.unwrap_or(FINISH_OTHER),
            usage: usage(self.usage),
            provider_metadata: None,
        });
    }
}
