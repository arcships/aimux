//! OpenAI internal exports (`@ai-sdk/openai/internal`, `src/internal/index.ts`),
//! used by `azure` and `codex`.

pub(crate) use super::OpenAIResponsesModel;
pub(crate) use super::config::{OpenAIModelConfig, supported_urls};
pub(crate) use super::error::openai_failed_response_handler;
pub(crate) use super::responses::ResponsesNamespace;

#[cfg(feature = "azure")]
pub(crate) use super::chat::chat_language_model_options::{ChatOptionsProfile, parse_chat_options};
#[cfg(feature = "azure")]
pub(crate) use super::config::{BaseUrlInfo, OpenAIUrl, UrlRules, set_query_param};
#[cfg(feature = "azure")]
pub(crate) use super::responses::ResponsesProfile;
#[cfg(feature = "azure")]
pub(crate) use super::tools::{
    CodeInterpreterArgs, FileSearchArgs, ImageGenerationArgs, WebSearchArgs, WebSearchPreviewArgs,
    code_interpreter, file_search, image_generation, web_search, web_search_preview,
};
#[cfg(all(test, feature = "azure"))]
pub(crate) use super::tools::{
    ComparisonOperator, FileSearchFilter, FileSearchFilterValue, FileSearchRanking,
    ImageOutputFormat, ImageQuality,
};
#[cfg(feature = "azure")]
pub(crate) use super::{
    OpenAIEmbeddingModel, OpenAIImageModel, OpenAIModel, OpenAISpeechModel,
    OpenAITranscriptionModel,
};

#[cfg(feature = "codex")]
pub(crate) use super::image::image_model::{
    extract_images as extract_image_outputs, extract_provider_metadata as extract_image_metadata,
    extract_usage as extract_image_usage,
};
#[cfg(feature = "codex")]
pub(crate) use super::provider::list_models_once;
#[cfg(feature = "codex")]
pub(crate) use super::responses::{
    build_responses_request_body,
    responses_language_model::{
        build_responses_event_stream_with_raw, build_responses_generate_result,
    },
};
