//! Unit tests for Rerank 5 options and relevant spans metadata
//! (`@ai-sdk/cohere` `src/reranking/cohere-reranking-*.ts`).
//!
//! Supplementary boundary tests beyond the upstream
//! `cohere-reranking-model.test.ts` cases, kept beside the rest of the
//! `@ai-sdk/cohere` unit tests under `cohere/tests/`.

use std::sync::Arc;

use crate::cohere::chat_language_model_options::NAMESPACE;

use aimux_provider::error::AiMuxError;
use aimux_provider::reranking_model::{
    RerankingCallOptions, RerankingDocuments, RerankingModel, RerankingResult,
};
use aimux_provider::shared::SharedProviderOptions;
use serde_json::{Value, json};

use crate::cohere::{CohereProvider, CohereProviderSettings, create_cohere};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

fn provider(fetch: &Arc<MockFetch>) -> CohereProvider {
    create_cohere(CohereProviderSettings {
        api_key: Some("test-api-key".into()),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap()
}

fn response_body() -> Value {
    json!({
        "id": "resp-1",
        "results": [
            {
                "index": 1,
                "relevance_score": 0.9,
                "relevant_spans": [
                    { "start": 0, "end": 5, "score": 0.8 },
                    { "start": 6, "end": 9, "score": 0.4 }
                ]
            },
            { "index": 0, "relevance_score": 0.2, "relevant_spans": null },
            { "index": 2, "relevance_score": 0.1 }
        ]
    })
}

fn documents() -> RerankingDocuments {
    RerankingDocuments::Text {
        values: vec!["sunny day".into(), "rainy day".into(), "cloudy day".into()],
    }
}

fn options_with_cohere(cohere_options: &Value) -> SharedProviderOptions {
    let mut options = serde_json::Map::new();
    options.insert(NAMESPACE.to_owned(), cohere_options.clone());
    serde_json::from_value(Value::Object(options)).unwrap()
}

async fn rerank_with(
    cohere_options: Option<Value>,
    response: Value,
) -> (Arc<MockFetch>, RerankingResult) {
    let fetch = MockFetch::new(vec![Canned::json(&response)]);
    let mut options = RerankingCallOptions::new("rainy day", documents());
    if let Some(cohere_options) = cohere_options {
        options.provider_options = Some(options_with_cohere(&cohere_options));
    }
    let result = provider(&fetch)
        .reranking("rerank-v5.0-pro")
        .do_rerank(&options)
        .await
        .unwrap();
    (fetch, result)
}

#[tokio::test]
async fn sends_relevant_spans_with_threshold_and_max_spans() {
    let (fetch, _) = rerank_with(
        Some(json!({ "relevantSpans": { "threshold": 0.2, "maxSpans": 3 } })),
        response_body(),
    )
    .await;
    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].json_body()["relevant_spans"],
        json!({ "mode": "enabled", "threshold": 0.2, "max_spans": 3 })
    );
}

#[tokio::test]
async fn sends_relevant_spans_enabled_with_defaults_for_empty_object() {
    let (fetch, _) = rerank_with(Some(json!({ "relevantSpans": {} })), response_body()).await;
    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].json_body()["relevant_spans"],
        json!({ "mode": "enabled" })
    );
}

#[tokio::test]
async fn omits_relevant_spans_when_option_is_not_set() {
    let (fetch, _) = rerank_with(Some(json!({})), response_body()).await;
    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].json_body().get("relevant_spans").is_none());
}

#[tokio::test]
async fn returns_relevant_spans_in_provider_metadata_in_response_order() {
    let (_, result) = rerank_with(Some(json!({ "relevantSpans": {} })), response_body()).await;
    let metadata = result
        .provider_metadata
        .expect("provider metadata is present");
    let mut expected = serde_json::Map::new();
    expected.insert(
        NAMESPACE.to_owned(),
        json!({
            "relevantSpans": [
                {
                    "index": 1,
                    "spans": [
                        { "start": 0, "end": 5, "score": 0.8 },
                        { "start": 6, "end": 9, "score": 0.4 }
                    ]
                },
                { "index": 0, "spans": [] },
                { "index": 2, "spans": [] }
            ]
        }),
    );
    assert_eq!(
        serde_json::to_value(metadata).unwrap(),
        Value::Object(expected)
    );
}

#[tokio::test]
async fn omits_provider_metadata_when_relevant_spans_option_is_not_set() {
    let (_, result) = rerank_with(Some(json!({})), response_body()).await;
    assert!(result.provider_metadata.is_none());
}

#[tokio::test]
async fn rejects_values_outside_the_relevant_spans_schema_before_sending() {
    for cohere in [
        json!({ "relevantSpans": null }),
        json!({ "relevantSpans": { "threshold": "0.2" } }),
        json!({ "relevantSpans": { "maxSpans": null } }),
    ] {
        let fetch = MockFetch::new(Vec::new());
        let mut options = RerankingCallOptions::new("rainy day", documents());
        options.provider_options = Some(options_with_cohere(&cohere));
        let Err(error) = provider(&fetch)
            .reranking("rerank-v5.0-pro")
            .do_rerank(&options)
            .await
        else {
            panic!("{cohere} fails");
        };
        let AiMuxError::InvalidArgument { message, cause } = &error else {
            panic!("expected InvalidArgument for {cohere}, got {error:?}");
        };
        assert_eq!(
            message,
            "Invalid argument for parameter providerOptions: invalid cohere provider options",
            "{cohere}"
        );
        assert!(cause.is_some(), "{cohere}");
        assert!(fetch.seen().is_empty(), "{cohere}");
    }
}
