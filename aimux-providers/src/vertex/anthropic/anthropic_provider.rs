//! Anthropic provider on Vertex AI with application default credentials.
//!
//! Claude on Vertex is the Anthropic Messages API behind the
//! `publishers/anthropic/models/{model}:rawPredict` / `:streamRawPredict`
//! endpoints, so its model is the shared
//! [`AnthropicMessagesModel`](crate::anthropic::AnthropicMessagesModel), the
//! Rust form of `createVertexAnthropic`'s `AnthropicLanguageModel`. Only what
//! Vertex does differently is configured here:
//!
//! - the URL carries the model and the mode,
//! - the body drops `model` and gains `anthropic_version: "vertex-2023-10-16"`
//!   (the version is not a header),
//! - credentials and the base URL are the Vertex provider's, resolved on every
//!   request (OAuth bearer token; project and location),
//! - errors are Google-shaped,
//! - no URL sources, no structured-output beta and no `strict` tool
//!   definitions.
//!
//! Reference: <https://docs.cloud.google.com/claude-on-vertex-ai>

use crate::anthropic::{
    AnthropicConfig, AnthropicEndpoint, AnthropicMessagesModel, AnthropicRequestUrl,
};
use crate::google::internal::google_failed_response_handler;
use crate::vertex::auth_google_auth_library::GoogleAuth;
use crate::vertex::provider_base::{Publisher, Resolver};
use crate::vertex::{
    GoogleAuthOptions, VertexProvider, VertexProviderSettings, create_google_vertex,
};
use aimux_provider::AiMuxError;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::Provider;
use aimux_provider_utils::provider_support::shared::{
    Endpoint, ResolveEndpoint, TransformRequestBody,
};
use aimux_provider_utils::{FetchFunction, HeaderMapOpt, Resolvable};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

/// Settings for the Vertex Anthropic provider.
#[derive(Clone, Default)]
pub struct VertexAnthropicProviderSettings {
    pub project: Option<String>,
    pub location: Option<String>,
    pub base_url: Option<String>,
    pub headers: Option<Resolvable<HeaderMapOpt>>,
    pub fetch: Option<FetchFunction>,
    pub google_auth_options: Option<GoogleAuthOptions>,
    /// Overrides the OAuth token generator. A missing token becomes `Bearer null`.
    pub generate_auth_token: Option<Resolvable<Option<String>>>,
}

impl std::fmt::Debug for VertexAnthropicProviderSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VertexAnthropicProviderSettings")
            .field("project", &self.project)
            .field("location", &self.location)
            .field("base_url", &self.base_url)
            .field("headers", &self.headers.is_some())
            .field("fetch", &self.fetch.is_some())
            .field("google_auth_options", &self.google_auth_options)
            .field("generate_auth_token", &self.generate_auth_token.is_some())
            .finish()
    }
}

/// Create a Vertex Anthropic provider.
///
/// # Errors
///
/// Credentials are resolved when a model makes a request.
pub fn create_google_vertex_anthropic(
    settings: VertexAnthropicProviderSettings,
) -> Result<VertexAnthropicProvider, AiMuxError> {
    let mut auth = settings.google_auth_options.unwrap_or_default();
    if let Some(generator) = settings.generate_auth_token {
        auth = GoogleAuthOptions {
            auth_client: Some(generator),
            ..Default::default()
        };
    }
    let mut provider = create_google_vertex(VertexProviderSettings {
        project: settings.project,
        location: settings.location,
        base_url: settings.base_url,
        headers: settings.headers,
        fetch: settings.fetch.clone(),
        google_auth_options: Some(auth.clone()),
        ..Default::default()
    })?;
    let resolver = Arc::get_mut(&mut provider.resolver).expect("new provider resolver is unique");
    resolver.use_access_token_env = false;
    resolver.auth = GoogleAuth::new(auth, settings.fetch);
    Ok(VertexAnthropicProvider(provider))
}

/// Default Vertex Anthropic provider.
pub fn google_vertex_anthropic() -> &'static VertexAnthropicProvider {
    static DEFAULT: OnceLock<VertexAnthropicProvider> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        create_google_vertex_anthropic(VertexAnthropicProviderSettings::default())
            .expect("default Vertex Anthropic settings are valid")
    })
}

/// The Vertex Anthropic model factory.
pub struct VertexAnthropicProvider(VertexProvider);

impl VertexAnthropicProvider {
    #[must_use]
    pub fn call(&self, model_id: &str) -> Arc<dyn LanguageModel> {
        Arc::new(super::labels_model::VertexAnthropicLabelsModel::new(
            Arc::new(model(
                model_id,
                self.0.resolver.clone(),
                self.0.fetch.clone(),
                self.0.transform_request_body.clone(),
            )),
        ))
    }
}

impl Provider for VertexAnthropicProvider {
    fn language_model(&self, model_id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Ok(self.call(model_id))
    }

    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        model_id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        match api {
            aimux_provider::LanguageApi::Messages | aimux_provider::LanguageApi::Chat => {
                Some(Ok(self.call(model_id)))
            }
            _ => None,
        }
    }

    fn embedding_model(&self, model_id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Err(AiMuxError::NoSuchModel {
            model_id: model_id.into(),
            model_type: "embeddingModel".into(),
        })
    }

    fn image_model(&self, model_id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Err(AiMuxError::NoSuchModel {
            model_id: model_id.into(),
            model_type: "imageModel".into(),
        })
    }
}

/// The provider string of every Anthropic model on Vertex.
const PROVIDER: &str = "googleVertex.anthropic.messages";

/// An Anthropic Claude language model served via Vertex AI.
pub type VertexAnthropicModel = AnthropicMessagesModel;

/// The model `model_id` on the Vertex endpoint `resolver` resolves for each
/// request.
pub(super) fn model(
    model_id: &str,
    resolver: Arc<Resolver>,
    fetch: Option<FetchFunction>,
    transform_request_body: Option<TransformRequestBody>,
) -> VertexAnthropicModel {
    let endpoint = AnthropicEndpoint::Resolved(Arc::new(ClaudeEndpoint { resolver }));
    let config = AnthropicConfig {
        fetch,
        transform_request_body,
        build_request_url: AnthropicRequestUrl::Custom(request_url),
        body_rewrite: Some(request_body),
        supports_native_structured_output: false,
        supports_strict_tools: false,
        failed_response_handler: google_failed_response_handler,
        ..AnthropicConfig::new(PROVIDER, endpoint)
    };
    AnthropicMessagesModel::with_config(model_id.to_string(), config)
}

fn request_url(base_url: &str, model_id: &str, stream: bool) -> String {
    let method = if stream {
        "streamRawPredict"
    } else {
        "rawPredict"
    };
    format!("{base_url}/{model_id}:{method}")
}

fn request_body(body: Value) -> Value {
    let mut envelope = serde_json::Map::new();
    envelope.insert("anthropic_version".into(), json!("vertex-2023-10-16"));
    if let Value::Object(map) = body {
        envelope.extend(map.into_iter().filter(|(key, _)| key != "model"));
    }
    Value::Object(envelope)
}

/// The Vertex endpoint of Anthropic's models (the `anthropic` publisher),
/// resolved for every request.
struct ClaudeEndpoint {
    resolver: Arc<Resolver>,
}

#[async_trait::async_trait]
impl ResolveEndpoint for ClaudeEndpoint {
    async fn resolve(&self) -> Result<Endpoint, AiMuxError> {
        self.resolver.endpoint(Publisher::Anthropic).await
    }
}
