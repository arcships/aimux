//! Recording names and exchange policies for all providers, independent of build features.

use super::preset;
use crate::{BASELINE_EXCHANGE_POLICY, ExchangePolicy};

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
