//! # aimux-core
//!
//! Core abstractions for the aimux toolkit.
//!
//! Architecture (aligned with Vercel AI SDK V4):
//!
//! ```text
//!   User-facing API          Provider-facing trait
//!   ──────────────           ─────────────────────
//!   generate_text()  ──►     LanguageModel::do_generate()
//!   stream_text()    ──►     LanguageModel::do_stream()
//!   embed()          ──►     EmbeddingModel::do_embed()
//!   generate_image() ──►     ImageModel::do_generate()
//!   ...              ──►     ...
//! ```
//!
//! Users call the free operation functions; providers implement the `do_*`
//! methods that perform one provider attempt.

mod abort_signal;
pub mod composite;
pub mod content;
pub mod decide;
pub mod decision_model;
mod decision_replay;
pub mod download;
#[doc(hidden)]
pub mod download_guard;
pub mod embed;
pub mod embedding_model;
pub mod error;
pub mod files_model;
pub mod generate;
pub mod generate_image;
pub mod generate_object;
pub mod generate_speech;
pub mod generate_text;
pub mod generate_video;
pub mod image_model;
pub mod image_model_middleware;
pub mod json_repair;
pub mod language_model;
pub mod language_model_message;
pub mod language_model_middleware;
pub mod math;
pub mod message;
pub mod middleware;
pub mod model_catalogue;
pub mod openai_output;
pub mod operation;
pub mod options;
pub mod prompt;
pub mod provider;
pub mod recording;
pub mod registry;
pub mod replay;
pub mod rerank;
pub mod reranking_model;
pub mod result;
mod schema_validator;
pub mod search;
pub mod search_model;
pub mod session;
pub mod shared;
pub mod skills_model;
pub mod speech_model;
pub mod stream_part;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod timestamp;
pub mod tool;
pub mod trace;
pub mod transcribe;
pub mod transcription_model;
pub mod types;
pub mod util;
pub mod video_model;
pub mod wire;

pub use composite::{moa, router};
pub(crate) use generate_text::to_response_messages as response_messages;
pub use generate_text::{output, parse_tool_call, step_result};
pub use registry::{custom_provider, provider_registry, wrap_provider};
pub use util::retry;

/// Convenience re-exports.
pub mod prelude {
    pub use crate::abort_signal::AbortSignal;
    pub use crate::composite::ChildModel;
    pub use crate::content::{
        AssistantContentPart, ToolContentPart, ToolResultContentPart, ToolResultOutput,
        ToolResultPart, UserContentPart,
    };
    pub use crate::decision_model::{
        DecideOptions, DecideResult, DecideUsage, DecisionAnswer, DecisionBooleanCriteria,
        DecisionCallOptions, DecisionInput, DecisionModel, DecisionQuestion, DecisionQuestionType,
        DecisionQuestions, DecisionResult, DecisionRounding, DecisionUsage, decide,
    };
    pub use crate::embedding_model::{
        EmbeddingCallOptions, EmbeddingModel, EmbeddingResult, embed,
    };
    pub use crate::error::{AiMuxError, ApiCallError, ApiCallErrorOrigin};
    pub use crate::files_model::{Files, UploadFileCallOptions, UploadFileResult};
    #[allow(deprecated)]
    pub use crate::generate::generate_object;
    pub use crate::generate::{
        GenerateObjectResponse, GenerateObjectResult, GenerateTextOptions, GenerateTextResult,
        IncludeOptions, StreamTextResult, generate_text, generate_text_as_openai,
        generate_text_result_to_chat_completion, stream_text, stream_text_as_openai,
    };
    pub use crate::image_model::{ImageCallOptions, ImageModel, ImageResult, generate_image};
    pub use crate::image_model_middleware::{ImageModelMiddleware, wrap_image_model};
    pub use crate::language_model::{LanguageModel, SupportedUrls};
    pub use crate::language_model_message::LanguageModelPrompt;
    pub use crate::language_model_middleware::{
        LanguageModelMiddleware, LanguageModelOperation, wrap_language_model,
    };
    pub use crate::message::{
        AssistantContent, ModelMessage, ModelPrompt, ToolContent, UserContent,
    };
    pub use crate::moa::{MoaConfig, MoaFailMode, MoaModel};
    pub use crate::model_catalogue::{
        CatalogueSource, Modality, ModelCapabilities, ModelCost, ModelLimits, ModelModalities,
        ModelSpec, ModelType, ReasoningMode, ReasoningSpec, ReasoningVisibility, RuntimeModel,
    };
    pub use crate::openai_output::{
        ChatCompletion, ChatCompletionChunk, ChatCompletionStream, DONE_FRAME, OpenAiStreamOptions,
        ResponseIdentity, encode_chunk_sse, to_chat_completion, to_chat_completion_stream,
        to_chat_completion_stream_with_identity,
    };
    pub use crate::options::{CallOptions, LanguageModelV4ToolChoice, ResponseFormat};
    pub use crate::output::Output;
    pub use crate::parse_tool_call::{
        RepairToolCall, ToolCallRepair, ToolCallRepairContext, ToolCallRepairReply,
        apply_tool_call_repair, apply_tool_call_repair_to_result, tool_call_repair_context,
        tool_call_repair_inputs,
    };
    pub use crate::prompt::{ToolChoice, prepare_tool_choice};
    pub use crate::provider::{LanguageApi, Provider};
    pub use crate::reranking_model::{
        RerankingCallOptions, RerankingModel, RerankingResult, rerank,
    };
    pub use crate::result::{
        ContentPart, GenerateResult, GeneratedFile, GeneratedFileOutput, LanguageModelFile,
        RawToolApprovalRequest, ReasoningOutput, ReasoningPart, Source, StreamResult,
        ToolApprovalRequestOutput, ToolApprovalResponseOutput, ToolOutputDenied, TypedToolError,
        TypedToolResult,
    };
    pub use crate::router::{
        FallbackPolicy, Router, RouterConfig, RouterModel, RuleRouter, WeightedRouter,
    };
    pub use crate::search_model::{
        SearchCallOptions, SearchModel, SearchResponse, SearchResult, SearchResultItem, search,
    };
    pub use crate::session::{
        SessionCall, SessionInferer, SessionSource, SessionStore, SessionView, init_session_infer,
        init_session_store, list_sessions, session_calls,
    };
    pub use crate::shared::{
        AspectRatio, FileBytes, FileData, GeneratedFileData, JsonObject, ResponseInfo,
        SharedHeaders, SharedProviderMetadata, SharedProviderOptions, SharedProviderReference,
        Size, StreamResponseInfo, provider_namespace,
    };
    pub use crate::skills_model::{SkillFile, Skills, UploadSkillCallOptions, UploadSkillResult};
    pub use crate::speech_model::{SpeechCallOptions, SpeechModel, SpeechResult, generate_speech};
    pub use crate::step_result::{
        OutputChunkTimingStats, StepModel, StepResponse, StepResponseMetadata, StepResult,
        StepResultPerformance,
    };
    pub use crate::stream_part::{StreamPart, TextStreamPart};
    pub use crate::timestamp::Timestamp;
    pub use crate::tool::{
        FunctionTool, FunctionToolInputExample, ProviderTool, RawToolCall, Tool, ToolCall,
        ToolResult,
    };
    pub use crate::transcription_model::{
        AudioChunk, InputAudioFormat, TranscriptionCallOptions, TranscriptionModel,
        TranscriptionResult, TranscriptionStreamOptions, TranscriptionStreamPart,
        TranscriptionStreamResult, stream_transcribe, transcribe,
    };
    pub use crate::types::{
        FinishReason, FinishReasonUnified, InputTokenDetails, InputTokenUsage, LanguageModelUsage,
        OutputTokenDetails, OutputTokenUsage, ReasoningEffort, Usage, Warning,
    };
    pub use crate::video_model::{
        VideoCallOptions, VideoModel, VideoOperationStart, VideoOperationStatus, VideoPollOptions,
        VideoResult, generate_video,
    };
    pub use crate::wrap_provider::wrap_provider;
}

// Root-level re-exports for convenience.
pub use abort_signal::AbortSignal;
pub use custom_provider::{CustomProvider, CustomProviderOptions, custom_provider};
pub use decision_model::DecisionModel;
pub use embedding_model::EmbeddingModel;
pub use error::{
    AiMuxError, ApiCallError, ApiCallErrorOrigin, ErrorCause, RetryError, RetryErrorReason,
    SourceError, ToolChoiceViolationError,
};
pub use files_model::Files;
pub use image_model::ImageModel;
pub use language_model::LanguageModel;
pub use provider::{LanguageApi, Provider};
pub use provider_registry::{ProviderRegistry, ProviderRegistryOptions, create_provider_registry};
pub use reranking_model::RerankingModel;
pub use search_model::SearchModel;
pub use skills_model::Skills;
pub use speech_model::SpeechModel;
pub use timestamp::{Timestamp, TimestampError};
pub use transcription_model::TranscriptionModel;
pub use video_model::VideoModel;
