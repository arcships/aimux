//! Cohere embedding model — implements the `EmbeddingModel` trait.
//!
//! Aligned with Vercel AI SDK `CohereEmbeddingModel`
//! (`reference/ai/packages/cohere/src/cohere-embedding-model.ts`).
//!
//! Endpoint: `POST {base_url}/embed`

use aimux_provider_utils::provider_support::shared::EndpointConfig;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use aimux_provider::embedding_model::{
    EmbeddingCallOptions, EmbeddingModel, EmbeddingResponse, EmbeddingResult, EmbeddingUsage,
};
use aimux_provider::error::AiMuxError;

use super::embedding_model_options::parse_cohere_provider_options;

/// A Cohere embedding model (e.g. `"embed-english-v3.0"`).
pub struct CohereEmbeddingModel {
    model_id: String,
    config: EndpointConfig,
}

impl CohereEmbeddingModel {
    pub(crate) fn from_config(model_id: String, config: EndpointConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl EmbeddingModel for CohereEmbeddingModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn max_embeddings_per_call(&self) -> Option<u32> {
        Some(96)
    }

    fn supports_parallel_calls(&self) -> bool {
        true
    }

    async fn do_embed(
        &self,
        options: &EmbeddingCallOptions,
    ) -> Result<EmbeddingResult, AiMuxError> {
        let cohere_options = parse_cohere_provider_options(options.provider_options.as_ref())?;
        if options.values.len() > 96 {
            return Err(AiMuxError::invalid_argument(format!(
                "Too many values for a single embedding call: {} supports at most 96 values, received {}",
                self.provider(),
                options.values.len()
            )));
        }

        let mut body = Map::new();
        body.insert("model".to_string(), json!(self.model_id));
        let embedding_type = cohere_options
            .embedding_type
            .map_or("float", |kind| kind.as_str());
        body.insert("embedding_types".to_string(), json!([embedding_type]));
        body.insert("texts".to_string(), json!(options.values));
        // Default input_type is "search_query" when not provided.
        body.insert(
            "input_type".to_string(),
            json!(
                cohere_options
                    .input_type
                    .map_or("search_query", |input_type| input_type.as_str())
            ),
        );
        if let Some(truncate) = cohere_options.truncate {
            body.insert("truncate".to_string(), json!(truncate.as_str()));
        }
        if let Some(output_dimension) = cohere_options.output_dimension {
            body.insert("output_dimension".to_string(), json!(output_dimension));
        }

        let exchange = self.config.exchange(options.headers.as_ref()).await?;

        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(exchange.url("/embed"), options),
            exchange.transform_body(Value::Object(body)),
            aimux_provider_utils::create_json_response_handler::<CohereEmbeddingResponse>(),
            super::error::cohere_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;

        let raw_value = resp.raw_value;
        let data = resp.value;
        let embeddings = data.embeddings;
        let embeddings = embeddings
            .into_iter()
            .find(|(kind, _)| kind == embedding_type)
            .map(|(_, vectors)| vectors)
            .ok_or_else(|| {
                AiMuxError::invalid_response_data(format!(
                    "the response has no {embedding_type} embeddings"
                ))
            })?;
        let usage = EmbeddingUsage {
            tokens: aimux_provider::types::clamp_token_count_f64(
                data.meta.billed_units.input_tokens,
            )
            .unwrap_or(0),
        };

        Ok(EmbeddingResult {
            embeddings,
            usage: Some(usage),
            provider_metadata: None,
            response: Some(EmbeddingResponse {
                headers: Some(response_headers),
                body: raw_value,
            }),
            warnings: Vec::new(),
        })
    }
}

#[derive(Deserialize)]
struct CohereEmbeddingResponse {
    embeddings: std::collections::HashMap<String, Vec<Vec<f32>>>,
    meta: CohereEmbeddingMeta,
}

#[derive(Deserialize)]
struct CohereEmbeddingMeta {
    billed_units: CohereEmbeddingBilledUnits,
}

#[derive(Deserialize)]
struct CohereEmbeddingBilledUnits {
    input_tokens: f64,
}
