//! aimux 扩展: the native OpenAI Decisions API (the AI SDK's OpenAI package
//! decides through its Responses model instead).
//!
//! Thin wrapper delegating wire encoding and decoding to
//! `crate::decision::openai_decisions`.
use std::sync::Arc;

use aimux_provider::AiMuxError;
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModel, DecisionQuestionType, DecisionResult,
};
use async_trait::async_trait;

use crate::decision::openai_decisions::OpenAIDecisionsModel;
use crate::decision::support::DecisionEndpoint;
use crate::openai::config::OpenAIModelConfig;

/// Native OpenAI Decisions model; [`OpenAIProvider::decision`](super::OpenAIProvider::decision)
/// creates it.
pub struct OpenAIDecisionModel {
    inner: OpenAIDecisionsModel,
}

impl OpenAIDecisionModel {
    /// A native Decisions model. The server validates model availability.
    ///
    /// # Errors
    /// Rejects an empty ID.
    pub(crate) fn from_config(
        model_id: &str,
        config: OpenAIModelConfig,
    ) -> Result<Self, AiMuxError> {
        Ok(Self {
            inner: OpenAIDecisionsModel::new("openai", "OpenAI", model_id, Arc::new(config))?,
        })
    }
}

/// The decision endpoint of an OpenAI or Azure model config: its URL callback,
/// credential resolution, and transport.
#[async_trait]
impl DecisionEndpoint for OpenAIModelConfig {
    fn url(&self, path: &str) -> Result<String, AiMuxError> {
        OpenAIModelConfig::url(self, path)
    }

    async fn request(
        &self,
        url: &str,
        options: &DecisionCallOptions,
    ) -> Result<aimux_provider_utils::HttpRequest, AiMuxError> {
        let headers = self.request_headers(options.headers.as_ref()).await?;
        Ok(self.http_request(url.to_string(), headers, options))
    }
}

#[async_trait]
impl DecisionModel for OpenAIDecisionModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        self.inner.supported_question_types()
    }

    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        self.inner.do_decide(options).await
    }
}
