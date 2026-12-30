//! TypeSafe AI (`@ai-sdk/typesafe-ai@3.0.58`) and backwards-compatible Jev provider factories.

use aimux_provider_utils::catalog::endpoints::jev::{
    API_KEY_ENV_VAR, BASE_URL_ENV_VAR, DEFAULT_ENDPOINT, LEGACY_API_KEY_ENV_VAR,
};
use aimux_provider_utils::catalog::pins::TYPESAFE_AI;
use aimux_provider_utils::provider_support::decision::DecisionProbabilitySource;
use aimux_provider_utils::provider_support::shared::package_fetch;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use aimux_provider::decision_model::DecisionModel;
use aimux_provider::{AiMuxError, Provider};
use aimux_provider_utils::{
    FetchFunction, HeaderMapOpt, Resolvable, combine_headers, normalize_headers, validate_base_url,
    with_user_agent_suffix,
};

use super::decision_model::{JevDecisionModel, TypeSafeAiDecisionModel};

pub(super) fn load_typesafe_api_key_from_env() -> Result<String, AiMuxError> {
    if let Ok(value) = std::env::var(API_KEY_ENV_VAR)
        && !value.is_empty()
    {
        return Ok(value);
    }
    if let Ok(value) = std::env::var(LEGACY_API_KEY_ENV_VAR)
        && !value.is_empty()
    {
        return Ok(value);
    }
    Err(AiMuxError::LoadApiKey {
        env_var: API_KEY_ENV_VAR.to_owned(),
        description: "TypeSafe".to_owned(),
    })
}

pub(super) fn env_base_url() -> Option<String> {
    std::env::var(BASE_URL_ENV_VAR)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

#[derive(Clone)]
pub struct JevConfig {
    pub api_key: String,
    /// Full POST URL for the official API, or an explicitly configured proxy.
    pub endpoint: String,
    pub headers: HashMap<String, String>,
    pub probability_source: DecisionProbabilitySource,
    /// Optional HTTP transport (for example `ReplaySession::fetch`).
    pub fetch: Option<FetchFunction>,
    pub(super) api_key_resolver: Option<Resolvable<String>>,
    pub(super) lazy_env: bool,
}

impl std::fmt::Debug for JevConfig {
    /// Never prints the API key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JevConfig")
            .field(
                "api_key",
                &(!self.api_key.is_empty() || self.api_key_resolver.is_some()),
            )
            .field("endpoint", &self.endpoint)
            .field("headers", &self.headers.len())
            .field("probability_source", &self.probability_source)
            .field("fetch", &self.fetch.is_some())
            .finish()
    }
}

impl Default for JevConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            endpoint: DEFAULT_ENDPOINT.into(),
            headers: HashMap::new(),
            probability_source: DecisionProbabilitySource::Native,
            fetch: None,
            api_key_resolver: None,
            lazy_env: true,
        }
    }
}

impl JevConfig {
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            endpoint: DEFAULT_ENDPOINT.into(),
            headers: HashMap::new(),
            probability_source: DecisionProbabilitySource::Native,
            fetch: None,
            api_key_resolver: None,
            lazy_env: false,
        }
    }

    /// Load API key from `TYPESAFE_AI_API_KEY` (falling back to `TYPESAFE_API_KEY`)
    /// and optional base URL from `TYPESAFE_AI_BASE_URL` (POST `{base_url}/systemone`).
    ///
    /// # Errors
    /// Returns `LoadApiKey` if neither key variable is set, or `InvalidArgument`
    /// if `TYPESAFE_AI_BASE_URL` is set to an invalid URL.
    pub fn from_env() -> Result<Self, AiMuxError> {
        let mut config = Self::new(load_typesafe_api_key_from_env()?);
        if let Some(raw_base) = env_base_url() {
            let base = validate_base_url(&raw_base)?;
            config.endpoint = format!("{base}/systemone");
        }
        Ok(config)
    }

    /// Override the complete endpoint (for example a trusted API proxy).
    #[must_use]
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Override the HTTP transport for Jev exchanges.
    #[must_use]
    pub fn with_fetch(mut self, fetch: FetchFunction) -> Self {
        self.fetch = Some(fetch);
        self
    }

    pub(super) async fn resolve_api_key(&self) -> Result<String, AiMuxError> {
        if let Some(resolver) = &self.api_key_resolver {
            return resolver.resolve().await;
        }
        if self.lazy_env {
            return load_typesafe_api_key_from_env();
        }
        Ok(self.api_key.clone())
    }

    pub(super) fn resolve_endpoint(&self) -> Result<String, AiMuxError> {
        if self.lazy_env
            && self.endpoint == DEFAULT_ENDPOINT
            && let Some(raw_base) = env_base_url()
        {
            let base = validate_base_url(&raw_base)?;
            return Ok(format!("{base}/systemone"));
        }
        Ok(self.endpoint.clone())
    }
}

pub struct JevProvider {
    config: JevConfig,
}

impl JevProvider {
    #[must_use]
    pub fn new(config: JevConfig) -> Self {
        Self { config }
    }

    /// Construct the Jev alias with request-time credential resolution.
    /// An omitted key uses the TypeSafe environment variables.
    ///
    /// # Errors
    /// Returns `InvalidArgument` for an invalid HTTP endpoint.
    pub fn from_settings(
        api_key: Option<Resolvable<String>>,
        endpoint: Option<String>,
        headers: Option<HeaderMapOpt>,
        fetch: Option<FetchFunction>,
        probability_source: DecisionProbabilitySource,
    ) -> Result<Self, AiMuxError> {
        let resolved_endpoint = match endpoint.filter(|s| !s.is_empty()) {
            Some(raw) => {
                let parsed = reqwest::Url::parse(&raw).map_err(|e| {
                    AiMuxError::invalid_argument(format!("invalid Jev endpoint: {e}"))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(AiMuxError::invalid_argument(
                        "invalid Jev endpoint: scheme must be http or https",
                    ));
                }
                raw
            }
            None => DEFAULT_ENDPOINT.to_owned(),
        };
        let flat_headers = headers
            .map(|map| {
                map.into_iter()
                    .filter_map(|(k, v)| v.map(|val| (k, val)))
                    .collect()
            })
            .unwrap_or_default();
        let lazy_env = api_key.is_none();
        Ok(JevProvider::new(JevConfig {
            api_key: String::new(),
            endpoint: resolved_endpoint,
            headers: flat_headers,
            probability_source,
            fetch,
            api_key_resolver: api_key,
            lazy_env,
        }))
    }
}

impl Provider for JevProvider {
    aimux_provider_utils::__unsupported_required_model!(
        language_model,
        LanguageModel,
        "languageModel"
    );
    aimux_provider_utils::__unsupported_required_model!(
        embedding_model,
        EmbeddingModel,
        "embeddingModel"
    );
    aimux_provider_utils::__unsupported_required_model!(image_model, ImageModel, "imageModel");

    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        if model_id.trim().is_empty() {
            return Some(Err(AiMuxError::invalid_argument(
                "decision model ID cannot be empty",
            )));
        }
        Some(Ok(Arc::new(JevDecisionModel::from_config(
            self.config.clone(),
            model_id.into(),
        ))))
    }
}

/// Settings for [`create_typesafe_ai`] (`@ai-sdk/typesafe-ai` `TypeSafeAiProviderSettings`).
#[derive(Clone, Default)]
pub struct TypeSafeAiProviderSettings {
    /// API key. Defaults to `TYPESAFE_AI_API_KEY`, falling back to `TYPESAFE_API_KEY`.
    pub api_key: Option<Resolvable<String>>,
    /// Base URL. Defaults to `TYPESAFE_AI_BASE_URL`, then `https://api.typesafe.ai/v1`.
    pub base_url: Option<String>,
    /// Extra headers on every request.
    pub headers: Option<HeaderMapOpt>,
    /// Optional HTTP transport (for example `ReplaySession::fetch`).
    pub fetch: Option<FetchFunction>,
}

impl std::fmt::Debug for TypeSafeAiProviderSettings {
    /// Never prints the API key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeSafeAiProviderSettings")
            .field("api_key", &self.api_key.is_some())
            .field("base_url", &self.base_url)
            .field("headers", &self.headers.as_ref().map(HashMap::len))
            .field("fetch", &self.fetch.is_some())
            .finish()
    }
}

#[derive(Clone)]
pub(super) enum EndpointTarget {
    BaseUrl(String),
    EnvBaseUrl(Option<String>),
}

#[derive(Clone)]
pub(super) struct TypeSafeEndpoint {
    target: EndpointTarget,
    api_key: Option<Resolvable<String>>,
    headers: Option<HeaderMapOpt>,
    fetch: Option<FetchFunction>,
}

impl TypeSafeEndpoint {
    pub(super) fn resolve_url(&self) -> Result<String, AiMuxError> {
        match &self.target {
            EndpointTarget::BaseUrl(base) => Ok(format!("{base}/systemone")),
            EndpointTarget::EnvBaseUrl(Some(raw)) => {
                let base = validate_base_url(raw)?;
                Ok(format!("{base}/systemone"))
            }
            EndpointTarget::EnvBaseUrl(None) => Ok(DEFAULT_ENDPOINT.to_owned()),
        }
    }

    pub(super) async fn resolve_headers(&self) -> Result<HeaderMapOpt, AiMuxError> {
        let key = match &self.api_key {
            Some(resolvable) => resolvable.resolve().await?,
            None => load_typesafe_api_key_from_env()?,
        };
        let mut auth = HeaderMapOpt::new();
        if !key.is_empty() {
            auth.insert("Authorization".into(), Some(format!("Bearer {key}")));
        }
        let combined = match &self.headers {
            Some(user) => combine_headers(&[&auth, user]),
            None => auth,
        };
        let mut normalized = normalize_headers(combined).into_iter().collect();
        let pkg = TYPESAFE_AI;
        with_user_agent_suffix(
            &mut normalized,
            &format!("ai-sdk-{}/{}", pkg.name, pkg.version),
        );
        Ok(normalized.into_iter().map(|(k, v)| (k, Some(v))).collect())
    }

    pub(super) fn fetch(&self) -> Option<FetchFunction> {
        self.fetch.clone()
    }
}

/// Official `@ai-sdk/typesafe-ai` provider.
pub struct TypeSafeAiProvider {
    endpoint: TypeSafeEndpoint,
}

impl TypeSafeAiProvider {
    /// Create a TypeSafe decision model (`provider() == "typesafe.decision"`).
    #[must_use]
    pub fn decision(&self, model_id: &str) -> TypeSafeAiDecisionModel {
        TypeSafeAiDecisionModel::from_endpoint(self.endpoint.clone(), model_id.to_owned())
    }

    /// Alias of [`decision`](Self::decision), matching upstream `evaluationModel`.
    #[must_use]
    pub fn evaluation(&self, model_id: &str) -> TypeSafeAiDecisionModel {
        self.decision(model_id)
    }
}

/// Create a TypeSafe AI provider (`@ai-sdk/typesafe-ai` `createTypeSafeAi`).
///
/// # Errors
/// Returns `InvalidArgument` when an explicit `base_url` is not a valid `http(s)` URL.
pub fn create_typesafe_ai(
    settings: TypeSafeAiProviderSettings,
) -> Result<TypeSafeAiProvider, AiMuxError> {
    let target = match settings.base_url.as_deref() {
        Some(url) => EndpointTarget::BaseUrl(validate_base_url(url)?),
        None => EndpointTarget::EnvBaseUrl(env_base_url()),
    };
    Ok(TypeSafeAiProvider {
        endpoint: TypeSafeEndpoint {
            target,
            api_key: settings.api_key,
            headers: settings.headers,
            fetch: Some(package_fetch(settings.fetch, TYPESAFE_AI)),
        },
    })
}

/// Default TypeSafe AI provider instance (`@ai-sdk/typesafe-ai` `typeSafeAi`).
pub fn typesafe_ai() -> &'static TypeSafeAiProvider {
    static DEFAULT: OnceLock<TypeSafeAiProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| TypeSafeAiProvider {
        endpoint: TypeSafeEndpoint {
            target: EndpointTarget::EnvBaseUrl(env_base_url()),
            api_key: None,
            headers: None,
            fetch: Some(package_fetch(None, TYPESAFE_AI)),
        },
    })
}

impl Provider for TypeSafeAiProvider {
    aimux_provider_utils::__unsupported_required_model!(
        language_model,
        LanguageModel,
        "languageModel"
    );
    aimux_provider_utils::__unsupported_required_model!(
        embedding_model,
        EmbeddingModel,
        "embeddingModel"
    );
    aimux_provider_utils::__unsupported_required_model!(image_model, ImageModel, "imageModel");

    fn decision_model(&self, model_id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        if model_id.trim().is_empty() {
            return Some(Err(AiMuxError::invalid_argument(
                "decision model ID cannot be empty",
            )));
        }
        Some(Ok(Arc::new(self.decision(model_id))))
    }
}
