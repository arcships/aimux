//! `google-provider.ts`: [`create_google`], [`google()`] and
//! [`GoogleProvider`].

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;

use aimux_provider::decision_model::DecisionModel;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::files_model::Files;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider::speech_model::SpeechModel;
use aimux_provider::transcription_model::TranscriptionModel;
use aimux_provider::video_model::VideoModel;
use aimux_provider_utils::{
    DecisionLanguageModel, FetchFunction, HeaderMapOpt, Resolvable, validate_base_url,
};

use super::decision_model::GoogleDecisionModel;
use super::embedding_model::GoogleEmbeddingModel;
use super::error::google_failed_response_handler;
use super::files::GoogleFiles;
use super::image_model::GoogleImageModel;
use super::image_settings::GoogleImageSettings;
use super::language_model::GoogleModel;
use super::options::{self, Namespace};
use super::speech_model::GoogleSpeechModel;
use super::transcription::GoogleTranscriptionModel;
use super::video_model::GoogleVideoModel;
use crate::shared::{EndpointConfig, SupportedUrlsSource};
use aimux_provider_utils::{AuthScheme, Credential, ProviderHeaders};

pub(crate) const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub(crate) const API_KEY_ENV_VAR: &str = "GOOGLE_GENERATIVE_AI_API_KEY";
const DEFAULT_NAME: &str = "google.generative-ai";

/// The media types the API fetches from an external `https` URL itself
/// (`supportedExternalUrlMediaTypes` in `createGoogle`).
const EXTERNAL_URL_MEDIA_TYPES: [&str; 22] = [
    "text/html",
    "text/css",
    "text/plain",
    "text/xml",
    "text/csv",
    "text/rtf",
    "text/javascript",
    "application/json",
    "application/pdf",
    "image/bmp",
    "image/jpeg",
    "image/png",
    "image/webp",
    "video/mp4",
    "video/mpeg",
    "video/quicktime",
    "video/avi",
    "video/x-flv",
    "video/mpg",
    "video/webm",
    "video/wmv",
    "video/3gpp",
];

/// `supportsExternalFileUrls`: `/(^|\/)gemini-/` matches and
/// `/(^|\/)gemini-2\.0/` does not.
fn supports_external_file_urls(model_id: &str) -> bool {
    let starts_a_segment =
        |prefix: &str| model_id.starts_with(prefix) || model_id.contains(&format!("/{prefix}"));
    starts_a_segment("gemini-") && !starts_a_segment("gemini-2.0")
}

/// The URL patterns the API fetches itself (`getSupportedUrls` in
/// `createGoogle`): Files API URLs and YouTube links for every media type,
/// plus external `https` URLs for the models that accept them.
pub(crate) fn supported_urls(base_url: &str, model_id: Option<&str>) -> SupportedUrls {
    let include_external = model_id.is_none_or(supports_external_file_urls);
    let pattern = |source: &str| regex::Regex::new(source).expect("static pattern");
    let mut urls = std::collections::HashMap::new();
    urls.insert(
        "*".to_string(),
        vec![
            pattern(r"^https://generativelanguage\.googleapis\.com/v1beta/files/.*$"),
            pattern(&format!("^{}/files/.*$", regex::escape(base_url))),
            pattern(r"^https://(?:www\.)?youtube\.com/watch\?v=[\w-]+(?:&[\w=&.-]*)?$"),
            pattern(r"^https://youtu\.be/[\w-]+(?:\?[\w=&.-]*)?$"),
        ],
    );
    if include_external {
        let https = pattern(r"^https://.*$");
        for media_type in EXTERNAL_URL_MEDIA_TYPES {
            urls.insert(media_type.to_string(), vec![https.clone()]);
        }
    }
    SupportedUrls(urls)
}

/// Settings of [`create_google`] (the AI SDK's `GoogleProviderSettings`).
///
/// Every field is optional. Nothing here is evaluated when the provider is
/// created except `base_url` and `name`; `api_key` and `headers` are
/// evaluated on every request.
#[derive(Clone, Default)]
pub struct GoogleProviderSettings {
    /// Base URL for the API calls. Default
    /// `https://generativelanguage.googleapis.com/v1beta`; a trailing slash is
    /// removed.
    pub base_url: Option<String>,
    /// The API key, sent as `x-goog-api-key`. `None` loads
    /// `GOOGLE_GENERATIVE_AI_API_KEY` when a request is made and fails that
    /// request with `AiMuxError::LoadApiKey` if it is unset. An explicit value
    /// is used as given, `""` included: it never falls back to the
    /// environment.
    pub api_key: Option<String>,
    /// Extra headers on every request. A `None` value removes the header,
    /// including `x-goog-api-key`. Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// The provider name, the `provider()` string of the language, embedding
    /// image, video and files interfaces (`{name}.speech` and
    /// `{name}.transcription` for the speech and transcription models). Default `"google.generative-ai"`.
    pub name: Option<String>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Generates IDs for tool calls and sources that have no provider ID.
    pub generate_id: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// Opens the WebSocket of live transcription (the AI SDK's `webSocket`).
    /// `None` uses the built-in client.
    #[cfg(feature = "realtime")]
    pub web_socket: Option<Arc<dyn aimux_provider_utils::ws::WsConnector>>,
}

impl std::fmt::Debug for GoogleProviderSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("GoogleProviderSettings");
        debug
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.is_some())
            .field(
                "headers",
                &self.headers.as_ref().map(std::collections::HashMap::len),
            )
            .field("name", &self.name)
            .field("fetch", &self.fetch.is_some())
            .field("generate_id", &self.generate_id.is_some());
        #[cfg(feature = "realtime")]
        debug.field("web_socket", &self.web_socket.is_some());
        debug.finish()
    }
}

/// Create a Google Generative AI provider.
///
/// # Errors
///
/// Returns `AiMuxError::invalid_argument` when `base_url` is not an `http(s)`
/// URL with a host. That is the only way this fails: the key is loaded per
/// request, not here.
pub fn create_google(settings: GoogleProviderSettings) -> Result<GoogleProvider, AiMuxError> {
    let base_url = match settings.base_url.as_deref() {
        Some(url) => validate_base_url(url)?,
        None => DEFAULT_BASE_URL.to_string(),
    };
    Ok(GoogleProvider {
        name: settings.name.unwrap_or_else(|| DEFAULT_NAME.to_string()),
        base_url,
        headers: ProviderHeaders::new(
            Credential::explicit_or_env(
                settings.api_key.map(Resolvable::Value),
                API_KEY_ENV_VAR,
                "Google Generative AI",
            ),
            AuthScheme::Header("x-goog-api-key"),
            Vec::new(),
            settings.headers,
        )
        .with_user_agent(
            crate::shared::aisdk_pins::GOOGLE.name,
            crate::shared::aisdk_pins::GOOGLE.version,
        ),
        fetch: Some(crate::shared::package_fetch(
            settings.fetch,
            crate::shared::aisdk_pins::GOOGLE,
        )),
        generate_id: settings.generate_id,
        #[cfg(feature = "realtime")]
        web_socket: settings.web_socket,
    })
}

/// The default provider: `create_google` with default settings, created on
/// first use. Creating it reads nothing from the environment and cannot fail;
/// a missing key surfaces from the first request instead.
pub fn google() -> &'static GoogleProvider {
    static DEFAULT: OnceLock<GoogleProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_google(GoogleProviderSettings::default())
            .expect("default Google settings are always valid")
    })
}

/// A Google Generative AI provider (the AI SDK's `GoogleProvider`). Cheap to
/// clone the models out of; it holds no HTTP client.
pub struct GoogleProvider {
    name: String,
    base_url: String,
    headers: ProviderHeaders,
    fetch: Option<FetchFunction>,
    generate_id: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    #[cfg(feature = "realtime")]
    web_socket: Option<Arc<dyn aimux_provider_utils::ws::WsConnector>>,
}

impl GoogleProvider {
    /// The model configuration reporting `provider` as its identity.
    fn model_config(&self, provider: String) -> EndpointConfig {
        EndpointConfig::fixed(
            provider,
            self.base_url.clone(),
            self.headers.clone(),
            self.fetch.clone(),
            None,
        )
        .with_supported_urls(SupportedUrlsSource::ByModel {
            base_url: self.base_url.clone(),
            resolve: supported_urls,
        })
    }

    /// A language model; `provider()` is the provider name
    /// (`"google.generative-ai"` by default).
    #[must_use]
    pub fn chat(&self, model_id: &str) -> GoogleModel {
        GoogleModel::from_config(
            model_id.to_string(),
            self.model_config(self.name.clone()),
            Namespace::Google,
        )
        .with_generate_id(self.generate_id.clone())
    }

    /// Streams stateless Interactions using the caller's Google AI plan quota.
    /// Pass the registered application identity as `user_agent` and a plan bearer token in each call's Authorization header.
    /// API keys, billing projects and the provider's other credentials do not participate in this route.
    #[must_use]
    pub fn per_user_quota(
        &self,
        model_id: &str,
        user_agent: &str,
    ) -> super::GooglePerUserQuotaModel {
        super::GooglePerUserQuotaModel {
            model: model_id.to_owned(),
            url: format!("{}/interactions:createPerUserQuota", self.base_url),
            user_agent: user_agent.to_owned(),
            fetch: self.fetch.clone(),
        }
    }

    /// Alias of [`chat`](Self::chat), matching `generativeAI`.
    #[must_use]
    pub fn generative_ai(&self, model_id: &str) -> GoogleModel {
        self.chat(model_id)
    }

    /// A text embedding model (e.g. `"gemini-embedding-001"`); `provider()` is
    /// the provider name.
    #[must_use]
    pub fn embedding(&self, model_id: &str) -> GoogleEmbeddingModel {
        GoogleEmbeddingModel::from_config(
            model_id.to_string(),
            self.model_config(self.name.clone()),
        )
    }

    /// An image generation model (e.g. `"gemini-2.5-flash-image"`); `provider()` is the provider name.
    #[must_use]
    pub fn image(&self, model_id: &str) -> GoogleImageModel {
        self.image_with_settings(model_id, GoogleImageSettings::default())
    }

    /// [`image`](Self::image) with model settings.
    #[must_use]
    pub fn image_with_settings(
        &self,
        model_id: &str,
        settings: GoogleImageSettings,
    ) -> GoogleImageModel {
        GoogleImageModel::from_config(
            model_id.to_string(),
            settings,
            self.model_config(self.name.clone()),
        )
    }

    /// A video generation model (e.g. `"veo-3.0-generate-001"`);
    /// `provider()` is the provider name.
    #[must_use]
    pub fn video(&self, model_id: &str) -> GoogleVideoModel {
        GoogleVideoModel::from_config(model_id.to_string(), self.model_config(self.name.clone()))
    }

    /// A speech (TTS) model (e.g. `"gemini-2.5-flash-preview-tts"`);
    /// `provider()` is `"{name}.speech"`.
    #[must_use]
    pub fn speech(&self, model_id: &str) -> GoogleSpeechModel {
        GoogleSpeechModel::from_config(
            model_id.to_string(),
            self.model_config(format!("{}.speech", self.name)),
            options::Namespace::Google,
        )
    }

    /// A transcription (STT) model: a unary one (`"gemini-3.5-transcribe"`)
    /// or a live one (`"gemini-3.5-transcribe-live"`); `provider()` is
    /// `"{name}.transcription"`.
    #[must_use]
    pub fn transcription(&self, model_id: &str) -> GoogleTranscriptionModel {
        GoogleTranscriptionModel::from_config(
            model_id.to_string(),
            self.model_config(format!("{}.transcription", self.name)),
            #[cfg(feature = "realtime")]
            self.web_socket.clone(),
        )
    }

    /// The files interface; `provider()` is the provider name.
    #[must_use]
    pub fn files(&self) -> GoogleFiles {
        GoogleFiles::from_config(self.model_config(self.name.clone()))
    }

    /// A native Gemini Decisions model (`POST {base_url}/decisions`);
    /// `provider()` is `"{name}.decision"` without a `.generative-ai` suffix.
    #[must_use]
    pub fn decision(&self, model_id: &str) -> GoogleDecisionModel {
        let name = self
            .name
            .strip_suffix(".generative-ai")
            .unwrap_or(&self.name);
        GoogleDecisionModel::from_config(
            model_id.to_string(),
            self.model_config(format!("{name}.decision")),
            Namespace::Google,
        )
    }

    /// Decisions from structured Gemini output; `provider()` is
    /// `"{name}.evaluation"` without a `.generative-ai` suffix.
    #[must_use]
    pub fn evaluation(&self, model_id: &str) -> DecisionLanguageModel {
        let name = self
            .name
            .strip_suffix(".generative-ai")
            .unwrap_or(&self.name);
        DecisionLanguageModel::new(
            Arc::new(self.chat(model_id)),
            Some(format!("{name}.evaluation")),
        )
    }

    /// The provider as a function: the default language model for an id. The
    /// AI SDK's callable provider; the same model as [`chat`](Self::chat) and
    /// [`language_model`](Provider::language_model).
    #[must_use]
    pub fn call(&self, model_id: &str) -> Arc<dyn LanguageModel> {
        Arc::new(self.chat(model_id))
    }
}

impl Provider for GoogleProvider {
    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        Some(self)
    }

    fn language_model(&self, model_id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(self.call(model_id))
    }

    fn embedding_model(&self, model_id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Ok(Arc::new(self.embedding(model_id)))
    }

    fn image_model(&self, model_id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Ok(Arc::new(self.image(model_id)))
    }

    fn video_model(&self, model_id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.video(model_id))))
    }

    fn speech_model(&self, model_id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.speech(model_id))))
    }

    fn transcription_model(
        &self,
        model_id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.transcription(model_id))))
    }

    /// Native Gemini Decisions API model (`POST {base_url}/decisions`);
    /// `provider()` is `"{name}.decision"` without a `.generative-ai` suffix.
    /// Structured-output language-model decisions remain available via
    /// [`GoogleProvider::evaluation`].
    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.decision(model_id))))
    }

    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        model_id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        match api {
            aimux_provider::LanguageApi::Chat => Some(Ok(Arc::new(self.chat(model_id)))),
            _ => None,
        }
    }

    fn files(&self) -> Option<Arc<dyn Files>> {
        Some(Arc::new(self.files()))
    }
}

impl ProviderDiscovery for GoogleProvider {
    /// `GET {base_url}/models` (Gemini native): one exchange, no retry.
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        let config = self.model_config(format!("{}.models", self.name));
        Box::pin(async move { list_models_once(&config).await })
    }
}

/// One `GET {base_url}/models` exchange against a Gemini-shaped API: no retry,
/// no recording. Discovery is not a Core operation and the AI SDK has no
/// equivalent, so a failure is reported to the caller as it happened. Shared
/// by Vertex.
///
/// # Errors
///
/// Returns the header-resolution error (a missing key is `LoadApiKey`),
/// `ApiCall` for HTTP/transport failures and `JsonParse` when the body does
/// not deserialize into the models list.
pub(crate) async fn list_models_once(
    config: &EndpointConfig,
) -> Result<Vec<RuntimeModel>, AiMuxError> {
    // Gemini response: { models: [{ name: "models/gemini-...", displayName, ... }] }
    #[derive(serde::Deserialize)]
    struct Resp {
        #[serde(default)]
        models: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        #[serde(default)]
        display_name: Option<String>,
    }

    let exchange = config.exchange(None).await?;
    let resp = aimux_provider_utils::get_from_api(
        exchange.with_transport(aimux_provider_utils::HttpRequest {
            url: exchange.url("/models"),
            headers: exchange.headers(),
            ..Default::default()
        }),
        aimux_provider_utils::create_json_response_handler(),
        google_failed_response_handler(),
    )
    .await?;
    let parsed: Resp = resp.value;
    Ok(parsed
        .models
        .into_iter()
        .map(|entry| RuntimeModel {
            // Strip "models/" prefix -> bare model id.
            id: entry
                .name
                .strip_prefix("models/")
                .unwrap_or(&entry.name)
                .to_string(),
            owned_by: entry.display_name,
            created: None,
            limits: None,
        })
        .collect())
}
