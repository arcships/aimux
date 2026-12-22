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
    /// Recognized `provider_options[namespace]` keys read by this search adapter.
    ProviderOptions {
        namespace: &'static str,
        keys: &'static [&'static str],
    },
}

impl SearchOption {
    /// Every top-level [`SearchCallOptions`] field (excluding `providerOptions`,
    /// which is validated per namespace and key), in warning order.
    const TOP_LEVEL: [Self; 5] = [
        Self::MaxResults,
        Self::IncludeRawContent,
        Self::TimeRange,
        Self::IncludeDomains,
        Self::ExcludeDomains,
    ];

    /// The camelCase wire field name of [`SearchCallOptions`].
    fn wire_name(self) -> &'static str {
        match self {
            Self::MaxResults => "maxResults",
            Self::IncludeRawContent => "includeRawContent",
            Self::TimeRange => "timeRange",
            Self::IncludeDomains => "includeDomains",
            Self::ExcludeDomains => "excludeDomains",
            Self::ProviderOptions { .. } => "providerOptions",
        }
    }

    /// Whether the caller passed an effective value for this top-level option.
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
            Self::ProviderOptions { .. } => false,
        }
    }
}

/// `Warning::Unsupported` for every caller-set [`SearchCallOptions`] option (and
/// unrecognized `providerOptions` namespace or key) that the provider does not
/// map to its upstream request.
pub(crate) fn unsupported_option_warnings(
    options: &SearchCallOptions,
    mapped: &[SearchOption],
) -> Vec<Warning> {
    let mut warnings: Vec<Warning> = SearchOption::TOP_LEVEL
        .into_iter()
        .filter(|option| !mapped.contains(option) && option.is_set(options))
        .map(|option| Warning::Unsupported {
            feature: option.wire_name().to_owned(),
            details: None,
        })
        .collect();

    if let Some(provider_options) = options.provider_options.as_ref() {
        let recognized: Vec<(&str, &[&str])> = mapped
            .iter()
            .filter_map(|opt| match *opt {
                SearchOption::ProviderOptions { namespace, keys } => Some((namespace, keys)),
                _ => None,
            })
            .collect();

        let mut active_namespaces: Vec<(&str, Vec<&str>)> = provider_options
            .iter()
            .filter_map(|(ns, map)| {
                let mut keys: Vec<&str> = map
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, _)| key.as_str())
                    .collect();
                (!keys.is_empty()).then(|| {
                    keys.sort_unstable();
                    (ns.as_str(), keys)
                })
            })
            .collect();
        active_namespaces.sort_unstable_by_key(|(ns, _)| *ns);

        if !active_namespaces.is_empty() {
            if recognized.is_empty() {
                warnings.push(Warning::Unsupported {
                    feature: "providerOptions".to_owned(),
                    details: None,
                });
            } else {
                for (ns, keys) in active_namespaces {
                    if let Some((_, allowed_keys)) = recognized
                        .iter()
                        .find(|(recognized_ns, _)| *recognized_ns == ns)
                    {
                        for key in keys {
                            if !allowed_keys.contains(&key) {
                                warnings.push(Warning::Unsupported {
                                    feature: format!("providerOptions.{ns}.{key}"),
                                    details: None,
                                });
                            }
                        }
                    } else {
                        warnings.push(Warning::Unsupported {
                            feature: format!("providerOptions.{ns}"),
                            details: None,
                        });
                    }
                }
            }
        }
    }

    warnings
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
    let provider_label = exchange.provider();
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
            SearchOption::ProviderOptions {
                namespace: "serper",
                keys: &["gl"],
            },
        ];
        let warnings = unsupported_option_warnings(&options, &mapped);
        assert_eq!(
            unsupported_names(&warnings),
            vec!["includeRawContent", "timeRange"]
        );
    }

    #[test]
    fn search_warns_on_foreign_namespace_and_ignored_own_namespace_fields() {
        let mut options = SearchCallOptions::new("query");
        options.provider_options = Some(
            serde_json::from_value(serde_json::json!({
                "linkup": {
                    "depth": "deep",
                    "outputType": "sourcedAnswer",
                    "ignoredOwnField": true,
                    "nullField": null
                },
                "foreign_vendor": {
                    "foo": "bar"
                },
                "empty_vendor": {}
            }))
            .unwrap(),
        );
        let mapped = [SearchOption::ProviderOptions {
            namespace: "linkup",
            keys: &["depth", "outputType"],
        }];
        let warnings = unsupported_option_warnings(&options, &mapped);
        assert_eq!(
            unsupported_names(&warnings),
            vec![
                "providerOptions.foreign_vendor",
                "providerOptions.linkup.ignoredOwnField",
            ]
        );
    }

    #[test]
    fn search_ignores_unset_or_ineffective_option_values() {
        let mut options = SearchCallOptions::new("query");
        options.include_raw_content = Some(false);
        options.include_domains = Some(Vec::new());
        options.exclude_domains = Some(Vec::new());
        options.provider_options =
            Some(serde_json::from_value(serde_json::json!({"linkup": {"depth": null}})).unwrap());
        assert!(unsupported_option_warnings(&options, &[]).is_empty());
    }
}
