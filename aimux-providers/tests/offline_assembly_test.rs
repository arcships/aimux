//! Test-first behavioral contract tests for `aimux-providers` offline assembly
//! and provider `ExchangePolicy` lookup (RFC-0048 §6).

use std::sync::{Arc, Mutex};

use aimux_provider::Provider;
use aimux_provider::error::AiMuxError;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{
    BASELINE_EXCHANGE_POLICY, Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse,
    HeaderClass,
};
use aimux_providers::{
    JevConfig, JevProvider, OFFLINE_API_KEY, create_offline_provider, exchange_policy,
    is_known_provider, is_offline_provider_supported, offline_provider_name,
    offline_provider_names,
};
use async_trait::async_trait;
use bytes::Bytes;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serial_test::serial;

struct CaptureFetch {
    requests: Mutex<Vec<FetchRequest>>,
    body: &'static [u8],
}

impl CaptureFetch {
    fn new(body: &'static [u8]) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            body,
        })
    }

    fn take(&self) -> Vec<FetchRequest> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

#[async_trait]
impl Fetch for CaptureFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let url = request.url.clone();
        self.requests.lock().unwrap().push(request);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(FetchResponse::from_bytes(
            StatusCode::OK,
            headers,
            url,
            Bytes::from_static(self.body),
        ))
    }
}

struct EnvGuard(&'static str, Option<std::ffi::OsString>);
impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        // SAFETY: guarded by `#[serial]`.
        unsafe { std::env::set_var(key, value) };
        Self(key, prev)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: guarded by `#[serial]`.
        unsafe {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
}

const EXCLUDED_PROVIDERS: &[&str] = &[
    // 10 excluded packages (SigV4 / ADC / Azure token / Basic / cx / no default URL)
    "amazon_bedrock",
    "anthropic_aws",
    "aws_polly",
    "azure",
    "dataforseo",
    "google_pse",
    "google_vertex",
    "open_responses",
    "openai_compatible",
    "searxng",
    // 12 path-parameterized presets
    "cloudflare",
    "cloudflare_workers_ai",
    "vertex_ai_ai21_models",
    "vertex_ai_anthropic_models",
    "vertex_ai_deepseek_models",
    "vertex_ai_llama_models",
    "vertex_ai_minimax_models",
    "vertex_ai_mistral_models",
    "vertex_ai_moonshot_models",
    "vertex_ai_openai_models",
    "vertex_ai_qwen_models",
    "vertex_ai_zai_models",
];

#[test]
fn offline_provider_catalog_includes_expected_entries_and_excludes_unavailable_ones() {
    assert_eq!(OFFLINE_API_KEY, "aimux-replay-offline");
    let names = offline_provider_names();
    assert!(
        names.windows(2).all(|w| w[0] < w[1]),
        "must be sorted & unique"
    );

    for required in [
        "anthropic",
        "bedrock_mantle",
        "codex",
        "cohere",
        "deepseek",
        "google",
        "groq",
        "huggingface",
        "jev",
        "mistral",
        "neon",
        "oci",
        "ollama",
        "openai",
        "openrouter",
        "snowflake",
        "snowflake_cortex",
        "typesafe",
        "xai",
    ] {
        assert!(
            names.contains(&required),
            "missing offline provider {required}"
        );
    }
    for excluded in EXCLUDED_PROVIDERS {
        assert!(
            !names.contains(excluded),
            "excluded provider {excluded} must not appear in offline_provider_names()"
        );
    }

    assert!(is_known_provider("open_responses"));
    assert!(is_known_provider("open-responses"));
    assert!(!is_offline_provider_supported("open_responses"));
    assert!(!is_offline_provider_supported("open-responses"));

    let dummy_fetch: FetchFunction = CaptureFetch::new(b"{}");
    for name in &names {
        create_offline_provider(name, dummy_fetch.clone())
            .unwrap_or_else(|e| panic!("create_offline_provider({name}) failed: {e}"));
    }
    for excluded in EXCLUDED_PROVIDERS {
        let err = create_offline_provider(excluded, dummy_fetch.clone())
            .err()
            .unwrap_or_else(|| panic!("expected error for excluded provider {excluded}"));
        assert!(
            matches!(err, AiMuxError::UnsupportedFunctionality(_)),
            "{excluded}: expected UnsupportedFunctionality, got {err:?}"
        );
    }
    let alias = create_offline_provider("open-responses", dummy_fetch.clone())
        .err()
        .expect("hyphenated protocol alias must be excluded");
    assert!(
        matches!(alias, AiMuxError::UnsupportedFunctionality(_)),
        "open-responses: {alias:?}"
    );
    let unknown = create_offline_provider("no_such_offline_vendor", dummy_fetch)
        .err()
        .expect("unknown provider must error");
    assert!(
        matches!(unknown, AiMuxError::NoSuchProvider { .. }),
        "{unknown:?}"
    );
}

#[tokio::test]
#[serial]
async fn offline_providers_never_read_poisoned_env_vars_and_route_only_through_injected_fetch() {
    let _g1 = EnvGuard::set("OPENAI_BASE_URL", "not a url");
    let _g2 = EnvGuard::set("ANTHROPIC_BASE_URL", "not a url");
    let _g3 = EnvGuard::set("OPENAI_API_KEY", "poisoned-openai-key");
    let _g4 = EnvGuard::set("ANTHROPIC_API_KEY", "poisoned-anthropic-key");
    let _g5 = EnvGuard::set("OLLAMA_API_KEY", "poisoned-ollama-key");
    let _g6 = EnvGuard::set("CODEX_API_KEY", "poisoned-codex-key");
    let _g7 = EnvGuard::set("TYPESAFE_API_KEY", "poisoned-jev-key");

    let capture = CaptureFetch::new(br#"{"id":"x","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#);
    for (pkg, expected_host_fragment) in [
        ("openai", "api.openai.com"),
        ("codex", "api.openai.com"),
        ("bedrock_mantle", "aimux-replay-offline"),
        ("neon", "aimux-replay-offline"),
        ("ollama", "127.0.0.1"),
    ] {
        let provider = create_offline_provider(pkg, capture.clone()).unwrap();
        let model = provider.language_model("test-model").unwrap();
        let options = CallOptions::new(vec![
            aimux_provider::language_model_message::LanguageModelMessage::user_text("hi"),
        ]);
        let _ = model.do_generate(&options).await;
        let seen = capture.take();
        assert_eq!(seen.len(), 1, "{pkg} must dispatch via injected fetch");
        assert!(
            seen[0]
                .url
                .host_str()
                .unwrap_or("")
                .contains(expected_host_fragment),
            "{pkg}: unexpected host {}",
            seen[0].url
        );
        for val in seen[0].headers.values() {
            let text = val.to_str().unwrap_or("");
            assert!(!text.contains("poisoned-"), "{pkg} leaked env var: {text}");
        }
    }

    // JevConfig::with_fetch + offline jev provider route strictly through injected fetch.
    let jev_capture = CaptureFetch::new(
        br#"{"model":"jev-1","answers":{},"usage":{"input_tokens":1,"output_tokens":1}}"#,
    );
    let jev_provider = create_offline_provider("jev", jev_capture.clone()).unwrap();
    let jev_model = jev_provider.decision_model("jev-latest").unwrap().unwrap();
    let decide_opts: aimux_provider::decision_model::DecisionCallOptions =
        serde_json::from_value(serde_json::json!({
            "state": [{"type": "text", "text": "test"}],
            "questions": {"ok": {"type": "boolean", "instructions": "ok?"}}
        }))
        .unwrap();
    let _ = jev_model.do_decide(&decide_opts).await;
    let jev_seen = jev_capture.take();
    assert_eq!(jev_seen.len(), 1);
    assert_eq!(jev_seen[0].url.path(), "/v1/systemone");
    assert_eq!(
        jev_seen[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("Bearer {OFFLINE_API_KEY}")
    );

    // Offline typesafe provider also routes strictly through injected fetch via default_providers.
    let ts_capture = CaptureFetch::new(
        br#"{"model":"jev-1","answers":{},"usage":{"input_tokens":1,"output_tokens":1}}"#,
    );
    let ts_provider = create_offline_provider("typesafe", ts_capture.clone()).unwrap();
    let ts_model = ts_provider.decision_model("jev-latest").unwrap().unwrap();
    let _ = ts_model.do_decide(&decide_opts).await;
    let ts_seen = ts_capture.take();
    assert_eq!(ts_seen.len(), 1);
    assert_eq!(ts_seen[0].url.path(), "/v1/systemone");
    assert_eq!(
        ts_seen[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("Bearer {OFFLINE_API_KEY}")
    );

    // Direct JevConfig::with_fetch builder also works independently.
    let direct_capture = CaptureFetch::new(b"{}");
    let direct = JevProvider::new(JevConfig::new("direct-key").with_fetch(direct_capture.clone()));
    let direct_model = direct.decision_model("jev-latest").unwrap().unwrap();
    let _ = direct_model.do_decide(&decide_opts).await;
    assert_eq!(direct_capture.take().len(), 1);
}

#[test]
fn offline_provider_name_and_exchange_policy_tables_cover_packages_and_presets() {
    for (model_provider, expected_pkg) in [
        ("openai.chat", Some("openai")),
        ("openai.responses", Some("openai")),
        ("openai.completion", Some("openai")),
        ("openai", Some("openai")),
        ("anthropic.messages", Some("anthropic")),
        ("anthropic.evaluation", Some("anthropic")),
        ("google.generative-ai", Some("google")),
        ("google.decision", Some("google")),
        ("google.evaluation", Some("google")),
        ("google.vertex.decision", Some("google_vertex")),
        ("vertex.decision", Some("google_vertex")),
        ("codex.responses", Some("codex")),
        ("cohere.chat", Some("cohere")),
        ("deepseek.chat", Some("deepseek")),
        ("groq.chat", Some("groq")),
        ("huggingface.responses", Some("huggingface")),
        ("mistral.chat", Some("mistral")),
        ("xai.responses", Some("xai")),
        ("jev", Some("jev")),
        ("typesafe", Some("typesafe")),
        ("typesafe.decision", Some("typesafe")),
        ("parallel_ai.search", Some("parallel_ai")),
        ("parallel.decision", Some("parallel_ai")),
        ("parallel_ai.decision", Some("parallel_ai")),
        ("openrouter.chat", Some("openrouter")),
        ("openrouter", Some("openrouter")),
        ("openrouter.completion", Some("openrouter")),
        ("hosted_vllm", Some("hosted_vllm")),
        ("ollama.chat", Some("ollama")),
        ("ollama", Some("ollama")),
        ("vllm", Some("vllm")),
        ("bedrock_mantle.chat", Some("bedrock_mantle")),
        ("bedrock.converse", Some("amazon_bedrock")),
        ("azure", Some("azure")),
        ("azure.chat", Some("azure")),
        ("anthropic-aws.messages", Some("anthropic_aws")),
        ("google.vertex", Some("google_vertex")),
        ("cloudflare.chat", Some("cloudflare")),
        ("cloudflare", Some("cloudflare")),
        ("custom-alias.chat", None),
    ] {
        assert_eq!(
            offline_provider_name(model_provider),
            expected_pkg,
            "model_provider={model_provider}"
        );
    }

    let anthropic = exchange_policy("anthropic.messages");
    assert_eq!(
        anthropic.classify_header("x-api-key"),
        HeaderClass::Authentication
    );
    assert_eq!(
        anthropic.classify_header("anthropic-version"),
        HeaderClass::Semantic
    );
    assert_eq!(
        anthropic.classify_header("anthropic-beta"),
        HeaderClass::Semantic
    );

    let openai = exchange_policy("openai.chat");
    assert_eq!(
        openai.classify_header("openai-organization"),
        HeaderClass::Semantic
    );
    assert_eq!(
        openai.classify_header("openai-project"),
        HeaderClass::Semantic
    );

    let codex = exchange_policy("codex.responses");
    assert_eq!(codex.classify_header("originator"), HeaderClass::Semantic);
    assert_eq!(
        codex.classify_header("chatgpt-account-id"),
        HeaderClass::Semantic
    );

    let google = exchange_policy("google.generative-ai");
    assert_eq!(
        google.classify_header("x-goog-api-key"),
        HeaderClass::Authentication
    );
    assert!(google.is_authentication_query_param("key"));

    let azure = exchange_policy("azure.chat");
    assert_eq!(
        azure.classify_header("api-key"),
        HeaderClass::Authentication
    );
    assert_eq!(
        exchange_policy("azure").classify_header("api-key"),
        HeaderClass::Authentication
    );
    assert_eq!(
        azure.classify_header("ocp-apim-subscription-key"),
        HeaderClass::Authentication
    );

    let elevenlabs = exchange_policy("elevenlabs.speech");
    assert_eq!(
        elevenlabs.classify_header("xi-api-key"),
        HeaderClass::Authentication
    );

    let typesafe = exchange_policy("typesafe.decision");
    assert_eq!(
        typesafe.classify_header("typesafe-danger-zone-images"),
        HeaderClass::Semantic
    );
    assert_eq!(
        typesafe.classify_header("typesafe-danger-zone-long-context"),
        HeaderClass::Semantic
    );

    assert_eq!(exchange_policy("unknown-custom"), BASELINE_EXCHANGE_POLICY);
}

#[tokio::test]
async fn custom_path_prefixed_base_urls_keep_explicit_search_and_decision_routes() {
    use aimux_provider::DecisionModel;
    use aimux_provider::search_model::{SearchCallOptions, SearchModel};
    use aimux_provider_utils::Resolvable;
    use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};
    use aimux_providers::{ParallelAiProviderSettings, create_parallel_ai};
    use serde_json::json;

    let options = serde_json::from_str(include_str!(
        "../../providers/search/tests/fixtures/parallel_decision_options.json"
    ))
    .unwrap();
    let response = serde_json::from_str(include_str!(
        "../../providers/search/tests/fixtures/parallel_decision_response.json"
    ))
    .unwrap();

    let search_mock = MockFetch::new(vec![Canned::json(&json!({
        "results": [{
            "url": "https://www.rust-lang.org",
            "title": "Rust",
            "excerpts": ["A language."]
        }]
    }))]);
    let search_provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("proxy-search-key".into())),
        base_url: Some("https://gateway.example/parallel/".into()),
        fetch: Some(search_mock.transport()),
        ..Default::default()
    })
    .expect("valid custom search base URL");

    search_provider
        .search_model()
        .do_search(&SearchCallOptions::new("rust"))
        .await
        .expect("search through path-prefixed proxy succeeds");

    let search_seen = search_mock.seen();
    assert_eq!(search_seen.len(), 1);
    assert_eq!(
        search_seen[0].url,
        "https://gateway.example/parallel/v1/search"
    );
    assert_eq!(search_seen[0].headers["x-api-key"], "proxy-search-key");

    let decision_mock = MockFetch::new(vec![Canned::json(&response)]);
    let decision_provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("proxy-decision-key".into())),
        base_url: Some("https://gateway.example/parallel/v1/".into()),
        fetch: Some(decision_mock.transport()),
        ..Default::default()
    })
    .expect("valid custom decision API root");

    decision_provider
        .decision("fast")
        .do_decide(&options)
        .await
        .expect("decision through custom API root succeeds");

    let decision_seen = decision_mock.seen();
    assert_eq!(decision_seen.len(), 1);
    assert_eq!(
        decision_seen[0].url,
        "https://gateway.example/parallel/v1/decisions"
    );
    assert_eq!(decision_seen[0].headers["x-api-key"], "proxy-decision-key");

    // Offline provider assembly preserves canonical default endpoints for both modalities.
    let offline_mock = MockFetch::new(vec![
        Canned::json(&response),
        Canned::json(&json!({ "results": [] })),
    ]);
    let offline = create_offline_provider("parallel_ai", offline_mock.transport())
        .expect("offline parallel_ai provider");
    offline
        .decision_model("fast")
        .expect("decision modality")
        .expect("valid model")
        .do_decide(&options)
        .await
        .expect("offline decision succeeds");
    offline
        .search_model("parallel-search")
        .expect("search modality")
        .expect("valid model")
        .do_search(&SearchCallOptions::new("rust"))
        .await
        .expect("offline search succeeds");
    let offline_seen = offline_mock.seen();
    assert_eq!(offline_seen.len(), 2);
    assert_eq!(offline_seen[0].url, "https://api.parallel.ai/v1/decisions");
    assert_eq!(offline_seen[1].url, "https://api.parallel.ai/v1/search");
}
