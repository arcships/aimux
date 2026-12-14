//! `POST /api/calls` — one model call (generate or stream, RFC-0029 §5).

use std::convert::Infallible;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;

use aimux_core::generate::{GenerateTextOptions, generate_text, stream_text};
use aimux_core::prompt::convert_to_language_model_prompt;
use aimux_devtools::replay::{ExchangeMatcher, ReplaySession, Similarity};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::LanguageApi;
use aimux_provider_utils::message::ModelPrompt;

use crate::api::err_response;
use crate::model_builder;
use crate::state::AppState;
use crate::wire::{self, WireCallRequest, WireCallResponse};

/// `POST /api/calls` — validates the wire request, builds (or reuses) the
/// model, and returns either a non-streaming JSON result or an SSE stream of
/// `TextStreamPart` events + a final `meta` event (trace anchor).
pub async fn call(State(state): State<AppState>, Json(req): Json<WireCallRequest>) -> Response {
    match run(state, req).await {
        Ok(resp) => resp,
        Err(e) => err_response(e),
    }
}

async fn run(state: AppState, req: WireCallRequest) -> Result<Response, AiMuxError> {
    let options = wire::to_generate_options(&req.options, req.session_id.as_deref())?;
    let prompt = wire::to_model_prompt(&req.messages)?;
    let session_id = req.session_id.clone();

    let (model, approximate): (Arc<dyn LanguageModel>, bool) = if req.mock {
        let lm_prompt = match &prompt {
            ModelPrompt::Messages(list) => convert_to_language_model_prompt(list, None, None)?,
            ModelPrompt::Text(text) => {
                vec![aimux_provider::language_model_message::LanguageModelMessage::user_text(text)]
            }
        };
        let selected = {
            let guard = state.mock_set.lock().unwrap();
            let set = guard.as_ref().ok_or_else(|| {
                AiMuxError::invalid_argument("no mock recordings loaded; POST /api/mock/load first")
            })?;
            set.select(&lm_prompt, Similarity::Score)
                .map_err(|e| AiMuxError::invalid_argument(e.to_string()))?
                .clone()
        };
        let replay_session = ReplaySession::new(
            selected.clone(),
            ExchangeMatcher::Sequential,
            aimux_providers::exchange_policy,
        )
        .map_err(|e| AiMuxError::invalid_argument(e.to_string()))?;
        let pkg = aimux_providers::offline_provider_name(&selected.target.model.provider)
            .unwrap_or(req.provider.as_str());
        let offline_provider =
            aimux_providers::create_offline_provider(pkg, replay_session.fetch())?;
        let recorded_provider = selected.target.model.provider.as_str();
        let model_id = selected.target.model.model_id.as_str();
        let preferred_api = if recorded_provider.ends_with(".chat") {
            Some(LanguageApi::Chat)
        } else if recorded_provider.ends_with(".responses") {
            Some(LanguageApi::Responses)
        } else if recorded_provider.ends_with(".completion") {
            Some(LanguageApi::Completion)
        } else if recorded_provider.ends_with(".messages") {
            Some(LanguageApi::Messages)
        } else {
            None
        };
        let model = if let Some(api) = preferred_api
            && let Some(res) = offline_provider.language_model_with_api(api, model_id)
        {
            res?
        } else {
            offline_provider.language_model(model_id)?
        };
        (model, true)
    } else {
        // api_key: explicit spec (env: ref, or plaintext on loopback) > Settings
        // key store > provider's registered env var (RFC-0029 §5.5). A custom
        // base_url gets only a key carried in the request.
        let key = wire::resolve_api_key(
            req.api_key.as_deref(),
            &req.provider,
            &state.keys,
            state.loopback,
            model_builder::is_custom_base_url(&req.provider, req.base_url.as_deref()),
        )?;
        let m =
            model_builder::build_model(&req.provider, key, &req.model, req.base_url.as_deref())?;
        (
            state.traced(m, &req.provider, req.base_url.as_deref()),
            false,
        )
    };

    if req.stream {
        Ok(stream_response(
            state,
            model,
            prompt,
            options,
            session_id.as_deref(),
            approximate,
        )
        .await)
    } else {
        non_stream_response(
            state,
            model,
            prompt,
            options,
            session_id.as_deref(),
            approximate,
        )
        .await
    }
}

/// Non-streaming: JSON `{text, finishReason, usage, meta, approximate?}`.
async fn non_stream_response(
    state: AppState,
    model: Arc<dyn LanguageModel>,
    prompt: ModelPrompt,
    options: GenerateTextOptions,
    session_id: Option<&str>,
    approximate: bool,
) -> Result<Response, AiMuxError> {
    match state
        .devtools
        .scope(generate_text(&*model, prompt, options))
        .await
    {
        Ok(r) => {
            let mut meta = state.last_meta(session_id);
            if approximate && let Some(m) = meta.as_mut() {
                m.approximate = Some(true);
            }
            let resp = WireCallResponse {
                text: r.text(),
                finish_reason: serde_json::to_value(r.finish_reason()).unwrap_or_default(),
                usage: serde_json::to_value(r.usage()).unwrap_or_default(),
                meta,
                error: None,
                approximate: approximate.then_some(true),
            };
            Ok(Json(resp).into_response())
        }
        Err(e) => Err(e),
    }
}

/// Streaming: SSE of `stream_part` events followed by `meta`.
async fn stream_response(
    state: AppState,
    model: Arc<dyn LanguageModel>,
    prompt: ModelPrompt,
    options: GenerateTextOptions,
    session_id: Option<&str>,
    approximate: bool,
) -> Response {
    match state
        .devtools
        .scope(stream_text(&*model, prompt, options))
        .await
    {
        Ok(mut result) => {
            let state = state.clone();
            let session_id = session_id.map(str::to_string);
            let stream = async_stream::stream! {
                while let Some(item) = result.stream.next().await {
                    match item {
                        Ok(part) => {
                            let data = serde_json::to_string(&part).unwrap_or_else(|_| "{}".into());
                            yield Ok::<Event, Infallible>(
                                Event::default().event("stream_part").data(data),
                            );
                        }
                        Err(e) => {
                            yield Ok::<Event, Infallible>(
                                Event::default().event("error").data(e.to_string()),
                            );
                        }
                    }
                }
                // Trace anchor: the newest completed recording for this call.
                if let Some(mut meta) = state.last_meta(session_id.as_deref()) {
                    if approximate {
                        meta.approximate = Some(true);
                    }
                    let data = serde_json::to_string(&meta).unwrap_or_default();
                    yield Ok::<Event, Infallible>(Event::default().event("meta").data(data));
                }
            };
            Sse::new(stream)
                .keep_alive(KeepAlive::default())
                .into_response()
        }
        Err(e) => err_response(e),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::http::StatusCode;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use crate::api::router;
    use crate::settings::KeyStore;
    use crate::state::AppState;

    const CHAT: &str = r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

    /// A one-endpoint OpenAI-compatible server that keeps every raw request.
    async fn capture_server() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        body.len() >= length
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                sink.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).to_string());
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{CHAT}",
                    CHAT.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        (url, seen)
    }

    async fn call(app: axum::Router, body: serde_json::Value) -> (StatusCode, String) {
        let resp = app
            .oneshot(
                axum::http::Request::post("/api/calls")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    fn request(provider: &str, base_url: &str, api_key: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "provider": provider,
            "model": "m",
            "apiKey": api_key,
            "baseUrl": base_url,
            "stream": false,
            "options": {"maxRetries": 0},
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
        })
    }

    /// Sets an environment variable for the test and restores it on drop.
    struct EnvVar(&'static str, Option<std::ffi::OsString>);

    impl EnvVar {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            // SAFETY: no other test reads or writes these providers' variables.
            unsafe { std::env::set_var(name, value) };
            Self(name, previous)
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    /// A caller-supplied base_url never receives the Settings key or the
    /// provider's environment key: with no key in the request, the call goes
    /// out without one.
    #[tokio::test]
    async fn custom_base_url_gets_no_stored_or_env_key() {
        // A vendor package and a registry row, with their own key variables.
        let _package_key = EnvVar::set("DEEPSEEK_API_KEY", "env-secret-7");
        let _row_key = EnvVar::set("API2GPT_API_KEY", "env-secret-8");

        let keys = KeyStore::from_path(None);
        keys.set("deepseek", "sk-stored-secret-1", false).unwrap();
        keys.set("api2gpt", "sk-stored-secret-2", false).unwrap();
        keys.set("amazon_bedrock", "sk-stored-secret-3", false)
            .unwrap();
        let app = router(AppState::with_bind_host_and_store("127.0.0.1", keys));
        let (url, seen) = capture_server().await;

        for provider in ["deepseek", "api2gpt"] {
            let (status, body) = call(app.clone(), request(provider, &url, None)).await;
            assert_eq!(status, StatusCode::OK, "{provider}: {body}");
        }
        // An env: reference is refused outright for a custom base_url.
        let (status, body) = call(
            app.clone(),
            request("api2gpt", &url, Some("env:API2GPT_API_KEY")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A provider that reads other credentials from the environment (AWS)
        // is not called at a custom base_url.
        let (status, body) = call(app.clone(), request("amazon_bedrock", &url, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A key carried in the request (loopback) is what the endpoint gets.
        let (status, body) =
            call(app, request("deepseek", &url, Some("sk-for-this-endpoint"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "the refused calls must not reach the server");
        for raw in seen.iter() {
            for secret in [
                "sk-stored-secret-1",
                "sk-stored-secret-2",
                "sk-stored-secret-3",
                "env-secret-7",
                "env-secret-8",
            ] {
                assert!(!raw.contains(secret), "{secret} leaked: {raw}");
            }
        }
        assert!(seen[2].contains("sk-for-this-endpoint"), "{}", seen[2]);
    }

    /// B18: calls of one provider and model at two endpoints get two trace
    /// scopes; calls at one endpoint share a scope.
    #[tokio::test]
    async fn each_endpoint_gets_its_own_trace_scope() {
        let state = AppState::with_bind_host_and_store("127.0.0.1", KeyStore::from_path(None));
        let app = router(state.clone());
        let (first, _) = capture_server().await;
        let (second, _) = capture_server().await;

        for url in [&first, &first, &second] {
            let (status, body) =
                call(app.clone(), request("deepseek", url, Some("sk-endpoint"))).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }

        let scopes: Vec<u64> = state
            .trace_sink
            .records()
            .iter()
            .map(|record| record.scope_key)
            .collect();
        assert_eq!(scopes.len(), 3, "{scopes:?}");
        assert_eq!(scopes[0], scopes[1], "one endpoint, one scope");
        assert_ne!(scopes[0], scopes[2], "two endpoints, two scopes");
        // Records still report the model's provider, not the scope name.
        let records = state.trace_sink.records();
        assert!(
            records
                .iter()
                .all(|record| record.provider == records[0].provider
                    && !record.provider.contains(&first))
        );
    }
}
