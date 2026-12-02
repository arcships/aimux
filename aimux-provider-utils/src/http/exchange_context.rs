//! Exchange classification and per-operation context extracted from model call options.

use std::time::Duration;

use aimux_provider::AiMuxError;

use crate::diagnostic_scope::DiagnosticScope;

/// What an exchange does on the server.
///
/// The kind decides two things a provider cannot otherwise express: the
/// default whole-response hang guard (when [`super::HttpRequest::response_timeout`]
/// is `None`), and whether a failure is retryable once the request may have
/// reached the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExchangeKind {
    /// An ordinary API call: a 30s hang guard, and transport failures and
    /// the hang guard are retryable.
    #[default]
    Standard,
    /// A synchronous generation (an image endpoint that answers when the
    /// image is done): the server starts billable work and may legitimately
    /// hold the connection for minutes. The hang guard defaults to 10
    /// minutes, and once the request may have reached the server (the hang
    /// guard tripped, the transport timed out, the connection broke while
    /// sending or reading the body) the failure is not retryable, so a
    /// generation the server already accepted is not submitted again. A
    /// refused connection and an HTTP status keep their usual retryability.
    Generation,
}

/// [`ExchangeKind::Standard`]'s default hang guard.
pub(crate) const EXCHANGE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// [`ExchangeKind::Generation`]'s default hang guard.
pub(crate) const GENERATION_EXCHANGE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl ExchangeKind {
    /// The hang guard of an exchange of this kind that declares none.
    #[must_use]
    pub fn default_response_timeout(self) -> Duration {
        match self {
            Self::Standard => EXCHANGE_RESPONSE_TIMEOUT,
            Self::Generation => GENERATION_EXCHANGE_RESPONSE_TIMEOUT,
        }
    }

    /// A failure that may come after the request reached the server, with the
    /// retryability this kind allows: a generation is never replayed.
    pub(crate) fn after_send(self, error: AiMuxError) -> AiMuxError {
        match (self, error) {
            (Self::Generation, AiMuxError::ApiCall(mut detail)) if detail.is_retryable => {
                detail.is_retryable = false;
                AiMuxError::ApiCall(detail)
            }
            (_, error) => error,
        }
    }
}

/// The per-operation context of an exchange: the call options' cancellation,
/// and for language-model and decision calls the call id of the active
/// [`DiagnosticScope`].
pub trait ExchangeContext {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal>;
    /// The Core deadline used only to widen a generation's exchange guard.
    /// Providers pass the context through; Core still enforces the deadline.
    fn operation_timeout(&self) -> Option<&aimux_provider::options::TimeoutConfiguration> {
        None
    }
    /// Only language-model and decision calls participate in correlation;
    /// other modalities carry no call id by default.
    fn call_id(&self) -> Option<String> {
        None
    }
}

impl ExchangeContext for aimux_provider::options::CallOptions {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
        self.abort_signal.clone()
    }
    fn call_id(&self) -> Option<String> {
        DiagnosticScope::current().map(|scope| scope.call_id().to_owned())
    }
}

impl ExchangeContext for aimux_provider::decision_model::DecisionCallOptions {
    fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
        self.abort_signal.clone()
    }
    fn call_id(&self) -> Option<String> {
        DiagnosticScope::current().map(|scope| scope.call_id().to_owned())
    }
}

macro_rules! exchange_context_abort_only {
    ($($ty:path),* $(,)?) => {
        $(impl ExchangeContext for $ty {
            fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
                self.abort_signal.clone()
            }
        })*
    };
}

exchange_context_abort_only!(
    aimux_provider::search_model::SearchCallOptions,
    aimux_provider::video_model::VideoCallOptions,
    aimux_provider::transcription_model::TranscriptionCallOptions,
    aimux_provider::embedding_model::EmbeddingCallOptions,
    aimux_provider::reranking_model::RerankingCallOptions,
    aimux_provider::files_model::UploadFileCallOptions,
);

macro_rules! generation_exchange_context {
    ($($ty:path),* $(,)?) => {
        $(impl ExchangeContext for $ty {
            fn abort_signal(&self) -> Option<aimux_provider::AbortSignal> {
                self.abort_signal.clone()
            }
            fn operation_timeout(&self) -> Option<&aimux_provider::options::TimeoutConfiguration> {
                self.timeout.as_ref()
            }
        })*
    };
}

generation_exchange_context!(
    aimux_provider::image_model::ImageCallOptions,
    aimux_provider::speech_model::SpeechCallOptions,
);
