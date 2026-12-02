//! The Hugging Face provider factory and default instance (`huggingface-provider.ts`).

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;

use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider_utils::{FetchFunction, HeaderMapOpt, Resolvable, validate_base_url};

use super::responses::HuggingFaceResponsesModel;
use crate::openai::internal::{OpenAIModelConfig, list_models_once};
use crate::shared::EndpointConfig;
use crate::shared::TransformRequestBody;
use aimux_provider_utils::{Credential, ProviderHeaders};

pub(crate) const DEFAULT_BASE_URL: &str = "https://router.huggingface.co/v1";
pub(crate) const API_KEY_ENV_VAR: &str = "HUGGINGFACE_API_KEY";
const DEFAULT_NAME: &str = "huggingface";

/// Settings of [`create_huggingface`] (the AI SDK's
/// `HuggingFaceProviderSettings`).
///
/// Every field is optional. Nothing here is evaluated when the provider is
/// created except `base_url` and `name`; `api_key` and `headers` are
/// evaluated on every request.
#[derive(Clone, Default)]
pub struct HuggingFaceProviderSettings {
    /// Base URL for the API calls. Default `https://router.huggingface.co/v1`;
    /// a trailing slash is removed.
    pub base_url: Option<String>,
    /// The API key. `None` loads `HUGGINGFACE_API_KEY` when a request is made
    /// and fails that request with `AiMuxError::LoadApiKey` if it is unset. An
    /// explicit value is used as given, `""` included: it never falls back to
    /// the environment. A [`Resolvable::Future`] is awaited once, an
    /// [`Resolvable::AsyncFn`] on every request.
    pub api_key: Option<Resolvable<String>>,
    /// Extra headers on every request. A `None` value removes the header,
    /// including `Authorization`. Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// The provider name, the prefix of the `provider()` strings
    /// (`"{name}.responses"`). Default `"huggingface"`. The providerOptions
    /// key stays `huggingface`.
    pub name: Option<String>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Rewrites every JSON request body once, after it is serialized and
    /// before it is sent.
    pub transform_request_body: Option<TransformRequestBody>,
}

impl std::fmt::Debug for HuggingFaceProviderSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HuggingFaceProviderSettings")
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
            )
            .finish()
    }
}

/// Create a Hugging Face provider.
///
/// # Errors
///
/// Returns `AiMuxError::invalid_argument` when `base_url` is not an `http(s)`
/// URL with a host. That is the only way this fails: the key is loaded per
/// request, not here.
pub fn create_huggingface(
    settings: HuggingFaceProviderSettings,
) -> Result<HuggingFaceProvider, AiMuxError> {
    let base_url = match settings.base_url.as_deref() {
        Some(url) => validate_base_url(url)?,
        None => DEFAULT_BASE_URL.to_string(),
    };
    Ok(HuggingFaceProvider {
        name: settings.name.unwrap_or_else(|| DEFAULT_NAME.to_string()),
        base_url,
        headers: ProviderHeaders::bearer(
            Credential::explicit_or_env(settings.api_key, API_KEY_ENV_VAR, "Hugging Face"),
            Vec::new(),
            settings.headers,
        ),
        fetch: Some(crate::shared::package_fetch(
            settings.fetch,
            crate::shared::aisdk_pins::HUGGINGFACE,
        )),
        transform_request_body: settings.transform_request_body,
    })
}

/// The default provider: `create_huggingface` with default settings, created
/// on first use. Creating it reads nothing from the environment and cannot
/// fail; a missing key surfaces from the first request instead.
pub fn huggingface() -> &'static HuggingFaceProvider {
    static DEFAULT: OnceLock<HuggingFaceProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_huggingface(HuggingFaceProviderSettings::default())
            .expect("default Hugging Face settings are always valid")
    })
}

/// A Hugging Face provider (the AI SDK's `HuggingFaceProvider`). Cheap to
/// clone the models out of; it holds no HTTP client.
pub struct HuggingFaceProvider {
    name: String,
    base_url: String,
    headers: ProviderHeaders,
    fetch: Option<FetchFunction>,
    transform_request_body: Option<TransformRequestBody>,
}

impl HuggingFaceProvider {
    fn endpoint_config(&self, method: &str) -> EndpointConfig {
        EndpointConfig::fixed(
            format!("{}.{method}", self.name),
            self.base_url.clone(),
            self.headers.clone(),
            self.fetch.clone(),
            self.transform_request_body.clone(),
        )
    }

    fn openai_config(&self, method: &str) -> OpenAIModelConfig {
        OpenAIModelConfig::fixed(
            format!("{}.{method}", self.name),
            self.base_url.clone(),
            self.headers.clone(),
            self.fetch.clone(),
            self.transform_request_body.clone(),
        )
    }

    /// A Responses model (e.g. `"deepseek-ai/DeepSeek-V3-0324"`);
    /// `provider()` is `"{name}.responses"`.
    ///
    /// The Hugging Face Responses API supports function tools only (no
    /// built-in tools), and uses the `text.format` field for structured output.
    #[must_use]
    pub fn responses(&self, model_id: &str) -> HuggingFaceResponsesModel {
        HuggingFaceResponsesModel::from_config(
            model_id.to_string(),
            self.endpoint_config("responses"),
        )
    }

    /// The provider as a function: the default language model for an id. The
    /// AI SDK's callable provider; the same model as
    /// [`responses`](Self::responses) and
    /// [`language_model`](Provider::language_model).
    #[must_use]
    pub fn call(&self, model_id: &str) -> Arc<dyn LanguageModel> {
        Arc::new(self.responses(model_id))
    }
}

impl Provider for HuggingFaceProvider {
    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        Some(self)
    }

    fn language_model(&self, model_id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(self.call(model_id))
    }

    fn embedding_model(&self, model_id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Err(AiMuxError::no_such_model(model_id, "embeddingModel"))
    }

    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        model_id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        match api {
            aimux_provider::LanguageApi::Responses => Some(Ok(Arc::new(self.responses(model_id)))),
            _ => None,
        }
    }

    fn image_model(&self, model_id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Err(AiMuxError::no_such_model(model_id, "imageModel"))
    }
}

impl ProviderDiscovery for HuggingFaceProvider {
    /// `GET {base_url}/models`: one exchange, no retry.
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        let config = self.openai_config("models");
        Box::pin(async move { list_models_once(&config).await })
    }
}
