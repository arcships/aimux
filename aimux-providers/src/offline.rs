//! Offline provider assembly and per-provider `ExchangePolicy` registry
//! (RFC-0048 §6).
//!
//! Offline construction never reads environment variables and installs the
//! caller's `FetchFunction` (for example `ReplaySession::fetch`) as the sole
//! transport leaf.

use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider_utils::{
    BASELINE_EXCHANGE_POLICY, ExchangePolicy, FetchFunction, Resolvable, validate_base_url,
};

use crate::codex::{CODEX_API_BASE_URL, CodexMode, CodexProviderSettings, create_codex};
use crate::default_providers::{
    create_provider, provider_names, provider_reads_ambient_credentials,
};
use crate::descriptors::{canonical_package_id, native_default_base_url, package_descriptor};
use crate::preset::{self, PresetDescriptor, PresetSettings};

/// Fixed placeholder API key installed by [`create_offline_provider`].
pub const OFFLINE_API_KEY: &str = "aimux-replay-offline";

const OFFLINE_HOST_PLACEHOLDER: &str = "aimux-replay-offline";

/// Built-in packages without an offline recipe because they have no
/// credentials or no default endpoint: the protocol-only packages and the
/// local search client. Packages that read ambient credentials are excluded
/// separately, driven by [`provider_reads_ambient_credentials`].
const EXCLUDED_NO_ENDPOINT_PACKAGES: [&str; 3] = [
    crate::open_responses::PACKAGE_ID,
    crate::openai_compatible::PACKAGE_ID,
    "searxng",
];

fn is_offline_excluded(name: &str) -> bool {
    EXCLUDED_NO_ENDPOINT_PACKAGES.contains(&name) || provider_reads_ambient_credentials(name)
}

const ANTHROPIC_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-api-key"],
    semantic_headers: &["anthropic-version", "anthropic-beta"],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const OPENAI_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &[],
    semantic_headers: &["openai-organization", "openai-project"],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const CODEX_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &[],
    semantic_headers: &["originator", "chatgpt-account-id"],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const GOOGLE_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-goog-api-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &["key"],
};

const VERTEX_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-goog-api-key"],
    semantic_headers: &["anthropic-version", "anthropic-beta"],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const AZURE_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["api-key", "ocp-apim-subscription-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const ELEVENLABS_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["xi-api-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const HUME_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-hume-api-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const PRODIA_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-prodia-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const X_API_KEY_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-api-key"],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

const TYPESAFE_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &[],
    semantic_headers: &[
        "typesafe-danger-zone-images",
        "typesafe-danger-zone-long-context",
    ],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

/// Sorted list of every built-in provider name supported by [`create_offline_provider`].
#[must_use]
pub fn offline_provider_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = provider_names()
        .into_iter()
        .filter(|name| is_offline_provider_supported(name))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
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
    package_descriptor(name).is_some()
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
        let base_url = package_descriptor(canonical)
            .and_then(|d| d.base_url_env)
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

/// Maps a recorded `model.provider` string (for example `"openai.chat"`,
/// `"anthropic.messages"`, `"google.generative-ai"`, `"jev"`, `"openrouter.chat"`)
/// to its registered built-in package or preset name via exact table lookup.
#[must_use]
pub fn offline_provider_name(model_provider: &str) -> Option<&'static str> {
    if let Some(native) = native_model_provider_package(model_provider) {
        return Some(native);
    }
    if let Some(entry) = preset::lookup(model_provider) {
        return Some(entry.descriptor.name.as_str());
    }
    if let Some((prefix, suffix)) = model_provider.split_once('.')
        && matches!(
            suffix,
            "chat" | "completion" | "embedding" | "image" | "video" | "evaluation"
        )
        && let Some(entry) = preset::lookup(prefix)
    {
        return Some(entry.descriptor.name.as_str());
    }
    None
}

/// Returns the registered [`ExchangePolicy`] for `model_provider`, falling back
/// to [`BASELINE_EXCHANGE_POLICY`] for providers without extra header or query rules.
#[must_use]
pub fn exchange_policy(model_provider: &str) -> ExchangePolicy {
    if model_provider == "google-ai-ultra" {
        return GOOGLE_POLICY;
    }
    match offline_provider_name(model_provider) {
        Some("jev" | "typesafe") => TYPESAFE_POLICY,
        Some("anthropic" | "anthropic_aws") => ANTHROPIC_POLICY,
        Some("openai") => OPENAI_POLICY,
        Some("codex") => CODEX_POLICY,
        Some("google") => GOOGLE_POLICY,
        Some("google_vertex") => VERTEX_POLICY,
        Some("azure") => AZURE_POLICY,
        Some("elevenlabs") => ELEVENLABS_POLICY,
        Some("hume") => HUME_POLICY,
        Some("prodia") => PRODIA_POLICY,
        Some("exa_ai" | "lmnt" | "parallel_ai" | "serper" | "tinyfish" | "you_com") => {
            X_API_KEY_POLICY
        }
        _ => BASELINE_EXCHANGE_POLICY,
    }
}

fn preset_offline_base_url(descriptor: &PresetDescriptor) -> Option<String> {
    if descriptor.params.is_empty() {
        return Some(descriptor.base_url.clone());
    }
    let (scheme, rest) = descriptor.base_url.split_once("://")?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if path.is_some_and(|p| p.contains('{')) {
        return None;
    }
    let expanded_host = replace_template_placeholders(host, OFFLINE_HOST_PLACEHOLDER)?;
    let url = match path {
        Some(p) => format!("{scheme}://{expanded_host}/{p}"),
        None => format!("{scheme}://{expanded_host}"),
    };
    validate_base_url(&url).ok()
}

fn replace_template_placeholders(input: &str, replacement: &str) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let close = after_open.find('}')?;
        out.push_str(replacement);
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn native_model_provider_package(model_provider: &str) -> Option<&'static str> {
    match model_provider {
        "jev" => Some("jev"),
        "typesafe" | "typesafe.decision" => Some("typesafe"),
        "openai"
        | "openai.chat"
        | "openai.responses"
        | "openai.completion"
        | "openai.embedding"
        | "openai.image"
        | "openai.speech"
        | "openai.transcription"
        | "openai.files"
        | "openai.evaluation" => Some("openai"),
        "anthropic.messages" | "anthropic.evaluation" | "anthropic.files" | "anthropic.skills" => {
            Some("anthropic")
        }
        "anthropic-aws.messages" => Some("anthropic_aws"),
        "google.generative-ai"
        | "google.generative-ai.speech"
        | "google.generative-ai.transcription"
        | "google.decision"
        | "google.evaluation" => Some("google"),
        "google.vertex"
        | "google.vertex.chat"
        | "google.vertex.decision"
        | "google.vertex.embedding"
        | "google.vertex.image"
        | "google.vertex.video"
        | "google.vertex.transcription"
        | "vertex.chat"
        | "vertex.decision"
        | "vertex.embedding"
        | "vertex.image"
        | "vertex.video"
        | "vertex.transcription"
        | "vertex.anthropic.messages" => Some("google_vertex"),
        "bedrock.converse"
        | "bedrock.embedding"
        | "bedrock.image"
        | "bedrock.reranking"
        | "amazon-bedrock.converse"
        | "amazon-bedrock.chat" => Some("amazon_bedrock"),
        "amazon-polly" | "amazon-polly.speech" => Some("aws_polly"),
        "azure"
        | "azure.chat"
        | "azure.responses"
        | "azure.completion"
        | "azure.embedding"
        | "azure.image"
        | "azure.speech"
        | "azure.transcription" => Some("azure"),
        "codex.responses" | "codex.image" => Some("codex"),
        "cohere.chat" | "cohere.embedding" | "cohere.reranking" => Some("cohere"),
        "deepseek.chat" => Some("deepseek"),
        "groq.chat" | "groq.transcription" => Some("groq"),
        "huggingface.responses" => Some("huggingface"),
        "mistral.chat" | "mistral.embedding" | "mistral.speech" | "mistral.transcription" => {
            Some("mistral")
        }
        "xai.responses" | "xai.chat" | "xai.embedding" | "xai.image" | "xai.speech"
        | "xai.transcription" | "xai.video" => Some("xai"),
        "assemblyai.transcription" => Some("assemblyai"),
        "blackForestLabs.image" => Some("black_forest_labs"),
        "cartesia.speech" | "cartesia.transcription" => Some("cartesia"),
        "dataforseo.search" => Some("dataforseo"),
        "deepgram.transcription" => Some("deepgram"),
        "elevenlabs.speech" | "elevenlabs.transcription" => Some("elevenlabs"),
        "exa_ai.search" => Some("exa_ai"),
        "fal.image" | "fal.transcription" | "fal.video" => Some("fal"),
        "firecrawl.search" => Some("firecrawl"),
        "gladia.transcription" => Some("gladia"),
        "google_pse.search" => Some("google_pse"),
        "hume.speech" => Some("hume"),
        "jina_ai.reranking" => Some("jina_ai"),
        "klingai.video" => Some("klingai"),
        "linkup.search" => Some("linkup"),
        "lmnt.speech" => Some("lmnt"),
        "luma.image" => Some("luma"),
        "parallel_ai.search" | "parallel.decision" | "parallel_ai.decision" => Some("parallel_ai"),
        "prodia.image" | "prodia.video" => Some("prodia"),
        "recraft.image" => Some("recraft"),
        "replicate.image" | "replicate.video" => Some("replicate"),
        "revai.transcription" => Some("revai"),
        "runwayml.video" => Some("runwayml"),
        "searxng.search" => Some("searxng"),
        "serper.search" => Some("serper"),
        "stability.image" => Some("stability"),
        "tavily.search" => Some("tavily"),
        "tinyfish.search" => Some("tinyfish"),
        "voyage.embedding" | "voyage.reranking" => Some("voyage"),
        "you_com.search" => Some("you_com"),
        _ => None,
    }
}
