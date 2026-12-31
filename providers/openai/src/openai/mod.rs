//! OpenAI provider (`@ai-sdk/openai`). One file per upstream file, named after
//! it without the `openai-` prefix, in the upstream sub-directories; this file
//! is `index.ts`.
//!
//! [`create_openai`] is the Rust form of the AI SDK's `createOpenAI`: it takes
//! [`OpenAIProviderSettings`], validates the base URL, fixes the provider name
//! and returns an [`OpenAIProvider`]. The API key is not read there; it is
//! loaded in the request headers of every call, from the setting or from
//! `OPENAI_API_KEY`. [`openai()`] is the default instance.
//!
//! This package is the native OpenAI API only. The OpenAI-compatible protocol
//! and registry presets have separate factories.

mod chat;
pub mod completion;
mod config;
pub mod decision;
pub mod embedding;
mod error;
pub mod files;
pub mod image;
#[cfg(any(feature = "azure", feature = "codex"))]
pub(crate) mod internal;
pub mod language_model_capabilities;
mod normalize_json_schema;
mod provider;
pub(crate) mod remove_unsupported_prompt_cache_breakpoints;
pub mod responses;
pub mod speech;
mod stream_error;
mod tool;
pub mod tools;
pub mod transcription;

pub use chat::OpenAIModel;
pub use completion::OpenAICompletionModel;
pub use decision::OpenAIDecisionModel;
pub use embedding::OpenAIEmbeddingModel;
pub use files::OpenAIFiles;
pub use image::OpenAIImageModel;
pub use provider::{OpenAIProvider, OpenAIProviderSettings, create_openai, openai};
pub use responses::OpenAIResponsesModel;
pub use speech::OpenAISpeechModel;
pub use tools::{OpenAIComputerAction, OpenAIComputerSafetyCheck};
pub use transcription::OpenAITranscriptionModel;

use error::openai_failed_response_handler;
use stream_error::openai_stream_error;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use chat::chat_language_model::chat_test_stream;

fn validate_logprobs<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    use serde::Deserialize;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => Ok(()),
        _ => Err(serde::de::Error::custom("expected a boolean or number")),
    }
}

#[cfg(test)]
mod tests;
