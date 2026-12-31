//! Default endpoints, credential environment variables and protocol package IDs.

pub mod anthropic {
    pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
    pub const API_KEY_ENV_VAR: &str = "ANTHROPIC_API_KEY";
    pub const BASE_URL_ENV_VAR: &str = "ANTHROPIC_BASE_URL";
}

pub mod anthropic_aws {
    pub const API_KEY_ENV_VAR: &str = "ANTHROPIC_AWS_API_KEY";
    pub const WORKSPACE_ID_ENV_VAR: &str = "ANTHROPIC_AWS_WORKSPACE_ID";
}

pub mod assemblyai {
    pub const DEFAULT_BASE_URL: &str = "https://api.assemblyai.com";
    pub const API_KEY_ENV_VAR: &str = "ASSEMBLYAI_API_KEY";
}

pub mod aws {
    pub const REGION_ENV_VAR: &str = "AWS_REGION";
    pub const ACCESS_KEY_ID_ENV_VAR: &str = "AWS_ACCESS_KEY_ID";
    pub const SECRET_ACCESS_KEY_ENV_VAR: &str = "AWS_SECRET_ACCESS_KEY";
    pub const SESSION_TOKEN_ENV_VAR: &str = "AWS_SESSION_TOKEN";
}

pub mod azure {
    pub const API_KEY_ENV_VAR: &str = "AZURE_API_KEY";
    /// The environment variable Azure reads its resource name from.
    pub const AZURE_RESOURCE_NAME_ENV_VAR: &str = "AZURE_RESOURCE_NAME";
}

pub mod bedrock {
    pub const BEARER_TOKEN_ENV_VAR: &str = "AWS_BEARER_TOKEN_BEDROCK";
    pub const RUNTIME_ENDPOINT_ENV_VAR: &str = "AWS_ENDPOINT_URL_BEDROCK_RUNTIME";
    pub const AGENT_RUNTIME_ENDPOINT_ENV_VAR: &str = "AWS_ENDPOINT_URL_BEDROCK_AGENT_RUNTIME";
}

pub mod black_forest_labs {
    pub const DEFAULT_BASE_URL: &str = "https://api.bfl.ai";
    pub const API_KEY_ENV_VAR: &str = "BFL_API_KEY";
}

pub mod bytedance {
    pub const DEFAULT_BASE_URL: &str = "https://ark.cn-beijing.volces.com/api/v3";
    pub const API_KEY_ENV_VAR: &str = "ARK_API_KEY";
}

pub mod cartesia {
    pub const DEFAULT_BASE_URL: &str = "https://api.cartesia.ai";
    pub const API_KEY_ENV_VAR: &str = "CARTESIA_API_KEY";
}

pub mod codex {
    /// OAuth token endpoint for `codex_refresh` (RFC-0018 §2 V3).
    pub const CODEX_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
    /// Default API-key base URL (official OpenAI Responses endpoint).
    pub const CODEX_API_BASE_URL: &str = super::openai::DEFAULT_BASE_URL;
    /// Default subscription base URL (undocumented ChatGPT backend endpoint). The
    /// Responses path is appended, giving `https://chatgpt.com/backend-api/codex/responses`
    /// (the endpoint the `chatgpt` cassettes record).
    pub const CODEX_SUBSCRIPTION_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
    /// Environment variable the API-key mode reads when no key is given.
    pub const CODEX_API_KEY_ENV_VAR: &str = "CODEX_API_KEY";
}

pub mod cohere {
    pub const DEFAULT_BASE_URL: &str = "https://api.cohere.com/v2";
    pub const API_KEY_ENV_VAR: &str = "COHERE_API_KEY";
}

pub mod dataforseo {
    pub const DEFAULT_BASE_URL: &str = "https://api.dataforseo.com";
    pub const LOGIN_ENV_VAR: &str = "DATAFORSEO_LOGIN";
    pub const PASSWORD_ENV_VAR: &str = "DATAFORSEO_PASSWORD";
}

pub mod deepgram {
    pub const DEFAULT_BASE_URL: &str = "https://api.deepgram.com";
    pub const API_KEY_ENV_VAR: &str = "DEEPGRAM_API_KEY";
}

pub mod deepseek {
    pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
    pub const API_KEY_ENV_VAR: &str = "DEEPSEEK_API_KEY";
}

pub mod elevenlabs {
    pub const DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
    pub const API_KEY_ENV_VAR: &str = "ELEVENLABS_API_KEY";
}

pub mod exa_ai {
    pub const DEFAULT_BASE_URL: &str = "https://api.exa.ai";
    pub const API_KEY_ENV_VAR: &str = "EXA_API_KEY";
}

pub mod fal {
    /// The default `base_url` (`createFal`'s `defaultBaseURL`). Upstream uses it
    /// for the image model; the transcription and video models hard-code the
    /// queue host themselves (see [`DEFAULT_QUEUE_BASE_URL`]).
    pub const DEFAULT_BASE_URL: &str = "https://fal.run";
    /// The host the transcription and video models talk to, which upstream
    /// hard-codes in `fal-transcription-model.ts` and `fal-video-model.ts`
    /// rather than reading `baseURL`.
    pub const DEFAULT_QUEUE_BASE_URL: &str = "https://queue.fal.run";
    pub const API_KEY_ENV_VAR: &str = "FAL_KEY";
}

pub mod firecrawl {
    pub const DEFAULT_BASE_URL: &str = "https://api.firecrawl.dev";
    pub const API_KEY_ENV_VAR: &str = "FIRECRAWL_API_KEY";
}

pub mod gladia {
    pub const DEFAULT_BASE_URL: &str = "https://api.gladia.io";
    pub const API_KEY_ENV_VAR: &str = "GLADIA_API_KEY";
}

pub mod google {
    pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
    pub const API_KEY_ENV_VAR: &str = "GOOGLE_GENERATIVE_AI_API_KEY";
}

pub mod google_pse {
    pub const DEFAULT_BASE_URL: &str = "https://www.googleapis.com/customsearch/v1";
    pub const API_KEY_ENV_VAR: &str = "GOOGLE_API_KEY";
    pub const CX_ENV_VAR: &str = "GOOGLE_CSE_ID";
}

pub mod groq {
    pub const DEFAULT_BASE_URL: &str = "https://api.groq.com/openai/v1";
    pub const API_KEY_ENV_VAR: &str = "GROQ_API_KEY";
}

pub mod huggingface {
    pub const DEFAULT_BASE_URL: &str = "https://router.huggingface.co/v1";
    pub const API_KEY_ENV_VAR: &str = "HUGGINGFACE_API_KEY";
}

pub mod hume {
    pub const DEFAULT_BASE_URL: &str = "https://api.hume.ai";
    pub const API_KEY_ENV_VAR: &str = "HUME_API_KEY";
}

pub mod jev {
    pub const API_KEY_ENV_VAR: &str = "TYPESAFE_AI_API_KEY";
    pub const LEGACY_API_KEY_ENV_VAR: &str = "TYPESAFE_API_KEY";
    pub const BASE_URL_ENV_VAR: &str = "TYPESAFE_AI_BASE_URL";
    pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1";
    pub const DEFAULT_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
}

pub mod jina_ai {
    pub const DEFAULT_BASE_URL: &str = "https://api.jina.ai";
    pub const API_KEY_ENV_VAR: &str = "JINA_AI_API_KEY";
}

pub mod klingai {
    pub const DEFAULT_BASE_URL: &str = "https://api.klingai.com";
    pub const API_KEY_ENV_VAR: &str = "KLINGAI_API_KEY";
}

pub mod linkup {
    pub const DEFAULT_BASE_URL: &str = "https://api.linkup.so";
    pub const API_KEY_ENV_VAR: &str = "LINKUP_API_KEY";
}

pub mod lmnt {
    pub const DEFAULT_BASE_URL: &str = "https://api.lmnt.com";
    pub const API_KEY_ENV_VAR: &str = "LMNT_API_KEY";
}

pub mod luma {
    pub const DEFAULT_BASE_URL: &str = "https://api.lumalabs.ai";
    pub const API_KEY_ENV_VAR: &str = "LUMA_API_KEY";
}

pub mod minimax {
    /// The international endpoint.
    pub const DEFAULT_BASE_URL: &str = "https://api.minimax.io";
    /// The China endpoint every China host spelling is normalized to.
    pub const MINIMAX_CN_BASE_URL: &str = "https://api.minimax.cn";
    pub const API_KEY_ENV_VAR: &str = "MINIMAX_API_KEY";
}

pub mod mistral {
    pub const DEFAULT_BASE_URL: &str = "https://api.mistral.ai/v1";
    pub const API_KEY_ENV_VAR: &str = "MISTRAL_API_KEY";
}

pub mod open_responses {
    /// The package id of the generic Responses API protocol package.
    pub const PACKAGE_ID: &str = "open_responses";
}

pub mod openai {
    pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
    pub const API_KEY_ENV_VAR: &str = "OPENAI_API_KEY";
    pub const BASE_URL_ENV_VAR: &str = "OPENAI_BASE_URL";
}

pub mod openai_compatible {
    /// The package id of the OpenAI-compatible protocol package.
    pub const PACKAGE_ID: &str = "openai_compatible";
}

pub mod parallel_ai {
    /// Default Parallel Search base URL (`POST {base_url}/v1/search`).
    pub const DEFAULT_SEARCH_BASE_URL: &str = "https://api.parallel.ai";
    /// Default Parallel Decisions API root (`POST {base_url}/decisions`), matching
    /// `@ai-sdk/parallel@3.0.26`.
    pub const DEFAULT_DECISIONS_BASE_URL: &str = "https://api.parallel.ai/v1";
    /// Package descriptor default base URL (`default_method = SearchModel`).
    pub const DEFAULT_BASE_URL: &str = DEFAULT_SEARCH_BASE_URL;
    pub const API_KEY_ENV_VAR: &str = "PARALLEL_API_KEY";
}

pub mod prodia {
    pub const DEFAULT_BASE_URL: &str = "https://prodia.com/api";
    pub const API_KEY_ENV_VAR: &str = "PRODIA_API_KEY";
}

pub mod recraft {
    pub const DEFAULT_BASE_URL: &str = "https://external.api.recraft.ai/v1";
    pub const API_KEY_ENV_VAR: &str = "RECRAFT_API_TOKEN";
}

pub mod replicate {
    pub const DEFAULT_BASE_URL: &str = "https://api.replicate.com/v1";
    pub const API_KEY_ENV_VAR: &str = "REPLICATE_API_TOKEN";
}

pub mod revai {
    pub const DEFAULT_BASE_URL: &str = "https://api.rev.ai";
    pub const API_KEY_ENV_VAR: &str = "REVAI_API_KEY";
}

pub mod runwayml {
    pub const DEFAULT_BASE_URL: &str = "https://api.dev.runwayml.com";
    pub const API_KEY_ENV_VAR: &str = "RUNWAYML_API_SECRET";
}

pub mod searxng {
    pub const BASE_URL_ENV_VAR: &str = "SEARXNG_URL";
}

pub mod serper {
    pub const DEFAULT_BASE_URL: &str = "https://google.serper.dev";
    pub const API_KEY_ENV_VAR: &str = "SERPER_API_KEY";
}

pub mod stability {
    pub const DEFAULT_BASE_URL: &str = "https://api.stability.ai";
    pub const API_KEY_ENV_VAR: &str = "STABILITY_API_KEY";
}

pub mod tavily {
    pub const DEFAULT_BASE_URL: &str = "https://api.tavily.com";
    pub const API_KEY_ENV_VAR: &str = "TAVILY_API_KEY";
}

pub mod tinyfish {
    pub const DEFAULT_BASE_URL: &str = "https://api.search.tinyfish.ai";
    pub const API_KEY_ENV_VAR: &str = "TINYFISH_API_KEY";
}

pub mod vertex {
    pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
    /// The Express-mode base URL.
    pub const EXPRESS_MODE_BASE_URL: &str =
        "https://aiplatform.googleapis.com/v1/publishers/google";
    pub const API_KEY_ENV_VAR: &str = "GOOGLE_VERTEX_API_KEY";
    pub const ACCESS_TOKEN_ENV_VAR: &str = "GOOGLE_VERTEX_ACCESS_TOKEN";
    pub const PROJECT_ENV_VAR: &str = "GOOGLE_VERTEX_PROJECT";
    pub const LOCATION_ENV_VAR: &str = "GOOGLE_VERTEX_LOCATION";
}

pub mod voyage {
    pub const DEFAULT_BASE_URL: &str = "https://api.voyageai.com/v1";
    pub const API_KEY_ENV_VAR: &str = "VOYAGE_API_KEY";
}

pub mod xai {
    pub const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";
    pub const API_KEY_ENV_VAR: &str = "XAI_API_KEY";
}

pub mod you_com {
    pub const DEFAULT_BASE_URL: &str = "https://ydc-index.io";
    pub const API_KEY_ENV_VAR: &str = "YDC_API_KEY";
}
