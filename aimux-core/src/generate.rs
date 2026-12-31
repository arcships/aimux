//! Compatibility facade re-exporting [`crate::generate_text`] and [`crate::generate_object`].

#[allow(
    deprecated,
    reason = "preserve the generate_object compatibility export"
)]
pub use crate::generate_object::generate_object;
pub use crate::generate_object::{GenerateObjectResponse, GenerateObjectResult};
pub(crate) use crate::generate_text::invalid_tool_call_error;
pub use crate::generate_text::{
    GenerateTextOptions, GenerateTextResult, IncludeOptions, StreamTextResult, generate_text,
    generate_text_as_openai, generate_text_result_to_chat_completion, into_text_stream_part,
    stream_text, stream_text_as_openai,
};
pub(crate) use crate::prompt::split_prompt;
