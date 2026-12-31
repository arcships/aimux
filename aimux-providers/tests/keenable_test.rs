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

#[tokio::test]
async fn include_domains_are_enforced_on_returned_results() {
    for domains in [
        vec![" HTTPS://Rust-Lang.org/ ", "DOCS.rs."],
        vec![" RUST-LANG.org. "],
    ] {
        for query in [
            "rust site:github.com",
            r#"rust "unbalanced"#,
            "rust (site:github.com OR",
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "results": [
                        {"title": "allowed", "url": "https://rust-lang.org/learn"},
                        {"title": "subdomain", "url": "https://doc.rust-lang.org/book"},
                        {"title": "second", "url": "https://docs.rs/serde"},
                        {"title": "other", "url": "https://github.com/rust-lang/rust"},
                        {"title": "suffix", "url": "https://notrust-lang.org/"},
                        {"title": "prefix", "url": "https://rust-lang.org.evil.example/"},
                        {"title": "userinfo", "url": "https://rust-lang.org@evil.example/"},
                        {"title": "missing"},
                        {"title": "malformed", "url": "not a url"}
                    ]
                })))
                .mount(&server)
                .await;
            let provider = make_provider(&server);
            let mut options = SearchCallOptions::new(query);
            options.include_domains = Some(domains.iter().map(ToString::to_string).collect());
            let result = provider.search_model().do_search(&options).await.unwrap();
            let titles: Vec<_> = result
                .results
                .iter()
                .map(|r| r.title.as_deref().unwrap())
                .collect();
            if domains.len() == 1 {
                assert_eq!(titles, vec!["allowed", "subdomain"]);
            } else {
                assert_eq!(titles, vec!["allowed", "subdomain", "second"]);
            }
            let requests = server.received_requests().await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
            if domains.len() == 1 {
                assert_eq!(body["site"], "rust-lang.org");
                assert_eq!(body["query"], query);
            } else {
                assert_eq!(
                    body["query"],
                    format!("{query} (site:rust-lang.org OR site:docs.rs)")
                );
            }
        }
    }
}

#[tokio::test]
async fn include_domain_paths_are_enforced() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"url": "https://github.com/microsoft"},
                {"url": "https://github.com/microsoft/terminal"},
                {"url": "https://github.com/microsoft-other/repo"},
                {"url": "https://github.com/other"}
            ]
        })))
        .mount(&server)
        .await;
    let provider = make_provider(&server);
    let mut options = SearchCallOptions::new("terminal");
    options.include_domains = Some(vec!["github.com/microsoft".to_string()]);
    let result = provider.search_model().do_search(&options).await.unwrap();
    assert_eq!(result.results.len(), 2);
}

#[tokio::test]
async fn invalid_include_domains_fail_before_request() {
    let server = MockServer::start().await;
    let provider = make_provider(&server);
    for domain in [
        "",
        " ",
        "rust-lang.org OR site:github.com",
        "ftp://rust-lang.org",
        "https://user@rust-lang.org",
        "*.rust-lang.org",
        "127.0.0.1",
        "rust-lang.org)",
    ] {
        let mut options = SearchCallOptions::new("rust");
        options.include_domains = Some(vec![domain.to_string()]);
        let err = provider
            .search_model()
            .do_search(&options)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("invalid Keenable include domain"),
            "{domain}: {err}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn documented_error_codes_are_preserved() {
    for (status, error, message, code) in [
        (401, "Unauthorized", "Invalid API key", "invalid_api_key"),
        (400, "Bad Request", "Invalid query", "invalid_parameter"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(serde_json::json!({
                    "error": error,
                    "message": message,
                    "code": code,
                    "type": "invalid_request"
                })),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server);
        let err = provider
            .search_model()
            .do_search(&SearchCallOptions::new("rust"))
            .await
            .unwrap_err();
        match err {
            aimux_provider::error::AiMuxError::ApiCall(api) => {
                assert_eq!(api.status_code, Some(status));
                assert_eq!(api.provider_code.as_deref(), Some(code));
                assert_eq!(api.message, message);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
