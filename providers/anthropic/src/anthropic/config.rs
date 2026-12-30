//! Configuration for the Anthropic Messages protocol.

use aimux_provider_utils::provider_support::shared::{
    Endpoint, ResolveEndpoint, TransformRequestBody,
};
use indexmap::IndexSet;
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use aimux_provider::AiMuxError;
use aimux_provider::language_model::SupportedUrls;
use aimux_provider_utils::{Credential, ProviderHeaders};
use aimux_provider_utils::{
    ExchangeContext, FetchFunction, HeaderMapOpt, HttpRequest, ResponseHandler, combine_headers,
    normalize_headers,
};

use super::language_model::RequestProfile;
use super::language_model_options::options_name_of;
use super::request_rewrite::{AnthropicBodyRewrite, AnthropicRequestUrl};

/// Source of the base URL and headers for a Messages request.
#[derive(Clone)]
pub enum AnthropicEndpoint {
    Fixed {
        base_url: String,
        headers: ProviderHeaders,
    },
    /// Resolve the location and credentials for each request.
    Resolved(Arc<dyn ResolveEndpoint>),
    /// Report an invalid environment setting when a request is made.
    Invalid(AiMuxError),
}

/// What a model needs to talk to the API (upstream `AnthropicConfig`). Built
/// by the provider that owns the model; read by
/// [`AnthropicMessagesModel`](super::AnthropicMessagesModel) and the files
/// interface.
#[derive(Clone)]
pub struct AnthropicConfig {
    /// The identity the model reports from `provider()`.
    pub provider: String,
    /// Transport; `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// URLs the model fetches itself. Empty: the caller downloads them.
    pub supported_urls: SupportedUrls,
    /// Where the messages call goes.
    pub build_request_url: AnthropicRequestUrl,
    /// The host's rewrite of the finished request body, before
    /// `transform_request_body`.
    pub body_rewrite: Option<AnthropicBodyRewrite>,
    /// The user's request-body rewrite from the public settings.
    pub transform_request_body: Option<TransformRequestBody>,
    /// Structured outputs and their beta header.
    pub supports_native_structured_output: bool,
    /// `strict` on tool definitions.
    pub supports_strict_tools: bool,
    /// Parses a failed response (aimux: the host's error shape).
    pub failed_response_handler: fn() -> ResponseHandler<AiMuxError>,
    /// The providerOptions key read in addition to `anthropic` and written
    /// on response metadata.
    pub provider_options_name: String,
    /// Where `base_url` and `headers` of a request come from.
    pub endpoint: AnthropicEndpoint,
}

impl AnthropicConfig {
    /// Configure a Messages endpoint. Hosted APIs can override URL construction,
    /// request-body conversion, capabilities and error handling independently.
    #[must_use]
    pub fn new(provider: impl Into<String>, endpoint: AnthropicEndpoint) -> Self {
        let provider = provider.into();
        Self {
            provider_options_name: options_name_of(&provider),
            provider,
            endpoint,
            fetch: None,
            supported_urls: SupportedUrls::default(),
            build_request_url: AnthropicRequestUrl::Messages,
            body_rewrite: None,
            transform_request_body: None,
            supports_native_structured_output: true,
            supports_strict_tools: true,
            failed_response_handler: super::error::anthropic_failed_response_handler,
        }
    }

    pub(super) async fn resolved(&self) -> Result<ResolvedConfig<'_>, AiMuxError> {
        let (base_url, headers) = match &self.endpoint {
            AnthropicEndpoint::Fixed { base_url, headers } => (base_url.clone(), headers.clone()),
            AnthropicEndpoint::Invalid(error) => return Err(error.clone()),
            AnthropicEndpoint::Resolved(endpoint) => {
                let Endpoint { base_url, headers } = endpoint.resolve().await?;
                (
                    base_url,
                    ProviderHeaders::bearer(Credential::None, Vec::new(), Some(headers)),
                )
            }
        };
        Ok(ResolvedConfig {
            config: self,
            base_url,
            headers,
        })
    }

    /// What the request body builder needs to know about this host.
    pub(super) fn request_profile(&self) -> RequestProfile {
        RequestProfile {
            options_name: self.provider_options_name.clone(),
            supports_native_structured_output: self.supports_native_structured_output,
            supports_strict_tools: self.supports_strict_tools,
        }
    }

    /// The host's error handler.
    pub(super) fn failed_response_handler(&self) -> ResponseHandler<AiMuxError> {
        (self.failed_response_handler)()
    }

    /// Run the host's body rewrite, then the user's.
    pub(super) fn transform_body(&self, mut body: Value) -> Value {
        if let Some(rewrite) = self.body_rewrite {
            body = rewrite(body);
        }
        match &self.transform_request_body {
            Some(transform) => transform(body),
            None => body,
        }
    }
}

pub(super) struct ResolvedConfig<'a> {
    config: &'a AnthropicConfig,
    base_url: String,
    headers: ProviderHeaders,
}

impl ResolvedConfig<'_> {
    /// The full URL of an endpoint path: `base_url` followed by `path`.
    pub(super) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// The URL of the messages call for a model.
    pub(super) fn messages_url(&self, model_id: &str, stream: bool) -> String {
        self.config
            .build_request_url
            .build(&self.base_url, model_id, stream)
    }

    /// Resolve the provider headers, add the `anthropic-beta` header and
    /// return the list that goes on the wire. The header joins, in the AI
    /// SDK's insertion order and without duplicates: `betas`, the
    /// lower-cased values of the provider then the per-call `anthropic-beta`
    /// headers (case-insensitive name), and `option_betas`
    /// (`providerOptions.anthropic.anthropicBeta`).
    ///
    /// # Errors
    ///
    /// Returns the error of the credential or header producer, for instance
    /// `AiMuxError::LoadApiKey` when no key was given and the environment
    /// variable is unset.
    pub(super) async fn request_headers(
        &self,
        call_headers: Option<&HashMap<String, String>>,
        betas: &IndexSet<String>,
        option_betas: &[String],
    ) -> Result<Vec<(String, String)>, AiMuxError> {
        let provider = self.headers.resolve().await?;
        let call: HeaderMapOpt = call_headers
            .map(|headers| {
                headers
                    .iter()
                    .map(|(name, value)| (name.clone(), Some(value.clone())))
                    .collect()
            })
            .unwrap_or_default();
        let mut merged_betas = betas.clone();
        for headers in [&provider, &call] {
            for (name, value) in headers {
                if name.eq_ignore_ascii_case("anthropic-beta") {
                    for beta in value.as_deref().unwrap_or_default().split(',') {
                        let beta = beta.trim().to_ascii_lowercase();
                        if !beta.is_empty() {
                            merged_betas.insert(beta);
                        }
                    }
                }
            }
        }
        merged_betas.extend(option_betas.iter().cloned());
        let mut beta_layer = HeaderMapOpt::new();
        if !merged_betas.is_empty() {
            beta_layer.insert(
                "anthropic-beta".to_string(),
                Some(merged_betas.into_iter().collect::<Vec<_>>().join(",")),
            );
        }
        Ok(normalize_headers(combine_headers(&[
            &provider,
            &call,
            &beta_layer,
        ])))
    }

    /// An exchange that inherits the operation's cancellation and recording
    /// context and carries this config's transport and credential origin.
    pub(super) fn http_request(
        &self,
        url: String,
        headers: Vec<(String, String)>,
        options: &impl ExchangeContext,
    ) -> HttpRequest {
        self.with_transport(HttpRequest::new(url, headers, options))
    }

    /// Attach the transport and the credential origin to a request.
    pub(super) fn with_transport(&self, mut request: HttpRequest) -> HttpRequest {
        request.fetch = self.config.fetch.clone();
        request.credentialed_origin = Some(self.base_url.clone());
        request
    }
}
