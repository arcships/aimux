//! Voyage embedding model — implements the `EmbeddingModel` trait.
//!
//! Aligned with Vercel AI SDK `VoyageEmbeddingModel`
//! (`reference/ai/packages/voyage/src/voyage-embedding-model.ts`).
//!
//! Endpoint: `POST {base_url}/embeddings`
//!
//! Unlike OpenAI, Voyage returns `data` items with an `index` field that may
//! be out of order; the model sorts by `index` before extracting embeddings.

use aimux_provider_utils::provider_support::shared::{EndpointConfig, namespaced_options};
use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use aimux_provider::embedding_model::{
    EmbeddingCallOptions, EmbeddingModel, EmbeddingResponse, EmbeddingResult, EmbeddingUsage,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::shared::SharedProviderOptions;

use super::provider::{NAMESPACE, voyage_failed_response_handler};

/// A Voyage embedding model (e.g. `"voyage-3.5"`).
pub struct VoyageEmbeddingModel {
    model_id: String,
    config: EndpointConfig,
}

impl VoyageEmbeddingModel {
    pub(crate) fn from_config(model_id: String, config: EndpointConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl EmbeddingModel for VoyageEmbeddingModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn max_embeddings_per_call(&self) -> Option<u32> {
        Some(128)
    }

    fn supports_parallel_calls(&self) -> bool {
        true
    }

    async fn do_embed(
        &self,
        options: &EmbeddingCallOptions,
    ) -> Result<EmbeddingResult, AiMuxError> {
        let voyage_options = parse_voyage_provider_options(options.provider_options.as_ref());

        let mut body = Map::new();
        body.insert("input".to_string(), json!(options.values));
        body.insert("model".to_string(), json!(self.model_id));
        if let Some(input_type) = voyage_options.input_type {
            body.insert("input_type".to_string(), json!(input_type));
        }
        if let Some(truncation) = voyage_options.truncation {
            body.insert("truncation".to_string(), json!(truncation));
        }
        if let Some(output_dimension) = voyage_options.output_dimension {
            body.insert("output_dimension".to_string(), json!(output_dimension));
        }
        if let Some(output_dtype) = voyage_options.output_dtype {
            body.insert("output_dtype".to_string(), json!(output_dtype));
        }

        let exchange = self.config.exchange(options.headers.as_ref()).await?;

        // `send()` returns Ok only for 2xx; non-2xx responses are mapped to an
        // error internally using the shared error structure.
        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(exchange.url("/embeddings"), options),
            exchange.transform_body(Value::Object(body)),
            aimux_provider_utils::create_json_response_handler(),
            voyage_failed_response_handler(),
        )
        .await?;

        let response_headers: HashMap<String, String> = resp.response_headers.clone();

        let raw_value: Value = resp.value;

        // Extract embeddings: sort data by index, then map to embedding arrays.
        let embeddings: Vec<Vec<f32>> = raw_value
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                let mut indexed: Vec<(u64, Vec<f32>)> = arr
                    .iter()
                    .map(|item| {
                        let index = item
                            .get("index")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0);
                        let embedding = item
                            .get("embedding")
                            .and_then(|e| e.as_array())
                            .map(|vals| {
                                vals.iter()
                                    .filter_map(|v| v.as_f64().map(|f| f as f32))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (index, embedding)
                    })
                    .collect();
                indexed.sort_by_key(|(i, _)| *i);
                indexed.into_iter().map(|(_, e)| e).collect()
            })
            .unwrap_or_default();

        // Extract usage: response.usage.total_tokens (defaults to 0)
        let tokens = raw_value
            .get("usage")
            .and_then(|u| u.get("total_tokens"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);

        Ok(EmbeddingResult {
            embeddings,
            usage: Some(EmbeddingUsage { tokens }),
            provider_metadata: None,
            response: Some(EmbeddingResponse {
                headers: Some(response_headers),
                body: Some(raw_value),
            }),
            warnings: Vec::new(),
        })
    }
}

// ── Provider options parsing ─────────────────────────────────────────────────

struct VoyageEmbeddingProviderOptions {
    input_type: Option<String>,
    truncation: Option<bool>,
    output_dimension: Option<u32>,
    output_dtype: Option<String>,
}

fn parse_voyage_provider_options(
    options: Option<&SharedProviderOptions>,
) -> VoyageEmbeddingProviderOptions {
    let provider_opts = namespaced_options(options, NAMESPACE);
    VoyageEmbeddingProviderOptions {
        input_type: provider_opts
            .and_then(|o| o.get("inputType"))
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string),
        truncation: provider_opts
            .and_then(|o| o.get("truncation"))
            .and_then(serde_json::Value::as_bool),
        output_dimension: provider_opts
            .and_then(|o| o.get("outputDimension"))
            .and_then(serde_json::Value::as_u64)
            .map(|d| d as u32),
        output_dtype: provider_opts
            .and_then(|o| o.get("outputDtype"))
            .and_then(|d| d.as_str())
            .map(std::string::ToString::to_string),
    }
}
