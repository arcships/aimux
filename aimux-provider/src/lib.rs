//! # aimux-provider
//!
//! V4 provider specification layer for aimux (`@ai-sdk/provider`).
//!
//! Defines the provider-facing model traits (`LanguageModel`, `EmbeddingModel`,
//! `ImageModel`, `TranscriptionModel`, `SpeechModel`, `RerankingModel`,
//! `VideoModel`, `SearchModel`, `DecisionModel`, `Files`, `Skills`), the
//! `Provider` / `ProviderDiscovery` factory traits, middleware contracts,
//! V4 prompt/content/result/stream-part types, download callback interfaces,
//! and the shared `AiMuxError` taxonomy.
//!
//! This crate sits at the bottom of the workspace dependency graph: it depends
//! on no other `aimux-*` crate, no HTTP client (`reqwest`), and no `tokio`
//! networking or runtime features (`tokio-util` is used with
//! `default-features = false` solely for `CancellationToken` on `tokio::sync`).

pub mod abort_signal;
pub mod content;
pub mod decision_model;
pub mod download;
pub mod embedding_model;
pub mod error;
pub mod files_model;
pub mod image_model;
pub mod image_model_middleware;
pub mod language_model;
pub mod language_model_message;
pub mod language_model_middleware;
pub mod options;
pub mod provider;
pub mod reranking_model;
pub mod result;
pub mod search_model;
pub mod shared;
pub mod skills_model;
pub mod speech_model;
pub mod stream_part;
pub mod timestamp;
pub mod tool;
pub mod transcription_model;
pub mod types;
pub mod video_model;
pub mod wire;

/// Convenience re-exports for provider authors and spec consumers.
pub mod prelude {
    pub use crate::abort_signal::AbortSignal;
    pub use crate::content::{
        AssistantContentPart, ToolContentPart, ToolResultContentPart, ToolResultOutput,
        ToolResultPart, UserContentPart,
    };
    pub use crate::decision_model::{
        DecisionAnswer, DecisionBooleanCriteria, DecisionCallOptions, DecisionInput, DecisionModel,
        DecisionModelV4State, DecisionModelV4StatePart, DecisionQuestion, DecisionQuestionType,
        DecisionQuestions, DecisionResult, DecisionRounding, DecisionState, DecisionStatePart,
        DecisionUsage,
    };
    pub use crate::embedding_model::{EmbeddingCallOptions, EmbeddingModel, EmbeddingResult};
    pub use crate::error::{AiMuxError, ApiCallError, ApiCallErrorOrigin};
    pub use crate::files_model::{Files, UploadFileCallOptions, UploadFileResult};
    pub use crate::image_model::{ImageCallOptions, ImageModel, ImageResult};
    pub use crate::image_model_middleware::ImageModelMiddleware;
    pub use crate::language_model::{LanguageModel, SupportedUrls};
    pub use crate::language_model_message::LanguageModelPrompt;
    pub use crate::language_model_middleware::{LanguageModelMiddleware, LanguageModelOperation};
    pub use crate::options::{CallOptions, LanguageModelV4ToolChoice, ResponseFormat};
    pub use crate::provider::{
        LanguageApi, ModelLimits, Provider, ProviderDiscovery, RuntimeModel,
    };
    pub use crate::reranking_model::{RerankingCallOptions, RerankingModel, RerankingResult};
    pub use crate::result::{
        GenerateResult, LanguageModelFile, RawToolApprovalRequest, ReasoningOutput, Source,
        StreamResult,
    };
    pub use crate::search_model::{
        SearchCallOptions, SearchModel, SearchResponse, SearchResult, SearchResultItem,
    };
    pub use crate::shared::{
        AspectRatio, FileBytes, FileData, GeneratedFileData, JsonObject, ResponseInfo,
        SharedHeaders, SharedProviderMetadata, SharedProviderOptions, SharedProviderReference,
        Size, StreamResponseInfo, provider_namespace,
    };
    pub use crate::skills_model::{SkillFile, Skills, UploadSkillCallOptions, UploadSkillResult};
    pub use crate::speech_model::{SpeechCallOptions, SpeechModel, SpeechResult};
    pub use crate::stream_part::StreamPart;
    pub use crate::timestamp::Timestamp;
    pub use crate::tool::{
        FunctionTool, FunctionToolInputExample, ProviderTool, RawToolCall, Tool, ToolResult,
    };
    pub use crate::transcription_model::{
        AudioChunk, InputAudioFormat, TranscriptionCallOptions, TranscriptionModel,
        TranscriptionResult, TranscriptionStreamOptions, TranscriptionStreamPart,
        TranscriptionStreamResult,
    };
    pub use crate::types::{
        FinishReason, FinishReasonUnified, InputTokenUsage, OutputTokenUsage, ReasoningEffort,
        Usage, Warning,
    };
    pub use crate::video_model::{
        VideoCallOptions, VideoModel, VideoOperationStart, VideoOperationStatus, VideoPollOptions,
        VideoResult,
    };
}

// Root-level re-exports for convenience.
pub use abort_signal::AbortSignal;
pub use decision_model::DecisionModel;
pub use embedding_model::EmbeddingModel;
pub use error::{
    AiMuxError, ApiCallError, ApiCallErrorOrigin, ErrorCause, RetryError, RetryErrorReason,
    SourceError, ToolChoiceViolationError,
};
pub use files_model::Files;
pub use image_model::ImageModel;
pub use language_model::LanguageModel;
pub use provider::{LanguageApi, ModelLimits, Provider, ProviderDiscovery, RuntimeModel};
pub use reranking_model::RerankingModel;
pub use search_model::SearchModel;
pub use skills_model::Skills;
pub use speech_model::SpeechModel;
pub use timestamp::{Timestamp, TimestampError};
pub use transcription_model::TranscriptionModel;
pub use video_model::VideoModel;
