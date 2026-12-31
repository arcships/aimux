use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{
    SearchCallOptions, SearchModel, SearchResult, SearchResultItem,
};

use crate::shared::{EndpointConfig, SearchOption, post_json_search};

const MODEL_ID: &str = "keenable-search";

/// Keenable error body: a flat object with error, message and code.
/// Older nested error objects are also accepted.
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
        let provider_code = data
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| error.and_then(|e| e.get("code")).and_then(Value::as_str))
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct DomainFilter {
    host: String,
    path: String,
}

impl DomainFilter {
    fn parse(input: &str) -> Result<Self, AiMuxError> {
        let invalid =
            || AiMuxError::invalid_argument(format!("invalid Keenable include domain: {input:?}"));
        let value = input.trim();
        if value.is_empty()
            || value.chars().any(|c| {
                c.is_whitespace()
                    || c.is_control()
                    || matches!(c, '"' | '(' | ')' | '\\' | '*' | ',' | '|')
            })
        {
            return Err(invalid());
        }
        let candidate = if let Some((scheme, rest)) = value.split_once("://") {
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return Err(invalid());
            }
            format!("https://{rest}")
        } else {
            format!("https://{value}")
        };
        let parsed = url::Url::parse(&candidate).map_err(|_| invalid())?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(invalid());
        }
        let host = match parsed.host() {
            Some(url::Host::Domain(host)) => host.trim_end_matches('.').to_ascii_lowercase(),
            _ => return Err(invalid()),
        };
        if !host.contains('.')
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        {
            return Err(invalid());
        }
        let path = parsed.path().trim_end_matches('/').to_string();
        if (parsed.query().is_some() || parsed.fragment().is_some()) && !path.is_empty() {
            return Err(invalid());
        }
        Ok(Self { host, path })
    }

    fn site(&self) -> String {
        format!("{}{}", self.host, self.path)
    }

    fn matches(&self, value: &str) -> bool {
        let Ok(parsed) = url::Url::parse(value) else {
            return false;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return false;
        }
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let host_matches = host == self.host
            || host
                .strip_suffix(&self.host)
                .is_some_and(|prefix| prefix.ends_with('.'));
        if !host_matches {
            return false;
        }
        self.path.is_empty()
            || parsed.path() == self.path
            || parsed
                .path()
                .strip_prefix(&self.path)
                .is_some_and(|rest| rest.starts_with('/'))
    }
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
        let filters = options
            .include_domains
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|d| DomainFilter::parse(d))
            .collect::<Result<Vec<_>, _>>()?;
        let mut normalized = options.clone();
        if options.include_domains.is_some() {
            let mut sites = Vec::new();
            for filter in &filters {
                let site = filter.site();
                if !sites.contains(&site) {
                    sites.push(site);
                }
            }
            normalized.include_domains = Some(sites);
        }
        let options = &normalized;
        let mut body = build_request_body(options);
        if let Some(query) = query_with_sites(options) {
            body["query"] = json!(query);
        }
        let mut result = post_json_search(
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
        .await?;
        if !filters.is_empty() {
            // Enforce the caller's restriction
            // independently of operators already present in the query.
            result.results.retain(|item| {
                item.url
                    .as_deref()
                    .is_some_and(|u| filters.iter().any(|filter| filter.matches(u)))
            });
        }
        Ok(result)
    }
}
