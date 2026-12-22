//! Shared search exchange, execution, and result-building helpers.

use aimux_provider::ErrorCause;
use aimux_provider::error::AiMuxError;
use aimux_provider::search_model::{
    SearchCallOptions, SearchResponse, SearchResult, SearchResultItem,
};
use aimux_provider::shared::{SharedHeaders, Warning};
use aimux_provider_utils::{
    ResponseHandler, create_json_response_handler, get_from_api, post_json_to_api,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::EndpointConfig;
use super::exchange::Exchange;

/// An option field of [`SearchCallOptions`] that a provider may or may not map
/// to its upstream request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchOption {
    MaxResults,
    IncludeRawContent,
    TimeRange,
    IncludeDomains,
    ExcludeDomains,
    ProviderOptions,
}

impl SearchOption {
    /// Every option, in warning order.
    const ALL: [Self; 6] = [
        Self::MaxResults,
        Self::IncludeRawContent,
        Self::TimeRange,
        Self::IncludeDomains,
        Self::ExcludeDomains,
        Self::ProviderOptions,
    ];

    /// The camelCase wire field name of [`SearchCallOptions`].
    fn wire_name(self) -> &'static str {
        match self {
            Self::MaxResults => "maxResults",
            Self::IncludeRawContent => "includeRawContent",
            Self::TimeRange => "timeRange",
            Self::IncludeDomains => "includeDomains",
            Self::ExcludeDomains => "excludeDomains",
            Self::ProviderOptions => "providerOptions",
        }
    }

    /// Whether the caller passed an effective value for this option.
    fn is_set(self, options: &SearchCallOptions) -> bool {
        match self {
            Self::MaxResults => options.max_results.is_some(),
            Self::IncludeRawContent => options.include_raw_content == Some(true),
            Self::TimeRange => options.time_range.is_some(),
            Self::IncludeDomains => options
                .include_domains
                .as_ref()
                .is_some_and(|domains| !domains.is_empty()),
            Self::ExcludeDomains => options
                .exclude_domains
                .as_ref()
                .is_some_and(|domains| !domains.is_empty()),
            Self::ProviderOptions => options
                .provider_options
                .as_ref()
                .is_some_and(|provider_options| !provider_options.is_empty()),
        }
    }
}

/// `Warning::Unsupported` for every caller-set [`SearchCallOptions`] option that
/// the provider does not map to its upstream request.
pub(crate) fn unsupported_option_warnings(
    options: &SearchCallOptions,
    mapped: &[SearchOption],
) -> Vec<Warning> {
    SearchOption::ALL
        .into_iter()
        .filter(|option| !mapped.contains(option) && option.is_set(options))
        .map(|option| Warning::Unsupported {
            feature: option.wire_name().to_owned(),
            details: None,
        })
        .collect()
}

/// Build a [`SearchResult`] from mapped items, optional answer, and captured HTTP metadata.
fn search_result(
    results: Vec<SearchResultItem>,
    answer: Option<String>,
    response_headers: SharedHeaders,
    response_body: Option<Value>,
    warnings: Vec<Warning>,
) -> SearchResult {
    SearchResult {
        results,
        answer,
        provider_metadata: None,
        warnings,
        response: Some(SearchResponse {
            headers: Some(response_headers),
            body: response_body,
        }),
    }
}

/// Resolve `config`, send a JSON `POST` search request to `path`, and map the response.
pub(crate) async fn post_json_search<R, F>(
    config: &EndpointConfig,
    path: &str,
    options: &SearchCallOptions,
    mapped_options: &[SearchOption],
    body: Value,
    failed_response_handler: ResponseHandler<AiMuxError>,
    map_response: F,
) -> Result<SearchResult, AiMuxError>
where
    R: DeserializeOwned + Send + 'static,
    F: FnOnce(R) -> (Vec<SearchResultItem>, Option<String>),
{
    let exchange = config.exchange(options.headers.as_ref()).await?;
    let resp = post_json_to_api(
        exchange.request(exchange.url(path), options),
        body,
        create_json_response_handler::<R>(),
        failed_response_handler,
    )
    .await?;
    let (results, answer) = map_response(resp.value);
    Ok(search_result(
        results,
        answer,
        resp.response_headers,
        resp.raw_value,
        unsupported_option_warnings(options, mapped_options),
    ))
}

/// Send a `GET` query search using an already-resolved [`Exchange`] and map the response.
pub(crate) async fn get_query_search_with_exchange<R, B, F>(
    exchange: &Exchange,
    path: Option<&str>,
    provider_label: &str,
    options: &SearchCallOptions,
    mapped_options: &[SearchOption],
    build_query: B,
    failed_response_handler: ResponseHandler<AiMuxError>,
    map_response: F,
) -> Result<SearchResult, AiMuxError>
where
    R: DeserializeOwned + Send + 'static,
    B: FnOnce(&mut url::Url),
    F: FnOnce(R) -> (Vec<SearchResultItem>, Option<String>),
{
    let raw_url = match path {
        Some(p) => exchange.url(p),
        None => exchange.base_url().to_string(),
    };
    let label = provider_label
        .strip_suffix(".search")
        .unwrap_or(provider_label);
    let mut url = url::Url::parse(&raw_url).map_err(|e| AiMuxError::InvalidArgument {
        message: format!("invalid {label} endpoint: {e}"),
        cause: Some(ErrorCause::source(&e)),
    })?;
    build_query(&mut url);
    let resp = get_from_api(
        exchange.request(url.to_string(), options),
        create_json_response_handler::<R>(),
        failed_response_handler,
    )
    .await?;
    let (results, answer) = map_response(resp.value);
    Ok(search_result(
        results,
        answer,
        resp.response_headers,
        resp.raw_value,
        unsupported_option_warnings(options, mapped_options),
    ))
}

/// Resolve `config` and run [`get_query_search_with_exchange`].
pub(crate) async fn get_query_search<R, B, F>(
    config: &EndpointConfig,
    path: Option<&str>,
    options: &SearchCallOptions,
    mapped_options: &[SearchOption],
    build_query: B,
    failed_response_handler: ResponseHandler<AiMuxError>,
    map_response: F,
) -> Result<SearchResult, AiMuxError>
where
    R: DeserializeOwned + Send + 'static,
    B: FnOnce(&mut url::Url),
    F: FnOnce(R) -> (Vec<SearchResultItem>, Option<String>),
{
    let exchange = config.exchange(options.headers.as_ref()).await?;
    get_query_search_with_exchange(
        &exchange,
        path,
        &config.provider,
        options,
        mapped_options,
        build_query,
        failed_response_handler,
        map_response,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_options_set() -> SearchCallOptions {
        let mut options = SearchCallOptions::new("query");
        options.max_results = Some(5);
        options.include_raw_content = Some(true);
        options.time_range = Some("week".to_string());
        options.include_domains = Some(vec!["example.com".to_string()]);
        options.exclude_domains = Some(vec!["spam.example".to_string()]);
        options.provider_options =
            Some(serde_json::from_value(serde_json::json!({"serper": {"gl": "us"}})).unwrap());
        options
    }

    fn unsupported_names(warnings: &[Warning]) -> Vec<&str> {
        warnings
            .iter()
            .map(|warning| match warning {
                Warning::Unsupported { feature, details } => {
                    assert_eq!(details, &None);
                    feature.as_str()
                }
                other => panic!("unexpected warning: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn search_warns_for_every_unmapped_option() {
        let options = all_options_set();
        let warnings = unsupported_option_warnings(&options, &[]);
        assert_eq!(
            unsupported_names(&warnings),
            vec![
                "maxResults",
                "includeRawContent",
                "timeRange",
                "includeDomains",
                "excludeDomains",
                "providerOptions",
            ]
        );
    }

    #[test]
    fn search_skips_mapped_options() {
        let options = all_options_set();
        let mapped = [
            SearchOption::MaxResults,
            SearchOption::IncludeDomains,
            SearchOption::ExcludeDomains,
            SearchOption::ProviderOptions,
        ];
        let warnings = unsupported_option_warnings(&options, &mapped);
        assert_eq!(
            unsupported_names(&warnings),
            vec!["includeRawContent", "timeRange"]
        );
    }

    #[test]
    fn search_ignores_unset_or_ineffective_option_values() {
        let mut options = SearchCallOptions::new("query");
        options.include_raw_content = Some(false);
        options.include_domains = Some(Vec::new());
        options.exclude_domains = Some(Vec::new());
        options.provider_options = Some(Default::default());
        assert!(unsupported_option_warnings(&options, &[]).is_empty());
    }
}
