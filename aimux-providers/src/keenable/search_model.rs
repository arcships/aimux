use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{
    SearchCallOptions, SearchModel, SearchResult, SearchResultItem,
};

use crate::shared::{EndpointConfig, SearchOption, post_json_search};

const MODEL_ID: &str = "keenable-search";

/// Keenable error body: `{ "error": { "message": "...", "code": "..." } }`
/// or a plain `{ "message": "..." }`.
fn keenable_failed_response_handler() -> aimux_provider_utils::ResponseHandler<AiMuxError> {
    aimux_provider_utils::create_json_error_response_handler(|data| {
        let error = data.get("error");
        let message = error
            .and_then(|e| e.get("message"))
            .or_else(|| data.get("message"))
            .and_then(Value::as_str)
            .or_else(|| error.and_then(Value::as_str))
            .unwrap_or("Keenable request failed")
            .to_string();
        let provider_code = error
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str)
            .map(str::to_string);
        aimux_provider_utils::ProviderErrorParts {
            message,
            provider_code,
        }
    })
}

fn build_request_body(options: &SearchCallOptions) -> Value {
    let mut body = json!({ "query": options.query });
    if let Some(max) = options.max_results {
        body["max_results"] = json!(max);
    }
    if let Some(include) = &options.include_domains {
        // Keenable takes one `site`; several domains go into the query as
        // `site:` operators, which the API documents for this case.
        if include.len() == 1 {
            body["site"] = json!(include[0]);
        }
    }
    if let Some(exclude) = &options.exclude_domains {
        body["exclude_domains"] = json!(exclude);
    }
    body
}

fn query_with_sites(options: &SearchCallOptions) -> Option<String> {
    let include = options.include_domains.as_ref()?;
    if include.len() < 2 {
        return None;
    }
    let sites = include
        .iter()
        .map(|d| format!("site:{d}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    Some(format!("{} ({sites})", options.query))
}

#[derive(Debug, Deserialize)]
struct KeenableResult {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    snippet: Option<String>,
}

#[derive(Debug, Deserialize)]
struct KeenableResponse {
    #[serde(default)]
    results: Vec<KeenableResult>,
}

/// Field mapping: `title` → `title`, `url` → `url`, `snippet` → `content`.
fn map_results(entries: Vec<KeenableResult>) -> Vec<SearchResultItem> {
    entries
        .into_iter()
        .map(|r| SearchResultItem {
            title: r.title,
            url: r.url,
            content: r.snippet,
            raw_content: None,
            score: None,
            provider_metadata: None,
        })
        .collect()
}

/// A Keenable search model.
pub struct KeenableSearchModel {
    config: EndpointConfig,
}

impl KeenableSearchModel {
    pub(crate) fn from_config(config: EndpointConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchModel for KeenableSearchModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        MODEL_ID
    }

    async fn do_search(&self, options: &SearchCallOptions) -> Result<SearchResult, AiMuxError> {
        let mut body = build_request_body(options);
        if let Some(query) = query_with_sites(options) {
            body["query"] = json!(query);
        }
        post_json_search(
            &self.config,
            "/v1/search",
            options,
            &[
                SearchOption::MaxResults,
                SearchOption::IncludeDomains,
                SearchOption::ExcludeDomains,
            ],
            body,
            keenable_failed_response_handler(),
            |parsed: KeenableResponse| (map_results(parsed.results), None),
        )
        .await
    }
}
