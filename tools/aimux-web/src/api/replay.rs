//! Replay / mock endpoints (RFC-0048 §4.3 / §7).

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use aimux_core::prompt::convert_to_language_model_prompt;
use aimux_devtools::replay::{ReplayLimits, ReplayOverrides, ReplaySet, replay_with_model};
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::LanguageApi;
use aimux_provider_utils::message::ModelPrompt;

use crate::api::err_response;
use crate::state::AppState;
use crate::wire::{self, WireMessage};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayRequest {
    pub call_id: String,
    /// Built-in provider name to replay against; falls back to `target.modelRef.key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ReplayOverridesWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayOverridesWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<WireMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}

/// `POST /api/replay` — re-send a recorded call against the real API.
pub async fn run(State(state): State<AppState>, Json(req): Json<ReplayRequest>) -> Response {
    match run_inner(state, req).await {
        Ok(resp) => resp,
        Err(e) => err_response(e),
    }
}

async fn run_inner(state: AppState, req: ReplayRequest) -> Result<Response, AiMuxError> {
    let recording = state.recording(&req.call_id).ok_or_else(|| {
        AiMuxError::invalid_argument(format!("recording '{}' not found", req.call_id))
    })?;

    let (provider_id, method, model_id) =
        match req.provider.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(provider_id) => (provider_id, None, recording.target.model.model_id.as_str()),
            None => match &recording.target.model_ref {
                Some(model_ref) => (
                    model_ref.key.as_str(),
                    Some(model_ref.method.as_str()),
                    model_ref.model_id.as_str(),
                ),
                None => {
                    return Err(AiMuxError::invalid_argument(
                        "recording has no target.modelRef; specify `provider` to run live replay",
                    ));
                }
            },
        };

    let key = wire::resolve_api_key(
        req.api_key.as_deref(),
        provider_id,
        &state.keys,
        state.loopback,
        false,
    )?;

    let provider = aimux_providers::create_provider(
        provider_id,
        aimux_providers::PresetSettings {
            api_key: key.map(Into::into),
            ..Default::default()
        },
    )?;
    let model = match method {
        Some("chat") => provider
            .language_model_with_api(LanguageApi::Chat, model_id)
            .ok_or_else(|| {
                AiMuxError::UnsupportedFunctionality(format!(
                    "provider '{provider_id}' does not support chat API"
                ))
            })??,
        Some("responses") => provider
            .language_model_with_api(LanguageApi::Responses, model_id)
            .ok_or_else(|| {
                AiMuxError::UnsupportedFunctionality(format!(
                    "provider '{provider_id}' does not support responses API"
                ))
            })??,
        Some("completion") => provider
            .language_model_with_api(LanguageApi::Completion, model_id)
            .ok_or_else(|| {
                AiMuxError::UnsupportedFunctionality(format!(
                    "provider '{provider_id}' does not support completion API"
                ))
            })??,
        Some("messages") => provider
            .language_model_with_api(LanguageApi::Messages, model_id)
            .ok_or_else(|| {
                AiMuxError::UnsupportedFunctionality(format!(
                    "provider '{provider_id}' does not support messages API"
                ))
            })??,
        _ => provider.language_model(model_id)?,
    };

    let mut overrides = ReplayOverrides {
        prompt: None,
        temperature: None,
        max_output_tokens: None,
    };
    if let Some(o) = &req.overrides {
        overrides.temperature = o.temperature;
        overrides.max_output_tokens = o.max_output_tokens;
        if let Some(msgs) = &o.messages {
            let ModelPrompt::Messages(list) = wire::to_model_prompt(msgs)? else {
                return Err(AiMuxError::invalid_argument(
                    "prompt override must be a message list",
                ));
            };
            overrides.prompt = Some(convert_to_language_model_prompt(
                &list,
                None,
                model.provider().split('.').next(),
            )?);
        }
    }

    let result = state
        .devtools
        .scope(replay_with_model(&recording, &*model, Some(&overrides)))
        .await?;
    Ok(Json(json!({
        "callId": recording.call_id,
        "text": result.text(),
        "finishReason": serde_json::to_value(result.finish_reason()).unwrap_or_default(),
        "usage": serde_json::to_value(result.usage()).unwrap_or_default(),
        "toolCalls": serde_json::to_value(result.tool_calls()).unwrap_or_default(),
        "meta": state.last_meta(recording.session_id.as_deref()),
    }))
    .into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MockLoadRequest {
    pub jsonl: String,
}

/// `POST /api/mock/load` — validates and loads a Schema 3 JSONL [`ReplaySet`]
/// for offline mock chat replay (RFC-0048 §7).
pub async fn mock_load(
    State(state): State<AppState>,
    Json(req): Json<MockLoadRequest>,
) -> Response {
    match ReplaySet::load(&req.jsonl, ReplayLimits::default()) {
        Ok(set) => {
            let count = set.recordings().len();
            let first = &set.recordings()[0];
            let provider = first.target.model.provider.clone();
            let model = first.target.model.model_id.clone();
            *state.mock_set.lock().unwrap() = Some(set);
            Json(json!({
                "loaded": true,
                "count": count,
                "provider": provider,
                "model": model,
            }))
            .into_response()
        }
        Err(err) => err_response(AiMuxError::invalid_argument(err.to_string())),
    }
}
