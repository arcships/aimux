//! # aimux-providers
//!
//! LLM provider implementations for aimux.
//!
//! Provider factories implement `aimux_provider::Provider`.

#[doc(hidden)]
pub use aimux_provider_utils::{impl_modality_provider, impl_single_modality_provider};

pub mod catalogue;
pub use catalogue::{Catalogue, get_model_specs};

#[cfg(feature = "anthropic")]
pub mod anthropic {
    pub use aimux_anthropic::anthropic::*;
}
#[cfg(feature = "anthropic-aws")]
pub use aimux_anthropic::anthropic_aws;
#[cfg(feature = "azure")]
pub use aimux_openai::azure;

#[cfg(feature = "bedrock")]
pub use aimux_bedrock::bedrock;
#[cfg(feature = "cohere")]
pub mod cohere {
    pub use aimux_cohere::cohere::*;
}
mod config_loader;
#[cfg(feature = "deepseek")]
pub mod deepseek {
    pub use aimux_deepseek::deepseek::*;
}
mod default_providers;
#[cfg(feature = "google")]
pub mod google {
    pub use aimux_google::google::*;
}
#[cfg(feature = "groq")]
pub mod groq {
    pub use aimux_groq::groq::*;
}
#[cfg(feature = "typesafe")]
pub use aimux_search::jev;
#[cfg(feature = "typesafe")]
pub use aimux_search::typesafe;
#[cfg(feature = "typesafe")]
#[doc(hidden)]
pub use jev::{
    JevConfig, JevDecisionModel, JevProvider, TypeSafeAiDecisionModel, TypeSafeAiProvider,
    TypeSafeAiProviderSettings, create_typesafe_ai, typesafe_ai,
};
#[cfg(feature = "mistral")]
pub mod mistral {
    pub use aimux_mistral::mistral::*;
}
mod offline;
pub use aimux_provider_utils::catalog::exchange_policy::{exchange_policy, offline_provider_name};
pub use offline::{
    OFFLINE_API_KEY, create_offline_provider, is_known_provider, is_offline_provider_supported,
    offline_provider_names,
};
#[cfg(feature = "openai")]
pub mod openai {
    pub use aimux_openai::openai::*;
}
#[cfg(feature = "openai-compatible")]
pub use aimux_openai_compatible::openai_compatible;
mod packages;
pub use config_loader::{
    CodexModeSpec, EnvLookupPolicy, ProviderConfigDocument, ProviderConfigSettings,
    ProviderEntrySpec, provider_from_config, provider_from_config_with_policy,
    provider_from_config_with_transport, providers_from_config, providers_from_config_with_policy,
};
pub use default_providers::{
    create_provider, default_providers, provider_api_key_env, provider_default_base_url,
    provider_names, provider_reads_ambient_credentials,
};
pub use packages::{package_descriptor, package_descriptors, package_ids};
pub mod preset {
    #[cfg(feature = "preset")]
    pub use aimux_openai_compatible::preset::create;
    pub use aimux_provider_utils::catalog::preset::{
        AuthMode, DeriveSpec, MediaOverlayKind, ParamSpec, PresetDescriptor, PresetEntry,
        PresetSettings, PresetUsageProfile, entries, lookup, names,
    };
}
pub use preset::{AuthMode, MediaOverlayKind, PresetDescriptor, PresetEntry, PresetSettings};
mod shared;
#[cfg(feature = "vertex")]
pub use aimux_google::vertex;
#[cfg(any(feature = "voyage-embedding", feature = "voyage-reranking"))]
pub use aimux_search::voyage;

#[cfg(feature = "codex")]
pub use aimux_openai::codex;
#[cfg(feature = "xai")]
pub mod xai {
    pub use aimux_xai::xai::*;
}

#[cfg(feature = "huggingface")]
pub mod huggingface {
    pub use aimux_huggingface::huggingface::*;
}

// Speech-only providers (TTS).
#[cfg(any(feature = "cartesia-speech", feature = "cartesia-transcription"))]
pub use aimux_audio::cartesia;
#[cfg(any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription"))]
pub use aimux_audio::elevenlabs;
#[cfg(feature = "hume")]
pub use aimux_audio::hume;
#[cfg(feature = "lmnt")]
pub use aimux_audio::lmnt;

// Transcription-only providers (STT).
#[cfg(feature = "assemblyai")]
pub use aimux_audio::assemblyai;
#[cfg(feature = "deepgram")]
pub use aimux_audio::deepgram;

#[cfg(any(
    feature = "fal-image",
    feature = "fal-video",
    feature = "fal-transcription"
))]
pub use aimux_media::fal;

#[cfg(feature = "gladia")]
pub use aimux_audio::gladia;
#[cfg(feature = "revai")]
pub use aimux_audio::revai;

// Image-only providers.
#[cfg(feature = "black-forest-labs")]
pub use aimux_media::black_forest_labs;
#[cfg(feature = "luma")]
pub use aimux_media::luma;
#[cfg(any(feature = "prodia-image", feature = "prodia-video"))]
pub use aimux_media::prodia;
#[cfg(any(feature = "replicate-image", feature = "replicate-video"))]
pub use aimux_media::replicate;

// Native image and video protocols.
#[cfg(any(feature = "bytedance-image", feature = "bytedance-video"))]
pub use aimux_media::bytedance;

// Video-only providers.
#[cfg(feature = "klingai")]
pub use aimux_media::klingai;

// Image and video media providers (text models stay on the registry rows).
#[cfg(any(feature = "minimax-image", feature = "minimax-video"))]
pub use aimux_media::minimax;

// Generic Responses API wrapper.
#[cfg(feature = "open-responses")]
pub use aimux_open_responses::open_responses;

#[cfg(feature = "anthropic")]
#[doc(hidden)]
pub use anthropic::{
    AnthropicMessagesModel, AnthropicProvider, AnthropicProviderSettings, create_anthropic,
};
#[cfg(feature = "anthropic-aws")]
#[doc(hidden)]
pub use anthropic_aws::{
    AnthropicAwsAuth, AnthropicAwsProvider, AnthropicAwsProviderSettings, create_anthropic_aws,
};
#[cfg(feature = "azure")]
#[doc(hidden)]
pub use azure::{
    AzureChatModel, AzureOpenAIProvider, AzureOpenAIProviderSettings, AzureOpenAITools,
    AzureResponsesModel, azure, create_azure,
};
#[cfg(feature = "bedrock")]
#[doc(hidden)]
pub use bedrock::{
    AmazonBedrockProvider, AmazonBedrockProviderSettings, BedrockEmbeddingModel, BedrockImageModel,
    BedrockModel, BedrockRerankingModel, amazon_bedrock, create_amazon_bedrock,
};
#[cfg(feature = "bytedance-image")]
#[doc(hidden)]
pub use bytedance::ByteDanceImageModel;
#[cfg(feature = "bytedance-video")]
#[doc(hidden)]
pub use bytedance::ByteDanceVideoModel;
#[cfg(any(feature = "bytedance-image", feature = "bytedance-video"))]
#[doc(hidden)]
pub use bytedance::{ByteDanceProvider, ByteDanceProviderSettings, bytedance, create_bytedance};
#[cfg(feature = "cohere")]
#[doc(hidden)]
pub use cohere::{
    CohereEmbeddingModel, CohereModel, CohereProvider, CohereProviderSettings,
    CohereRerankingModel, cohere, create_cohere,
};
#[cfg(feature = "google")]
#[doc(hidden)]
pub use google::{
    GoogleDecisionModel, GoogleDecisionResolution, GoogleEmbeddingModel, GoogleFiles,
    GoogleImageModel, GoogleImageSettings, GoogleModel, GoogleProvider, GoogleProviderSettings,
    GoogleSpeechModel, GoogleTranscriptionModel, GoogleVideoModel, create_google, google,
};
#[cfg(feature = "mistral")]
#[doc(hidden)]
pub use mistral::{
    MistralEmbeddingModel, MistralModel, MistralProvider, MistralProviderSettings,
    MistralSpeechModel, MistralTranscriptionModel, create_mistral, mistral,
};
#[cfg(feature = "openai")]
#[doc(hidden)]
pub use openai::{
    OpenAIDecisionModel, OpenAIEmbeddingModel, OpenAIImageModel, OpenAIProvider,
    OpenAIProviderSettings, OpenAIResponsesModel, OpenAISpeechModel, OpenAITranscriptionModel,
    create_openai,
};
#[cfg(feature = "vertex")]
#[doc(hidden)]
pub use vertex::{
    GoogleAuthOptions, GoogleAuthScopes, VertexDecisionModel, VertexEmbeddingModel,
    VertexImageModel, VertexModel, VertexProvider, VertexProviderSettings,
    VertexTranscriptionModel, VertexVideoModel, create_google_vertex, google_vertex,
};
#[cfg(feature = "vertex-anthropic")]
#[doc(hidden)]
pub use vertex::{
    VertexAnthropicModel, VertexAnthropicProvider, VertexAnthropicProviderSettings,
    create_google_vertex_anthropic, google_vertex_anthropic,
};
#[cfg(feature = "vertex-maas")]
#[doc(hidden)]
pub use vertex::{
    VertexMaasProviderSettings, VertexPartnerProviderSettings, VertexXaiProvider,
    VertexXaiProviderSettings, create_google_vertex_maas, create_google_vertex_xai,
    google_vertex_maas, google_vertex_xai,
};
#[cfg(feature = "voyage-embedding")]
#[doc(hidden)]
pub use voyage::VoyageEmbeddingModel;
#[cfg(feature = "voyage-reranking")]
#[doc(hidden)]
pub use voyage::VoyageRerankingModel;
#[cfg(any(feature = "voyage-embedding", feature = "voyage-reranking"))]
#[doc(hidden)]
pub use voyage::{VoyageProvider, VoyageProviderSettings, create_voyage, voyage};

#[cfg(feature = "codex")]
#[doc(hidden)]
pub use codex::{
    CODEX_API_BASE_URL, CODEX_API_KEY_ENV_VAR, CODEX_OAUTH_TOKEN_URL, CODEX_SUBSCRIPTION_BASE_URL,
    CodexImageModel, CodexMode, CodexModel, CodexProvider, CodexProviderSettings, CodexTokens,
    codex, codex_refresh, codex_refresh_at, create_codex,
};
#[cfg(feature = "xai")]
#[doc(hidden)]
pub use xai::{
    XAIProvider, XAIProviderSettings, XaiResponsesModel, XaiSpeechModel, XaiTranscriptionModel,
    XaiVideoModel, create_xai, xai,
};

#[cfg(feature = "cartesia-speech")]
#[doc(hidden)]
pub use cartesia::CartesiaSpeechModel;
#[cfg(feature = "cartesia-transcription")]
#[doc(hidden)]
pub use cartesia::CartesiaTranscriptionModel;
#[cfg(any(feature = "cartesia-speech", feature = "cartesia-transcription"))]
#[doc(hidden)]
pub use cartesia::{CartesiaProvider, CartesiaProviderSettings, cartesia, create_cartesia};
#[cfg(feature = "elevenlabs-speech")]
#[doc(hidden)]
pub use elevenlabs::ElevenLabsSpeechModel;
#[cfg(feature = "elevenlabs-transcription")]
#[doc(hidden)]
pub use elevenlabs::ElevenLabsTranscriptionModel;
#[cfg(any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription"))]
#[doc(hidden)]
pub use elevenlabs::{
    ElevenLabsProvider, ElevenLabsProviderSettings, create_elevenlabs, elevenlabs,
};
#[cfg(feature = "huggingface")]
#[doc(hidden)]
pub use huggingface::{
    HuggingFaceProvider, HuggingFaceProviderSettings, HuggingFaceResponsesModel,
    create_huggingface, huggingface,
};
#[cfg(feature = "hume")]
#[doc(hidden)]
pub use hume::{HumeProvider, HumeProviderSettings, HumeSpeechModel, create_hume, hume};
#[cfg(feature = "lmnt")]
#[doc(hidden)]
pub use lmnt::{LMNTProvider, LMNTProviderSettings, LMNTSpeechModel, create_lmnt, lmnt};

#[cfg(feature = "assemblyai")]
#[doc(hidden)]
pub use assemblyai::{
    AssemblyAIProvider, AssemblyAIProviderSettings, AssemblyAITranscriptionModel, assemblyai,
    create_assemblyai,
};
#[cfg(feature = "deepgram")]
#[doc(hidden)]
pub use deepgram::{
    DeepgramProvider, DeepgramProviderSettings, DeepgramTranscriptionModel, create_deepgram,
    deepgram,
};
#[cfg(feature = "fal-image")]
#[doc(hidden)]
pub use fal::FalImageModel;
#[cfg(feature = "fal-transcription")]
#[doc(hidden)]
pub use fal::FalTranscriptionModel;
#[cfg(feature = "fal-video")]
#[doc(hidden)]
pub use fal::FalVideoModel;
#[cfg(any(
    feature = "fal-image",
    feature = "fal-video",
    feature = "fal-transcription"
))]
#[doc(hidden)]
pub use fal::{FalProvider, FalProviderSettings, create_fal, fal};

// Image-only provider re-exports.
#[cfg(feature = "black-forest-labs")]
#[doc(hidden)]
pub use black_forest_labs::{
    BlackForestLabsImageModel, BlackForestLabsProvider, BlackForestLabsProviderSettings,
    black_forest_labs, create_black_forest_labs,
};
#[cfg(feature = "gladia")]
#[doc(hidden)]
pub use gladia::{
    GladiaProvider, GladiaProviderSettings, GladiaTranscriptionModel, create_gladia, gladia,
};
#[cfg(feature = "klingai")]
#[doc(hidden)]
pub use klingai::{
    KlingAIProvider, KlingAIProviderSettings, KlingAIVideoModel, create_klingai, klingai,
};
#[cfg(feature = "luma")]
#[doc(hidden)]
pub use luma::{LumaImageModel, LumaProvider, LumaProviderSettings, create_luma, luma};
#[cfg(feature = "minimax-image")]
#[doc(hidden)]
pub use minimax::MiniMaxImageModel;
#[cfg(feature = "minimax-video")]
#[doc(hidden)]
pub use minimax::MiniMaxVideoModel;
#[cfg(any(feature = "minimax-image", feature = "minimax-video"))]
#[doc(hidden)]
pub use minimax::{MiniMaxProvider, MiniMaxProviderSettings, create_minimax, minimax};
#[cfg(feature = "prodia-image")]
#[doc(hidden)]
pub use prodia::ProdiaImageModel;
#[cfg(feature = "prodia-video")]
#[doc(hidden)]
pub use prodia::ProdiaVideoModel;
#[cfg(any(feature = "prodia-image", feature = "prodia-video"))]
#[doc(hidden)]
pub use prodia::{ProdiaProvider, ProdiaProviderSettings, create_prodia, prodia};
#[cfg(feature = "replicate-image")]
#[doc(hidden)]
pub use replicate::ReplicateImageModel;
#[cfg(feature = "replicate-video")]
#[doc(hidden)]
pub use replicate::ReplicateVideoModel;
#[cfg(any(feature = "replicate-image", feature = "replicate-video"))]
#[doc(hidden)]
pub use replicate::{ReplicateProvider, ReplicateProviderSettings, create_replicate, replicate};
#[cfg(feature = "revai")]
#[doc(hidden)]
pub use revai::{
    RevaiProvider, RevaiProviderSettings, RevaiTranscriptionModel, create_revai, revai,
};

#[cfg(feature = "open-responses")]
#[doc(hidden)]
pub use open_responses::{
    OpenResponsesModel, OpenResponsesProvider, OpenResponsesProviderSettings, create_open_responses,
};

// Modality-specific providers (non-language, e.g. rerank-only).
#[cfg(feature = "jina-ai")]
pub use aimux_search::jina_ai;
#[cfg(feature = "jina-ai")]
#[doc(hidden)]
pub use jina_ai::{
    JinaAiProvider, JinaAiProviderSettings, JinaAiRerankingModel, create_jina_ai, jina_ai,
};

// AWS Polly speech (TTS) provider — SigV4 authenticated, speech modality only.
#[cfg(feature = "aws-polly")]
pub use aimux_audio::aws_polly;
#[cfg(feature = "aws-polly")]
#[doc(hidden)]
pub use aws_polly::{
    AwsPollyProvider, AwsPollyProviderSettings, AwsPollySpeechModel, aws_polly, create_aws_polly,
};

// Recraft image provider (OpenAI Images-compatible + Recraft extension fields).
#[cfg(feature = "recraft")]
pub use aimux_media::recraft;
#[cfg(feature = "recraft")]
#[doc(hidden)]
pub use recraft::{
    RecraftImageModel, RecraftProvider, RecraftProviderSettings, create_recraft, recraft,
};

// Stability image provider (image modality only).
#[cfg(feature = "stability")]
pub use aimux_media::stability;
#[cfg(feature = "stability")]
#[doc(hidden)]
pub use stability::{
    StabilityImageModel, StabilityProvider, StabilityProviderSettings, create_stability, stability,
};

// Video-only provider (runwayml).
#[cfg(feature = "runwayml")]
pub use aimux_media::runwayml;
#[cfg(feature = "runwayml")]
#[doc(hidden)]
pub use runwayml::{
    RunwaymlProvider, RunwaymlProviderSettings, RunwaymlVideoModel, create_runwayml, runwayml,
};

// Search and decision provider (parallel_ai).
#[cfg(any(feature = "parallel-ai-search", feature = "parallel-ai-decision"))]
pub use aimux_search::parallel_ai;
#[cfg(feature = "parallel-ai-search")]
#[doc(hidden)]
pub use parallel_ai::ParallelAiSearchModel;
#[cfg(any(feature = "parallel-ai-search", feature = "parallel-ai-decision"))]
#[doc(hidden)]
pub use parallel_ai::{
    ParallelAiProvider, ParallelAiProviderSettings, create_parallel_ai, parallel_ai,
};
#[cfg(feature = "parallel-ai-decision")]
#[doc(hidden)]
pub use parallel_ai::{
    ParallelCitation, ParallelDecisionModel, ParallelDecisionModelId, ParallelDecisionModelOptions,
    ParallelDecisionProviderMetadata, parallel_model_capabilities,
};

// Search-only providers (web search modality).
#[cfg(feature = "dataforseo")]
pub use aimux_search::dataforseo;
#[cfg(feature = "exa-ai")]
pub use aimux_search::exa_ai;
#[cfg(feature = "firecrawl")]
pub use aimux_search::firecrawl;
#[cfg(feature = "google-pse")]
pub use aimux_search::google_pse;
#[cfg(feature = "linkup")]
pub use aimux_search::linkup;
#[cfg(feature = "searxng")]
pub use aimux_search::searxng;
#[cfg(feature = "serper")]
pub use aimux_search::serper;
#[cfg(feature = "tavily")]
pub use aimux_search::tavily;
#[cfg(feature = "tinyfish")]
pub use aimux_search::tinyfish;
#[cfg(feature = "you-com")]
pub use aimux_search::you_com;

#[cfg(feature = "dataforseo")]
#[doc(hidden)]
pub use dataforseo::{
    DataforseoProvider, DataforseoProviderSettings, DataforseoSearchModel, create_dataforseo,
    dataforseo,
};
#[cfg(feature = "exa-ai")]
#[doc(hidden)]
pub use exa_ai::{ExaAiProvider, ExaAiProviderSettings, ExaAiSearchModel, create_exa_ai, exa_ai};
#[cfg(feature = "firecrawl")]
#[doc(hidden)]
pub use firecrawl::{
    FirecrawlProvider, FirecrawlProviderSettings, FirecrawlSearchModel, create_firecrawl, firecrawl,
};
#[cfg(feature = "google-pse")]
#[doc(hidden)]
pub use google_pse::{
    GooglePseProvider, GooglePseProviderSettings, GooglePseSearchModel, create_google_pse,
    google_pse,
};
#[cfg(feature = "linkup")]
#[doc(hidden)]
pub use linkup::{
    LinkupProvider, LinkupProviderSettings, LinkupSearchModel, create_linkup, linkup,
};
#[cfg(feature = "searxng")]
#[doc(hidden)]
pub use searxng::{
    SearxngProvider, SearxngProviderSettings, SearxngSearchModel, create_searxng, searxng,
};
#[cfg(feature = "serper")]
#[doc(hidden)]
pub use serper::{
    SerperProvider, SerperProviderSettings, SerperSearchModel, create_serper, serper,
};
#[cfg(feature = "tavily")]
#[doc(hidden)]
pub use tavily::{
    TavilyProvider, TavilyProviderSettings, TavilySearchModel, create_tavily, tavily,
};
#[cfg(feature = "tinyfish")]
#[doc(hidden)]
pub use tinyfish::{
    TinyfishProvider, TinyfishProviderSettings, TinyfishSearchModel, create_tinyfish, tinyfish,
};
#[cfg(feature = "you-com")]
#[doc(hidden)]
pub use you_com::{
    YouComProvider, YouComProviderSettings, YouComSearchModel, create_you_com, you_com,
};

pub use aimux_provider_utils::provider_support::decision::DecisionProbabilitySource;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use aimux_provider_utils::test_support;
