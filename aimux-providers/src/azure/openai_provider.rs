//! The Azure OpenAI provider (azure-openai-provider.ts).

use aimux_provider::SourceError;
use std::sync::{Arc, OnceLock};

use aimux_provider::ErrorCause;
use aimux_provider::decision_model::DecisionModel;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider::shared::Warning;
use aimux_provider::speech_model::SpeechModel;
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionModel, TranscriptionResult, TranscriptionStreamOptions,
    TranscriptionStreamResult,
};
use aimux_provider_utils::{
    DiagnosticScope, ExchangePhase, Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse,
    HeaderMapOpt, HttpRequest, RequestCredentials, Resolvable, observe_leaf, validate_base_url,
};
use futures::future::BoxFuture;

use crate::openai::internal::{
    BaseUrlInfo, OpenAIEmbeddingModel, OpenAIImageModel, OpenAIModel, OpenAIModelConfig,
    OpenAIResponsesModel, OpenAISpeechModel, OpenAITranscriptionModel, OpenAIUrl, ResponsesProfile,
    UrlRules, openai_failed_response_handler, set_query_param, supported_urls,
};
use aimux_provider_utils::{AuthScheme, Credential, ProviderHeaders};

use super::AzureOpenAITools;
use super::options;
use super::transcription_model_options::{Api, AzureOptions, is_default_speech, parse_options};

/// The chat-completions model of the Azure package (`provider.chat(id)`): the
/// OpenAI one, configured for Azure.
pub type AzureChatModel = OpenAIModel;
/// The Responses model of the Azure package: the OpenAI one, configured for
/// Azure.
pub type AzureResponsesModel = OpenAIResponsesModel;

/// Settings of an Azure language model (the AI SDK's
/// `AzureOpenAILanguageModelSettings`).
#[derive(Clone, Debug, Default)]
pub struct AzureOpenAILanguageModelSettings {
    /// The underlying model ID used for reported identity and capability
    /// detection. Defaults to the deployment ID. Requests always use the
    /// deployment ID.
    pub model_id: Option<String>,
}

pub(crate) const API_KEY_ENV_VAR: &str = "AZURE_API_KEY";
/// The `api-version` of the AI SDK's v1 URL form.
const DEFAULT_API_VERSION: &str = "v1";
/// The `api-version` the deployments listing needs: the v1 API has no such
/// call, so discovery keeps the dated version unless the caller sets one.
const DEPLOYMENTS_API_VERSION: &str = "2024-10-21";

/// Settings of [`create_azure`] (the AI SDK's `AzureOpenAIProviderSettings`).
///
/// Every field is optional. Nothing here is evaluated when the provider is
/// created except `base_url` and the `api_key` / `token_provider` conflict;
/// the credential, the resource name and `headers` are evaluated on every
/// request.
#[derive(Clone, Default)]
pub struct AzureOpenAIProviderSettings {
    /// Name of the Azure OpenAI resource, the `{resource}` in
    /// `https://{resource}.openai.azure.com/openai`. Either this or `base_url`
    /// can be used; `None` (and no `base_url`) loads `AZURE_RESOURCE_NAME`
    /// when a request is made and fails that request with
    /// `AiMuxError::LoadSetting` if it is unset. It must be a single DNS label.
    pub resource_name: Option<String>,
    /// A different URL prefix for API calls, e.g. a proxy. Wins over
    /// `resource_name`. With an unversioned Azure OpenAI base URL the request
    /// URL is `{base_url}/v1{path}`; one that already ends in `/openai/v1` is
    /// used as is; a non-Azure gateway gets `{base_url}{path}`. A trailing
    /// slash is removed.
    pub base_url: Option<String>,
    /// Azure Speech endpoint prefix. Independent of `base_url` and `api_version`.
    /// Defaults to the resource's Cognitive Services endpoint.
    pub speech_base_url: Option<String>,
    /// The API key, sent as `api-key`. `None` (with no `token_provider`) loads
    /// `AZURE_API_KEY` when a request is made and fails that request with
    /// `AiMuxError::LoadApiKey` if it is unset. An explicit value is used as
    /// given, `""` included. Giving a non-empty key together with
    /// `token_provider` is an error.
    pub api_key: Option<Resolvable<String>>,
    /// Microsoft Entra ID access token, sent as `Authorization: Bearer` (and
    /// no `api-key`). Use an [`Resolvable::AsyncFn`] to get a fresh token on
    /// every request. A caller-set `Authorization` header wins over it.
    pub token_provider: Option<Resolvable<String>>,
    /// Extra headers on every request. A `None` value removes the header.
    /// Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// The `api-version` query parameter. Default `"v1"`.
    pub api_version: Option<String>,
    /// Use the legacy deployment URL form
    /// `{base}/deployments/{deployment}{path}?api-version=` instead of
    /// `{base}/v1{path}`.
    pub use_deployment_based_urls: bool,
}

impl std::fmt::Debug for AzureOpenAIProviderSettings {
    /// Never prints credentials or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureOpenAIProviderSettings")
            .field("resource_name", &self.resource_name)
            .field("base_url", &self.base_url)
            .field("speech_base_url", &self.speech_base_url)
            .field("api_key", &self.api_key)
            .field("token_provider", &self.token_provider)
            .field(
                "headers",
                &self.headers.as_ref().map(std::collections::HashMap::len),
            )
            .field("fetch", &self.fetch.is_some())
            .field("api_version", &self.api_version)
            .field("use_deployment_based_urls", &self.use_deployment_based_urls)
            .finish()
    }
}

fn base_url_info(base_url: Option<&str>) -> Result<BaseUrlInfo, AiMuxError> {
    let Some(base_url) = base_url else {
        return Ok(BaseUrlInfo {
            is_azure_openai: true,
            is_foundry_project: false,
            is_versioned: false,
        });
    };
    let url = url::Url::parse(base_url).map_err(|e| AiMuxError::InvalidArgument {
        message: format!("invalid Azure base URL: {e}"),
        cause: Some(ErrorCause::source(&e)),
    })?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let is_azure_openai = host.ends_with(".openai.azure.com")
        || host.ends_with(".services.ai.azure.com")
        || host.ends_with(".cognitiveservices.azure.com");
    let path = url.path().trim_end_matches('/').to_string();
    Ok(BaseUrlInfo {
        is_azure_openai,
        is_foundry_project: host.ends_with(".services.ai.azure.com")
            && path.starts_with("/api/projects/"),
        is_versioned: is_azure_openai && path.to_ascii_lowercase().ends_with("/openai/v1"),
    })
}

/// Create an Azure OpenAI provider.
///
/// # Errors
///
/// Returns `AiMuxError::invalid_argument` when a non-empty `api_key` and
/// `token_provider` are given or `base_url` / `speech_base_url` is not an `http(s)` URL with a
/// host. Those are the only ways this fails: credentials and the resource
/// name are resolved per request, not here.
pub fn create_azure(
    settings: AzureOpenAIProviderSettings,
) -> Result<AzureOpenAIProvider, AiMuxError> {
    let has_api_key = match &settings.api_key {
        None => false,
        Some(Resolvable::Value(value)) => !value.is_empty(),
        Some(_) => true,
    };
    if has_api_key && settings.token_provider.is_some() {
        return Err(AiMuxError::invalid_argument(
            "Both apiKey and tokenProvider were provided. Please use only one authentication \
             method."
                .to_string(),
        ));
    }
    let base_url = settings
        .base_url
        .as_deref()
        .map(validate_base_url)
        .transpose()?;
    let speech_base_url = settings
        .speech_base_url
        .as_deref()
        .map(validate_base_url)
        .transpose()?;
    let info = base_url_info(base_url.as_deref())?;
    let fetch = settings
        .token_provider
        .clone()
        .map(|token| {
            Arc::new(BearerTokenFetch {
                token,
                fetch: settings.fetch.clone(),
            }) as FetchFunction
        })
        .or(settings.fetch);
    let speech_headers = match &settings.token_provider {
        Some(_) => ProviderHeaders::bearer(Credential::None, Vec::new(), settings.headers.clone()),
        None => ProviderHeaders::new(
            Credential::explicit_or_env(settings.api_key.clone(), API_KEY_ENV_VAR, "Azure Speech"),
            AuthScheme::Header("Ocp-Apim-Subscription-Key"),
            Vec::new(),
            settings.headers.clone(),
        ),
    };
    let headers = match settings.token_provider {
        Some(_) => ProviderHeaders::bearer(Credential::None, Vec::new(), settings.headers),
        None => ProviderHeaders::new(
            Credential::explicit_or_env(settings.api_key, API_KEY_ENV_VAR, "Azure OpenAI"),
            AuthScheme::Header("api-key"),
            Vec::new(),
            settings.headers,
        ),
    };
    Ok(AzureOpenAIProvider {
        resource_name: settings.resource_name,
        base_url,
        speech_base_url,
        speech_headers: speech_headers.with_user_agent(
            crate::shared::aisdk_pins::AZURE.name,
            crate::shared::aisdk_pins::AZURE.version,
        ),
        info,
        api_version: settings.api_version,
        use_deployment_based_urls: settings.use_deployment_based_urls,
        fetch: Some(crate::shared::package_fetch(
            fetch,
            crate::shared::aisdk_pins::AZURE,
        )),
        headers: headers.with_user_agent(
            crate::shared::aisdk_pins::AZURE.name,
            crate::shared::aisdk_pins::AZURE.version,
        ),
        tools: AzureOpenAITools,
    })
}

/// Resolve authentication after per-call headers have been merged, like the
/// token-provider fetch of azure-openai-provider.ts:248-262. A request marked
/// [`RequestCredentials::Omit`] (a redirect hop that left the request's
/// origin) gets no token: upstream adds it once, before fetch follows the
/// redirect and drops `authorization` on a cross-origin hop.
struct BearerTokenFetch {
    token: Resolvable<String>,
    fetch: Option<FetchFunction>,
}

#[async_trait::async_trait]
impl Fetch for BearerTokenFetch {
    async fn fetch(&self, mut request: FetchRequest) -> Result<FetchResponse, FetchError> {
        if request.credentials == RequestCredentials::Include
            && !request.headers.contains_key("authorization")
        {
            let token_future = self.token.resolve();
            let token = match DiagnosticScope::current() {
                Some(scope) => {
                    DiagnosticScope::scope(
                        Some(scope.with_phase(ExchangePhase::Auxiliary)),
                        token_future,
                    )
                    .await
                }
                None => token_future.await,
            }
            .map_err(|error| FetchError::Other(SourceError::new(&error)))?;
            request.headers.insert(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {token}").parse().map_err(
                    |error: reqwest::header::InvalidHeaderValue| {
                        FetchError::Other(SourceError::new(&error))
                    },
                )?,
            );
        }
        observe_leaf(self.fetch.clone()).fetch(request).await
    }

    fn is_observed(&self) -> bool {
        true
    }
}

/// The default provider: `create_azure` with default settings, created on
/// first use. Creating it reads nothing from the environment and cannot fail;
/// a missing key or resource name surfaces from the first request instead.
pub fn azure() -> &'static AzureOpenAIProvider {
    static DEFAULT: OnceLock<AzureOpenAIProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_azure(AzureOpenAIProviderSettings::default())
            .expect("default Azure settings are always valid")
    })
}

/// An Azure OpenAI provider (the AI SDK's `AzureOpenAIProvider`). Models are
/// addressed by deployment name. Cheap to clone the models out of; it holds no
/// HTTP client.
pub struct AzureOpenAIProvider {
    resource_name: Option<String>,
    base_url: Option<String>,
    speech_base_url: Option<String>,
    speech_headers: ProviderHeaders,
    info: BaseUrlInfo,
    api_version: Option<String>,
    use_deployment_based_urls: bool,
    headers: ProviderHeaders,
    fetch: Option<FetchFunction>,
    /// The provider tools (`azure.tools` in the AI SDK).
    pub tools: AzureOpenAITools,
}

impl AzureOpenAIProvider {
    fn url_rules(&self) -> UrlRules {
        UrlRules {
            resource_name: self.resource_name.clone(),
            base_url: self.base_url.clone(),
            info: self.info,
            api_version: self
                .api_version
                .clone()
                .unwrap_or_else(|| DEFAULT_API_VERSION.to_string()),
            use_deployment_based_urls: self.use_deployment_based_urls,
        }
    }

    /// The model configuration of a deployment, reporting `provider` as its
    /// identity. Requests use the deployment ID; the model's own ID (which may
    /// differ, see [`AzureOpenAILanguageModelSettings`]) drives capabilities.
    fn model_config(&self, provider: &str, deployment: &str) -> OpenAIModelConfig {
        OpenAIModelConfig {
            provider: provider.to_string(),
            request_model_id: Some(deployment.to_string()),
            url: OpenAIUrl::AzureDeployment {
                rules: self.url_rules(),
                deployment: deployment.to_string(),
            },
            headers: self.headers.clone(),
            token_provider: None,
            fetch: self.fetch.clone(),
            supported_urls: supported_urls(provider),
            transform_request_body: None,
            responses: ResponsesProfile::default(),
            chat_options: options::CHAT_OPTIONS,
        }
    }

    /// A chat-completions model for a deployment; `provider()` is
    /// `"azure.chat"`.
    #[must_use]
    pub fn chat(&self, deployment: &str) -> AzureChatModel {
        self.chat_with_settings(deployment, &AzureOpenAILanguageModelSettings::default())
    }

    /// [`chat`](Self::chat) with settings: `model_id` separates the underlying
    /// model (capability detection) from the deployment ID sent on the wire.
    #[must_use]
    pub fn chat_with_settings(
        &self,
        deployment: &str,
        settings: &AzureOpenAILanguageModelSettings,
    ) -> AzureChatModel {
        OpenAIModel::from_config(
            settings
                .model_id
                .clone()
                .unwrap_or_else(|| deployment.to_string()),
            self.model_config("azure.chat", deployment),
        )
    }

    /// A Responses API model for a deployment; `provider()` is
    /// `"azure.responses"`. Reads providerOptions from `azure` merged over
    /// `openai`, writes metadata under `azure`, and treats `assistant-` file
    /// data as uploaded file ids.
    #[must_use]
    pub fn responses(&self, deployment: &str) -> AzureResponsesModel {
        self.responses_with_settings(deployment, &AzureOpenAILanguageModelSettings::default())
    }

    /// [`responses`](Self::responses) with settings: `model_id` separates the
    /// underlying model (capability detection) from the deployment ID sent on
    /// the wire.
    #[must_use]
    pub fn responses_with_settings(
        &self,
        deployment: &str,
        settings: &AzureOpenAILanguageModelSettings,
    ) -> AzureResponsesModel {
        let mut config = self.model_config("azure.responses", deployment);
        config.responses = ResponsesProfile {
            namespace: options::RESPONSES,
            file_id_prefixes: vec!["assistant-"],
            explicit_message_item_type: self.info.is_foundry_project,
        };
        OpenAIResponsesModel::from_config(
            settings
                .model_id
                .clone()
                .unwrap_or_else(|| deployment.to_string()),
            config,
        )
    }

    /// An embedding model for a deployment; `provider()` is
    /// `"azure.embeddings"`.
    #[must_use]
    pub fn embedding(&self, deployment: &str) -> OpenAIEmbeddingModel {
        OpenAIEmbeddingModel::from_config(
            deployment.to_string(),
            self.model_config("azure.embeddings", deployment),
        )
    }

    /// An image model for a deployment (e.g. DALL-E); `provider()` is
    /// `"azure.image"`.
    #[must_use]
    pub fn image(&self, deployment: &str) -> OpenAIImageModel {
        // Deployment names do not identify the model family
        // (`azure-openai-provider.ts:372-376`).
        OpenAIImageModel::from_config(
            deployment.to_string(),
            self.model_config("azure.image", deployment),
        )
        .with_unknown_input_capabilities()
    }

    /// A transcription model; `provider()` is `"azure.transcription"`.
    /// The Azure Speech API is selected per call by `providerOptions.azure.api`
    /// and defaults to Speech for the MAI transcription model, OpenAI otherwise.
    #[must_use]
    pub fn transcription(&self, deployment: &str) -> AzureTranscriptionModel {
        let mut speech = self.model_config("azure.transcription", deployment);
        speech.url = OpenAIUrl::AzureSpeech {
            rules: self.url_rules(),
            speech_base_url: self.speech_base_url.clone(),
        };
        speech.headers = self.speech_headers.clone();
        AzureTranscriptionModel::new(
            deployment.to_string(),
            OpenAITranscriptionModel::from_config(
                deployment.to_string(),
                self.model_config("azure.transcription", deployment),
            ),
            speech,
        )
    }

    /// A speech model for a deployment; `provider()` is `"azure.speech"`.
    #[must_use]
    pub fn speech(&self, deployment: &str) -> OpenAISpeechModel {
        OpenAISpeechModel::from_config(
            deployment.to_string(),
            self.model_config("azure.speech", deployment),
        )
    }

    /// The provider as a function: the default language model for a
    /// deployment. The AI SDK's callable provider returns the Responses model,
    /// the same one as [`responses`](Self::responses) and
    /// [`language_model`](Provider::language_model).
    #[must_use]
    pub fn call(&self, deployment: &str) -> Arc<dyn LanguageModel> {
        Arc::new(self.responses(deployment))
    }

    /// [`call`](Self::call) with settings; see
    /// [`AzureOpenAILanguageModelSettings`].
    #[must_use]
    pub fn call_with_settings(
        &self,
        deployment: &str,
        settings: &AzureOpenAILanguageModelSettings,
    ) -> Arc<dyn LanguageModel> {
        Arc::new(self.responses_with_settings(deployment, settings))
    }
}

impl Provider for AzureOpenAIProvider {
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

    fn transcription_model(
        &self,
        model_id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.transcription(model_id))))
    }

    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        model_id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        match api {
            aimux_provider::LanguageApi::Chat => Some(Ok(Arc::new(self.chat(model_id)))),
            aimux_provider::LanguageApi::Responses => Some(Ok(Arc::new(self.responses(model_id)))),
            _ => None,
        }
    }

    fn speech_model(&self, model_id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        Some(Ok(Arc::new(self.speech(model_id))))
    }

    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        Some(
            crate::decision::openai_decisions::OpenAIDecisionsModel::new(
                options::NAMESPACE,
                options::NAMESPACE,
                model_id,
                Arc::new(self.model_config(options::NAMESPACE, model_id)),
            )
            .map(|model| Arc::new(model) as Arc<dyn DecisionModel>),
        )
    }
}

impl ProviderDiscovery for AzureOpenAIProvider {
    /// `GET {prefix}/deployments?api-version=...`: one exchange, no retry.
    /// Azure lists *deployments*, not models; each deployment's `id` is the
    /// model id to pass to [`Provider::language_model`].
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        let mut rules = self.url_rules();
        if self.api_version.is_none() {
            rules.api_version = DEPLOYMENTS_API_VERSION.to_string();
        }
        let config = self.model_config("azure.responses", "");
        let fetch = self.fetch.clone();
        Box::pin(async move {
            // Azure response: { data: [{ id, model, modelName, ... }] }
            #[derive(serde::Deserialize)]
            struct Resp {
                #[serde(default)]
                data: Vec<Entry>,
            }
            #[derive(serde::Deserialize)]
            struct Entry {
                id: String,
                #[serde(default)]
                model: Option<String>,
                #[serde(default, rename = "modelName")]
                model_name: Option<String>,
            }

            let provider_headers = config.request_headers(None).await?;
            let mut url =
                url::Url::parse(&format!("{}/deployments", rules.prefix()?)).map_err(|e| {
                    AiMuxError::InvalidArgument {
                        message: format!("invalid Azure URL: {e}"),
                        cause: Some(ErrorCause::source(&e)),
                    }
                })?;
            set_query_param(&mut url, "api-version", &rules.api_version);
            let url = url.to_string();
            let resp = aimux_provider_utils::get_from_api(
                HttpRequest {
                    credentialed_origin: Some(url.clone()),
                    fetch,
                    url,
                    headers: provider_headers,
                    ..Default::default()
                },
                aimux_provider_utils::create_json_response_handler(),
                openai_failed_response_handler(),
            )
            .await?;
            let parsed: Resp = resp.value;
            Ok(parsed
                .data
                .into_iter()
                .map(|entry| RuntimeModel {
                    id: entry.id,
                    owned_by: entry.model_name.or(entry.model),
                    created: None,
                    limits: None,
                })
                .collect())
        })
    }
}

/// Azure's transcription model, resolving the API from provider options on every call.
pub struct AzureTranscriptionModel {
    model_id: String,
    openai: OpenAITranscriptionModel,
    speech: OpenAIModelConfig,
}

impl AzureTranscriptionModel {
    pub(crate) fn new(
        model_id: String,
        openai: OpenAITranscriptionModel,
        speech: OpenAIModelConfig,
    ) -> Self {
        Self {
            model_id,
            openai,
            speech,
        }
    }

    fn uses_speech(&self, options: &AzureOptions) -> bool {
        matches!(
            options.api.unwrap_or(if is_default_speech(&self.model_id) {
                Api::Speech
            } else {
                Api::Openai
            }),
            Api::Speech
        )
    }
}

#[async_trait::async_trait]
impl TranscriptionModel for AzureTranscriptionModel {
    fn provider(&self) -> &str {
        "azure.transcription"
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn do_generate(
        &self,
        options: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError> {
        let mut azure = parse_options(options.provider_options.as_ref())?;
        if !self.uses_speech(&azure) {
            let mut result = self.openai.do_generate(options).await?;
            azure.api = None;
            let speech_options = serde_json::to_value(azure).expect("serializable options");
            for key in [
                "timestamps",
                "transcribeStyle",
                "locales",
                "diarization",
                "phraseList",
            ] {
                if speech_options.get(key).is_some() {
                    result.warnings.push(Warning::Unsupported {
                        feature: format!("providerOptions.azure.{key}"),
                        details: Some("This option requires the Azure Speech API.".into()),
                    });
                }
            }
            return Ok(result);
        }
        super::speech_transcription_model::do_generate(&self.model_id, &self.speech, options, azure)
            .await
    }

    fn do_stream(
        &self,
        options: TranscriptionStreamOptions,
    ) -> Option<futures::future::BoxFuture<'_, Result<TranscriptionStreamResult, AiMuxError>>> {
        Some(Box::pin(async move {
            if self.uses_speech(&parse_options(options.provider_options.as_ref())?) {
                return Err(AiMuxError::UnsupportedFunctionality(
                    "streaming transcription with the Azure Speech API".into(),
                ));
            }
            match self.openai.do_stream(options) {
                Some(stream) => stream.await,
                None => Err(AiMuxError::UnsupportedFunctionality(
                    "streaming transcription".into(),
                )),
            }
        }))
    }
}
