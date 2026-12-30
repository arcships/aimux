//! Voyage Reranking — implements the `RerankingModel` trait.
//!
//! Aligned with Vercel AI SDK `VoyageRerankingModel`
//! (`reference/ai/packages/voyage/src/reranking/voyage-reranking-model.ts`).

use aimux_provider_utils::provider_support::shared::{EndpointConfig, namespaced_options};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::reranking_model::{
    RerankingCallOptions, RerankingDocuments, RerankingModel, RerankingRank, RerankingResponse,
    RerankingResult,
};
use aimux_provider::shared::SharedProviderOptions;
use aimux_provider::types::Warning;

use super::provider::{NAMESPACE, voyage_failed_response_handler};

/// Voyage provider-specific reranking options.
#[derive(Debug, Clone, Default)]
struct VoyageRerankingOptions {
    return_documents: Option<bool>,
    truncation: Option<bool>,
}

fn parse_voyage_reranking_options(
    provider_options: Option<&SharedProviderOptions>,
) -> VoyageRerankingOptions {
    let mut opts = VoyageRerankingOptions::default();
    if let Some(voyage) = namespaced_options(provider_options, NAMESPACE) {
        if let Some(v) = voyage
            .get("returnDocuments")
            .and_then(serde_json::Value::as_bool)
        {
            opts.return_documents = Some(v);
        }
        if let Some(v) = voyage
            .get("truncation")
            .and_then(serde_json::Value::as_bool)
        {
            opts.truncation = Some(v);
        }
    }
    opts
}

/// The response from the Voyage `/rerank` endpoint.
#[derive(Debug, Deserialize)]
struct VoyageRerankingResponse {
    data: Vec<VoyageRerankingResult>,
}

#[derive(Debug, Deserialize)]
struct VoyageRerankingResult {
    index: u32,
    relevance_score: f64,
}

/// A Voyage reranking model.
pub struct VoyageRerankingModel {
    model_id: String,
    config: EndpointConfig,
}

impl VoyageRerankingModel {
    pub(crate) fn from_config(model_id: String, config: EndpointConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl RerankingModel for VoyageRerankingModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn do_rerank(
        &self,
        options: &RerankingCallOptions,
    ) -> Result<RerankingResult, AiMuxError> {
        let voyage_options = parse_voyage_reranking_options(options.provider_options.as_ref());

        let mut warnings = Vec::new();

        // Convert documents to strings.
        let documents: Vec<String> = match &options.documents {
            RerankingDocuments::Text { values } => values.clone(),
            RerankingDocuments::Object { values } => {
                warnings.push(Warning::Compatibility {
                    feature: "object documents".to_string(),
                    details: Some("Object documents are converted to strings.".to_string()),
                });
                values
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect()
            }
        };

        let mut body = json!({
            "query": options.query,
            "documents": documents,
            "model": self.model_id,
            "top_k": options.top_n,
        });

        if let Some(return_documents) = voyage_options.return_documents {
            body["return_documents"] = json!(return_documents);
        }
        if let Some(truncation) = voyage_options.truncation {
            body["truncation"] = json!(truncation);
        }

        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let body = exchange.transform_body(body);

        let resp = aimux_provider_utils::post_json_to_api(
            exchange.request(exchange.url("/rerank"), options),
            body.clone(),
            aimux_provider_utils::create_json_response_handler::<VoyageRerankingResponse>(),
            voyage_failed_response_handler(),
        )
        .await?;

        // Capture response headers.
        let response_headers = resp.response_headers;

        let raw_body = resp.raw_value.unwrap_or(Value::Null);
        let data = resp.value;

        let ranking: Vec<RerankingRank> = data
            .data
            .into_iter()
            .map(|r| RerankingRank {
                index: r.index,
                relevance_score: r.relevance_score,
            })
            .collect();

        Ok(RerankingResult {
            ranking,
            provider_metadata: None,
            warnings: Some(warnings),
            response: Some(RerankingResponse {
                id: None,
                timestamp: None,
                model_id: None,
                headers: Some(response_headers),
                body: Some(raw_body),
            }),
        })
    }
}
