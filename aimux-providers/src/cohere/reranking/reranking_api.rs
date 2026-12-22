//! `reranking/cohere-reranking-api.ts`: the `/rerank` response schema.

use serde::{Deserialize, Serialize};

/// The response from the Cohere `/rerank` endpoint.
#[derive(Debug, Deserialize)]
pub(super) struct CohereRerankingResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) results: Vec<CohereRerankingResult>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CohereRerankingResult {
    pub(super) index: u32,
    pub(super) relevance_score: f64,
    /// Only returned for documents with at least one relevant span.
    #[serde(default)]
    pub(super) relevant_spans: Option<Vec<CohereRelevantSpan>>,
}

/// A span of a document that is relevant to the query.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CohereRelevantSpan {
    pub(super) start: serde_json::Number,
    pub(super) end: serde_json::Number,
    pub(super) score: serde_json::Number,
}
