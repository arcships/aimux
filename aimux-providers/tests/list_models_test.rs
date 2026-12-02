//! Integration tests for `ProviderDiscovery::list_models` (RFC-0027).
//!
//! `list_models` returns `RuntimeModel` (provider's official data only).
//! Community catalogue (`get_model_specs`) is tested separately — the two are
//! deliberately decoupled.

use std::path::Path;

use serde_json::Value;
use serial_test::serial;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_provider::provider::{ModelLimits, ProviderDiscovery, RuntimeModel};
use aimux_providers::catalogue;
use aimux_providers::openai::{OpenAIProviderSettings, create_openai};
use aimux_providers::{PresetSettings, create_provider};

async fn mount_cassette_file(server: &MockServer, cassette_path: &Path) -> String {
    let text = std::fs::read_to_string(cassette_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", cassette_path.display()));
    let v: Value = serde_json::from_str(&text).expect("cassette is JSON");
    let req = &v["request"];
    let m = req["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
    let p = req["path"]
        .as_str()
        .expect("cassette has request.path")
        .to_string();
    let resp = &v["response"];
    let status = resp["status"].as_u64().unwrap_or(200) as u16;
    let body = resp["body"].as_str().unwrap_or("");
    let mut template = ResponseTemplate::new(status).set_body_bytes(body.as_bytes().to_vec());
    if let Some(headers) = resp["headers"].as_object() {
        for (name, val) in headers {
            if let Some(s) = val.as_str() {
                template = template.append_header(name.as_str(), s);
            }
        }
    }
    Mock::given(method(m.as_str()))
        .and(path(p.as_str()))
        .respond_with(template)
        .mount(server)
        .await;
    p
}

fn base_url_for(server_uri: &str, cassette_path_str: &str) -> String {
    let base = cassette_path_str
        .strip_suffix("/models")
        .unwrap_or(cassette_path_str);
    format!("{server_uri}{base}")
}

#[tokio::test]
#[serial]
async fn openai_provider_list_models() {
    let server = MockServer::start().await;
    let cassette = Path::new("tests/cassettes/openai/list_models_smoke.json");
    let recorded_path = mount_cassette_file(&server, cassette).await;
    let base_url = base_url_for(&server.uri(), &recorded_path);
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(base_url),
        ..Default::default()
    })
    .unwrap();
    let models: Vec<RuntimeModel> = provider.list_models().await.unwrap();
    assert!(models.iter().any(|m| m.id == "gpt-4o"));
    assert!(models.iter().all(|m| m.owned_by.is_some()));
}

#[tokio::test]
#[serial]
async fn deepseek_provider_list_models_via_discovery_handle() {
    let server = MockServer::start().await;
    let cassette = Path::new("tests/cassettes/deepseek/list_models_smoke.json");
    let recorded_path = mount_cassette_file(&server, cassette).await;
    let base_url = base_url_for(&server.uri(), &recorded_path);
    let provider = create_provider(
        "deepseek",
        PresetSettings {
            api_key: Some("test-key".to_string().into()),
            base_url: Some(base_url),
            ..Default::default()
        },
    )
    .unwrap();
    let handle = provider.discovery().expect("deepseek lists its models");
    let models = handle.list_models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert!(models.iter().any(|m| m.id == "deepseek-v4-flash"));
    assert!(models.iter().any(|m| m.id == "deepseek-v4-pro"));
}

#[tokio::test]
#[serial]
async fn discovery_then_language_model() {
    let server = MockServer::start().await;
    let cassette = Path::new("tests/cassettes/deepseek/list_models_smoke.json");
    let recorded_path = mount_cassette_file(&server, cassette).await;
    let base_url = base_url_for(&server.uri(), &recorded_path);
    let handle = create_provider(
        "deepseek",
        PresetSettings {
            api_key: Some("test-key".to_string().into()),
            base_url: Some(base_url),
            ..Default::default()
        },
    )
    .unwrap();
    let discovery = handle.discovery().expect("deepseek lists its models");
    let models = discovery.list_models().await.unwrap();
    let first_id = models[0].id.clone();
    let _model = handle.language_model(&first_id).unwrap();
}

#[tokio::test]
#[serial]
async fn anthropic_list_models() {
    let server = MockServer::start().await;
    let cassette = Path::new("tests/cassettes/anthropic/list_models_smoke.json");
    let _ = mount_cassette_file(&server, cassette).await;
    let base_url = server.uri().trim_end_matches('/').to_string();
    use aimux_providers::anthropic::{AnthropicProviderSettings, create_anthropic};
    let provider = create_anthropic(AnthropicProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{base_url}/v1")),
        ..Default::default()
    })
    .unwrap();
    let models: Vec<RuntimeModel> = provider.list_models().await.unwrap();
    assert!(!models.is_empty());
    assert!(models.iter().all(|m| !m.id.is_empty()));
}

#[tokio::test]
#[serial]
async fn google_list_models() {
    let server = MockServer::start().await;
    let cassette = Path::new("tests/cassettes/gemini/list_models_smoke.json");
    let recorded_path = mount_cassette_file(&server, cassette).await;
    let base_url = format!(
        "{}{}",
        server.uri(),
        recorded_path
            .strip_suffix("/models")
            .unwrap_or(&recorded_path)
    );
    use aimux_providers::google::{GoogleProviderSettings, create_google};
    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(base_url),
        ..Default::default()
    })
    .unwrap();
    let models: Vec<RuntimeModel> = provider.list_models().await.unwrap();
    assert!(!models.is_empty());
    assert!(models.iter().all(|m| !m.id.starts_with("models/")));
}

#[tokio::test]
#[serial]
async fn list_models_malformed_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"not json at all".to_vec()))
        .mount(&server)
        .await;
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let err = provider.list_models().await.unwrap_err();
    assert!(matches!(
        err,
        aimux_provider::AiMuxError::ApiCall(ref detail)
            if detail.status_code == Some(200)
                && detail.message.starts_with("Invalid JSON response:")
    ));
}

#[tokio::test]
#[serial]
async fn list_models_empty_data() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(br#"{"data":[]}"#.to_vec()))
        .mount(&server)
        .await;
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let models: Vec<RuntimeModel> = provider.list_models().await.unwrap();
    assert!(models.is_empty());
}

/// `list_models` of a by-name provider against `body` served at `/v1/models`.
async fn listed(name: &str, body: Value) -> Vec<RuntimeModel> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = create_provider(
        name,
        PresetSettings {
            api_key: Some("test-key".to_string().into()),
            base_url: Some(format!("{}/v1", server.uri())),
            ..Default::default()
        },
    )
    .unwrap();
    provider
        .discovery()
        .expect("the provider lists its models")
        .list_models()
        .await
        .unwrap()
}

fn limits(models: &[RuntimeModel], id: &str) -> Value {
    let model = models.iter().find(|model| model.id == id).unwrap();
    serde_json::to_value(&model.limits).unwrap()
}

/// The limits a provider declares in its list response are carried on the
/// listed model (#402): OpenRouter's `context_length` and
/// `top_provider.max_completion_tokens`, vLLM's `max_model_len`. Nothing is
/// inferred: a model with no limit keys has none, and a value that is not an
/// integer is ignored rather than failing the list.
#[tokio::test]
#[serial]
async fn list_models_carries_the_limits_the_provider_declares() {
    let models = listed(
        "openrouter",
        serde_json::json!({ "data": [
            { "id": "openai/gpt-4o", "context_length": 128000,
              "top_provider": { "context_length": 128000, "max_completion_tokens": 16384,
                                "is_moderated": true } },
            { "id": "meta/llama", "context_length": 131072,
              "top_provider": { "max_completion_tokens": null } },
            { "id": "odd/model", "context_length": "8k" },
            { "id": "bare/model" },
            { "id": "scoped/model",
              "top_provider": { "context_length": 65536, "max_completion_tokens": 8192 } }
        ] }),
    )
    .await;
    assert_eq!(
        limits(&models, "openai/gpt-4o"),
        serde_json::json!({ "context": 128000, "output": 16384 })
    );
    assert_eq!(
        limits(&models, "meta/llama"),
        serde_json::json!({ "context": 131072 })
    );
    assert_eq!(limits(&models, "odd/model"), Value::Null);
    assert_eq!(limits(&models, "bare/model"), Value::Null);
    // A window declared only on `top_provider` is read from there.
    assert_eq!(
        limits(&models, "scoped/model"),
        serde_json::json!({ "context": 65536, "output": 8192 })
    );

    let models = listed(
        "vllm",
        serde_json::json!({ "object": "list", "data": [
            { "id": "Qwen/Qwen3-8B", "object": "model", "owned_by": "vllm",
              "max_model_len": 32768 },
            { "id": "both/model", "object": "model", "context_length": 8192,
              "max_model_len": 32768 }
        ] }),
    )
    .await;
    assert_eq!(
        limits(&models, "Qwen/Qwen3-8B"),
        serde_json::json!({ "context": 32768 })
    );
    // With both declared, the top-level `context_length` is the window.
    assert_eq!(
        limits(&models, "both/model"),
        serde_json::json!({ "context": 8192 })
    );

    // A native package on the shared OpenAI-shaped list reads the same keys.
    let models = listed(
        "groq",
        serde_json::json!({ "data": [
            { "id": "llama-3.3-70b-versatile", "owned_by": "Meta", "context_length": 131072 }
        ] }),
    )
    .await;
    assert_eq!(
        limits(&models, "llama-3.3-70b-versatile"),
        serde_json::json!({ "context": 131072 })
    );
}

#[tokio::test]
#[serial]
async fn list_models_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(500)
                // A zero retry hint keeps the default retries instant.
                .insert_header("retry-after-ms", "0")
                .set_body_bytes(br#"{"error":"internal"}"#.to_vec()),
        )
        .mount(&server)
        .await;
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let err = provider.list_models().await.unwrap_err();
    assert!(!err.to_string().is_empty());
}

#[test]
fn catalogue_normalize_and_lookup() {
    assert_eq!(
        catalogue::normalize_provider_name("fireworks-ai"),
        Some("fireworks")
    );
    assert_eq!(
        catalogue::normalize_provider_name("google-vertex"),
        Some("google_vertex")
    );
    let anya2a = serde_json::json!({"updated_at":"1","providers":{"fireworks-ai":{"models":[{"id":"fw-1","type":"chat","tool_call":true}]}}});
    let cat = catalogue::parse_anya2a_all(&anya2a).unwrap();
    assert!(cat.lookup("fireworks", "fw-1").is_some());
    assert!(cat.lookup("fireworks-ai", "fw-1").is_none());
}

#[test]
fn parse_anya2a_missing_providers_key() {
    let err = catalogue::parse_anya2a_all(&serde_json::json!({"updated_at":"0"})).unwrap_err();
    assert!(matches!(err, aimux_provider::AiMuxError::JsonParse { .. }));
}

#[tokio::test]
#[serial]
async fn get_model_specs_success() {
    let server = MockServer::start().await;
    let body = r#"{"updated_at":"12345","providers":{"deepseek":{"models":[{"id":"deepseek-chat","type":"chat","tool_call":true}]}}}"#;
    Mock::given(method("GET"))
        .and(path("/all.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("content-type", "application/json")
                .set_body_bytes(body.as_bytes().to_vec()),
        )
        .mount(&server)
        .await;
    let cat = aimux_providers::get_model_specs(Some(&format!("{}/all.json", server.uri())))
        .await
        .unwrap();
    assert_eq!(cat.updated_at, 12345);
    assert!(cat.lookup("deepseek", "deepseek-chat").is_some());
}

#[tokio::test]
#[serial]
async fn get_model_specs_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/all.json"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let err = aimux_providers::get_model_specs(Some(&format!("{}/all.json", server.uri())))
        .await
        .unwrap_err();
    assert!(!err.to_string().is_empty());
}

#[test]
fn model_spec_serde_roundtrip() {
    use aimux_provider_utils::model_catalogue::*;
    let spec = ModelSpec {
        display_name: Some("GPT-4o".into()),
        r#type: ModelType::Chat,
        limits: ModelLimits {
            context: Some(128000),
            output: Some(16384),
            input: None,
        },
        modalities: ModelModalities {
            input: vec![Modality::Text, Modality::Image],
            output: vec![Modality::Text],
        },
        capabilities: ModelCapabilities {
            tool_call: true,
            structured_output: true,
            temperature: true,
            attachment: true,
        },
        reasoning: Some(ReasoningSpec {
            supported: true,
            default_enabled: false,
            mode: Some(ReasoningMode::Effort),
            effort_default: Some("high".into()),
            effort_options: vec!["low".into(), "high".into()],
            budget_min: None,
            interleaved: true,
            visibility: Some(ReasoningVisibility::Summary),
        }),
        cost: Some(ModelCost {
            input: Some(2.5),
            output: Some(10.0),
            cache_read: Some(1.25),
            cache_write: None,
        }),
        source: CatalogueSource::Anya2a,
        provider: Some("openai".into()),
        raw: None,
    };
    let json = serde_json::to_string(&spec).unwrap();
    assert_eq!(spec, serde_json::from_str::<ModelSpec>(&json).unwrap());
}

#[test]
fn modality_other_fallback() {
    assert_eq!(
        serde_json::from_str::<aimux_provider_utils::model_catalogue::Modality>(r#""quantum""#)
            .unwrap(),
        aimux_provider_utils::model_catalogue::Modality::Other
    );
}

#[test]
fn model_type_image_edit_alias() {
    assert_eq!(
        serde_json::from_str::<aimux_provider_utils::model_catalogue::ModelType>(r#""image-edit""#)
            .unwrap(),
        aimux_provider_utils::model_catalogue::ModelType::ImageEdit
    );
}
