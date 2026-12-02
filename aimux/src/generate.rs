//! Compatibility facade re-exporting [`crate::generate_text`] and [`crate::generate_object`].

#[allow(deprecated)]
pub use crate::generate_object::generate_object;
pub use crate::generate_object::{GenerateObjectResponse, GenerateObjectResult};
pub use crate::generate_text::{
    GenerateTextOptions, GenerateTextResult, IncludeOptions, StreamTextResult, generate_text,
    generate_text_as_openai, generate_text_result_to_chat_completion, into_text_stream_part,
    provider_response_body_preference, stream_text, stream_text_as_openai,
};
pub(crate) use crate::generate_text::{
    generate_text_from_language_model_prompt, invalid_tool_call_error,
};
pub(crate) use crate::prompt::split_prompt;
