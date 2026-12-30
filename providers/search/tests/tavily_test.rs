//! Tavily search provider tests.

use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_provider::provider::Provider;
use aimux_provider::search_model::{SearchCallOptions, SearchModel};

use aimux_provider_utils::Resolvable;
use aimux_search::tavily::{TavilyProvider, TavilyProviderSettings, create_tavily};

fn make_provider(server: &MockServer) -> TavilyProvider {
    let config = TavilyProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    create_tavily(config).unwrap()
}

#[test]
fn language_model_returns_unsupported() {
    let provider = create_tavily(TavilyProviderSettings {
        api_key: Some(Resolvable::Value("test-key".to_string())),
        ..Default::default()
    })
    .unwrap();
    assert!(provider.language_model("any").is_err());
}

#[tokio::test]
async fn do_search_returns_results() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query": "rust lang",
            "answer": "Rust is a systems programming language.",
            "results": [
                {"title": "Rust", "url": "https://rust-lang.org", "content": "Rust is...", "score": 0.95}
            ]
        })))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let model = provider.search_model();
    let result = model
        .do_search(&SearchCallOptions::new("rust lang"))
        .await
        .expect("should succeed");

    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].title.as_deref(), Some("Rust"));
    assert_eq!(
        result.results[0].url.as_deref(),
        Some("https://rust-lang.org")
    );
    assert_eq!(result.results[0].score, Some(0.95));
    assert_eq!(
        result.answer.as_deref(),
        Some("Rust is a systems programming language.")
    );
}

#[tokio::test]
async fn uses_bearer_auth_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer my-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": []})))
        .mount(&server)
        .await;

    let config = TavilyProviderSettings {
        api_key: Some(Resolvable::Value("my-key".to_string())),
        base_url: Some(server.uri().to_string()),
        ..Default::default()
    };
    let provider = create_tavily(config).unwrap();
    let model = provider.search_model();
    model
        .do_search(&SearchCallOptions::new("test"))
        .await
        .expect("should succeed");
}

#[tokio::test]
async fn status_401_maps_to_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "detail": {"error": "Invalid API key"}
        })))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let model = provider.search_model();
    let result = model.do_search(&SearchCallOptions::new("test")).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn sends_singular_include_raw_content_and_reports_exact_warnings() {
    use aimux_provider::shared::Warning;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": []
        })))
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let model = provider.search_model();
    let mut options = SearchCallOptions::new("rust");
    options.max_results = Some(3);
    options.include_raw_content = Some(true);
    options.include_domains = Some(vec!["rust-lang.org".into()]);
    options.exclude_domains = Some(vec!["spam.example".into()]);
    options.time_range = Some("week".into());
    options.provider_options =
        Some(serde_json::from_value(serde_json::json!({ "tavily": { "topic": "news" } })).unwrap());

    let result = model.do_search(&options).await.expect("search succeeds");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["include_raw_content"], serde_json::json!(true));
    assert!(
        body.get("include_raw_contents").is_none(),
        "must not emit legacy plural include_raw_contents: {body}"
    );
    assert_eq!(body["max_results"], serde_json::json!(3));
    assert_eq!(
        body["include_domains"],
        serde_json::json!(["rust-lang.org"])
    );
    assert_eq!(body["exclude_domains"], serde_json::json!(["spam.example"]));

    assert_eq!(
        result.warnings,
        vec![
            Warning::Unsupported {
                feature: "timeRange".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "providerOptions".into(),
                details: None,
            },
        ]
    );
}
