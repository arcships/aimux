//! Text generation operations and call-layer types (`ai/src/generate-text/`).

#[cfg(feature = "generate-text")]
mod call;
mod content_part;
#[cfg(feature = "generate-text")]
mod convert_content;
#[cfg(feature = "generate-text")]
mod generate_text_result;
#[cfg(feature = "generate-text")]
mod openai;
#[cfg(feature = "generate-text")]
mod options;
#[cfg(feature = "generate-text")]
pub mod output;
pub mod parse_tool_call;
#[cfg(feature = "generate-text")]
mod repair_tool_call;
pub mod step_result;
#[cfg(feature = "generate-text")]
mod stream_step;
#[cfg(feature = "generate-text")]
mod stream_text;
#[cfg(feature = "generate-text")]
mod stream_text_result;
mod text_stream_part;
#[cfg(feature = "generate-text")]
pub(crate) mod to_response_messages;
mod tool_call;
mod usage;

#[cfg(feature = "generate-text")]
pub use call::generate_text;
#[cfg(feature = "generate-text")]
#[doc(hidden)]
pub use call::generate_text_from_language_model_prompt;
pub use content_part::{
    ContentPart, GeneratedFile, GeneratedFileOutput, ReasoningPart, TaggedToolResult,
    ToolApprovalRequestOutput, ToolApprovalResponseOutput, ToolOutputDenied, TypedSource,
    TypedToolError, TypedToolResult,
};
#[cfg(feature = "generate-text")]
pub(crate) use convert_content::invalid_tool_call_error;
#[cfg(feature = "generate-text")]
pub use generate_text_result::GenerateTextResult;
#[cfg(all(test, feature = "generate-text"))]
pub(crate) use generate_text_result::OutputState;
#[cfg(feature = "generate-text")]
pub use openai::{
    generate_text_as_openai, generate_text_result_to_chat_completion, stream_text_as_openai,
};
#[cfg(feature = "generate-text")]
pub use options::{GenerateTextOptions, IncludeOptions};
#[cfg(feature = "generate-text")]
pub use output::Output;
#[cfg(feature = "generate-text")]
pub use stream_text::stream_text;
#[cfg(feature = "generate-text")]
pub use stream_text_result::StreamTextResult;
pub use text_stream_part::{TextStreamPart, into_text_stream_part};
pub use tool_call::{ToolCall, TypedToolCall};
pub use usage::{
    InputTokenDetails, LanguageModelUsage, OutputTokenDetails, add_language_model_usage,
    as_language_model_usage,
};

#[cfg(test)]
mod tests;
