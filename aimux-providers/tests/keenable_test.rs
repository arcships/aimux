//! Keenable search provider tests.

use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_provider::provider::Provider;
use aimux_provider::search_model::{SearchCallOptions, SearchModel};

use aimux_provider_utils::Resolvable;
use aimux_providers::{KeenableProvider, KeenableProviderSettings, create_keenable};

fn make_provider(server: &MockServer) -> KeenableProvider {
    let config = KeenableProviderSettings {
        api_key: Some(Resolvable::Value("keen_test_key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    create_keenable(config).unwrap()
}

#[test]
fn language_model_returns_unsupported() {
    let provider = create_keenable(KeenableProviderSettings {
        api_key: Some(Resolvable::Value("keen_test_key".to_string())),
        ..Default::default()
    })
    .unwrap();
    assert!(provider.language_model("any").is_err());
}

#[tokio::test]
async fn do_search_sends_key_header_and_maps_snippet() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", "keen_test_key"))
        .and(body_partial_json(serde_json::json!({
            "query": "rust lang",
            "max_results": 3,
            "site": "rust-lang.org"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query": "rust lang",
            "results": [
                {"title": "Rust", "url": "https://rust-lang.org", "snippet": "Rust is..."}
            ]
        })))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let model = provider.search_model();
    let mut options = SearchCallOptions::new("rust lang");
    options.max_results = Some(3);
    options.include_domains = Some(vec!["rust-lang.org".to_string()]);
    let result = model.do_search(&options).await.expect("should succeed");

    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].title.as_deref(), Some("Rust"));
    assert_eq!(
        result.results[0].url.as_deref(),
        Some("https://rust-lang.org")
    );
    assert_eq!(result.results[0].content.as_deref(), Some("Rust is..."));
    assert_eq!(model.provider(), "keenable.search");
}

#[tokio::test]
async fn several_include_domains_become_site_operators() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(body_partial_json(serde_json::json!({
            "query": "rust lang (site:rust-lang.org OR site:docs.rs)",
            "exclude_domains": ["example.com"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": []})))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let mut options = SearchCallOptions::new("rust lang");
    options.include_domains = Some(vec!["rust-lang.org".to_string(), "docs.rs".to_string()]);
    options.exclude_domains = Some(vec!["example.com".to_string()]);
    let result = provider
        .search_model()
        .do_search(&options)
        .await
        .expect("should succeed");
    assert!(result.results.is_empty());
}

#[tokio::test]
async fn http_error_is_reported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Authentication failed", "code": "invalid_api_key"}
        })))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let err = provider
        .search_model()
        .do_search(&SearchCallOptions::new("rust lang"))
        .await
        .expect_err("should fail");
    assert!(err.to_string().contains("Authentication failed"), "{err}");
}
