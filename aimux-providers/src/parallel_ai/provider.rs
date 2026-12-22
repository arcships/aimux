//! Parallel provider settings, factory and provider object
//! (`parallel-provider.ts`).

use std::sync::OnceLock;

use aimux_provider::error::AiMuxError;
use aimux_provider_utils::{
    AuthScheme, Credential, FetchFunction, HeaderMapOpt, ProviderHeaders, Resolvable,
    validate_base_url,
};

use crate::shared::{EndpointConfig, debug_vendor_settings};

use super::VERSION;

/// Default Parallel API root, matching `@ai-sdk/parallel`'s
/// `https://api.parallel.ai/v1`; Decisions are at `{base_url}/decisions` and
/// search at `{base_url}/search`.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.parallel.ai/v1";
pub(crate) const API_KEY_ENV_VAR: &str = "PARALLEL_API_KEY";
const DEFAULT_NAME: &str = "parallel_ai";

/// The `@ai-sdk/parallel@3.0.26` package identity and provider-utils
/// dependency of that release (its `ai-sdk-parallel/<version>` and
/// `ai-sdk-provider-utils/<version>` user-agent parts).
const PACKAGE: crate::shared::aisdk_pins::Package = crate::shared::aisdk_pins::Package {
    name: "parallel",
    version: VERSION,
    provider_utils: "5.0.98",
};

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
        .with_user_agent(PACKAGE.name, PACKAGE.version);
        Self {
            name,
            base_url,
            headers,
            fetch: Some(crate::shared::package_fetch(fetch, PACKAGE)),
        }
    }

    /// The provider name fixed when the provider was created.
    pub(crate) fn configured_name(&self) -> &str {
        &self.name
    }

    /// The base URL fixed when the provider was created.
    pub(crate) fn configured_base_url(&self) -> &str {
        &self.base_url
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
