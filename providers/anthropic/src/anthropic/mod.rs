//! Anthropic provider.
//!
//! [`create_anthropic`] is the Rust form of the AI SDK's `createAnthropic`: it
//! takes [`AnthropicProviderSettings`], validates the base URL, rejects an
//! `api_key` given together with an `auth_token`, fixes the provider name and
//! returns an [`AnthropicProvider`]. Credentials are not read there; they are
//! loaded in the request headers of every call, from the settings or (for the
//! key) from `ANTHROPIC_API_KEY`. [`anthropic()`] is the default instance.
//!
//! Hosted Messages APIs supply their endpoint and request conversion through
//! [`AnthropicConfig`].

mod api;
mod config;
mod convert_to_prompt;
mod convert_usage;
mod error;
pub mod files;
mod get_cache_control;
#[cfg(feature = "aws")]
pub(crate) mod internal;
mod language_model;
mod language_model_options;
mod map_anthropic_usage_iteration;
mod map_stop_reason;
mod message_metadata;
pub mod prepare_tools;
mod provider;
mod redact_anthropic_request_credentials;
mod request_rewrite;
pub use aimux_provider_utils::provider_support::anthropic_tools::sanitize_json_schema;
pub mod skills;

pub use config::{AnthropicConfig, AnthropicEndpoint};
pub use files::AnthropicFiles;
pub use language_model::AnthropicMessagesModel;
pub use language_model_options::options_name_of;
pub use provider::{AnthropicProvider, AnthropicProviderSettings, anthropic, create_anthropic};
pub use request_rewrite::{AnthropicBodyRewrite, AnthropicRequestUrl};
pub use skills::AnthropicSkills;

#[cfg(test)]
mod tests;
