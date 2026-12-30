//! Request body transformations for the Chat Completions API.

use super::TransformRequestBody;
use serde_json::Value;

/// Apply the endpoint's transformation before the caller's transformation.
#[derive(Clone, Default)]
pub struct CompatibleBodyRewrite {
    pub host: Option<fn(Value) -> Value>,
    pub user: Option<TransformRequestBody>,
}

impl CompatibleBodyRewrite {
    #[must_use]
    pub fn apply(&self, mut body: Value) -> Value {
        if let Some(host) = self.host {
            body = host(body);
        }
        if let Some(user) = &self.user {
            body = user(body);
        }
        body
    }
}
