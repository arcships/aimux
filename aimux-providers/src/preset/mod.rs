//! Presets: a runtime table parsed once from the embedded registry.
//!
//! A preset is an OpenAI-compatible vendor described by data: a name, a
//! default base URL, the environment variable of its key (or no key at all),
//! an optional environment variable for the base URL and optional template
//! parameters. [`lookup`] finds a descriptor by name; [`create`] assembles an
//! [`OpenAICompatibleProvider`] from it. A vendor that has its own package is
//! not a preset: [`crate::create_provider`] builds it through that package.
//!
//! What is evaluated when, following the AI SDK's `loadApiKey` /
//! `loadSetting` timing:
//!
//! - **Creating** a preset validates the explicit settings only: a base URL
//!   must be `http(s)` with a host, the `params` keys must be declared by the
//!   descriptor and their values must be plain host or path segments. It reads
//!   no environment variable; creating any valid row with default settings
//!   cannot fail.
//! - **Requests** evaluate the rest, on every request: the API key (the
//!   explicit one, or the descriptor's environment variable; unset fails the
//!   request with `LoadApiKey`) and the base URL (explicit, then the
//!   descriptor's base-URL variable, then the template expanded from
//!   explicit parameters, environment and defaults; a missing parameter fails
//!   the request with `InvalidArgument` naming it).
//! - A preset with [`AuthMode::None`] (a local server) needs no key and injects
//!   no placeholder. It sends `Authorization` only with an explicit key or,
//!   when the row names one, a set and nonempty key variable (a runtime
//!   started with `--api-key`).

use std::collections::HashMap;
use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::types::Usage;
use aimux_provider_utils::catalog::pins;
use aimux_provider_utils::catalog::preset::{expand_base_url, validate_params};
use aimux_provider_utils::{Credential, FetchFunction, ProviderHeaders};
use serde_json::Value;

use crate::openai_compatible::{
    BaseUrl, ChatSettings, CompatibleBodyRewrite, ConvertUsage, OpenAICompatibleConfig,
    OpenAICompatibleProvider, ResolveBaseUrl, usage_from_raw,
};
pub use aimux_provider_utils::catalog::preset::{
    AuthMode, DeriveSpec, MediaOverlayKind, ParamSpec, PresetDescriptor, PresetEntry,
    PresetSettings, PresetUsageProfile, entries, lookup, names,
};

/// Create the provider of the registry row `name`: the row's base URL, key
/// variable and chat settings, with `settings` overriding individual fields. The
/// result is an ordinary [`OpenAICompatibleProvider`]; nothing is read from
/// the environment here.
///
/// # Errors
///
/// [`AiMuxError::NoSuchProvider`] for a name that is not in the registry,
/// `InvalidArgument` for an unusable explicit `base_url`, an undeclared (or
/// derived) `params` key, or a `params` value that is not a plain segment.
pub fn create(
    name: &str,
    settings: PresetSettings,
) -> Result<OpenAICompatibleProvider, AiMuxError> {
    let entry = lookup(name).ok_or_else(|| AiMuxError::NoSuchProvider {
        provider_id: name.to_string(),
        model_id: name.to_string(),
        model_type: String::new(),
        available_providers: entries()
            .map(|entry| entry.descriptor.name.to_string())
            .collect(),
    })?;
    assemble(entry.descriptor, settings)
}

fn assemble(
    descriptor: &'static PresetDescriptor,
    settings: PresetSettings,
) -> Result<OpenAICompatibleProvider, AiMuxError> {
    validate_params(descriptor, &settings.params)?;

    let base_url = match settings.base_url {
        Some(url) => BaseUrl::Fixed(url),
        None if descriptor.params.is_empty() && descriptor.base_url_env.is_none() => {
            BaseUrl::Fixed(descriptor.base_url.clone())
        }
        None => BaseUrl::Dynamic(Arc::new(PresetBaseUrl {
            descriptor,
            params: settings.params,
        })),
    };

    let credential = match (descriptor.auth, settings.api_key) {
        (_, Some(key)) => Credential::Explicit(key),
        (AuthMode::ApiKey, None) => Credential::Env {
            var: descriptor.env_var.clone(),
            description: descriptor.display.clone(),
        },
        (AuthMode::None, None) if descriptor.env_var.is_empty() => Credential::None,
        (AuthMode::None, None) => Credential::OptionalEnv(descriptor.env_var.clone()),
    };

    let chat = ChatSettings {
        include_usage: true,
        supports_structured_outputs: true,
        structured_output_models: descriptor.structured_output_models.as_deref(),
        supports_top_k: true,
        max_tokens_key: descriptor.max_tokens_key.as_deref(),
        convert_usage: descriptor.usage_profile.map(|profile| match profile {
            PresetUsageProfile::Alibaba => Arc::new(alibaba_usage) as ConvertUsage,
            PresetUsageProfile::MoonshotAi => Arc::new(moonshotai_usage) as ConvertUsage,
        }),
        ..ChatSettings::default()
    };

    // The Bedrock Mantle transport appends the package part a second time,
    // after `ai-sdk-provider-utils/<v>` (amazon-bedrock-sigv4-fetch.ts:126-130,
    // the API-key fetch of bedrock-mantle-provider.ts). The assembly names
    // the package's provider-utils in that part.
    let (package, fetch) = match descriptor.user_agent.0 {
        "amazon-bedrock" => {
            let package = pins::AMAZON_BEDROCK;
            let fetch: FetchFunction = Arc::new(aimux_provider_utils::UserAgentFetch {
                inner: settings.fetch,
                provider_utils: None,
                suffix: Some(format!("ai-sdk-{}/{}", package.name, package.version)),
            });
            (package, Some(fetch))
        }
        _ => (pins::OPENAI_COMPATIBLE, settings.fetch),
    };
    OpenAICompatibleConfig {
        headers: ProviderHeaders::bearer(credential, Vec::new(), settings.headers),
        fetch,
        body_rewrite: CompatibleBodyRewrite {
            user: settings.transform_request_body,
            ..Default::default()
        },
        chat,
        ..OpenAICompatibleConfig::new(&descriptor.name, base_url, package)
    }
    .build()
}

/// The base URL of a preset whose URL is read from the environment or
/// expanded from template parameters, evaluated per request so creating the
/// provider (and the preset default instances) never reads the environment
/// and never fails.
#[derive(Debug)]
struct PresetBaseUrl {
    descriptor: &'static PresetDescriptor,
    /// The explicit template parameters of the settings.
    params: HashMap<String, String>,
}

impl ResolveBaseUrl for PresetBaseUrl {
    fn resolve(&self) -> Result<String, AiMuxError> {
        expand_base_url(self.descriptor, &self.params, |name| {
            std::env::var(name).ok()
        })
    }
}

/// Alibaba's `convertUsage`: cache writes from
/// `prompt_tokens_details.cache_creation_input_tokens` (or
/// `cache_write_tokens`), taken out of the uncached input.
fn alibaba_usage(raw: Option<&Value>) -> Usage {
    let mut usage = usage_from_raw(raw);
    if let Some(raw) = raw.filter(|raw| !raw.is_null()) {
        let details = &raw["prompt_tokens_details"];
        let cache_write = tokens(&details["cache_creation_input_tokens"])
            .or_else(|| tokens(&details["cache_write_tokens"]))
            .unwrap_or(0);
        usage.input_tokens.cache_write = Some(cache_write);
        usage.input_tokens.no_cache = usage
            .input_tokens
            .no_cache
            .map(|tokens| tokens.saturating_sub(cache_write));
    }
    usage
}

/// Moonshot AI's `convertUsage`: cache reads from the top-level
/// `cached_tokens`.
fn moonshotai_usage(raw: Option<&Value>) -> Usage {
    let mut usage = usage_from_raw(raw);
    if let Some(cached) = raw.and_then(|raw| tokens(&raw["cached_tokens"])) {
        usage.input_tokens.cache_read = Some(cached);
        usage.input_tokens.no_cache = usage
            .input_tokens
            .total
            .map(|tokens| tokens.saturating_sub(cached));
    }
    usage
}

/// A token count of a raw usage object.
fn tokens(value: &Value) -> Option<u64> {
    value.as_u64()
}
