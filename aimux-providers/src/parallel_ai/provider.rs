//! Parallel provider settings, factory and provider object
//! (`parallel-provider.ts`).

use std::sync::OnceLock;

use aimux_provider::error::AiMuxError;
use aimux_provider_utils::{
    AuthScheme, Credential, FetchFunction, HeaderMapOpt, ProviderHeaders, Resolvable,
    validate_base_url,
};

use crate::shared::aisdk_pins::PARALLEL;
use crate::shared::{EndpointConfig, debug_vendor_settings};

/// Default Parallel API root, matching `@ai-sdk/parallel`'s
/// `https://api.parallel.ai/v1`; Decisions and search are rooted at it.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.parallel.ai/v1";
pub(crate) const API_KEY_ENV_VAR: &str = "PARALLEL_API_KEY";
const DEFAULT_NAME: &str = "parallel_ai";

/// Endpoint paths under the normalized Parallel API root.
const DECISIONS_PATH: &str = "/decisions";
const SEARCH_PATH: &str = "/search";

/// The Parallel endpoints derived once when the provider is created.
#[derive(Clone, Copy)]
pub(crate) struct ParallelEndpoints {
    pub(crate) decisions: &'static str,
    pub(crate) search: &'static str,
}

/// Normalize a validated base URL to the Parallel API root. A host-root URL
/// (the historical search-only form) gains the `/v1` API prefix; any URL with
/// a path already names the root.
fn normalize_api_root(base_url: String) -> String {
    match url::Url::parse(&base_url) {
        Ok(mut parsed) if parsed.path() == "/" => {
            parsed.set_path("/v1");
            parsed.to_string()
        }
        _ => base_url,
    }
}

/// Settings of [`create_parallel_ai`].
///
/// Every field is optional. Nothing here is evaluated when the provider is
/// created except `base_url` and `name`; `api_key` and `headers` are
/// evaluated on every request.
#[derive(Clone, Default)]
pub struct ParallelAiProviderSettings {
    /// Base URL for the API calls; trailing slashes are removed. Default
    /// `https://api.parallel.ai/v1`.
    pub base_url: Option<String>,
    /// The API key. `None` loads the environment variable when a request is
    /// made and fails that request with `AiMuxError::LoadApiKey` if it is
    /// unset. An explicit value is used as given, `""` included: it never
    /// falls back to the environment. A
    /// [`Resolvable::Future`](aimux_provider_utils::Resolvable::Future) is
    /// awaited once, a
    /// [`Resolvable::AsyncFn`](aimux_provider_utils::Resolvable::AsyncFn)
    /// on every request.
    pub api_key: Option<Resolvable<String>>,
    /// Extra headers on every request. A `None` value removes the header,
    /// including the credential. Per-call headers win over these.
    pub headers: Option<HeaderMapOpt>,
    /// The provider name, prefix of the `provider()` strings.
    pub name: Option<String>,
    /// The transport: a mock, a signing decorator, a proxy-aware client.
    /// `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
}

impl std::fmt::Debug for ParallelAiProviderSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        debug_vendor_settings(
            f,
            "ParallelAiProviderSettings",
            &self.base_url,
            &self.api_key,
            &self.headers,
            &self.name,
            self.fetch.is_some(),
        )
    }
}

/// Create a Parallel AI provider.
///
/// # Errors
///
/// Returns
/// [`AiMuxError::invalid_argument`](aimux_provider::error::AiMuxError::invalid_argument)
/// when `base_url` is not an `http(s)` URL with a host. That is the only
/// way this fails: the key is loaded per request, not here.
pub fn create_parallel_ai(
    settings: ParallelAiProviderSettings,
) -> Result<ParallelAiProvider, AiMuxError> {
    let base_url = match settings.base_url.as_deref() {
        Some(url) => validate_base_url(url)?,
        None => DEFAULT_BASE_URL.to_owned(),
    };
    Ok(ParallelAiProvider::from_parts(
        settings.name.unwrap_or_else(|| DEFAULT_NAME.to_owned()),
        base_url,
        settings.api_key,
        settings.headers,
        settings.fetch,
    ))
}

/// The default provider: [`create_parallel_ai`] with default settings,
/// created on first use. Creating it reads nothing from the environment and
/// cannot fail; a missing key surfaces from the first request instead.
pub fn parallel_ai() -> &'static ParallelAiProvider {
    static DEFAULT: OnceLock<ParallelAiProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        ParallelAiProvider::from_parts(
            DEFAULT_NAME.to_owned(),
            DEFAULT_BASE_URL.to_owned(),
            None,
            None,
            None,
        )
    })
}

/// A Parallel AI provider. Cheap to clone the models out of; it holds no HTTP
/// client.
pub struct ParallelAiProvider {
    name: String,
    base_url: String,
    endpoints: ParallelEndpoints,
    headers: ProviderHeaders,
    fetch: Option<FetchFunction>,
}

impl ParallelAiProvider {
    fn from_parts(
        name: String,
        base_url: String,
        api_key: Option<Resolvable<String>>,
        user_headers: Option<HeaderMapOpt>,
        fetch: Option<FetchFunction>,
    ) -> Self {
        let headers = ProviderHeaders::new(
            Credential::explicit_or_env(api_key, API_KEY_ENV_VAR, "Parallel AI"),
            AuthScheme::Header("x-api-key"),
            Vec::new(),
            user_headers,
        )
        .with_user_agent(PARALLEL.name, PARALLEL.version);
        Self {
            name,
            base_url: normalize_api_root(base_url),
            endpoints: ParallelEndpoints {
                decisions: DECISIONS_PATH,
                search: SEARCH_PATH,
            },
            headers,
            fetch: Some(crate::shared::package_fetch(fetch, PARALLEL)),
        }
    }

    /// The provider name fixed when the provider was created.
    pub(crate) fn configured_name(&self) -> &str {
        &self.name
    }

    /// The endpoints derived from the API root when the provider was created.
    pub(crate) fn endpoints(&self) -> ParallelEndpoints {
        self.endpoints
    }

    /// An [`EndpointConfig`] whose `provider()` string is `provider`.
    pub(crate) fn model_config_for(&self, provider: String) -> EndpointConfig {
        EndpointConfig::fixed(
            provider,
            self.base_url.clone(),
            self.headers.clone(),
            self.fetch.clone(),
            None,
        )
    }

    /// The search model's [`EndpointConfig`] (`"{name}.search"`).
    pub(crate) fn search_model_config(&self) -> EndpointConfig {
        self.model_config_for(format!("{}.search", self.name))
    }
}
