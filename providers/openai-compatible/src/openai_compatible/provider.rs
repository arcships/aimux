//! The OpenAI-compatible provider (`openai-compatible-provider.ts`):
//! [`create_openai_compatible`], its settings, and the configuration every
//! model of the provider gets (the AI SDK's `getCommonModelConfig`).
//!
//! Like the native OpenAI config, [`CompatModelConfig`] is the Rust shape of the
//! object `createOpenAICompatible` hands each model class (`{ provider, url,
//! headers, fetch, ... }`). It has no getters for the credential or the settings
//! that produced it. Where the AI SDK passes `url` and `headers` functions, it
//! holds data, or a package's own data behind [`ResolveBaseUrl`] /
//! [`ResolveFetchHeaders`]. The shared model never compares a provider name.

use aimux_provider_utils::catalog::pins::{OPENAI_COMPATIBLE, Package};
use aimux_provider_utils::provider_support::decision::{DecisionEndpoint, RuntimeDecisionModel};
use aimux_provider_utils::provider_support::shared::{
    ModelListLimits, get_model_list, package_fetch,
};
use std::collections::HashMap;
use std::sync::Arc;

use aimux_provider::ErrorCause;
use aimux_provider::SourceError;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider_utils::{
    ExchangeContext, Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse, HeaderMapOpt,
    HttpRequest, Resolvable, combine_headers, normalize_headers, validate_base_url,
};
use futures::future::BoxFuture;

use aimux_provider_utils::{Credential, ProviderHeaders};

use super::chat::{ChatSettings, ConvertUsage, MetadataExtractor, SupportedUrlsFn};
use super::request_rewrite::CompatibleBodyRewrite;
use super::{
    OpenAICompatibleChatModel, OpenAICompatibleCompletionModel, OpenAICompatibleEmbeddingModel,
    OpenAICompatibleImageModel, OpenAICompatibleVideoModel, TransformRequestBody,
};

/// Settings of [`create_openai_compatible`] (the AI SDK's
/// `OpenAICompatibleProviderSettings`).
#[derive(Clone, Default)]
pub struct OpenAICompatibleProviderSettings {
    /// The provider name: the first segment of every model's `provider()`
    /// string and the providerOptions namespace. Preserved as supplied.
    pub name: String,
    /// Base URL for the API calls. Required, `http(s)` with a host; a trailing
    /// slash is removed.
    pub base_url: String,
    /// The API key. `None` or `""` sends no `Authorization` header;
    /// a non-empty value is sent as `Bearer <value>`.
    pub api_key: Option<String>,
    /// Extra headers on every request. A `None` value removes the header,
    /// including the `Authorization` one. Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// Query parameters appended to every request URL (sorted by name).
    pub query_params: Option<HashMap<String, String>>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Ask streaming responses to include usage (`stream_options.include_usage`).
    pub include_usage: Option<bool>,
    /// Whether the chat endpoint accepts `json_schema` response formats; when
    /// not, a schema degrades to `json_object` with a warning.
    pub supports_structured_outputs: Option<bool>,
    /// Whether chat tool results may carry multi-part content: a `content`
    /// tool output is then sent as an array of content parts instead of a
    /// JSON string. Default `false`.
    pub supports_multi_part_tool_content: Option<bool>,
    /// Rewrites each chat JSON request body once, after it is serialized and
    /// before it is sent.
    pub transform_request_body: Option<TransformRequestBody>,
    /// Extracts metadata from chat responses and streaming chunks.
    pub metadata_extractor: Option<Arc<dyn MetadataExtractor>>,
    /// URL patterns supported by chat models, evaluated when requested.
    pub supported_urls: Option<SupportedUrlsFn>,
    /// Custom chat token accounting.
    pub convert_usage: Option<ConvertUsage>,
}

impl std::fmt::Debug for OpenAICompatibleProviderSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAICompatibleProviderSettings")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.is_some())
            .field(
                "headers",
                &self.headers.as_ref().map(std::collections::HashMap::len),
            )
            .field("query_params", &self.query_params)
            .field("fetch", &self.fetch.is_some())
            .field("include_usage", &self.include_usage)
            .field(
                "supports_structured_outputs",
                &self.supports_structured_outputs,
            )
            .field(
                "supports_multi_part_tool_content",
                &self.supports_multi_part_tool_content,
            )
            .field(
                "transform_request_body",
                &self.transform_request_body.is_some(),
            )
            .field("metadata_extractor", &self.metadata_extractor.is_some())
            .field("supported_urls", &self.supported_urls.is_some())
            .field("convert_usage", &self.convert_usage.is_some())
            .finish()
    }
}

/// Create an OpenAI-compatible provider.
///
/// # Errors
///
/// Returns `AiMuxError::invalid_argument` when `base_url` is not an `http(s)`
/// URL with a host. The key is not read
/// here.
pub fn create_openai_compatible(
    settings: OpenAICompatibleProviderSettings,
) -> Result<OpenAICompatibleProvider, AiMuxError> {
    let credential = settings
        .api_key
        .filter(|key| !key.is_empty())
        .map_or(Credential::None, |key| {
            Credential::Explicit(Resolvable::Value(key))
        });
    OpenAICompatibleConfig {
        headers: ProviderHeaders::bearer(credential, Vec::new(), settings.headers),
        query_params: settings.query_params,
        fetch: settings.fetch,
        body_rewrite: CompatibleBodyRewrite {
            user: settings.transform_request_body,
            ..Default::default()
        },
        chat: ChatSettings {
            include_usage: settings.include_usage.unwrap_or(false),
            supports_structured_outputs: settings.supports_structured_outputs.unwrap_or(false),
            supports_multi_part_tool_content: settings
                .supports_multi_part_tool_content
                .unwrap_or(false),
            supported_urls: settings.supported_urls,
            convert_usage: settings.convert_usage,
            metadata_extractor: settings.metadata_extractor,
            ..Default::default()
        },
        ..OpenAICompatibleConfig::new(
            settings.name,
            BaseUrl::Fixed(settings.base_url),
            OPENAI_COMPATIBLE,
        )
    }
    .build()
}

/// Protocol configuration for APIs with a fixed or per-request endpoint.
pub struct OpenAICompatibleConfig {
    pub name: String,
    pub base_url: BaseUrl,
    pub headers: ProviderHeaders,
    /// Resolved for each request after provider and per-call headers.
    pub fetch_headers: Option<Arc<dyn ResolveFetchHeaders>>,
    pub query_params: Option<HashMap<String, String>>,
    pub fetch: Option<FetchFunction>,
    pub body_rewrite: CompatibleBodyRewrite,
    pub chat: ChatSettings,
    /// The package and provider-utils versions in the user agent.
    pub package: Package,
}

impl OpenAICompatibleConfig {
    #[must_use]
    pub fn new(name: impl Into<String>, base_url: BaseUrl, package: Package) -> Self {
        Self {
            name: name.into(),
            base_url,
            package,
            headers: ProviderHeaders::bearer(Credential::None, Vec::new(), None),
            fetch_headers: None,
            query_params: None,
            fetch: None,
            body_rewrite: CompatibleBodyRewrite::default(),
            chat: ChatSettings::default(),
        }
    }

    /// Build a provider without resolving credentials or dynamic URLs.
    ///
    /// # Errors
    ///
    /// Returns `InvalidArgument` for an invalid fixed base URL.
    pub fn build(self) -> Result<OpenAICompatibleProvider, AiMuxError> {
        let base_url = match self.base_url {
            BaseUrl::Fixed(url) => BaseUrl::Fixed(validate_base_url(&url)?),
            dynamic => dynamic,
        };
        let query_params = self.query_params.map(|params| {
            let mut pairs: Vec<_> = params.into_iter().collect();
            pairs.sort();
            Arc::new(pairs)
        });
        Ok(OpenAICompatibleProvider {
            name: self.name,
            base_url,
            query_params,
            headers: self
                .headers
                .with_user_agent(self.package.name, self.package.version),
            fetch_headers: self.fetch_headers,
            fetch: Some(package_fetch(self.fetch, self.package)),
            body_rewrite: self.body_rewrite,
            chat: self.chat,
        })
    }
}

/// An OpenAI-compatible provider (the AI SDK's `OpenAICompatibleProvider`).
/// Cheap to take models out of; it holds no HTTP client.
pub struct OpenAICompatibleProvider {
    name: String,
    base_url: BaseUrl,
    query_params: Option<Arc<Vec<(String, String)>>>,
    headers: ProviderHeaders,
    fetch_headers: Option<Arc<dyn ResolveFetchHeaders>>,
    fetch: Option<FetchFunction>,
    body_rewrite: CompatibleBodyRewrite,
    chat: ChatSettings,
}

impl OpenAICompatibleProvider {
    fn model_config(&self, method: &str) -> CompatModelConfig {
        CompatModelConfig {
            provider: format!("{}.{method}", self.name),
            base_url: self.base_url.clone(),
            query_params: self.query_params.clone(),
            headers: self.headers.clone(),
            fetch_headers: self.fetch_headers.clone(),
            fetch: self.fetch.clone(),
            body_rewrite: if method == "chat" {
                self.body_rewrite.clone()
            } else {
                CompatibleBodyRewrite::default()
            },
            chat: self.chat.clone(),
        }
    }

    /// A chat-completions model; `provider()` is `"{name}.chat"`.
    #[must_use]
    pub fn chat(&self, model_id: &str) -> OpenAICompatibleChatModel {
        let mut config = self.model_config("chat");
        config.chat = config.chat.for_model(model_id);
        OpenAICompatibleChatModel::from_config(model_id.to_string(), config)
    }

    /// A text-completion model; `provider()` is `"{name}.completion"`.
    #[must_use]
    pub fn completion(&self, model_id: &str) -> OpenAICompatibleCompletionModel {
        OpenAICompatibleCompletionModel::from_config(
            model_id.to_string(),
            self.model_config("completion"),
        )
    }

    /// An embedding model; `provider()` is `"{name}.embedding"`.
    #[must_use]
    pub fn embedding(&self, model_id: &str) -> OpenAICompatibleEmbeddingModel {
        OpenAICompatibleEmbeddingModel::from_config(
            model_id.to_string(),
            self.model_config("embedding"),
        )
    }

    /// An image model; `provider()` is `"{name}.image"`.
    #[must_use]
    pub fn image(&self, model_id: &str) -> OpenAICompatibleImageModel {
        OpenAICompatibleImageModel::from_config(model_id.to_string(), self.model_config("image"))
    }

    /// An asynchronous video model; `provider()` is `"{name}.video"`.
    #[must_use]
    pub fn video(&self, model_id: &str) -> OpenAICompatibleVideoModel {
        OpenAICompatibleVideoModel::from_config(model_id.to_string(), self.model_config("video"))
    }

    /// The provider as a function: the default language model for an id, the
    /// chat model. The AI SDK's callable provider.
    #[must_use]
    pub fn call(&self, model_id: &str) -> Arc<dyn LanguageModel> {
        Arc::new(self.chat(model_id))
    }
}

impl Provider for OpenAICompatibleProvider {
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

    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        model_id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        match api {
            aimux_provider::LanguageApi::Chat => Some(Ok(Arc::new(self.chat(model_id)))),
            aimux_provider::LanguageApi::Completion => {
                Some(Ok(Arc::new(self.completion(model_id))))
            }
            _ => None,
        }
    }

    fn video_model(
        &self,
        model_id: &str,
    ) -> Option<Result<Arc<dyn aimux_provider::video_model::VideoModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.video(model_id))))
    }

    /// Native decisions over `/v1/systemone` (default) or `/v1/decisions`
    /// (`protocol: "decisions"`), using runtime-specific profiles for known
    /// servers and the generic OpenAI-compatible profile for all others.
    fn decision_model(
        &self,
        model_id: &str,
    ) -> Option<Result<Arc<dyn aimux_provider::DecisionModel>, AiMuxError>> {
        Some(
            RuntimeDecisionModel::new(
                &self.name,
                model_id,
                Arc::new(self.model_config("decision")),
            )
            .map(|model| Arc::new(model) as Arc<dyn aimux_provider::DecisionModel>),
        )
    }
}

impl ProviderDiscovery for OpenAICompatibleProvider {
    /// `GET {base_url}/models`: one exchange, no retry. Without a key no
    /// `Authorization` header is sent.
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        let config = self.model_config("models");
        Box::pin(async move { list_models_once(&config).await })
    }
}

/// A base URL evaluated when a request is made.
pub trait ResolveBaseUrl: std::fmt::Debug + Send + Sync {
    /// The base URL of one request.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings cannot produce a valid base URL.
    fn resolve(&self) -> Result<String, AiMuxError>;
}

/// Resolves [`OpenAICompatibleConfig::fetch_headers`] for each request.
#[async_trait::async_trait]
pub trait ResolveFetchHeaders: Send + Sync {
    /// The headers of one request.
    async fn resolve(&self) -> Result<HeaderMapOpt, AiMuxError>;
}

/// Where the base URL comes from.
///
/// A plain provider has a [`Fixed`](Self::Fixed) URL. A URL read from the
/// environment or built from settings (a preset's template, a Vertex AI
/// partner's project and location) is [`Dynamic`](Self::Dynamic): it is
/// evaluated per request, so creating the provider never reads the
/// environment and never fails.
#[derive(Clone, Debug)]
pub enum BaseUrl {
    Fixed(String),
    /// A package's own base URL, resolved when a request is made.
    Dynamic(Arc<dyn ResolveBaseUrl>),
}

impl BaseUrl {
    /// Resolve the base URL for one request.
    ///
    /// # Errors
    ///
    /// Propagates any error from the dynamic URL resolver.
    pub fn resolve(&self) -> Result<String, AiMuxError> {
        match self {
            Self::Fixed(url) => Ok(url.clone()),
            Self::Dynamic(resolver) => resolver.resolve(),
        }
    }
}

/// What a model needs to talk to the API.
#[derive(Clone)]
pub(crate) struct CompatModelConfig {
    /// The identity the model reports: `"{name}.{method}"`.
    pub provider: String,
    pub base_url: BaseUrl,
    /// Appended to every request URL, in this order.
    pub query_params: Option<Arc<Vec<(String, String)>>>,
    /// Provider headers (credential, user headers), produced on every request.
    pub headers: ProviderHeaders,
    /// Headers layered over the per-call headers, resolved on every request
    /// after `headers`: what an AI SDK package that builds on
    /// `createOpenAICompatible` adds in its own fetch wrapper (google-vertex's
    /// Node MaaS and xAI providers). Their `user-agent` replaces the whole
    /// header, the helper layer's part included ([`FetchUserAgent`]).
    pub fetch_headers: Option<Arc<dyn ResolveFetchHeaders>>,
    /// Transport; `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Request body transformations for chat calls.
    pub body_rewrite: CompatibleBodyRewrite,
    pub chat: ChatSettings,
}

/// The decision endpoint of a runtime preset: the base URL, credential and
/// transport of its other models.
#[async_trait::async_trait]
impl DecisionEndpoint for CompatModelConfig {
    fn url(&self, path: &str) -> Result<String, AiMuxError> {
        Ok(format!(
            "{}{}",
            self.base_url.resolve()?.trim_end_matches('/'),
            path
        ))
    }

    async fn request(
        &self,
        url: &str,
        options: &aimux_provider::decision_model::DecisionCallOptions,
    ) -> Result<HttpRequest, AiMuxError> {
        let headers = self.request_headers(options.headers.as_ref()).await?;
        let origin = self.base_url.resolve()?;
        Ok(self.with_transport(
            HttpRequest::new(url, headers.list, options),
            origin,
            headers.fetch_user_agent,
        ))
    }
}

impl CompatModelConfig {
    /// The providerOptions namespace of this provider: the first segment of
    /// the provider string.
    pub(crate) fn provider_options_name(&self) -> &str {
        self.provider.split('.').next().unwrap_or_default().trim()
    }

    /// The full URL of an endpoint path (with the query parameters) and the
    /// origin credentialed headers may be sent to.
    pub(crate) fn url(&self, path: &str) -> Result<(String, String), AiMuxError> {
        let base = self.base_url.resolve()?;
        let mut url =
            url::Url::parse(&format!("{base}{path}")).map_err(|e| AiMuxError::InvalidArgument {
                message: format!("invalid request URL for {}: {e}", self.provider),
                cause: Some(ErrorCause::source(&e)),
            })?;
        if let Some(params) = &self.query_params {
            // As the AI SDK does: the configured parameters replace whatever
            // query the base URL carried.
            url.set_query(None);
            if !params.is_empty() {
                url.query_pairs_mut()
                    .extend_pairs(params.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            }
        }
        Ok((url.to_string(), base))
    }

    /// `url` with the configured query parameters it does not already carry
    /// appended after the query it was received with. The received pairs keep
    /// their bytes and their order, and a parameter the URL already carries
    /// keeps the value it was sent with: a URL taken from a provider response
    /// is only ever extended, so a value or an encoding the gateway chose is
    /// never rewritten.
    pub(crate) fn with_configured_query(&self, url: &url::Url) -> String {
        let Some(params) = &self.query_params else {
            return url.to_string();
        };
        let missing: Vec<(&str, &str)> = params
            .iter()
            .filter(|(name, _)| {
                !url.query_pairs()
                    .any(|(received, _)| received == name.as_str())
            })
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        if missing.is_empty() {
            return url.to_string();
        }
        let appended = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(missing)
            .finish();
        let query = match url.query() {
            Some(received) if !received.is_empty() => format!("{received}&{appended}"),
            _ => appended,
        };
        let mut url = url.clone();
        url.set_query(Some(&query));
        url.to_string()
    }

    /// Resolve the provider headers, layer the per-call headers over them,
    /// then the fetch headers (case-insensitive, later wins, `None` removes),
    /// and return the list that goes on the wire with the fetch headers'
    /// `user-agent`.
    pub(crate) async fn request_headers(
        &self,
        call_headers: Option<&HashMap<String, String>>,
    ) -> Result<RequestHeaders, AiMuxError> {
        let provider = self.headers.resolve().await?;
        let call: HeaderMapOpt = call_headers
            .map(|headers| {
                headers
                    .iter()
                    .map(|(name, value)| (name.clone(), Some(value.clone())))
                    .collect()
            })
            .unwrap_or_default();
        let fetch = match &self.fetch_headers {
            Some(headers) => combine_headers(&[&headers.resolve().await?]),
            None => HeaderMapOpt::new(),
        };
        let fetch_user_agent = fetch.get("user-agent").cloned().flatten();
        Ok(RequestHeaders {
            list: normalize_headers(combine_headers(&[&provider, &call, &fetch])),
            fetch_user_agent,
        })
    }

    /// An exchange for `path` that inherits the operation's cancellation and
    /// recording context and carries this config's transport and credential
    /// origin.
    pub(crate) fn http_request(
        &self,
        path: &str,
        headers: RequestHeaders,
        options: &impl ExchangeContext,
    ) -> Result<HttpRequest, AiMuxError> {
        let (url, origin) = self.url(path)?;
        Ok(self.with_transport(
            HttpRequest::new(url, headers.list, options),
            origin,
            headers.fetch_user_agent,
        ))
    }

    /// Attach the transport and the credential origin to a request. A fetch
    /// headers' `user-agent` is sent as the whole header by the transport.
    pub(crate) fn with_transport(
        &self,
        mut request: HttpRequest,
        origin: String,
        fetch_user_agent: Option<String>,
    ) -> HttpRequest {
        request.fetch = match fetch_user_agent {
            Some(user_agent) => Some(Arc::new(FetchUserAgent {
                inner: self.fetch.clone(),
                user_agent,
            })),
            None => self.fetch.clone(),
        };
        request.credentialed_origin = Some(origin);
        request
    }

    /// The failed-response handler of this provider's error structure.
    pub(crate) fn failed_response_handler(
        &self,
    ) -> aimux_provider_utils::ResponseHandler<AiMuxError> {
        let structure = self.chat.error_structure.clone();
        aimux_provider_utils::create_json_error_response_handler(move |data| structure(data))
    }
}

/// The headers of one request ([`CompatModelConfig::request_headers`]).
pub(crate) struct RequestHeaders {
    /// What goes on the wire, before the helper layer adds its
    /// `ai-sdk-provider-utils` part.
    pub list: Vec<(String, String)>,
    /// The `user-agent` of the fetch headers, when they set one.
    pub fetch_user_agent: Option<String>,
}

/// The transport of a request whose fetch headers set `user-agent`: it sends
/// that value as the whole header, over the one the helper layer and the
/// package transport built. google-vertex's Node wrappers spread their
/// headers over `init.headers` after `postToApi` added its part
/// (google-vertex-maas-provider-node.ts:43-49,
/// google-vertex-xai-provider-node.ts:41-47), so nothing of it is left.
struct FetchUserAgent {
    /// The package transport (`None`: the process default).
    inner: Option<FetchFunction>,
    user_agent: String,
}

#[async_trait::async_trait]
impl Fetch for FetchUserAgent {
    async fn fetch(&self, mut request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let value =
            reqwest::header::HeaderValue::try_from(self.user_agent.as_str()).map_err(|error| {
                FetchError::Other(SourceError::with_cause(
                    "invalid header value for user-agent",
                    &error,
                ))
            })?;
        request.headers.insert(reqwest::header::USER_AGENT, value);
        aimux_provider_utils::observe_leaf(self.inner.clone())
            .fetch(request)
            .await
    }

    fn is_observed(&self) -> bool {
        true
    }
}

/// One `GET {base_url}/models` exchange for discovery: no retry, no
/// recording.
pub(crate) async fn list_models_once(
    config: &CompatModelConfig,
) -> Result<Vec<aimux_provider::provider::RuntimeModel>, AiMuxError> {
    let headers = config.request_headers(None).await?;
    let (url, origin) = config.url("/models")?;
    get_model_list(
        config.with_transport(
            aimux_provider_utils::HttpRequest {
                url,
                headers: headers.list,
                ..Default::default()
            },
            origin,
            headers.fetch_user_agent,
        ),
        config.failed_response_handler(),
        ModelListLimits::Read,
    )
    .await
}
