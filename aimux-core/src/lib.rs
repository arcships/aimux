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
//!
//! ## Cargo Features
//!
//! - `generate-text` *(enabled by default)*: compiles `generate_text`,
//!   `stream_text`, `generate_object`, `openai_output`, `Output`, tool-call
//!   validation/repair APIs, and runtime JSON Schema validation (`jsonschema`).
//!   Disabling default features (`default-features = false`) is a breaking 0.10
//!   opt-out that omits those modules; callers with `default-features = false`
//!   that still require high-level text generation should enable
//!   `features = ["generate-text"]`. Hosts that drive
//!   [`aimux_provider::language_model::LanguageModel::do_stream`] directly can
//!   set `default-features = false` to keep prompt conversion,
//!   [`parse_tool_call::parse_json_input`], media/search/decision operations,
//!   middleware, registries, and composite models while dropping `jsonschema`
//!   from the dependency graph.

pub mod composite;
pub mod decide;
pub mod embed;
#[cfg(feature = "generate-text")]
pub mod generate;
pub mod generate_image;
#[cfg(feature = "generate-text")]
pub mod generate_object;
pub mod generate_speech;
pub mod generate_text;
pub mod generate_video;
pub mod json_repair;
pub mod math;
pub mod middleware;
pub mod observation;
#[cfg(feature = "generate-text")]
pub mod openai_output;
pub mod operation;
pub mod prompt;
pub mod registry;
pub mod rerank;
#[cfg(feature = "generate-text")]
mod schema_validator;
pub mod search;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod transcribe;
pub mod util;

pub use composite::{moa, router};
#[cfg(feature = "generate-text")]
pub use generate_text::output;
#[cfg(feature = "generate-text")]
pub(crate) use generate_text::to_response_messages as response_messages;
pub use generate_text::{parse_tool_call, step_result};
pub use registry::{custom_provider, provider_registry, wrap_provider};
pub use util::retry;

/// Convenience re-exports for `aimux-core` operations and call-layer types.
pub mod prelude {
    pub use crate::composite::ChildModel;
    pub use crate::decide::{DecideOptions, DecideResult, DecideUsage, decide};
    pub use crate::embed::embed;
    #[cfg(feature = "generate-text")]
    #[allow(deprecated)]
    pub use crate::generate::generate_object;
    #[cfg(feature = "generate-text")]
    pub use crate::generate::{
        GenerateObjectResponse, GenerateObjectResult, GenerateTextOptions, GenerateTextResult,
        IncludeOptions, StreamTextResult, generate_text, generate_text_as_openai,
        generate_text_result_to_chat_completion, stream_text, stream_text_as_openai,
    };
    pub use crate::generate_image::generate_image;
    pub use crate::generate_speech::generate_speech;
    pub use crate::generate_text::{
        ContentPart, GeneratedFile, GeneratedFileOutput, InputTokenDetails, LanguageModelUsage,
        OutputTokenDetails, ReasoningPart, TextStreamPart, ToolApprovalRequestOutput,
        ToolApprovalResponseOutput, ToolCall, ToolOutputDenied, TypedToolError, TypedToolResult,
    };
    pub use crate::generate_video::generate_video;
    pub use crate::middleware::{wrap_image_model, wrap_language_model};
    pub use crate::moa::{MoaConfig, MoaFailMode, MoaModel};
    #[cfg(feature = "generate-text")]
    pub use crate::openai_output::{
        ChatCompletion, ChatCompletionChunk, ChatCompletionStream, DONE_FRAME, OpenAiStreamOptions,
        ResponseIdentity, encode_chunk_sse, to_chat_completion, to_chat_completion_stream,
        to_chat_completion_stream_with_identity,
    };
    #[cfg(feature = "generate-text")]
    pub use crate::output::Output;
    #[cfg(feature = "generate-text")]
    pub use crate::parse_tool_call::{
        RepairToolCall, ToolCallRepair, ToolCallRepairContext, ToolCallRepairReply,
        apply_tool_call_repair, apply_tool_call_repair_to_result, tool_call_repair_context,
        tool_call_repair_inputs,
    };
    pub use crate::prompt::{ToolChoice, prepare_tool_choice};
    pub use crate::rerank::rerank;
    pub use crate::router::{
        FallbackPolicy, Router, RouterConfig, RouterModel, RuleRouter, WeightedRouter,
    };
    pub use crate::search::search;
    pub use crate::step_result::{
        OutputChunkTimingStats, StepModel, StepResponse, StepResponseMetadata, StepResult,
        StepResultPerformance,
    };
    pub use crate::transcribe::{stream_transcribe, transcribe};
    pub use crate::wrap_provider::wrap_provider;
}

// Root-level re-exports for convenience.
pub use custom_provider::{CustomProvider, CustomProviderOptions, custom_provider};
pub use provider_registry::{ProviderRegistry, ProviderRegistryOptions, create_provider_registry};
