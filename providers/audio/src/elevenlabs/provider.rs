//! The ElevenLabs provider (`elevenlabs-provider.ts`, `elevenlabs-config.ts`).

use aimux_provider_utils::catalog::endpoints::elevenlabs::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};
use aimux_provider_utils::catalog::pins::ELEVENLABS;
use aimux_provider_utils::provider_support::shared::{
    EndpointConfig, TransformRequestBody, package_fetch,
};
use std::sync::OnceLock;

use aimux_provider::error::AiMuxError;
use aimux_provider_utils::{
    AuthScheme, Credential, FetchFunction, HeaderMapOpt, ProviderHeaders, Resolvable,
    validate_base_url,
};

#[cfg(feature = "elevenlabs-speech")]
use super::speech_model::ElevenLabsSpeechModel;
#[cfg(feature = "elevenlabs-transcription")]
use super::transcription_model::ElevenLabsTranscriptionModel;

// ── Settings ─────────────────────────────────────────────────────────────────

const DEFAULT_NAME: &str = "elevenlabs";

/// Settings of [`create_elevenlabs`] (the AI SDK's `ElevenLabsProviderSettings`).
///
/// Every field is optional. Nothing here is evaluated when the provider is
/// created except `base_url` and `name`; `api_key` and `headers` are
/// evaluated on every request, including the WebSocket handshake of realtime
/// transcription.
#[derive(Clone, Default)]
pub struct ElevenLabsProviderSettings {
    /// Base URL for the API calls. Default `https://api.elevenlabs.io`; a
    /// trailing slash is removed.
    pub base_url: Option<String>,
    /// The API key, sent as `xi-api-key`. `None` loads `ELEVENLABS_API_KEY`
    /// when a request is made and fails that request with
    /// `AiMuxError::LoadApiKey` if it is unset. An explicit value is used as
    /// given, `""` included: it never falls back to the environment. A
    /// [`Resolvable::Future`] is awaited once, an [`Resolvable::AsyncFn`] on
    /// every request.
    pub api_key: Option<Resolvable<String>>,
    /// Extra headers on every request. A `None` value removes the header,
    /// including `xi-api-key`. Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// The provider name, the prefix of the `provider()` strings
    /// (`"{name}.speech"`, `"{name}.transcription"`). Default `"elevenlabs"`.
    /// The providerOptions key stays `elevenlabs`.
    pub name: Option<String>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Rewrites every JSON request body once, after it is serialized and
    /// before it is sent.
    pub transform_request_body: Option<TransformRequestBody>,
    /// Opens the WebSocket of realtime transcription (the AI SDK's
    /// `webSocket`). `None` uses the built-in tungstenite connector.
    #[cfg(all(feature = "realtime", feature = "elevenlabs-transcription"))]
    pub web_socket: Option<std::sync::Arc<dyn aimux_provider_utils::ws::WsConnector>>,
}

impl std::fmt::Debug for ElevenLabsProviderSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("ElevenLabsProviderSettings");
        debug
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key)
            .field(
                "headers",
                &self.headers.as_ref().map(std::collections::HashMap::len),
            )
            .field("name", &self.name)
            .field("fetch", &self.fetch.is_some())
            .field(
                "transform_request_body",
                &self.transform_request_body.is_some(),
            );
        #[cfg(all(feature = "realtime", feature = "elevenlabs-transcription"))]
        debug.field("web_socket", &self.web_socket.is_some());
        debug.finish()
    }
}

/// Create an ElevenLabs provider.
///
/// # Errors
///
/// Returns `AiMuxError::invalid_argument` when `base_url` is not an `http(s)`
/// URL with a host. That is the only way this fails: the key is loaded per
/// request, not here.
pub fn create_elevenlabs(
    settings: ElevenLabsProviderSettings,
) -> Result<ElevenLabsProvider, AiMuxError> {
    let base_url = match settings.base_url.as_deref() {
        Some(url) => validate_base_url(url)?,
        None => DEFAULT_BASE_URL.to_string(),
    };
    Ok(ElevenLabsProvider {
        name: settings.name.unwrap_or_else(|| DEFAULT_NAME.to_string()),
        base_url,
        headers: ProviderHeaders::new(
            Credential::explicit_or_env(settings.api_key, API_KEY_ENV_VAR, "ElevenLabs"),
            AuthScheme::Header("xi-api-key"),
            Vec::new(),
            settings.headers,
        )
        .with_user_agent(ELEVENLABS.name, ELEVENLABS.version),
        fetch: Some(package_fetch(settings.fetch, ELEVENLABS)),
        transform_request_body: settings.transform_request_body,
        #[cfg(all(feature = "realtime", feature = "elevenlabs-transcription"))]
        web_socket: settings.web_socket,
    })
}

/// The default provider: `create_elevenlabs` with default settings, created
/// on first use. Creating it reads nothing from the environment and cannot
/// fail; a missing key surfaces from the first request instead.
pub fn elevenlabs() -> &'static ElevenLabsProvider {
    static DEFAULT: OnceLock<ElevenLabsProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_elevenlabs(ElevenLabsProviderSettings::default())
            .expect("default ElevenLabs settings are always valid")
    })
}

// ── Provider ─────────────────────────────────────────────────────────────────

/// ElevenLabs provider (the AI SDK's `ElevenLabsProvider`) — creates speech
/// and transcription models. Cheap to clone the models out of; it holds no
/// HTTP client.
pub struct ElevenLabsProvider {
    name: String,
    base_url: String,
    headers: ProviderHeaders,
    fetch: Option<FetchFunction>,
    transform_request_body: Option<TransformRequestBody>,
    #[cfg(all(feature = "realtime", feature = "elevenlabs-transcription"))]
    web_socket: Option<std::sync::Arc<dyn aimux_provider_utils::ws::WsConnector>>,
}

impl ElevenLabsProvider {
    fn model_config(&self, method: &str) -> EndpointConfig {
        EndpointConfig::fixed(
            format!("{}.{method}", self.name),
            self.base_url.clone(),
            self.headers.clone(),
            self.fetch.clone(),
            self.transform_request_body.clone(),
        )
    }

    #[cfg(feature = "elevenlabs-speech")]
    /// A speech (TTS) model (e.g. `"eleven_multilingual_v2"`); `provider()`
    /// is `"{name}.speech"`.
    #[must_use]
    pub fn speech(&self, model_id: &str) -> ElevenLabsSpeechModel {
        ElevenLabsSpeechModel::from_config(model_id.to_string(), self.model_config("speech"))
    }

    #[cfg(feature = "elevenlabs-transcription")]
    /// A transcription (STT) model (e.g. `"scribe_v1"`); `provider()` is
    /// `"{name}.transcription"`. Uses the `/v1/speech-to-text` endpoint.
    #[must_use]
    pub fn transcription(&self, model_id: &str) -> ElevenLabsTranscriptionModel {
        ElevenLabsTranscriptionModel::from_config(
            model_id.to_string(),
            self.model_config("transcription"),
            #[cfg(all(feature = "realtime", feature = "elevenlabs-transcription"))]
            self.web_socket.clone(),
        )
    }
}

aimux_provider_utils::impl_modality_provider!(ElevenLabsProvider {
    #[cfg(feature = "elevenlabs-transcription")]
    transcription_model: |p, id| p.transcription(id),
    #[cfg(feature = "elevenlabs-speech")]
    speech_model: |p, id| p.speech(id),
});
