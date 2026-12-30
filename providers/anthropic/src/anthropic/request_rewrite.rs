//! Request customization for hosts of the Messages protocol.

use serde_json::Value;

/// Build the URL for a model ID and streaming mode.
#[derive(Clone, Copy, Default)]
pub enum AnthropicRequestUrl {
    #[default]
    Messages,
    Custom(fn(base_url: &str, model_id: &str, stream: bool) -> String),
}

impl AnthropicRequestUrl {
    pub(super) fn build(self, base_url: &str, model_id: &str, stream: bool) -> String {
        match self {
            Self::Messages => format!("{base_url}/messages"),
            Self::Custom(build) => build(base_url, model_id, stream),
        }
    }
}

/// Protocol-specific conversion applied before the caller's request transform.
pub type AnthropicBodyRewrite = fn(Value) -> Value;
