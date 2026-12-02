//! Text generation operations and call-layer types (`ai/src/generate-text/`).

mod call;
mod content_part;
mod convert_content;
mod generate_text_result;
mod openai;
mod options;
pub mod output;
pub mod parse_tool_call;
mod repair_tool_call;
pub mod step_result;
mod stream_step;
mod stream_text;
mod stream_text_result;
mod text_stream_part;
pub(crate) mod to_response_messages;
mod tool_call;
mod usage;

pub(crate) use call::generate_text_from_language_model_prompt;
pub use call::{generate_text, provider_response_body_preference};
pub use content_part::{
    ContentPart, GeneratedFile, GeneratedFileOutput, ReasoningPart, TaggedToolResult,
    ToolApprovalRequestOutput, ToolApprovalResponseOutput, ToolOutputDenied, TypedSource,
    TypedToolError, TypedToolResult,
};
pub(crate) use convert_content::invalid_tool_call_error;
pub use generate_text_result::GenerateTextResult;
#[cfg(test)]
pub(crate) use generate_text_result::OutputState;
pub use openai::{
    generate_text_as_openai, generate_text_result_to_chat_completion, stream_text_as_openai,
};
pub use options::{GenerateTextOptions, IncludeOptions};
pub use output::Output;
pub use stream_text::stream_text;
pub use stream_text_result::StreamTextResult;
pub use text_stream_part::{TextStreamPart, into_text_stream_part};
pub use tool_call::{ToolCall, TypedToolCall};
pub use usage::{
    InputTokenDetails, LanguageModelUsage, OutputTokenDetails, add_language_model_usage,
    as_language_model_usage,
};

#[cfg(test)]
mod tests;
