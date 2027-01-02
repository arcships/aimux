//! Explicit call-layer observation (`CallObserver`, `CallScope`, RFC-0051).

mod active_call;
mod scope;
mod stream;

pub(crate) use active_call::{ActiveCall, CallGuard, enter_operation, run_attempt};
pub use scope::CallScope;
#[cfg(feature = "generate-text")]
pub(crate) use scope::new_call_id;
pub(crate) use scope::scope_call;
pub(crate) use stream::ObservedStream;

use std::future::Future;
use std::sync::Arc;

use aimux_provider::AbortSignal;

use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingResult};
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::{ImageCallOptions, ImageResult};
use aimux_provider::options::CallOptions;
use aimux_provider::reranking_model::{RerankingCallOptions, RerankingResult};
use aimux_provider::search_model::{SearchCallOptions, SearchResult};
use aimux_provider::speech_model::{SpeechCallOptions, SpeechResult};
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionResult, TranscriptionStreamOptions,
};
use aimux_provider::types::FinishReasonUnified;
use aimux_provider::video_model::{VideoCallOptions, VideoResult};
use aimux_provider_utils::{DiagnosticModel, FetchObserver, ModelCallAttempt};

use crate::decide::{DecideOptions, DecideResult};
use crate::generate_text::LanguageModelUsage;
use crate::operation::OperationSettings;
use crate::util::{retry, timeout};

/// Stable operation kind emitted to [`CallObserver`] and
/// [`aimux_provider_utils::DiagnosticScope::operation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OperationKind {
    LanguageModel,
    Decision,
    Embedding,
    Image,
    Speech,
    Transcription,
    TranscriptionStream,
    Video,
    Rerank,
    Search,
}

impl OperationKind {
    /// Stable diagnostic name written to [`aimux_provider_utils::DiagnosticScope::operation`]
    /// and `tracing` spans.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LanguageModel => "language-model",
            Self::Decision => "decision",
            Self::Embedding => "embedding",
            Self::Image => "image-model",
            Self::Speech => "speech-model",
            Self::Transcription => "transcription-model",
            Self::TranscriptionStream => "transcription-stream",
            Self::Video => "video-model",
            Self::Rerank => "reranking-model",
            Self::Search => "search-model",
        }
    }
}

/// Host-supplied addressable model reference forwarded unchanged to [`CallStartEvent`].
/// Cleared automatically for nested operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTargetRef {
    pub namespace: Arc<str>,
    pub key: Arc<str>,
    pub method: Arc<str>,
    pub model_id: Arc<str>,
}

/// Borrowed event emitted when an operation enters before preparation or validation.
pub struct CallStartEvent<'a> {
    pub call_id: &'a str,
    pub parent_call_id: Option<&'a str>,
    pub operation: OperationKind,
    pub model: &'a DiagnosticModel,
    pub target_ref: Option<&'a CallTargetRef>,
    pub settings: &'a OperationSettings,
}

/// Borrowed, zero-copy input view covering all 10 operation kinds (11 primary entrypoints).
#[non_exhaustive]
pub enum CallInput<'a> {
    LanguageModel {
        options: &'a CallOptions,
        settings: &'a OperationSettings,
    },
    Decision {
        options: &'a DecideOptions,
    },
    Embedding {
        options: &'a EmbeddingCallOptions,
    },
    Image {
        options: &'a ImageCallOptions,
    },
    Speech {
        options: &'a SpeechCallOptions,
    },
    Transcription {
        options: &'a TranscriptionCallOptions,
    },
    TranscriptionStream {
        options: &'a TranscriptionStreamOptions,
    },
    Video {
        options: &'a VideoCallOptions,
    },
    Rerank {
        options: &'a RerankingCallOptions,
    },
    Search {
        options: &'a SearchCallOptions,
    },
}

/// Borrowed event emitted after validation and preparation succeed, before model invocation.
pub struct CallInputEvent<'a> {
    pub call_id: &'a str,
    pub input: CallInput<'a>,
}

/// Borrowed event emitted when each logical `(seq, attempt)` model call begins.
pub struct ModelCallEvent<'a> {
    pub call_id: &'a str,
    pub model_call: ModelCallAttempt,
    pub parent: Option<ModelCallAttempt>,
    pub step_label: Option<&'a str>,
    pub model: Option<&'a DiagnosticModel>,
}

/// Borrowed, zero-copy terminal outcome view covering all 10 operation kinds.
#[non_exhaustive]
pub enum CallOutcome<'a> {
    LanguageModel {
        finish_reason: FinishReasonUnified,
        usage: &'a LanguageModelUsage,
    },
    Decision {
        result: &'a DecideResult,
    },
    Embedding {
        result: &'a EmbeddingResult,
    },
    Image {
        result: &'a ImageResult,
    },
    Speech {
        result: &'a SpeechResult,
    },
    Transcription {
        result: &'a TranscriptionResult,
    },
    TranscriptionStream {
        text: &'a str,
        duration_in_seconds: Option<f64>,
    },
    Video {
        result: &'a VideoResult,
    },
    Rerank {
        result: &'a RerankingResult,
    },
    Search {
        result: &'a SearchResult,
    },
    Error {
        error: &'a AiMuxError,
        usage: Option<&'a LanguageModelUsage>,
    },
    Cancelled,
    Incomplete,
}

/// Borrowed event emitted once when an operation reaches a terminal outcome.
pub struct CallFinishEvent<'a> {
    pub call_id: &'a str,
    pub outcome: CallOutcome<'a>,
}

/// Non-blocking, infallible call-layer observer trait.
pub trait CallObserver: Send + Sync + 'static {
    /// Optional transport-leaf observer automatically installed into
    /// [`aimux_provider_utils::DiagnosticScope`].
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> {
        None
    }

    /// Invoked at operation entry before preparation and validation.
    fn on_call_started(&self, _event: &CallStartEvent<'_>) {}

    /// Invoked once standardized input is ready after preparation and validation.
    fn on_call_input(&self, _event: &CallInputEvent<'_>) {}

    /// Invoked when each logical `(seq, attempt)` model call starts.
    fn on_model_call(&self, _event: &ModelCallEvent<'_>) {}

    /// Invoked once when the operation finishes, errors, aborts, or is cancelled.
    fn on_call_finished(&self, _event: &CallFinishEvent<'_>) {}

    /// Invoked once after every `on_exchange_finished` and (on non-panic paths)
    /// `on_call_finished` for `call_id` have returned. Must not panic.
    fn on_transport_closed(&self, _call_id: &str) {}
}

pub(crate) struct SimpleCallContext<'a, Opts> {
    pub(crate) kind: OperationKind,
    pub(crate) provider: &'a str,
    pub(crate) model_id: &'a str,
    pub(crate) settings: OperationSettings,
    pub(crate) abort_signal: Option<AbortSignal>,
    pub(crate) options: &'a Opts,
}

/// Shared execution skeleton for simple single-call modalities (`embed`, `generate_image`,
/// `generate_speech`, `rerank`, `search`).
pub(crate) async fn run_simple_operation<Opts, Res, F, Fut>(
    ctx: SimpleCallContext<'_, Opts>,
    make_input: impl FnOnce(&Opts) -> CallInput<'_>,
    make_outcome: impl FnOnce(&Res) -> CallOutcome<'_>,
    call: F,
) -> Result<Res, AiMuxError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Res, AiMuxError>>,
{
    let active = enter_operation(ctx.kind, ctx.provider, ctx.model_id, &ctx.settings);
    let result = async {
        let op_timeout = timeout::OperationTimeout::new(ctx.settings.timeout.unwrap_or_default())?;
        let retries = retry::prepare_retries(ctx.settings.max_retries, ctx.abort_signal.clone());
        active.emit_input(make_input(ctx.options));
        timeout::run(
            active.run_scoped(retries.retry(call)),
            ctx.abort_signal.as_ref(),
            op_timeout,
        )
        .await
    }
    .await;
    active.finish_result(&result, make_outcome);
    result
}
