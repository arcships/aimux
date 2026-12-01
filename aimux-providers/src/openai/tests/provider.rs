use std::sync::Arc;

use serde_json::json;

use crate::openai::{OpenAIProviderSettings, create_openai};
use crate::test_support::mock_fetch::{Canned, EnvVar, MockFetch, RouteFetch};
use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingModel};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;

const BASE_URL_ENV_VAR: &str = "OPENAI_BASE_URL";

/// `createSuccessfulResponse()`.
fn successful_response() -> Canned {
    Canned::json(&json!({
        "object": "list",
        "data": [{ "object": "embedding", "index": 0, "embedding": [0.1, 0.2] }],
        "model": "text-embedding-3-small",
        "usage": { "prompt_tokens": 1, "total_tokens": 1 },
    }))
}

/// A transport that answers every request with HTTP 500.
fn failing_fetch() -> Arc<RouteFetch> {
    RouteFetch::new(|_| Canned {
        status: 500,
        ..Canned::json(&json!({ "error": { "message": "test error" } }))
    })
}

fn hello_prompt() -> CallOptions {
    CallOptions::new(vec![LanguageModelMessage::user_text("Hello")])
}

/// Embeds `['hello']` through a provider built from `settings` and returns the
/// requested URLs.
async fn embedding_urls(settings: OpenAIProviderSettings) -> Vec<String> {
    let mock = MockFetch::new(vec![successful_response()]);
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-api-key".into()),
        fetch: Some(mock.transport()),
        ..settings
    })
    .unwrap();

    provider
        .embedding("text-embedding-3-small")
        .do_embed(&EmbeddingCallOptions::new("hello"))
        .await
        .unwrap();

    mock.seen().into_iter().map(|seen| seen.url).collect()
}

mod create_openai {
    use super::*;

    mod base_url_configuration {
        use super::*;

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › uses the default OpenAI base URL when not provided
        #[tokio::test]
        #[serial_test::serial]
        async fn uses_the_default_openai_base_url_when_not_provided() {
            let _env = EnvVar::set(BASE_URL_ENV_VAR, None);

            let urls = embedding_urls(OpenAIProviderSettings::default()).await;

            assert_eq!(urls, ["https://api.openai.com/v1/embeddings"]);
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › uses OPENAI_BASE_URL when set
        #[tokio::test]
        #[serial_test::serial]
        async fn uses_openai_base_url_when_set() {
            let _env = EnvVar::set(BASE_URL_ENV_VAR, Some("https://proxy.openai.example/v1/"));

            let urls = embedding_urls(OpenAIProviderSettings::default()).await;

            assert_eq!(urls, ["https://proxy.openai.example/v1/embeddings"]);
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › prefers the baseURL option over OPENAI_BASE_URL
        #[tokio::test]
        #[serial_test::serial]
        async fn prefers_the_base_url_option_over_openai_base_url() {
            let _env = EnvVar::set(BASE_URL_ENV_VAR, Some("https://env.openai.example/v1"));

            let urls = embedding_urls(OpenAIProviderSettings {
                base_url: Some("https://option.openai.example/v1/".into()),
                ..Default::default()
            })
            .await;

            assert_eq!(urls, ["https://option.openai.example/v1/embeddings"]);
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › rejects an empty baseURL option during provider creation
        #[test]
        fn rejects_an_empty_base_url_option_during_provider_creation() {
            let error = create_openai(OpenAIProviderSettings {
                api_key: Some("test-api-key".into()),
                base_url: Some(String::new()),
                ..Default::default()
            })
            .err()
            .expect("createOpenAI throws");

            // `AI_InvalidArgumentError` with `argument: 'baseURL'`: aimux's
            // invalid-argument error carries only the message.
            match error {
                AiMuxError::InvalidArgument { message, .. } => {
                    assert_eq!(message, "baseURL must be a non-empty string.");
                }
                other => panic!("expected an invalid argument error, got {other:?}"),
            }
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › rejects an empty OPENAI_BASE_URL during provider creation
        ///
        /// aimux reads `OPENAI_BASE_URL` at creation like the SDK, but by
        /// contract (`create_openai` docs, CHANGELOG "no longer panic on an
        /// invalid `OPENAI_BASE_URL`") reports an invalid value from every call
        /// instead of failing the factory, so the error is checked on the
        /// first call; it carries the SDK's message after the variable's name.
        #[tokio::test]
        #[serial_test::serial]
        async fn rejects_an_empty_openai_base_url_during_provider_creation() {
            let _env = EnvVar::set(BASE_URL_ENV_VAR, Some(""));
            let mock = MockFetch::new(vec![successful_response()]);

            let provider = create_openai(OpenAIProviderSettings {
                api_key: Some("test-api-key".into()),
                fetch: Some(mock.transport()),
                ..Default::default()
            })
            .expect("an invalid OPENAI_BASE_URL is reported per call");
            let error = provider
                .embedding("text-embedding-3-small")
                .do_embed(&EmbeddingCallOptions::new("hello"))
                .await
                .expect_err("Expected the call to reject an empty base URL.");

            match error {
                AiMuxError::InvalidArgument { message, .. } => {
                    assert!(message.starts_with("OPENAI_BASE_URL: "), "{message}");
                    assert!(
                        message.ends_with("baseURL must be a non-empty string."),
                        "{message}"
                    );
                }
                other => panic!("expected an invalid argument error, got {other:?}"),
            }
            assert!(mock.seen().is_empty());
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › uses the Responses API for the default language model
        #[tokio::test]
        async fn uses_the_responses_api_for_the_default_language_model() {
            let fetch = failing_fetch();
            let provider = create_openai(OpenAIProviderSettings {
                api_key: Some("test-api-key".into()),
                base_url: Some("https://proxy.openai.example/v1/".into()),
                fetch: Some(fetch.transport()),
                ..Default::default()
            })
            .unwrap();

            let _ = provider
                .call("gpt-4o-mini")
                .do_generate(&hello_prompt())
                .await;

            let urls: Vec<String> = fetch.seen().into_iter().map(|seen| seen.url).collect();
            assert_eq!(urls, ["https://proxy.openai.example/v1/responses"]);
        }

        /// upstream: @ai-sdk/openai src/openai-provider.test.ts › createOpenAI › baseURL configuration › uses the Chat Completions API for chat models
        #[tokio::test]
        async fn uses_the_chat_completions_api_for_chat_models() {
            let fetch = failing_fetch();
            let provider = create_openai(OpenAIProviderSettings {
                api_key: Some("test-api-key".into()),
                base_url: Some("https://proxy.openai.example/v1/".into()),
                fetch: Some(fetch.transport()),
                ..Default::default()
            })
            .unwrap();

            let _ = provider
                .chat("gpt-4o-mini")
                .do_generate(&hello_prompt())
                .await;

            let urls: Vec<String> = fetch.seen().into_iter().map(|seen| seen.url).collect();
            assert_eq!(urls, ["https://proxy.openai.example/v1/chat/completions"]);
        }
    }
}

// ── Older ports (previously `tests/openai_factory_test.rs`) ──
//
// `create_openai` against the recorded AI SDK behavior.
//
// `fixtures/aisdk/openai/*.json` hold what `@ai-sdk/openai`'s `createOpenAI`
// sent over a mocked fetch for a fixed input: URL, headers, body and the
// model's `provider` string. Each fixture is replayed here through an injected
// [`Fetch`] (the factory's `fetch` setting), so the test also proves the
// transport is the one the settings name. The expected request comes from the
// fixture; the inputs are rebuilt from the fixture's recorded `sdk.input`.
//
// The recorded `authorization` is redacted, so the key the case used is
// substituted back. The user-agent aimux sends is checked against the
// recorded one (package and provider-utils parts).

mod older_factory {
    use aimux_provider::tool::RawToolCall;
    use std::collections::{BTreeMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use bytes::Bytes;
    use futures::StreamExt;
    use reqwest::StatusCode;
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    use serde_json::{Value, json};
    use serial_test::serial;

    use crate::openai::{DEFAULT_BASE_URL, OpenAIProvider, OpenAIProviderSettings, create_openai};
    use aimux_provider::AiMuxError;
    use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingModel};
    use aimux_provider::language_model::LanguageModel;
    use aimux_provider::language_model_message::{
        AssistantPart, LanguageModelMessage, LanguageModelPrompt, TextPart,
    };
    use aimux_provider::options::CallOptions;
    use aimux_provider::result::{GenerateContent, GenerateResult};
    use aimux_provider::stream_part::StreamPart;
    use aimux_provider::tool::{FunctionTool, LanguageModelV4ToolChoice, Tool};
    use aimux_provider::types::FinishReasonUnified;
    use aimux_provider_utils::{
        Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse, HeaderMapOpt,
    };

    // ── injected transport ───────────────────────────────────────────────────────

    const KEY: &str = "sk-test-fixture";

    const ENV_KEY: &str = "sk-env-should-not-be-used";

    #[derive(Clone)]
    struct Canned {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Canned {
        fn json(body: &Value) -> Self {
            Self {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(body).unwrap(),
            }
        }
    }

    /// One request as the transport saw it.
    #[derive(Clone, Debug)]
    struct Seen {
        method: String,
        url: String,
        /// Lower-cased names (the `http` crate normalizes them).
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    impl Seen {
        fn json_body(&self) -> Value {
            serde_json::from_slice(&self.body).expect("request body is JSON")
        }
    }

    #[derive(Default)]
    struct MockFetch {
        canned: Mutex<VecDeque<Canned>>,
        seen: Mutex<Vec<Seen>>,
    }

    impl MockFetch {
        fn new(canned: Vec<Canned>) -> Arc<Self> {
            Arc::new(Self {
                canned: Mutex::new(canned.into()),
                seen: Mutex::default(),
            })
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }

        fn transport(self: &Arc<Self>) -> FetchFunction {
            self.clone()
        }
    }

    #[async_trait]
    impl Fetch for MockFetch {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            self.seen.lock().unwrap().push(Seen {
                method: request.method.to_string(),
                url: request.url.to_string(),
                headers: request
                    .headers
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.as_str().to_string(),
                            value.to_str().expect("ASCII header").to_string(),
                        )
                    })
                    .collect(),
                body: request.body.to_vec(),
            });
            let canned = self
                .canned
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| FetchError::Other("no canned response left".into()))?;
            let mut headers = HeaderMap::new();
            for (name, value) in &canned.headers {
                headers.insert(
                    HeaderName::try_from(name.as_str()).unwrap(),
                    HeaderValue::try_from(value.as_str()).unwrap(),
                );
            }
            Ok(FetchResponse::from_bytes(
                StatusCode::from_u16(canned.status).unwrap(),
                headers,
                request.url,
                Bytes::from(canned.body),
            ))
        }
    }

    /// The settings of a replayed case. The base URL is the default the
    /// fixtures were recorded with, given explicitly so that a case does not
    /// read `OPENAI_BASE_URL`, which the `#[serial]` cases of this binary set.
    fn settings(mock: &Arc<MockFetch>) -> OpenAIProviderSettings {
        OpenAIProviderSettings {
            api_key: Some(KEY.to_string()),
            base_url: Some(DEFAULT_BASE_URL.to_string()),
            fetch: Some(mock.transport()),
            ..Default::default()
        }
    }

    /// Sets (or removes) an environment variable and restores it on drop. Tests
    /// that use it are `#[serial]`.
    struct EnvVar {
        name: &'static str,
        saved: Option<String>,
    }

    impl EnvVar {
        fn set(name: &'static str, value: Option<&str>) -> Self {
            let saved = std::env::var(name).ok();
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
            Self { name, saved }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            unsafe {
                match &self.saved {
                    Some(value) => std::env::set_var(self.name, value),
                    None => std::env::remove_var(self.name),
                }
            }
        }
    }

    // ── fixtures ─────────────────────────────────────────────────────────────────

    /// Every fixture under `fixtures/aisdk/openai/`; the directory listing is
    /// compared to this so a new fixture cannot go unreplayed.
    const FIXTURES: [&str; 11] = [
        "chat-basic",
        "chat-custom-name",
        "chat-headers-merge",
        "chat-provider-options",
        "chat-stream-basic",
        "chat-system-and-settings",
        "chat-tools",
        "embedding-basic",
        "empty-api-key",
        "missing-api-key",
        "responses-basic",
    ];

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/aisdk/openai")
    }

    struct Fixture {
        name: &'static str,
        json: Value,
    }

    impl Fixture {
        fn load(name: &'static str) -> Self {
            assert!(FIXTURES.contains(&name), "unlisted fixture {name}");
            let path = fixtures_dir().join(format!("{name}.json"));
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            Self {
                name,
                json: serde_json::from_str(&text).expect("fixture is JSON"),
            }
        }

        fn provider_string(&self) -> &str {
            self.json["model"]["provider"].as_str().unwrap()
        }

        fn model_id(&self) -> &str {
            self.json["model"]["modelId"].as_str().unwrap()
        }

        fn sdk_input(&self) -> &Value {
            &self.json["sdk"]["input"]
        }

        /// The transport answering with the recorded response (or a plain chat
        /// completion for the case that never reached the wire).
        fn mock(&self) -> Arc<MockFetch> {
            let response = &self.json["response"];
            if response.is_null() {
                return MockFetch::new(vec![Canned::json(&json!({
                    "id": "chatcmpl-unused", "object": "chat.completion", "created": 1,
                    "model": "gpt-4o",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "x"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                }))]);
            }
            let body = match &response["body"] {
                Value::String(text) => text.clone().into_bytes(),
                other => serde_json::to_vec(other).unwrap(),
            };
            MockFetch::new(vec![Canned {
                status: response["status"].as_u64().unwrap() as u16,
                headers: response["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                    .collect(),
                body,
            }])
        }

        /// The recorded request must equal what went out: method, URL, headers
        /// (names case-insensitively; user-agent checked against the recording) and body.
        fn assert_request(&self, seen: &Seen, authorization: &str) {
            let recorded = &self.json["request"];
            assert_eq!(
                seen.method,
                recorded["method"].as_str().unwrap(),
                "{}",
                self.name
            );
            assert_eq!(seen.url, recorded["url"].as_str().unwrap(), "{}", self.name);

            let mut expected: BTreeMap<String, String> = recorded["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap().to_string()))
                .collect();
            // The user-agent is checked against the recording, not overwritten:
            // aimux sends `ai-sdk-openai/<v> ai-sdk-provider-utils/<v>`; every
            // recording carries the same provider-utils part, and a provider-layer
            // recording (not made through `ai`) starts with the same package part.
            let recorded_ua = expected.remove("user-agent").expect("recorded user-agent");
            let mut sent_headers = seen.headers.clone();
            let sent_ua = sent_headers.remove("user-agent").expect("sent user-agent");
            let (package_ua, utils_ua) = sent_ua
                .split_once(' ')
                .expect("package and provider-utils user-agent parts");
            assert!(
                package_ua.starts_with("ai-sdk-openai/")
                    && utils_ua.starts_with("ai-sdk-provider-utils/"),
                "{}: sent user-agent {sent_ua:?}",
                self.name
            );
            assert!(
                recorded_ua.contains(&format!(" {utils_ua} ")),
                "{}: recorded user-agent {recorded_ua:?} lacks {utils_ua:?}",
                self.name
            );
            if recorded_ua.starts_with("ai-sdk-openai/") {
                assert!(
                    recorded_ua.starts_with(&format!("{package_ua} ")),
                    "{}: recorded user-agent {recorded_ua:?} does not start with {package_ua:?}",
                    self.name
                );
            }
            assert_eq!(
                expected.get("authorization").map(String::as_str),
                Some("<redacted>"),
                "{}: the recording redacts the key",
                self.name
            );
            expected.insert("authorization".to_string(), authorization.to_string());
            assert_eq!(sent_headers, expected, "{}: headers", self.name);

            assert_eq!(seen.json_body(), recorded["body"], "{}: body", self.name);
        }

        /// The call options the recording was made with.
        fn call_options(&self) -> CallOptions {
            call_options_from(self.sdk_input())
        }
    }

    fn message(role: &str, text: &str) -> LanguageModelMessage {
        match role {
            "system" => LanguageModelMessage::System {
                content: text.into(),
                provider_options: None,
            },
            "user" => LanguageModelMessage::user_text(text),
            "assistant" => LanguageModelMessage::Assistant {
                content: vec![AssistantPart::Text(TextPart {
                    text: text.to_string(),
                    provider_options: None,
                })],
                provider_options: None,
            },
            other => panic!("unmapped role {other}"),
        }
    }

    /// Rebuild aimux call options from a recorded `sdk.input` (the subset the
    /// OpenAI fixtures use).
    fn call_options_from(input: &Value) -> CallOptions {
        let mut prompt: LanguageModelPrompt = Vec::new();
        if let Some(system) = input.get("system").and_then(Value::as_str) {
            prompt.push(message("system", system));
        }
        if let Some(text) = input.get("prompt").and_then(Value::as_str) {
            prompt.push(message("user", text));
        }
        for entry in input
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            prompt.push(message(
                entry["role"].as_str().unwrap(),
                entry["content"].as_str().unwrap(),
            ));
        }
        let mut options = CallOptions::new(prompt);
        options.temperature = input.get("temperature").and_then(Value::as_f64);
        options.top_p = input.get("topP").and_then(Value::as_f64);
        options.max_output_tokens = input
            .get("maxOutputTokens")
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        options.seed = input.get("seed").and_then(Value::as_u64);
        options.stop_sequences = input
            .get("stopSequences")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect());
        if let Some(tools) = input.get("tools").and_then(Value::as_object) {
            options.tools = Some(
                tools
                    .iter()
                    .map(|(name, tool)| {
                        let mut function =
                            FunctionTool::new(name.clone(), tool["inputSchema"].clone());
                        if let Some(description) = tool["description"].as_str() {
                            function = function.with_description(description);
                        }
                        Tool::Function(function)
                    })
                    .collect(),
            );
        }
        options.tool_choice = match input.get("toolChoice").and_then(Value::as_str) {
            Some("required") => Some(LanguageModelV4ToolChoice::Required),
            Some("none") => Some(LanguageModelV4ToolChoice::None),
            Some("auto") => Some(LanguageModelV4ToolChoice::Auto),
            None => options
                .tools
                .as_ref()
                .filter(|tools| !tools.is_empty())
                .map(|_| LanguageModelV4ToolChoice::Auto),
            Some(other) => panic!("unmapped toolChoice {other}"),
        };
        options.provider_options = input
            .get("providerOptions")
            .map(|value| serde_json::from_value(value.clone()).unwrap());
        options.headers = input.get("headers").and_then(Value::as_object).map(|h| {
            h.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect()
        });
        options
    }

    fn generated_text(result: &GenerateResult) -> String {
        result
            .content
            .iter()
            .filter_map(|part| match part {
                GenerateContent::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Result fields every recorded `generateText` case pins.
    fn assert_generate_result(fixture: &Fixture, result: &GenerateResult) {
        let recorded = &fixture.json["result"];
        assert_eq!(
            generated_text(result),
            recorded["text"].as_str().unwrap(),
            "{}: text",
            fixture.name
        );
        assert_eq!(
            result.response.as_ref().and_then(|r| r.id.as_deref()),
            recorded["response"]["id"].as_str(),
            "{}: response id",
            fixture.name
        );
        assert_eq!(
            result.response.as_ref().and_then(|r| r.model_id.as_deref()),
            recorded["response"]["modelId"].as_str(),
            "{}: response model",
            fixture.name
        );
        assert_eq!(
            result.usage.input_tokens.total,
            recorded["usage"]["inputTokens"].as_u64().map(|v| v as _),
            "{}: input tokens",
            fixture.name
        );
        assert_eq!(
            result.usage.output_tokens.total,
            recorded["usage"]["outputTokens"].as_u64().map(|v| v as _),
            "{}: output tokens",
            fixture.name
        );
        let unified = match recorded["finishReason"].as_str().unwrap() {
            "stop" => FinishReasonUnified::Stop,
            "tool-calls" => FinishReasonUnified::ToolCalls,
            other => panic!("unmapped finish reason {other}"),
        };
        assert_eq!(
            result.finish_reason.unified, unified,
            "{}: finish",
            fixture.name
        );
        if let Some(raw) = recorded["rawFinishReason"].as_str() {
            assert_eq!(
                result.finish_reason.raw.as_deref(),
                Some(raw),
                "{}: raw finish",
                fixture.name
            );
        }
    }

    fn bearer(key: &str) -> String {
        format!("Bearer {key}")
    }

    // ── the fixtures ─────────────────────────────────────────────────────────────

    #[test]
    fn every_fixture_is_replayed() {
        let mut on_disk: Vec<String> = std::fs::read_dir(fixtures_dir())
            .expect("fixtures/aisdk/openai exists")
            .map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                name.strip_suffix(".json")
                    .unwrap_or_else(|| panic!("unexpected file {name}"))
                    .to_string()
            })
            .collect();
        on_disk.sort();
        assert_eq!(
            on_disk, FIXTURES,
            "add a test for the new fixture and list it"
        );
    }

    /// Replay a chat fixture whose request is a plain `generateText`.
    async fn replay_chat(name: &'static str) {
        let fixture = Fixture::load(name);
        let mock = fixture.mock();
        let provider = create_openai(settings(&mock)).unwrap();
        let model = provider.chat(fixture.model_id());
        assert_eq!(
            model.provider(),
            fixture.provider_string(),
            "{name}: provider()"
        );
        assert_eq!(model.model_id(), fixture.model_id());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        let seen = mock.seen();
        assert_eq!(seen.len(), 1, "{name}: exactly one request");
        fixture.assert_request(&seen[0], &bearer(KEY));
        assert_generate_result(&fixture, &result);
    }

    #[tokio::test]
    async fn chat_basic() {
        replay_chat("chat-basic").await;
    }

    #[tokio::test]
    async fn chat_system_and_settings() {
        replay_chat("chat-system-and-settings").await;
    }

    #[tokio::test]
    async fn chat_provider_options_use_the_fixed_openai_namespace() {
        replay_chat("chat-provider-options").await;
    }

    #[tokio::test]
    async fn chat_tools() {
        let fixture = Fixture::load("chat-tools");
        let mock = fixture.mock();
        let model = create_openai(settings(&mock)).unwrap().chat("gpt-4o");
        assert_eq!(model.provider(), fixture.provider_string());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        fixture.assert_request(&mock.seen()[0], &bearer(KEY));
        assert_generate_result(&fixture, &result);
        let recorded = &fixture.json["result"]["content"][0];
        let call = result
            .content
            .iter()
            .find_map(|part| match part {
                GenerateContent::ToolCall(RawToolCall {
                    tool_call_id,
                    tool_name,
                    input,
                    ..
                }) => Some((tool_call_id.clone(), tool_name.clone(), input.clone())),
                _ => None,
            })
            .expect("a tool call");
        assert_eq!(call.0, recorded["toolCallId"].as_str().unwrap());
        assert_eq!(call.1, recorded["toolName"].as_str().unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&call.2).unwrap(),
            recorded["input"]
        );
    }

    #[tokio::test]
    async fn chat_custom_name() {
        let fixture = Fixture::load("chat-custom-name");
        let mock = fixture.mock();
        let provider = create_openai(OpenAIProviderSettings {
            name: Some("proxy".to_string()),
            ..settings(&mock)
        })
        .unwrap();
        let model = provider.chat(fixture.model_id());
        assert_eq!(model.provider(), "proxy.chat");
        assert_eq!(model.provider(), fixture.provider_string());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        // The name changes identity only, never the URL.
        fixture.assert_request(&mock.seen()[0], &bearer(KEY));
        assert_generate_result(&fixture, &result);
        assert_eq!(
            fixture.json["observations"]["providerIsProxyChat"],
            json!(true)
        );
    }

    #[tokio::test]
    async fn chat_headers_merge() {
        let fixture = Fixture::load("chat-headers-merge");
        let mock = fixture.mock();
        // The recording was made with provider headers { "x-a": "1", "X-B": "2" }
        // (scripts/aisdk-fixtures/cases/openai.mjs).
        let headers: HeaderMapOpt = [("x-a", "1"), ("X-B", "2")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), Some(v.to_string())))
            .collect();
        let provider = create_openai(OpenAIProviderSettings {
            headers: Some(headers),
            ..settings(&mock)
        })
        .unwrap();
        let model = provider.chat(fixture.model_id());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        let seen = mock.seen();
        fixture.assert_request(&seen[0], &bearer(KEY));
        assert_generate_result(&fixture, &result);
        // Case-insensitive override: the call's `x-b` replaced the provider's
        // `X-B`, and no second `x-b` went out.
        assert_eq!(seen[0].headers["x-b"], "3");
        let sent: Vec<&String> = seen[0]
            .headers
            .keys()
            .filter(|n| n.starts_with("x-"))
            .collect();
        assert_eq!(sent, ["x-a", "x-b", "x-c"]);
        assert_eq!(
            fixture.json["observations"]["headerNamesAsSent"],
            json!(["x-a", "x-b", "x-c"])
        );
    }

    #[tokio::test]
    async fn chat_stream_basic() {
        let fixture = Fixture::load("chat-stream-basic");
        let mock = fixture.mock();
        let model = create_openai(settings(&mock)).unwrap().chat("gpt-4o");
        assert_eq!(model.provider(), fixture.provider_string());

        let result = model.do_stream(&fixture.call_options()).await.unwrap();
        let parts: Vec<StreamPart> = result
            .stream
            .map(|part| part.expect("no stream error"))
            .collect()
            .await;

        // The recording's user-agent names the provider package; the stream case
        // is checked like the others.
        assert!(
            fixture.json["request"]["headers"]["user-agent"]
                .as_str()
                .unwrap()
                .starts_with("ai-sdk-openai/"),
            "the stream case is a provider-layer recording"
        );
        let mut seen = mock.seen();
        assert_eq!(seen.len(), 1);
        let sent = seen.remove(0);
        fixture.assert_request(&sent, &bearer(KEY));

        // Compare the text parts one by one with the recorded AI SDK
        // `result.parts`: only text-start/delta/end are kept (which also drops
        // the ai-layer-only start, start-step and finish-step), compared by id
        // and text in order; finish is compared by finishReason and usage.
        let expected = &fixture.json["result"]["parts"];
        let expected = expected.as_array().expect("result.parts");
        let expected_text: Vec<(String, String, Option<String>)> = expected
            .iter()
            .filter_map(|part| {
                let kind = part["type"].as_str()?;
                kind.starts_with("text-").then(|| {
                    (
                        kind.to_string(),
                        part["id"].as_str().unwrap().to_string(),
                        part["text"].as_str().map(str::to_string),
                    )
                })
            })
            .collect();
        let actual_text: Vec<(String, String, Option<String>)> = parts
            .iter()
            .filter_map(|part| match part {
                StreamPart::TextStart { id, .. } => Some(("text-start".into(), id.clone(), None)),
                // The ai layer drops empty deltas without provider metadata
                // (ai@7.0.127 stream-text.ts:2881-2891); the provider layer emits
                // them (openai@4.0.83 openai-chat-language-model.ts:623-633), and
                // so does aimux for the first `"content":""` chunk.
                StreamPart::TextDelta {
                    id,
                    delta,
                    provider_metadata,
                } if !delta.is_empty() || provider_metadata.is_some() => {
                    Some(("text-delta".into(), id.clone(), Some(delta.clone())))
                }
                StreamPart::TextEnd { id, .. } => Some(("text-end".into(), id.clone(), None)),
                _ => None,
            })
            .collect();
        assert!(
            parts.iter().any(
                |part| matches!(part, StreamPart::TextDelta { delta, .. } if delta.is_empty())
            )
        );
        assert_eq!(actual_text, expected_text);

        let expected_finish = expected
            .iter()
            .find(|part| part["type"] == "finish")
            .expect("a recorded finish part");
        let finish = parts.iter().find_map(|part| match part {
            StreamPart::Finish {
                finish_reason,
                usage,
                ..
            } => Some((finish_reason, usage)),
            _ => None,
        });
        let (reason, usage) = finish.expect("a finish part");
        assert_eq!(reason.unified, FinishReasonUnified::Stop);
        assert_eq!(json!(reason.unified), expected_finish["finishReason"]);
        assert_eq!(
            reason.raw.as_deref(),
            expected_finish["rawFinishReason"].as_str()
        );
        let total = &expected_finish["totalUsage"];
        let n = |v: &Value| v.as_u64().map(|n| u32::try_from(n).unwrap());
        assert_eq!(usage.input_tokens.total, n(&total["inputTokens"]));
        assert_eq!(
            usage.input_tokens.no_cache,
            n(&total["inputTokenDetails"]["noCacheTokens"])
        );
        // #478: the recording reports no `prompt_tokens_details` or
        // `completion_tokens_details`, so the cache read and reasoning counts
        // stay unknown where the AI SDK reports 0.
        assert_eq!(total["inputTokenDetails"]["cacheReadTokens"], json!(0));
        assert_eq!(usage.input_tokens.cache_read, None);
        assert_eq!(usage.output_tokens.total, n(&total["outputTokens"]));
        assert_eq!(
            usage.output_tokens.text,
            n(&total["outputTokenDetails"]["textTokens"])
        );
        assert_eq!(total["outputTokenDetails"]["reasoningTokens"], json!(0));
        assert_eq!(usage.output_tokens.reasoning, None);
        assert_eq!(
            usage.input_tokens.total.unwrap() + usage.output_tokens.total.unwrap(),
            n(&total["totalTokens"]).unwrap()
        );
    }

    async fn chat_error(status: u16, body: &Value) -> Box<aimux_provider::ApiCallError> {
        let mut canned = Canned::json(body);
        canned.status = status;
        let mock = MockFetch::new(vec![canned]);
        let error = create_openai(settings(&mock))
            .unwrap()
            .chat("test-model")
            .do_generate(&CallOptions::new(vec![LanguageModelMessage::user_text(
                "Hello",
            )]))
            .await
            .unwrap_err();
        let AiMuxError::ApiCall(error) = error else {
            panic!("expected an API call error, got {error:?}")
        };
        error
    }

    /// partial: `should parse OpenRouter resource exhausted error`; full port in src/openai/tests/error.rs.
    /// openai@4.0.83 `openai-error.test.ts` "should parse OpenRouter resource
    /// exhausted error": the message is `error.message`, a numeric `code` is
    /// accepted, and a 429 is retryable (provider@4.0.21
    /// `api-call-error.ts:28-32`: 408, 409, 429 and 5xx).
    #[tokio::test]
    async fn chat_error_429_is_retryable() {
        let message = "{\n  \"error\": {\n    \"code\": 429,\n    \"message\": \"Resource has been exhausted (e.g. check quota).\",\n    \"status\": \"RESOURCE_EXHAUSTED\"\n  }\n}\n";
        let response = json!({"error":{"message":message,"code":429}});
        let error = chat_error(429, &response).await;
        assert_eq!(error.message, message);
        assert_eq!(error.status_code, Some(429));
        assert_eq!(error.data, Some(response));
        assert!(error.is_retryable);
    }

    /// A 400 is not retryable (provider@4.0.21 `api-call-error.ts:28-32`).
    #[tokio::test]
    async fn chat_error_400_is_not_retryable() {
        let response = json!({"error":{"message":"Invalid request","type":"invalid_request_error","code":null}});
        let error = chat_error(400, &response).await;
        assert_eq!(error.message, "Invalid request");
        assert_eq!(error.status_code, Some(400));
        assert!(!error.is_retryable);
    }

    #[tokio::test]
    async fn responses_basic() {
        let fixture = Fixture::load("responses-basic");
        let mock = fixture.mock();
        let model = create_openai(settings(&mock)).unwrap().responses("gpt-4o");
        assert_eq!(model.provider(), fixture.provider_string());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        fixture.assert_request(&mock.seen()[0], &bearer(KEY));
        assert_generate_result(&fixture, &result);
    }

    #[tokio::test]
    async fn embedding_basic() {
        let fixture = Fixture::load("embedding-basic");
        let mock = fixture.mock();
        let model = create_openai(settings(&mock))
            .unwrap()
            .embedding("text-embedding-3-small");
        assert_eq!(model.provider(), fixture.provider_string());

        let values: Vec<String> = fixture.sdk_input()["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let options = EmbeddingCallOptions {
            values,
            ..EmbeddingCallOptions::new("")
        };
        let result = model.do_embed(&options).await.unwrap();

        fixture.assert_request(&mock.seen()[0], &bearer(KEY));
        let recorded: Vec<Vec<f32>> =
            serde_json::from_value(fixture.json["result"]["embeddings"].clone()).unwrap();
        assert_eq!(result.embeddings, recorded);
        assert_eq!(
            result.usage.map(|u| u.tokens),
            fixture.json["result"]["usage"]["tokens"]
                .as_u64()
                .map(|v| v as u32)
        );
    }

    #[serial]
    #[tokio::test]
    async fn missing_api_key_fails_the_call_not_the_factory() {
        let fixture = Fixture::load("missing-api-key");
        let _env = EnvVar::set("OPENAI_API_KEY", None);
        let mock = fixture.mock();

        // Creating the provider and a model reads no key.
        let provider = create_openai(OpenAIProviderSettings {
            base_url: Some(DEFAULT_BASE_URL.to_string()),
            fetch: Some(mock.transport()),
            ..Default::default()
        })
        .expect("no key is read at creation");
        let model = provider.chat(fixture.model_id());
        assert_eq!(model.provider(), fixture.provider_string());

        let error = model
            .do_generate(&fixture.call_options())
            .await
            .expect_err("the call has no key");
        match &error {
            AiMuxError::LoadApiKey {
                env_var,
                description,
            } => {
                assert_eq!(env_var, "OPENAI_API_KEY");
                assert_eq!(description, "OpenAI");
            }
            other => panic!("expected LoadApiKey, got {other:?}"),
        }
        // Same text as the SDK's: names the setting and the variable, no value.
        let message = error.to_string();
        assert!(
            message.contains("OpenAI") && message.contains("OPENAI_API_KEY"),
            "{message}"
        );
        assert_eq!(
            fixture.json["error"]["name"].as_str(),
            Some("AI_LoadAPIKeyError")
        );
        assert!(mock.seen().is_empty(), "nothing was sent");
        assert_eq!(fixture.json["observations"]["requestsSent"], json!(0));
    }

    #[serial]
    #[tokio::test]
    async fn an_explicit_empty_key_is_sent_as_given() {
        let fixture = Fixture::load("empty-api-key");
        // The environment holds a key; an explicit "" must not fall back to it.
        let _env = EnvVar::set("OPENAI_API_KEY", Some(ENV_KEY));
        let mock = fixture.mock();
        let provider = create_openai(OpenAIProviderSettings {
            api_key: Some(String::new()),
            base_url: Some(DEFAULT_BASE_URL.to_string()),
            fetch: Some(mock.transport()),
            ..Default::default()
        })
        .unwrap();
        let model = provider.chat(fixture.model_id());

        let result = model.do_generate(&fixture.call_options()).await.unwrap();

        let seen = mock.seen();
        assert_eq!(seen.len(), 1);
        // The wire value is exactly `Bearer ` (the SDK's headers object trims the
        // trailing space, which is what its observation records).
        fixture.assert_request(&seen[0], "Bearer ");
        assert_eq!(seen[0].headers["authorization"].trim(), "Bearer");
        assert!(!seen[0].headers["authorization"].contains(ENV_KEY));
        assert_eq!(
            fixture.json["observations"]["authorizationIsEmptyBearer"],
            json!(true)
        );
        assert_eq!(fixture.json["observations"]["usedEnvKey"], json!(false));
        assert_generate_result(&fixture, &result);
    }

    fn _assert_provider_is_shareable() {
        fn shareable<T: Send + Sync + 'static>() {}
        shareable::<OpenAIProvider>();
    }

    /// An empty or blank `base_url` fails the factory with the AI SDK's message
    /// (`validateBaseURL` via `src/openai-provider.ts:207-215`).
    #[test]
    fn an_empty_base_url_fails_with_the_sdk_message() {
        for base_url in ["", "   "] {
            let error = create_openai(OpenAIProviderSettings {
                api_key: Some("test-api-key".into()),
                base_url: Some(base_url.into()),
                ..Default::default()
            })
            .err()
            .expect("an empty base URL is rejected");
            assert!(
                matches!(&error, AiMuxError::InvalidArgument { message, .. } if message == "baseURL must be a non-empty string."),
                "{base_url:?}: {error:?}"
            );
        }
    }
}
