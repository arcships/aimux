//! The providerOptions and providerMetadata namespace of Azure OpenAI.
//!
//! The AI SDK's Azure package reuses the OpenAI models. Its Responses model
//! reads `providerOptions.azure` merged over `providerOptions.openai`
//! (resolved with `resolve_provider_options`) and writes response metadata
//! under `azure`. Chat merges `openai` then `azure`, so `azure` wins key by
//! key. Transcription reads `azure` for API routing and Speech options and
//! `openai` for OpenAI transcription options; the other models read `openai`
//! only.

use crate::openai::internal::{ChatOptionsProfile, ResponsesNamespace, parse_chat_options};

/// The Azure providerOptions / providerMetadata key.
pub(crate) const NAMESPACE: &str = "azure";

/// What the Responses model reads: `azure` first in precedence, then
/// `openai`; metadata under `azure`. Both present namespaces are merged, so
/// `azure` wins key by key and `openai` supplies the rest.
pub(crate) const RESPONSES: ResponsesNamespace =
    ResponsesNamespace::merged(&[NAMESPACE, "openai"], NAMESPACE).with_openai_option_fallback();

/// Chat uses the same option schema as the OpenAI package, with `openai` and
/// `azure` merged (later wins, so `azure` wins key by key).
pub(crate) const CHAT_OPTIONS: ChatOptionsProfile = ChatOptionsProfile {
    parse: parse_chat_options,
    namespaces: &["openai", NAMESPACE],
};
