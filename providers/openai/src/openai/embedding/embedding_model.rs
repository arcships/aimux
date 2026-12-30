//! OpenAI embedding model — implements the `EmbeddingModel` trait.
//!
//! Aligned with Vercel AI SDK `OpenAIEmbeddingModel`
//! (`reference/ai/packages/openai/src/embedding/openai-embedding-model.ts`).
//!
//! Endpoint: `POST {base_url}/embeddings`

use aimux_provider::ErrorCause;
use aimux_provider::embedding_model::{
    EmbeddingCallOptions, EmbeddingModel, EmbeddingResponse, EmbeddingResult, EmbeddingUsage,
};
use aimux_provider::error::AiMuxError;
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::openai::config::OpenAIModelConfig;
use crate::openai::embedding::embedding_api::OpenAIEmbeddingResponse;
use crate::openai::embedding::embedding_model_options::parse_openai_provider_options;

/// An OpenAI-compatible embedding model.
///
/// Works with any OpenAI-compatible `/embeddings` endpoint. Does **not** hold an
/// HTTP client — the `aimux-provider-utils` API helpers use the shared `Client` internally (RFC-0009 §4.1).
pub struct OpenAIEmbeddingModel {
    model_id: String,
    config: OpenAIModelConfig,
}

impl OpenAIEmbeddingModel {
    pub(crate) fn from_config(model_id: String, config: OpenAIModelConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl EmbeddingModel for OpenAIEmbeddingModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn max_embeddings_per_call(&self) -> Option<u32> {
        Some(2048)
    }

    fn supports_parallel_calls(&self) -> bool {
        true
    }

    async fn do_embed(
        &self,
        options: &EmbeddingCallOptions,
    ) -> Result<EmbeddingResult, AiMuxError> {
        if options.values.len() > 2048 {
            return Err(AiMuxError::invalid_argument(format!(
                "too many embedding values: {} exceeds 2048",
                options.values.len()
            )));
        }
        let openai_options = parse_openai_provider_options(options.provider_options.as_ref())?;

        let mut body = Map::new();
        body.insert("model".to_string(), json!(self.model_id));
        body.insert("input".to_string(), json!(options.values));
        body.insert("encoding_format".to_string(), json!("float"));
        if let Some(dimensions) = openai_options.dimensions {
            body.insert("dimensions".to_string(), json!(dimensions));
        }
        if let Some(user) = openai_options.user {
            body.insert("user".to_string(), json!(user));
        }

        let headers = self
            .config
            .request_headers(options.headers.as_ref())
            .await?;
        let body = self.config.transform_body(Value::Object(body));

        let resp = aimux_provider_utils::post_json_to_api(
            self.config
                .http_request(self.config.url("/embeddings")?, headers, options),
            body,
            aimux_provider_utils::create_json_response_handler(),
            crate::openai::error::openai_failed_response_handler(),
        )
        .await?;

        // `send` retries 408/409/429/5xx and returns an error for non-2xx, so an `Ok`
        // response here is guaranteed to be 2xx — no manual is_success() check.
        let response_headers = resp.response_headers;

        let raw_value: Value = resp.value;

        let parsed: OpenAIEmbeddingResponse =
            serde_json::from_value(raw_value.clone()).map_err(|error| {
                AiMuxError::InvalidResponseData {
                    message: error.to_string(),
                    cause: Some(ErrorCause::source(&error)),
                }
            })?;
        let embeddings = parsed.data.into_iter().map(|item| item.embedding).collect();
        let usage = parsed.usage.map(|usage| EmbeddingUsage {
            tokens: aimux_provider::types::clamp_token_count_f64(usage.prompt_tokens).unwrap_or(0),
        });

        Ok(EmbeddingResult {
            embeddings,
            usage,
            provider_metadata: None,
            response: Some(EmbeddingResponse {
                headers: Some(response_headers),
                body: Some(raw_value),
            }),
            warnings: Vec::new(),
        })
    }
}
