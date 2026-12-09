//! `x-vertex-ai-labels`: per-request Vertex AI labels on the Anthropic model.
//!
//! `providerOptions.vertex.labels` is base64-encoded UTF-8 JSON in the header,
//! as `google-vertex-anthropic-provider.ts` does in
//! `transformRequestHeaders`: an explicit header of that name (in any casing)
//! wins, and a request without labels carries no header. The label order is
//! kept, since the value is a serialized object.
//!
//! Upstream adds the header through a request-header hook of the shared
//! Anthropic model. aimux keeps the shared model untouched and applies the
//! same wire behavior in this decorator: it copies the call options, adds the
//! header and delegates. Every call gets its own copy, so concurrent calls
//! cannot see each other's labels.

use std::sync::Arc;

use async_trait::async_trait;
use indexmap::IndexMap;
use serde::Deserialize;

use aimux_provider::AiMuxError;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider_utils::optional_field;

/// The header that carries the labels.
const LABELS_HEADER: &str = "x-vertex-ai-labels";

/// The namespace the provider reads its own options from.
const NAMESPACE: &str = "vertex";

/// `googleVertexAnthropicProviderOptions` (`google-vertex-anthropic-options.ts`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VertexAnthropicProviderOptions {
    /// `z.record(z.string(), z.string()).optional()`.
    #[serde(default, deserialize_with = "optional_field")]
    labels: Option<IndexMap<String, String>>,
}

/// A model that adds `x-vertex-ai-labels` from `providerOptions.vertex.labels`
/// to every request.
pub(crate) struct VertexAnthropicLabelsModel {
    inner: Arc<dyn LanguageModel>,
}

impl VertexAnthropicLabelsModel {
    pub(crate) fn new(inner: Arc<dyn LanguageModel>) -> Self {
        Self { inner }
    }

    /// The call options with the labels header, or unchanged options when the
    /// request carries no labels or already sets the header.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` "invalid vertex provider options" when `labels` does
    /// not match its schema (a null, an array, or a non-string value).
    fn with_labels(&self, options: &CallOptions) -> Result<CallOptions, AiMuxError> {
        let resolved =
            aimux_provider_utils::resolve_provider_options::<VertexAnthropicProviderOptions>(
                options.provider_options.as_ref(),
                &[NAMESPACE],
                aimux_provider_utils::ProviderOptionsResolution::First,
            )?;
        let Some(labels) = resolved.options.and_then(|options| options.labels) else {
            return Ok(options.clone());
        };

        // Explicit headers take precedence, regardless of their casing.
        if options.headers.as_ref().is_some_and(|headers| {
            headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case(LABELS_HEADER))
        }) {
            return Ok(options.clone());
        }

        let json = serde_json::to_vec(&labels).map_err(|error| AiMuxError::InvalidArgument {
            message:
                "Invalid argument for parameter providerOptions: invalid vertex provider options"
                    .to_owned(),
            cause: Some(aimux_provider::ErrorCause::source(&error)),
        })?;
        let mut labeled = options.clone();
        labeled
            .headers
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(
                LABELS_HEADER.to_owned(),
                aimux_provider_utils::convert_to_base64(json.as_slice()).into_owned(),
            );
        Ok(labeled)
    }
}

#[async_trait]
impl LanguageModel for VertexAnthropicLabelsModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.inner.do_generate(&self.with_labels(options)?).await
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        self.inner.do_stream(&self.with_labels(options)?).await
    }

    async fn supported_urls(&self) -> SupportedUrls {
        self.inner.supported_urls().await
    }
}
