//! OpenAI-compatible provider.
//!
//! [`create_openai_compatible`] is the Rust form of the AI SDK's
//! `createOpenAICompatible`: it takes [`OpenAICompatibleProviderSettings`],
//! validates the base URL and returns an [`OpenAICompatibleProvider`]
//! whose models speak the chat-completions, embeddings, image and video endpoints of
//! any OpenAI-compatible server.
//!
//! What is fixed when the provider is created, and what is not:
//!
//! - The explicit settings (`name`, `base_url`, `headers`, `query_params`,
//!   `fetch`, the capability flags, `transform_request_body`) are fixed in the
//!   factory.
//! - A non-empty `api_key` produces a bearer header. `None` or `""` sends
//!   no `Authorization` header, which is what a local server wants.
//!
//! Identity: every model reports `"{name}.{method}"` (`groq.chat`,
//! `local.embedding`, ...). The providerOptions namespace is the same name:
//! options are read from `openaiCompatible`, then the name, then its camelCase
//! form (later wins), fields of the name's own namespace that the generic
//! schema does not know are passed through to the body, and provider metadata
//! is reported under the name.
//!
//! [`OpenAICompatibleConfig`] accepts per-request URLs, additional headers
//! and request body transformations for hosted APIs.

mod chat;
pub mod completion;
pub mod embedding;
mod error;
pub mod image;
mod provider;
mod request_rewrite;
mod utils;
pub mod video;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use chat::chat_test_stream;
pub use chat::{
    ChatSettings, ConvertUsage, MetadataExtractor, OpenAICompatibleChatModel,
    StreamMetadataExtractor, SupportedUrlsFn, usage_from_raw,
};
pub use completion::OpenAICompatibleCompletionModel;
pub use embedding::OpenAICompatibleEmbeddingModel;
pub use error::ErrorStructure;
pub use image::OpenAICompatibleImageModel;
pub use provider::{
    BaseUrl, OpenAICompatibleConfig, OpenAICompatibleProvider, OpenAICompatibleProviderSettings,
    ResolveBaseUrl, ResolveFetchHeaders, create_openai_compatible,
};
pub use request_rewrite::CompatibleBodyRewrite;
pub use video::OpenAICompatibleVideoModel;

pub use aimux_provider_utils::provider_support::shared::TransformRequestBody;

use provider::CompatModelConfig;

#[cfg(test)]
mod tests;
