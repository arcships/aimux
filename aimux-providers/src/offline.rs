//! Offline provider assembly (RFC-0048 §6).
//!
//! Offline construction never reads environment variables and installs the
//! caller's `FetchFunction` (for example `ReplaySession::fetch`) as the sole
//! transport.

use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider_utils::catalog::{canonical_package_id, package_descriptor_exact};
use aimux_provider_utils::{FetchFunction, Resolvable};

#[cfg(feature = "codex")]
use crate::codex::{CODEX_API_BASE_URL, CodexMode, CodexProviderSettings, create_codex};
use crate::{PresetSettings, packages, provider_reads_ambient_credentials};

/// Fixed placeholder API key installed by [`create_offline_provider`].
pub const OFFLINE_API_KEY: &str = "aimux-replay-offline";

enum OfflineRecipe {
    ApiKey {
        base_url: Option<String>,
    },
    #[cfg(feature = "codex")]
    Codex,
}

fn recipe(package: &packages::Package) -> Option<OfflineRecipe> {
    #[cfg(feature = "codex")]
    if package.id() == "codex" {
        return Some(OfflineRecipe::Codex);
    }
    if provider_reads_ambient_credentials(package.id()) {
        return None;
    }
    #[cfg(feature = "preset")]
    if let packages::Factory::Preset(descriptor, _) = &package.factory {
        let url = aimux_provider_utils::catalog::preset::preset_offline_base_url(descriptor)?;
        return Some(OfflineRecipe::ApiKey {
            base_url: Some(url),
        });
    }
    let default_url = package.default_base_url()?;
    let base_url = package
        .descriptor
        .base_url_env
        .as_ref()
        .map(|_| default_url.to_owned());
    Some(OfflineRecipe::ApiKey { base_url })
}

/// Sorted list of every built-in provider name supported by [`create_offline_provider`].
#[must_use]
pub fn offline_provider_names() -> Vec<&'static str> {
    packages::compiled_packages()
        .iter()
        .filter(|package| recipe(package).is_some())
        .map(packages::Package::id)
        .collect()
}

/// Returns `true` when `name` has an offline provider construction recipe.
#[must_use]
pub fn is_offline_provider_supported(name: &str) -> bool {
    packages::lookup(name).and_then(recipe).is_some()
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
/// Packages with separate modality endpoints retain their individual defaults.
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
    let package = packages::resolve(name, offline_provider_names)?;
    match recipe(package) {
        Some(OfflineRecipe::ApiKey { base_url }) => package.create(
            PresetSettings {
                api_key: Some(Resolvable::Value(OFFLINE_API_KEY.to_owned())),
                base_url,
                fetch: Some(fetch),
                ..Default::default()
            },
            None,
        ),
        #[cfg(feature = "codex")]
        Some(OfflineRecipe::Codex) => Ok(Arc::new(create_codex(CodexProviderSettings {
            mode: CodexMode::ApiKey(Some(Resolvable::Value(OFFLINE_API_KEY.to_owned()))),
            base_url: Some(CODEX_API_BASE_URL.to_owned()),
            fetch: Some(fetch),
            ..Default::default()
        })?)),
        None => Err(AiMuxError::UnsupportedFunctionality(format!(
            "offline construction unavailable for provider '{name}'"
        ))),
    }
}
