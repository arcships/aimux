use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{
    SearchCallOptions, SearchModel, SearchResult, SearchResultItem,
};

use crate::shared::{EndpointConfig, post_json_search};

/// Fixed model ID for the Parallel AI search model.
const MODEL_ID: &str = "parallel-search";

/// Failed-response handler of the Parallel AI endpoint: `message`, and `type`
/// else `code` as the provider code, from the body's `error` object, or from
/// the top level when there is none. This is the mapping the endpoint used
/// with the removed shared handler; it is not an AI SDK schema.
fn parallel_ai_failed_response_handler() -> aimux_provider_utils::ResponseHandler<AiMuxError> {
    crate::shared::message_type_error_response_handler()
}

/// Build the Parallel AI `/v1/search` request body (pure function).
///
/// The single `query` is used both as the `objective` and as the sole entry
/// in the `search_queries` array.
fn build_request_body(options: &SearchCallOptions) -> Value {
    json!({
        "objective": options.query,
        "search_queries": [options.query],
        "mode": "advanced",
    })
}

/// A single Parallel AI result entry. `excerpts` is a list of snippet
/// strings; all fields are optional so unknown-but-legal values degrade
/// safely.
#[derive(Debug, Deserialize)]
struct ParallelAiResult {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    excerpts: Vec<String>,
}

/// The response from the Parallel AI `/v1/search` endpoint.
#[derive(Debug, Deserialize)]
struct ParallelAiResponse {
    #[serde(default)]
    results: Vec<ParallelAiResult>,
}

fn map_results(entries: Vec<ParallelAiResult>) -> Vec<SearchResultItem> {
    entries
        .into_iter()
        .map(|r| SearchResultItem {
            title: r.title,
            url: r.url,
            // Join excerpt snippets into a single content string.
            content: if r.excerpts.is_empty() {
                None
            } else {
                Some(r.excerpts.join("\n"))
            },
            raw_content: None,
            score: None,
            provider_metadata: None,
        })
        .collect()
}

/// A Parallel AI search model.
pub struct ParallelAiSearchModel {
    config: EndpointConfig,
    path: &'static str,
}

impl ParallelAiSearchModel {
    pub(crate) fn from_config(config: EndpointConfig, base_url: &str) -> Self {
        // The provider's shared base URL is the Decisions root
        // (`https://api.parallel.ai/v1`, the `@ai-sdk/parallel` default);
        // search lives at that root's `/search`, while a host-root base URL
        // (the historical search-only usage) gets the `/v1` prefix.
        let path = if base_url.trim_end_matches('/').ends_with("/v1") {
            "/search"
        } else {
            "/v1/search"
        };
        Self { config, path }
    }
}

#[async_trait]
impl SearchModel for ParallelAiSearchModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        MODEL_ID
    }

    async fn do_search(&self, options: &SearchCallOptions) -> Result<SearchResult, AiMuxError> {
        let body = build_request_body(options);
        post_json_search(
            &self.config,
            self.path,
            options,
            &[],
            body,
            parallel_ai_failed_response_handler(),
            |data: ParallelAiResponse| (map_results(data.results), None),
        )
        .await
    }
}
