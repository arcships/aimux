//! Generic observed stream wrapper for `stream_text` and `stream_transcribe`.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::Stream;

use super::scope::sync_call_scope;
use super::{CallGuard, CallOutcome, CallScope};
use crate::generate_text::{LanguageModelUsage, TextStreamPart};
use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::TranscriptionStreamPart;
use aimux_provider::types::FinishReasonUnified;
use aimux_provider_utils::DiagnosticScope;

pub(crate) enum StreamPartEvent<'a> {
    LanguageModelFinish {
        finish_reason: FinishReasonUnified,
        usage: &'a LanguageModelUsage,
    },
    TranscriptionFinish {
        text: &'a str,
        duration_in_seconds: Option<f64>,
    },
    Abort,
    Error(AiMuxError),
    Other,
}

pub(crate) trait ObservedStreamPart {
    fn observe_part(&self) -> StreamPartEvent<'_>;
}

impl ObservedStreamPart for TextStreamPart {
    fn observe_part(&self) -> StreamPartEvent<'_> {
        match self {
            Self::Finish {
                finish_reason,
                total_usage,
                ..
            } => StreamPartEvent::LanguageModelFinish {
                finish_reason: *finish_reason,
                usage: total_usage,
            },
            Self::Abort { .. } => StreamPartEvent::Abort,
            Self::Error { error } => StreamPartEvent::Error(error.clone()),
            _ => StreamPartEvent::Other,
        }
    }
}

impl ObservedStreamPart for TranscriptionStreamPart {
    fn observe_part(&self) -> StreamPartEvent<'_> {
        match self {
            Self::Finish {
                text,
                duration_in_seconds,
                ..
            } => StreamPartEvent::TranscriptionFinish {
                text,
                duration_in_seconds: *duration_in_seconds,
            },
            Self::Error { error } => {
                let message = error
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| error.to_string());
                StreamPartEvent::Error(AiMuxError::other(message))
            }
            _ => StreamPartEvent::Other,
        }
    }
}

/// Stream wrapper that finishes a [`CallGuard`] on terminal part, EOF, error, or drop.
pub(crate) struct ObservedStream<S> {
    inner: S,
    guard: CallGuard,
    pending_error: Option<AiMuxError>,
    bind_scopes: Option<Option<CallScope>>,
}

impl<S> ObservedStream<S> {
    pub(crate) fn new(inner: S, guard: CallGuard, bind_scopes: Option<Option<CallScope>>) -> Self {
        Self {
            inner,
            guard,
            pending_error: None,
            bind_scopes,
        }
    }

    fn flush_pending_error(&mut self, usage: Option<&LanguageModelUsage>) -> bool {
        if let Some(error) = self.pending_error.take() {
            self.guard.finish(CallOutcome::Error {
                error: &error,
                usage,
            });
            true
        } else {
            false
        }
    }
}

impl<S, P> Stream for ObservedStream<S>
where
    S: Stream<Item = Result<P, AiMuxError>> + Unpin,
    P: ObservedStreamPart,
{
    type Item = Result<P, AiMuxError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let next = if let Some(call_scope) = &this.bind_scopes {
            let diag = this.guard.scope_clone();
            sync_call_scope(call_scope.clone(), || {
                DiagnosticScope::sync_scope(diag, || Pin::new(&mut this.inner).poll_next(cx))
            })
        } else {
            Pin::new(&mut this.inner).poll_next(cx)
        };

        match &next {
            Poll::Ready(Some(Ok(part))) => match part.observe_part() {
                StreamPartEvent::LanguageModelFinish {
                    finish_reason,
                    usage,
                } => {
                    if !this.flush_pending_error(Some(usage)) {
                        this.guard.finish(CallOutcome::LanguageModel {
                            finish_reason,
                            usage,
                        });
                    }
                }
                StreamPartEvent::TranscriptionFinish {
                    text,
                    duration_in_seconds,
                } => {
                    if !this.flush_pending_error(None) {
                        this.guard.finish(CallOutcome::TranscriptionStream {
                            text,
                            duration_in_seconds,
                        });
                    }
                }
                StreamPartEvent::Abort => {
                    if !this.flush_pending_error(None) {
                        this.guard.finish(CallOutcome::Cancelled);
                    }
                }
                StreamPartEvent::Error(error) => {
                    if !this.guard.is_finished() && this.pending_error.is_none() {
                        this.pending_error = Some(error);
                    }
                }
                StreamPartEvent::Other => {}
            },
            Poll::Ready(Some(Err(error))) => {
                if error.is_recoverable_stream_error() {
                    if !this.guard.is_finished() && this.pending_error.is_none() {
                        this.pending_error = Some(error.clone());
                    }
                } else if !this.flush_pending_error(None) {
                    this.guard.finish(CallOutcome::Error { error, usage: None });
                }
            }
            Poll::Ready(None) => {
                if !this.flush_pending_error(None) {
                    this.guard.finish(CallOutcome::Incomplete);
                }
            }
            Poll::Pending => {}
        }

        next
    }
}

impl<S> Drop for ObservedStream<S> {
    fn drop(&mut self) {
        if !self.guard.is_finished() {
            if std::thread::panicking() {
                self.guard.abort_on_panic();
            } else if !self.flush_pending_error(None) {
                self.guard.finish(CallOutcome::Cancelled);
            }
        }
    }
}
