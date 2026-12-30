//! # aimux-providers
//!
//! LLM provider implementations for aimux.
//!
//! Provider factories implement `aimux_provider::Provider`.

#[doc(hidden)]
pub use aimux_provider_utils::{impl_modality_provider, impl_single_modality_provider};

pub use preset::{AuthMode, MediaOverlayKind, PresetDescriptor, PresetEntry, PresetSettings};

pub mod catalogue;
pub use catalogue::{Catalogue, get_model_specs};

pub mod anthropic;
pub mod anthropic_aws;
pub mod azure;
pub mod bedrock;
pub mod cohere;
mod config_loader;
pub mod deepseek;
mod default_providers;
pub mod google;
pub mod groq;
pub mod jev;
pub use jev as typesafe;
pub use jev::{
    JevConfig, JevDecisionModel, JevProvider, TypeSafeAiDecisionModel, TypeSafeAiProvider,
    TypeSafeAiProviderSettings, create_typesafe_ai, typesafe_ai,
};
pub mod mistral;
mod offline;
pub use aimux_provider_utils::catalog::exchange_policy::{exchange_policy, offline_provider_name};
pub use offline::{
    OFFLINE_API_KEY, create_offline_provider, is_known_provider, is_offline_provider_supported,
    offline_provider_names,
};
pub mod openai;
pub mod openai_compatible;
pub use aimux_provider_utils::catalog::{package_descriptor, package_descriptors, package_ids};
pub use config_loader::{
    CodexModeSpec, EnvLookupPolicy, ProviderConfigDocument, ProviderConfigSettings,
    ProviderEntrySpec, provider_from_config, provider_from_config_with_policy,
    provider_from_config_with_transport, providers_from_config, providers_from_config_with_policy,
};
pub use default_providers::{
    create_provider, default_providers, provider_api_key_env, provider_default_base_url,
    provider_names, provider_reads_ambient_credentials,
};
pub mod preset;
mod shared;
pub mod vertex;
pub mod voyage;

pub mod codex;
pub mod xai;

pub mod huggingface;

// Speech-only providers (TTS).
pub mod cartesia;
pub mod elevenlabs;
pub mod hume;
pub mod lmnt;

// Transcription-only providers (STT).
pub mod assemblyai;
pub mod deepgram;
pub mod fal;
pub mod gladia;
pub mod revai;

// Image-only providers.
pub mod black_forest_labs;
pub mod luma;
pub mod prodia;
pub mod replicate;

// Native image and video protocols.
pub mod bytedance;

// Video-only providers.
pub mod klingai;

// Image and video media providers (text models stay on the registry rows).
pub mod minimax;

// Generic Responses API wrapper.
pub mod open_responses;

pub use anthropic::{
    AnthropicMessagesModel, AnthropicProvider, AnthropicProviderSettings, create_anthropic,
};
pub use anthropic_aws::{
    AnthropicAwsAuth, AnthropicAwsProvider, AnthropicAwsProviderSettings, create_anthropic_aws,
};
pub use azure::{
    AzureChatModel, AzureOpenAIProvider, AzureOpenAIProviderSettings, AzureOpenAITools,
    AzureResponsesModel, azure, create_azure,
};
pub use bedrock::{
    AmazonBedrockProvider, AmazonBedrockProviderSettings, BedrockEmbeddingModel, BedrockImageModel,
    BedrockModel, BedrockRerankingModel, amazon_bedrock, create_amazon_bedrock,
};
pub use bytedance::{
    ByteDanceImageModel, ByteDanceProvider, ByteDanceProviderSettings, ByteDanceVideoModel,
    bytedance, create_bytedance,
};
pub use cohere::{
    CohereEmbeddingModel, CohereModel, CohereProvider, CohereProviderSettings,
    CohereRerankingModel, cohere, create_cohere,
};
pub use google::{
    GoogleDecisionModel, GoogleDecisionResolution, GoogleEmbeddingModel, GoogleFiles,
    GoogleImageModel, GoogleImageSettings, GoogleModel, GoogleProvider, GoogleProviderSettings,
    GoogleSpeechModel, GoogleTranscriptionModel, GoogleVideoModel, create_google, google,
};
pub use mistral::{
    MistralEmbeddingModel, MistralModel, MistralProvider, MistralProviderSettings,
    MistralSpeechModel, MistralTranscriptionModel, create_mistral, mistral,
};
pub use openai::{
    OpenAIDecisionModel, OpenAIEmbeddingModel, OpenAIImageModel, OpenAIProvider,
    OpenAIProviderSettings, OpenAIResponsesModel, OpenAISpeechModel, OpenAITranscriptionModel,
    create_openai,
};
pub use vertex::{
    GoogleAuthOptions, GoogleAuthScopes, VertexAnthropicModel, VertexAnthropicProvider,
    VertexAnthropicProviderSettings, VertexDecisionModel, VertexEmbeddingModel, VertexImageModel,
    VertexMaasProviderSettings, VertexModel, VertexPartnerProviderSettings, VertexProvider,
    VertexProviderSettings, VertexTranscriptionModel, VertexVideoModel, VertexXaiProvider,
    VertexXaiProviderSettings, create_google_vertex, create_google_vertex_anthropic,
    create_google_vertex_maas, create_google_vertex_xai, google_vertex, google_vertex_anthropic,
    google_vertex_maas, google_vertex_xai,
};
pub use voyage::{
    VoyageEmbeddingModel, VoyageProvider, VoyageProviderSettings, VoyageRerankingModel,
    create_voyage, voyage,
};

pub use codex::{
    CODEX_API_BASE_URL, CODEX_API_KEY_ENV_VAR, CODEX_OAUTH_TOKEN_URL, CODEX_SUBSCRIPTION_BASE_URL,
    CodexImageModel, CodexMode, CodexModel, CodexProvider, CodexProviderSettings, CodexTokens,
    codex, codex_refresh, codex_refresh_at, create_codex,
};
pub use xai::{
    XAIProvider, XAIProviderSettings, XaiResponsesModel, XaiSpeechModel, XaiTranscriptionModel,
    XaiVideoModel, create_xai, xai,
};

pub use cartesia::{
    CartesiaProvider, CartesiaProviderSettings, CartesiaSpeechModel, CartesiaTranscriptionModel,
    cartesia, create_cartesia,
};
pub use elevenlabs::{
    ElevenLabsProvider, ElevenLabsProviderSettings, ElevenLabsSpeechModel,
    ElevenLabsTranscriptionModel, create_elevenlabs, elevenlabs,
};
pub use huggingface::{
    HuggingFaceProvider, HuggingFaceProviderSettings, HuggingFaceResponsesModel,
    create_huggingface, huggingface,
};
pub use hume::{HumeProvider, HumeProviderSettings, HumeSpeechModel, create_hume, hume};
pub use lmnt::{LMNTProvider, LMNTProviderSettings, LMNTSpeechModel, create_lmnt, lmnt};

pub use assemblyai::{
    AssemblyAIProvider, AssemblyAIProviderSettings, AssemblyAITranscriptionModel, assemblyai,
    create_assemblyai,
};
pub use deepgram::{
    DeepgramProvider, DeepgramProviderSettings, DeepgramTranscriptionModel, create_deepgram,
    deepgram,
};
pub use fal::{
    FalImageModel, FalProvider, FalProviderSettings, FalTranscriptionModel, FalVideoModel,
    create_fal, fal,
};

// Image-only provider re-exports.
pub use black_forest_labs::{
    BlackForestLabsImageModel, BlackForestLabsProvider, BlackForestLabsProviderSettings,
    black_forest_labs, create_black_forest_labs,
};
pub use gladia::{
    GladiaProvider, GladiaProviderSettings, GladiaTranscriptionModel, create_gladia, gladia,
};
pub use klingai::{
    KlingAIProvider, KlingAIProviderSettings, KlingAIVideoModel, create_klingai, klingai,
};
pub use luma::{LumaImageModel, LumaProvider, LumaProviderSettings, create_luma, luma};
pub use minimax::{
    MiniMaxImageModel, MiniMaxProvider, MiniMaxProviderSettings, MiniMaxVideoModel, create_minimax,
    minimax,
};
pub use prodia::{
    ProdiaImageModel, ProdiaProvider, ProdiaProviderSettings, ProdiaVideoModel, create_prodia,
    prodia,
};
pub use replicate::{
    ReplicateImageModel, ReplicateProvider, ReplicateProviderSettings, ReplicateVideoModel,
    create_replicate, replicate,
};
pub use revai::{
    RevaiProvider, RevaiProviderSettings, RevaiTranscriptionModel, create_revai, revai,
};

pub use open_responses::{
    OpenResponsesModel, OpenResponsesProvider, OpenResponsesProviderSettings, create_open_responses,
};

// Modality-specific providers (non-language, e.g. rerank-only).
pub mod jina_ai;
pub use jina_ai::{
    JinaAiProvider, JinaAiProviderSettings, JinaAiRerankingModel, create_jina_ai, jina_ai,
};

// AWS Polly speech (TTS) provider — SigV4 authenticated, speech modality only.
pub mod aws_polly;
pub use aws_polly::{
    AwsPollyProvider, AwsPollyProviderSettings, AwsPollySpeechModel, aws_polly, create_aws_polly,
};

// Recraft image provider (OpenAI Images-compatible + Recraft extension fields).
pub mod recraft;
pub use recraft::{
    RecraftImageModel, RecraftProvider, RecraftProviderSettings, create_recraft, recraft,
};

// Stability image provider (image modality only).
pub mod stability;
pub use stability::{
    StabilityImageModel, StabilityProvider, StabilityProviderSettings, create_stability, stability,
};

// Video-only provider (runwayml).
pub mod runwayml;
pub use runwayml::{
    RunwaymlProvider, RunwaymlProviderSettings, RunwaymlVideoModel, create_runwayml, runwayml,
};

// Search and decision provider (parallel_ai).
pub mod parallel_ai;
pub use parallel_ai::{
    ParallelAiProvider, ParallelAiProviderSettings, ParallelAiSearchModel, ParallelCitation,
    ParallelDecisionModel, ParallelDecisionModelId, ParallelDecisionModelOptions,
    ParallelDecisionProviderMetadata, create_parallel_ai, parallel_ai, parallel_model_capabilities,
};

// Search-only providers (web search modality).
pub mod dataforseo;
pub mod exa_ai;
pub mod firecrawl;
pub mod google_pse;
pub mod linkup;
pub mod searxng;
pub mod serper;
pub mod tavily;
pub mod tinyfish;
pub mod you_com;

pub use dataforseo::{
    DataforseoProvider, DataforseoProviderSettings, DataforseoSearchModel, create_dataforseo,
    dataforseo,
};
pub use exa_ai::{ExaAiProvider, ExaAiProviderSettings, ExaAiSearchModel, create_exa_ai, exa_ai};
pub use firecrawl::{
    FirecrawlProvider, FirecrawlProviderSettings, FirecrawlSearchModel, create_firecrawl, firecrawl,
};
pub use google_pse::{
    GooglePseProvider, GooglePseProviderSettings, GooglePseSearchModel, create_google_pse,
    google_pse,
};
pub use linkup::{
    LinkupProvider, LinkupProviderSettings, LinkupSearchModel, create_linkup, linkup,
};
pub use searxng::{
    SearxngProvider, SearxngProviderSettings, SearxngSearchModel, create_searxng, searxng,
};
pub use serper::{
    SerperProvider, SerperProviderSettings, SerperSearchModel, create_serper, serper,
};
pub use tavily::{
    TavilyProvider, TavilyProviderSettings, TavilySearchModel, create_tavily, tavily,
};
pub use tinyfish::{
    TinyfishProvider, TinyfishProviderSettings, TinyfishSearchModel, create_tinyfish, tinyfish,
};
pub use you_com::{
    YouComProvider, YouComProviderSettings, YouComSearchModel, create_you_com, you_com,
};

pub use aimux_provider_utils::provider_support::decision::DecisionProbabilitySource;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use aimux_provider_utils::test_support;
