//! Google Vertex AI provider.
//!
//! API keys select Express mode when the provider is created. Standard mode
//! uses project/location endpoints and application default credentials.

use super::auth_google_auth_library as auth;
use super::auth_google_auth_library::GoogleAuthOptions;
use super::embedding_model::VertexEmbeddingModel;
use super::gemini_transcription::VertexGeminiTranscriptionModel;
use super::image_model::VertexImageModel;
use super::transcription_model::VertexTranscriptionModel;
use super::video_model::VertexVideoModel;
use crate::google::internal::{
    GoogleDecisionModel, GoogleModel, GoogleSpeechModel, Namespace, list_models_once,
};
use crate::shared::{
    Endpoint, EndpointConfig, ResolveEndpoint, SupportedUrlsSource, TransformRequestBody,
};
use aimux_provider::decision_model::DecisionModel;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider::speech_model::SpeechModel;
use aimux_provider::transcription_model::TranscriptionModel;
use aimux_provider::video_model::VideoModel;
use aimux_provider_utils::{
    FetchFunction, HeaderMapOpt, Resolvable, combine_headers, is_valid_hostname_part, load_setting,
    normalize_headers, with_user_agent_suffix,
};
use futures::future::BoxFuture;
use std::sync::{Arc, OnceLock};

/// The Vertex AI Gemini model: the Gemini API's model reading the Vertex
/// namespaces, as `@ai-sdk/google-vertex` reuses `GoogleLanguageModel`.
pub type VertexModel = GoogleModel;

/// The Vertex AI Gemini Decisions model: the native Decisions model reading
/// Vertex namespaces (`googleVertex` / `vertex` / `google`).
pub type VertexDecisionModel = GoogleDecisionModel;

/// The Express-mode base URL.
const EXPRESS_MODE_BASE_URL: &str = "https://aiplatform.googleapis.com/v1/publishers/google";
pub(crate) const API_KEY_ENV_VAR: &str = "GOOGLE_VERTEX_API_KEY";
const ACCESS_TOKEN_ENV_VAR: &str = "GOOGLE_VERTEX_ACCESS_TOKEN";
pub(super) const PROJECT_ENV_VAR: &str = "GOOGLE_VERTEX_PROJECT";
pub(super) const LOCATION_ENV_VAR: &str = "GOOGLE_VERTEX_LOCATION";

/// Tuned models are addressed by their `endpoints/{id}` resource.
const ENDPOINT_MODEL_PREFIX: &str = "endpoints/";

/// Settings of [`create_google_vertex`] (the AI SDK's
/// `GoogleVertexProviderSettings`).
///
/// Every field is optional. The API-key environment setting is captured when
/// the provider is created; header and token producers run on each request.
#[derive(Clone, Default)]
pub struct VertexProviderSettings {
    /// Express-mode API key, sent as `x-goog-api-key`. `None` loads
    /// `GOOGLE_VERTEX_API_KEY` when the provider is created. An empty key means
    /// standard mode; whitespace is retained as in the upstream provider.
    pub api_key: Option<Resolvable<String>>,
    /// The location (region) of standard mode, such as
    /// `us-central1`, `global`, `us` or `eu`. `None` loads
    /// `GOOGLE_VERTEX_LOCATION` when a request is made and fails that request
    /// with `AiMuxError::LoadSetting` if it is unset. Use `base_url` for a
    /// custom endpoint.
    pub location: Option<String>,
    /// The Google Cloud project of standard mode. `None` loads
    /// `GOOGLE_VERTEX_PROJECT` when a request is made and fails that request
    /// with `AiMuxError::LoadSetting` if it is unset.
    pub project: Option<String>,
    /// Base URL for the API calls, replacing the host/project/location URL in
    /// both modes. A trailing slash is removed.
    pub base_url: Option<String>,
    /// Extra headers on every request, as a value or a producer called on
    /// every request. A `None` value removes the header. In standard mode they
    /// are layered over `Authorization`, so they can replace it; in Express
    /// mode `x-goog-api-key` wins.
    pub headers: Option<Resolvable<HeaderMapOpt>>,
    /// Overrides application default credentials with a token producer.
    /// `None` uses `GOOGLE_VERTEX_ACCESS_TOKEN` if set, then Google credentials.
    pub access_token: Option<Resolvable<String>>,
    /// Options for Google application default credentials.
    pub google_auth_options: Option<GoogleAuthOptions>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Custom WebSocket transport for Gemini live transcription.
    #[cfg(feature = "realtime")]
    pub web_socket: Option<Arc<dyn aimux_provider_utils::ws::WsConnector>>,
    /// Rewrites every JSON request body once, after it is serialized and
    /// before it is sent.
    pub transform_request_body: Option<TransformRequestBody>,
    /// Generates IDs for tool calls and sources of the Gemini models that
    /// have no provider ID.
    pub generate_id: Option<Arc<dyn Fn() -> String + Send + Sync>>,
}

impl std::fmt::Debug for VertexProviderSettings {
    /// Never prints keys, tokens or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VertexProviderSettings")
            .field("api_key", &self.api_key)
            .field("location", &self.location)
            .field("project", &self.project)
            .field("base_url", &self.base_url)
            .field("headers", &self.headers.is_some())
            .field("access_token", &self.access_token)
            .field("google_auth_options", &self.google_auth_options)
            .field("fetch", &self.fetch.is_some())
            .field(
                "transform_request_body",
                &self.transform_request_body.is_some(),
            )
            .field("generate_id", &self.generate_id.is_some())
            .finish()
    }
}

/// The host of a location: `global` is the bare host, `us` and `eu` the
/// multi-region `rep` hosts, anything else a regional host.
pub(super) fn location_host(location: &str) -> String {
    match location {
        "global" => "aiplatform.googleapis.com".to_string(),
        "eu" | "us" => format!("aiplatform.{location}.rep.googleapis.com"),
        _ => format!("{location}-aiplatform.googleapis.com"),
    }
}

/// A location that goes into a host name: one DNS label
/// (@ai-sdk/google-vertex@5.0.100 google-vertex-provider-base.ts:230-245).
pub(crate) fn check_location(location: &str) -> Result<(), AiMuxError> {
    if !is_valid_hostname_part(location) {
        return Err(AiMuxError::invalid_argument(
            "Invalid Google Vertex location. Expected a single DNS label (letters, digits, and hyphens). \
             Use `base_url` for custom endpoints.",
        ));
    }
    Ok(())
}

/// Which publisher's models a base URL addresses.
#[derive(Clone, Copy)]
pub(crate) enum Publisher {
    Google,
    Anthropic,
}

/// A project and a location, resolved for one request.
pub(crate) struct ProjectLocation {
    pub(crate) project: String,
    pub(crate) location: String,
}

/// Where the project and location of a request come from (Speech-to-Text and
/// the operations that name them); Express mode fails the request.
#[derive(Clone)]
pub(crate) struct ProjectLocationSource {
    resolver: Arc<Resolver>,
    /// The model kind named in the Express-mode error.
    what: &'static str,
}

impl ProjectLocationSource {
    /// The project and location of one request.
    pub(crate) async fn resolve(&self) -> Result<ProjectLocation, AiMuxError> {
        if self.resolver.express_key().await?.is_some() {
            return Err(AiMuxError::invalid_argument(format!(
                "Google Vertex {} models do not support Express Mode API keys. \
                 Use standard Google Cloud credentials instead.",
                self.what
            )));
        }
        Ok(ProjectLocation {
            location: self.resolver.location()?,
            project: self.resolver.project()?,
        })
    }
}

#[derive(Clone, Copy)]
enum GeminiEndpointScope {
    /// Standard publisher route (`.../publishers/google`).
    Publisher,
    /// Tuned endpoint (`.../locations/{location}`), rejects Express Mode.
    Tuned,
    /// Location-scoped Decisions route (`.../locations/{location}`), rejects Express Mode.
    Decision,
}

impl GeminiEndpointScope {
    fn express_mode_error(self) -> Option<&'static str> {
        match self {
            Self::Publisher => None,
            Self::Tuned => Some(
                "Google Vertex tuned models do not support Express Mode API keys. \
                 Use standard Google Cloud credentials instead.",
            ),
            Self::Decision => Some(
                "Google Vertex decision models do not support Express Mode API keys. \
                 Use standard Google Cloud credentials instead.",
            ),
        }
    }

    fn strip_publisher_suffix(self) -> bool {
        !matches!(self, Self::Publisher)
    }
}

/// The endpoint of a Gemini-publisher or location-scoped model. Tuned and
/// Decision routes fail in Express Mode and omit the `/publishers/google`
/// suffix when no custom `base_url` is set.
#[derive(Clone)]
struct GeminiEndpoint {
    resolver: Arc<Resolver>,
    scope: GeminiEndpointScope,
}

#[async_trait::async_trait]
impl ResolveEndpoint for GeminiEndpoint {
    /// The base URL and provider headers of one request.
    async fn resolve(&self) -> Result<Endpoint, AiMuxError> {
        if let Some(msg) = self.scope.express_mode_error()
            && self.resolver.express_key().await?.is_some()
        {
            return Err(AiMuxError::invalid_argument(msg.to_string()));
        }
        let mut endpoint = self.resolver.endpoint(Publisher::Google).await?;
        if self.scope.strip_publisher_suffix() && self.resolver.base_url.is_none() {
            endpoint.base_url = endpoint
                .base_url
                .strip_suffix("/publishers/google")
                .unwrap_or(&endpoint.base_url)
                .to_string();
        }
        Ok(endpoint)
    }
}

/// The settings that decide, per request, which mode applies, where requests
/// go and what authenticates them.
pub(crate) struct Resolver {
    api_key: Option<Resolvable<String>>,
    express_mode: bool,
    location: Option<String>,
    project: Option<String>,
    base_url: Option<String>,
    headers: Option<Resolvable<HeaderMapOpt>>,
    access_token: Option<Resolvable<String>>,
    pub(super) auth: auth::GoogleAuth,
    pub(super) use_access_token_env: bool,
}

impl Resolver {
    /// The API key for the mode selected when the provider was created.
    pub(super) async fn express_key(&self) -> Result<Option<String>, AiMuxError> {
        if !self.express_mode {
            return Ok(None);
        }
        match &self.api_key {
            Some(key) => Ok(Some(key.resolve().await?)),
            None => Ok(None),
        }
    }

    fn location(&self) -> Result<String, AiMuxError> {
        let location = load_setting(self.location.as_deref(), LOCATION_ENV_VAR, "location")?;
        check_location(&location)?;
        Ok(location)
    }

    fn project(&self) -> Result<String, AiMuxError> {
        load_setting(self.project.as_deref(), PROJECT_ENV_VAR, "project")
    }

    /// The base URL of `publisher`'s models.
    fn base_url(&self, express: bool, publisher: Publisher) -> Result<String, AiMuxError> {
        match publisher {
            Publisher::Google => {
                if let Some(url) = &self.base_url {
                    return Ok(url.clone());
                }
                if express {
                    return Ok(EXPRESS_MODE_BASE_URL.to_string());
                }
                let location = self.location()?;
                let project = self.project()?;
                Ok(format!(
                    "https://{}/v1beta1/projects/{project}/locations/{location}/publishers/google",
                    location_host(&location)
                ))
            }
            Publisher::Anthropic => {
                if let Some(url) = &self.base_url {
                    return Ok(url.clone());
                }
                let location = self.location()?;
                let project = self.project()?;
                let root = format!(
                    "https://{}/v1/projects/{project}/locations/{location}",
                    location_host(&location)
                );
                Ok(format!("{root}/publishers/anthropic/models"))
            }
        }
    }

    /// The provider headers of a request.
    pub(super) async fn headers(
        &self,
        express_key: Option<&str>,
    ) -> Result<HeaderMapOpt, AiMuxError> {
        if let Some(key) = express_key {
            let user = match &self.headers {
                Some(headers) => headers.resolve().await?,
                None => HeaderMapOpt::new(),
            };
            let mut fixed = HeaderMapOpt::new();
            fixed.insert("x-goog-api-key".to_string(), Some(key.to_string()));
            return Ok(combine_headers(&[&user, &fixed]));
        }
        let token = match &self.access_token {
            Some(token) => token.resolve().await?,
            None if self.use_access_token_env => match std::env::var(ACCESS_TOKEN_ENV_VAR) {
                Ok(token) => token,
                Err(_) => self.auth.access_token().await?,
            },
            None => self.auth.access_token().await?,
        };
        let user = match &self.headers {
            Some(headers) => headers.resolve().await?,
            None => HeaderMapOpt::new(),
        };
        let mut auth = HeaderMapOpt::new();
        auth.insert("Authorization".to_string(), Some(format!("Bearer {token}")));
        Ok(combine_headers(&[&auth, &user]))
    }

    /// The endpoint of `publisher`'s models for one request.
    pub(crate) async fn endpoint(&self, publisher: Publisher) -> Result<Endpoint, AiMuxError> {
        let express_key = match publisher {
            Publisher::Google => self.express_key().await?,
            Publisher::Anthropic => None,
        };
        let base_url = self.base_url(express_key.is_some(), publisher)?;
        let headers = self.headers(express_key.as_deref()).await?;
        let headers = match publisher {
            // google-vertex-provider-base.ts:283-289 appends the package part.
            Publisher::Google => {
                let package = crate::shared::aisdk_pins::GOOGLE_VERTEX;
                let mut headers = normalize_headers(headers).into_iter().collect();
                with_user_agent_suffix(
                    &mut headers,
                    &format!("ai-sdk-{}/{}", package.name, package.version),
                );
                headers
                    .into_iter()
                    .map(|(name, value)| (name, Some(value)))
                    .collect()
            }
            // The Anthropic sub-provider passes the caller's headers as they
            // are (google-vertex-anthropic-provider.ts:216-220).
            Publisher::Anthropic => headers,
        };
        Ok(Endpoint { base_url, headers })
    }
}

/// Create a Google Vertex AI provider.
///
/// # Errors
///
/// Credentials, project and location errors are reported by model requests.
pub fn create_google_vertex(
    settings: VertexProviderSettings,
) -> Result<VertexProvider, AiMuxError> {
    let base_url = settings
        .base_url
        .map(|url| url.trim_end_matches('/').to_string());
    let api_key = settings
        .api_key
        .or_else(|| std::env::var(API_KEY_ENV_VAR).ok().map(Resolvable::Value));
    let express_mode = match &api_key {
        Some(Resolvable::Value(key)) => !key.is_empty(),
        Some(_) => true,
        None => false,
    };
    let mut google_auth_options = settings.google_auth_options.unwrap_or_default();
    if google_auth_options.project_id.is_none() {
        google_auth_options.project_id = settings.project.clone();
    }
    Ok(VertexProvider {
        resolver: Arc::new(Resolver {
            api_key,
            express_mode,
            location: settings.location,
            project: settings.project,
            base_url,
            headers: settings.headers,
            access_token: settings.access_token,
            use_access_token_env: true,
            auth: auth::GoogleAuth::new(google_auth_options, settings.fetch.clone()),
        }),
        fetch: Some(crate::shared::package_fetch(
            settings.fetch,
            crate::shared::aisdk_pins::GOOGLE_VERTEX,
        )),
        #[cfg(feature = "realtime")]
        web_socket: settings.web_socket,
        transform_request_body: settings.transform_request_body,
        generate_id: settings.generate_id,
    })
}

/// The default provider: `create_google_vertex` with default settings, created
/// on first use. It captures the API-key environment setting; a missing
/// token, project or location surfaces from the first
/// request instead.
pub fn google_vertex() -> &'static VertexProvider {
    static DEFAULT: OnceLock<VertexProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_google_vertex(VertexProviderSettings::default())
            .expect("default Vertex settings are always valid")
    })
}

/// A Google Vertex AI provider (the AI SDK's `GoogleVertexProvider`). Cheap to
/// clone the models out of; it holds no HTTP client.
pub struct VertexProvider {
    pub(super) resolver: Arc<Resolver>,
    pub(super) fetch: Option<FetchFunction>,
    #[cfg(feature = "realtime")]
    web_socket: Option<Arc<dyn aimux_provider_utils::ws::WsConnector>>,
    pub(super) transform_request_body: Option<TransformRequestBody>,
    generate_id: Option<Arc<dyn Fn() -> String + Send + Sync>>,
}

/// The URL patterns the Vertex models fetch themselves
/// (`supportedUrls` in `createGoogleVertex`).
fn supported_urls() -> SupportedUrls {
    let pattern = |source: &str| regex::Regex::new(source).expect("static pattern");
    SupportedUrls(
        [(
            "*".to_string(),
            vec![pattern(r"^https?://.*$"), pattern(r"^gs://.*$")],
        )]
        .into_iter()
        .collect(),
    )
}

impl VertexProvider {
    /// The configuration of a Gemini-publisher model reporting `provider`.
    /// With `tuned`, the request fails in Express mode (tuned models are
    /// served from a deployed endpoint, which an API key cannot reach).
    fn model_config(&self, provider: &str, tuned: bool) -> EndpointConfig {
        let scope = if tuned {
            GeminiEndpointScope::Tuned
        } else {
            GeminiEndpointScope::Publisher
        };
        self.model_config_with_scope(provider, scope)
    }

    fn model_config_with_scope(
        &self,
        provider: &str,
        scope: GeminiEndpointScope,
    ) -> EndpointConfig {
        EndpointConfig::new(
            provider.to_string(),
            GeminiEndpoint {
                resolver: self.resolver.clone(),
                scope,
            },
            self.fetch.clone(),
        )
        .with_supported_urls(SupportedUrlsSource::Fixed(supported_urls()))
        .with_transform_request_body(self.transform_request_body.clone())
    }

    /// The project and location of a request, for the Speech-to-Text models.
    pub(super) fn project_location(&self, what: &'static str) -> ProjectLocationSource {
        ProjectLocationSource {
            resolver: self.resolver.clone(),
            what,
        }
    }

    /// A Gemini model (e.g. `"gemini-2.0-flash"`, or a tuned
    /// `"endpoints/{id}"`); `provider()` is `"google.vertex.chat"`.
    ///
    /// A tuned model fails its requests with `AiMuxError::invalid_argument` in
    /// Express mode.
    #[must_use]
    pub fn chat(&self, model_id: &str) -> VertexModel {
        GoogleModel::from_config(
            model_id.to_string(),
            self.model_config(
                "google.vertex.chat",
                model_id.starts_with(ENDPOINT_MODEL_PREFIX),
            ),
            Namespace::Vertex,
        )
        .with_generate_id(self.generate_id.clone())
    }

    /// An embedding model (e.g. `"textembedding-gecko@001"`); `provider()` is
    /// `"google.vertex.embedding"`.
    #[must_use]
    pub fn embedding(&self, model_id: &str) -> VertexEmbeddingModel {
        VertexEmbeddingModel::from_config(
            model_id.to_string(),
            self.model_config("google.vertex.embedding", false),
        )
    }

    /// An image generation model (e.g. `"imagen-4.0-generate-001"` or
    /// `"gemini-2.5-flash-image"`); `provider()` is `"google.vertex.image"`.
    #[must_use]
    pub fn image(&self, model_id: &str) -> VertexImageModel {
        VertexImageModel::from_config(
            model_id.to_string(),
            self.model_config("google.vertex.image", false),
        )
    }

    /// A video generation model (e.g. `"veo-3.0-generate-001"`);
    /// `provider()` is `"google.vertex.video"`.
    #[must_use]
    pub fn video(&self, model_id: &str) -> VertexVideoModel {
        VertexVideoModel::from_config(
            model_id.to_string(),
            self.model_config("google.vertex.video", false),
        )
    }

    /// A Gemini speech (TTS) model, served by the Google speech model with
    /// the Vertex options namespaces; `provider()` is `"google.vertex.speech"`.
    /// Chirp (Cloud Text-to-Speech) ids are not ported and fail with
    /// `AiMuxError::UnsupportedFunctionality`.
    ///
    /// # Errors
    ///
    /// `UnsupportedFunctionality` for a `chirp*` id.
    pub fn speech(&self, model_id: &str) -> Result<GoogleSpeechModel, AiMuxError> {
        if model_id.starts_with("chirp") {
            return Err(AiMuxError::UnsupportedFunctionality(
                "Google Vertex Chirp speech models are not supported".into(),
            ));
        }
        Ok(GoogleSpeechModel::from_config(
            model_id.to_string(),
            self.model_config("google.vertex.speech", false),
            Namespace::Vertex,
        ))
    }

    /// A Gemini or Speech-to-Text transcription model; `provider()`
    /// is `"google.vertex.transcription"`. Its requests need a project and a
    /// location and fail in Express mode.
    #[must_use]
    pub fn transcription(&self, model_id: &str) -> Arc<dyn TranscriptionModel> {
        if model_id.starts_with("gemini") {
            return Arc::new(VertexGeminiTranscriptionModel::from_config(
                model_id.to_string(),
                self.model_config("google.vertex.transcription", false),
                self.project_location("transcription"),
                #[cfg(feature = "realtime")]
                self.web_socket.clone(),
            ));
        }
        Arc::new(VertexTranscriptionModel::from_config(
            model_id.to_string(),
            self.model_config("google.vertex.transcription", false),
            self.project_location("transcription"),
        ))
    }

    /// A native Gemini Decisions model targeting the location-scoped Decisions
    /// endpoint (`.../locations/{location}/decisions`); `provider()` is
    /// `"google.vertex.decision"`. Requests reject Express Mode API keys.
    #[must_use]
    pub fn decision(&self, model_id: &str) -> VertexDecisionModel {
        GoogleDecisionModel::from_config(
            model_id.to_string(),
            self.model_config_with_scope("google.vertex.decision", GeminiEndpointScope::Decision),
            Namespace::Vertex,
        )
    }

    /// The provider as a function: the default language model for an id. The
    /// AI SDK's callable provider; the same model as [`chat`](Self::chat).
    #[must_use]
    pub fn call(&self, model_id: &str) -> Arc<dyn LanguageModel> {
        Arc::new(self.chat(model_id))
    }
}

impl Provider for VertexProvider {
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

    fn speech_model(&self, model_id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        Some(
            self.speech(model_id)
                .map(|model| Arc::new(model) as Arc<dyn SpeechModel>),
        )
    }

    fn transcription_model(
        &self,
        model_id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        Some(Ok(self.transcription(model_id)))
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

    fn video_model(&self, model_id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.video(model_id))))
    }

    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.decision(model_id))))
    }
}

impl ProviderDiscovery for VertexProvider {
    /// `GET {base_url}/models` (Gemini native): one exchange, no retry.
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        let config = self.model_config("google.vertex.models", false);
        Box::pin(async move { list_models_once(&config).await })
    }
}
