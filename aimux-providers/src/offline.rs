//! Offline provider assembly (RFC-0048 §6).
//!
//! Offline construction never reads environment variables and installs the
//! caller's `FetchFunction` (for example `ReplaySession::fetch`) as the sole
//! transport.

use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider_utils::catalog::endpoints;
use aimux_provider_utils::catalog::preset::preset_offline_base_url;
use aimux_provider_utils::{FetchFunction, Resolvable};

use crate::codex::{CODEX_API_BASE_URL, CodexMode, CodexProviderSettings, create_codex};
use crate::default_providers::{
    create_provider, provider_names, provider_reads_ambient_credentials,
};
use crate::preset::{self, PresetSettings};
use aimux_provider_utils::catalog::descriptors::{
    canonical_package_id, native_default_base_url, package_descriptor_exact,
};

/// Fixed placeholder API key installed by [`create_offline_provider`].
pub const OFFLINE_API_KEY: &str = "aimux-replay-offline";

/// Built-in packages without an offline recipe because they have no
/// credentials or no default endpoint: the protocol-only packages and the
/// local search client. Packages that read ambient credentials are excluded
/// separately, driven by [`provider_reads_ambient_credentials`].
const EXCLUDED_NO_ENDPOINT_PACKAGES: [&str; 3] = [
    endpoints::open_responses::PACKAGE_ID,
    endpoints::openai_compatible::PACKAGE_ID,
    "searxng",
];

fn is_offline_excluded(name: &str) -> bool {
    EXCLUDED_NO_ENDPOINT_PACKAGES.contains(&name) || provider_reads_ambient_credentials(name)
}

/// Sorted list of every built-in provider name supported by [`create_offline_provider`].
#[must_use]
pub fn offline_provider_names() -> Vec<&'static str> {
    provider_names()
        .into_iter()
        .filter(|name| is_offline_provider_supported(name))
        .collect()
}

/// Returns `true` when `name` has an offline provider construction recipe.
#[must_use]
pub fn is_offline_provider_supported(name: &str) -> bool {
    let name = canonical_package_id(name);
    if name == "codex" {
        return true;
    }
    if is_offline_excluded(name) {
        return false;
    }
    if native_default_base_url(name).is_some() {
        return true;
    }
    preset::lookup(name)
        .and_then(|entry| preset_offline_base_url(entry.descriptor))
        .is_some()
}

/// Returns `true` when `name` is a known built-in package, preset, or protocol
/// package (`"openai_compatible"`, `"open_responses"`).
#[must_use]
pub fn is_known_provider(name: &str) -> bool {
    package_descriptor_exact(canonical_package_id(name)).is_some()
}

/// Builds an offline [`Provider`] instance for `name` using [`OFFLINE_API_KEY`],
/// a fixed or placeholder concrete base URL, and `fetch` as the sole transport.
/// Never reads environment variables.
///
/// # Errors
/// Returns [`AiMuxError::UnsupportedFunctionality`] when `name` is a known
/// provider without an offline recipe (SigV4, Vertex ADC, Azure token,
/// path-parameterized presets, etc.) and [`AiMuxError::NoSuchProvider`] when
/// `name` is unknown.
pub fn create_offline_provider(
    name: &str,
    fetch: FetchFunction,
) -> Result<Arc<dyn Provider>, AiMuxError> {
    let canonical = canonical_package_id(name);
    if canonical == "codex" {
        return Ok(Arc::new(create_codex(CodexProviderSettings {
            mode: CodexMode::ApiKey(Some(Resolvable::Value(OFFLINE_API_KEY.to_owned()))),
            base_url: Some(CODEX_API_BASE_URL.to_owned()),
            fetch: Some(fetch),
            ..Default::default()
        })?));
    }
    if is_offline_excluded(canonical) {
        return Err(AiMuxError::UnsupportedFunctionality(format!(
            "offline construction unavailable for provider '{name}'"
        )));
    }
    if let Some(default_url) = native_default_base_url(canonical) {
        // Only override `base_url` when the package reads an environment
        // fallback (e.g. `ANTHROPIC_BASE_URL`), so multi-modality packages with
        // per-modality default roots (`parallel_ai`) keep each modality's
        // canonical default endpoint.
        let base_url = package_descriptor_exact(canonical)
            .and_then(|d| d.base_url_env.as_ref())
            .map(|_| default_url.to_owned());
        return create_provider(
            canonical,
            PresetSettings {
                api_key: Some(Resolvable::Value(OFFLINE_API_KEY.to_owned())),
                base_url,
                fetch: Some(fetch),
                ..Default::default()
            },
        );
    }
    if let Some(entry) = preset::lookup(canonical) {
        let Some(base_url) = preset_offline_base_url(entry.descriptor) else {
            return Err(AiMuxError::UnsupportedFunctionality(format!(
                "offline construction unavailable for provider '{name}'"
            )));
        };
        return create_provider(
            canonical,
            PresetSettings {
                api_key: Some(Resolvable::Value(OFFLINE_API_KEY.to_owned())),
                base_url: Some(base_url),
                fetch: Some(fetch),
                ..Default::default()
            },
        );
    }
    Err(AiMuxError::NoSuchProvider {
        provider_id: name.to_owned(),
        model_id: name.to_owned(),
        model_type: String::new(),
        available_providers: offline_provider_names()
            .into_iter()
            .map(str::to_owned)
            .collect(),
    })
}
