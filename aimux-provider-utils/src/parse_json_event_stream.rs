//! SSE (Server-Sent Events) decoding for streaming model responses.
//!
//! The parser is the [`sse-stream`](https://crates.io/crates/sse-stream) crate
//! (the WHATWG "parsing an event stream" algorithm: `\n`, `\r` and `\r\n`
//! line endings in any mix, a leading UTF-8 BOM, `field: value` with one
//! optional leading space, lines without `:` as empty-valued fields,
//! `:`-prefixed comments, an `id` containing U+0000 ignored, `retry` only when
//! all ASCII digits, unknown fields ignored, a partial block at end of stream
//! dropped).
//!
//! This module is the thin adapter that gives it the AI SDK's dispatch
//! semantics, the way `parseJsonEventStream` wraps `eventsource-parser`:
//!
//! - a block is dispatched only if it had at least one `data` line; comment-
//!   only and metadata-only blocks are dropped;
//! - an empty `event` value means no event type;
//! - `retry` is reported on the event it was parsed with (upstream reports it
//!   through `onRetry`), so a `retry` block without `data` is dropped;
//! - a single event is limited to [`DEFAULT_MAX_EVENT_SIZE`] bytes, as
//!   `parseJsonEventStream` limits it to 64 MiB; a larger event fails with
//!   [`SseError::EventTooLarge`] and ends the stream.
//!
//! Differences from upstream kept on purpose: a field value that is not valid
//! UTF-8 is a strict [`SseError::Utf8`] and ends the stream (upstream decodes
//! lossily), and a transport error ends the stream after it is reported.

use std::error::Error as StdError;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use futures::Stream;
use pin_project_lite::pin_project;
use sse_stream::SseByteStream;
use thiserror::Error;

/// The default maximum size of a single SSE event, in bytes: 64 MiB, the
/// `parseJsonEventStream` default.
pub const DEFAULT_MAX_EVENT_SIZE: usize = 64 * 1024 * 1024;

/// A terminal decoding error: after yielding one, the stream ends.
#[derive(Debug, Error)]
pub enum SseError {
    /// A recognized field value (`data`, `event`, `id`, `retry`) is not valid
    /// UTF-8.
    #[error("utf-8 decode error: {0}")]
    Utf8(#[source] std::str::Utf8Error),
    /// The underlying byte stream failed; the source is the transport error.
    #[error("stream error: {0}")]
    Stream(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A single event exceeded the configured limit while being buffered.
    #[error("SSE event exceeded the maximum size of {max_event_size} bytes")]
    EventTooLarge { max_event_size: usize },
    /// Any other decoder error.
    #[error("SSE decode error: {0}")]
    Decode(#[source] sse_stream::Error),
}

/// Maps a decoder error, recovering the size-limit variant that the decoder
/// wraps as a body error.
fn map_input_error<E>(error: sse_stream::Error) -> SseError
where
    E: StdError + Send + Sync + 'static,
{
    match error {
        sse_stream::Error::Body(source) => match source.downcast::<SseInputError<E>>() {
            Ok(source) => match *source {
                SseInputError::EventTooLarge { max_event_size } => {
                    SseError::EventTooLarge { max_event_size }
                }
                SseInputError::Transport(source) => SseError::Stream(Box::new(source)),
            },
            Err(source) => SseError::Stream(source),
        },
        other => other.into(),
    }
}

impl From<sse_stream::Error> for SseError {
    fn from(error: sse_stream::Error) -> Self {
        match error {
            sse_stream::Error::Body(source) => Self::Stream(source),
            sse_stream::Error::Utf8Parse(source) => Self::Utf8(source),
            other => Self::Decode(other),
        }
    }
}

/// A parsed SSE event.
#[derive(Debug, Clone, Default)]
pub struct SseEvent {
    /// The `event:` field (`None` when absent or empty).
    pub event: Option<String>,
    /// The `data:` field; multiple `data` lines are joined with `\n`.
    pub data: String,
    /// The `id:` field (optional).
    pub id: Option<String>,
    /// The `retry:` field (optional; all-digit values only).
    pub retry: Option<u64>,
}

/// The bounds a transport error needs to be reported through [`SseError`].
#[doc(hidden)]
pub trait SseStreamError: StdError + Send + Sync + 'static {}

impl<E: StdError + Send + Sync + 'static> SseStreamError for E {}

/// An input error: the transport's, or an event over the size limit.
#[derive(Debug, Error)]
enum SseInputError<E> {
    #[error(transparent)]
    Transport(E),
    #[error("SSE event exceeded the maximum size of {max_event_size} bytes")]
    EventTooLarge { max_event_size: usize },
}

pin_project! {
    /// Tracks the bytes of the event currently being buffered and fails the
    /// input stream before they exceed `max_event_size`.
    struct SizeLimited<S> {
        #[pin]
        inner: S,
        max_event_size: usize,
        buffered: usize,
        // The previous byte ended a line.
        at_line_start: bool,
        // The previous byte was `\r`, whose `\n` belongs to the same break.
        after_cr: bool,
        finished: bool,
    }
}

impl<S, E> Stream for SizeLimited<S>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: SseStreamError,
{
    type Item = Result<Bytes, SseInputError<E>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self.project();
        if *this.finished {
            return Poll::Ready(None);
        }
        match ready!(this.inner.as_mut().poll_next(cx)) {
            None => Poll::Ready(None),
            Some(Err(error)) => {
                *this.finished = true;
                Poll::Ready(Some(Err(SseInputError::Transport(error))))
            }
            Some(Ok(bytes)) => {
                let mut buffered = *this.buffered;
                for byte in bytes.iter().copied() {
                    buffered += 1;
                    match byte {
                        b'\n' if *this.after_cr => *this.after_cr = false,
                        b'\n' if *this.at_line_start => {
                            buffered = 0;
                            *this.at_line_start = false;
                        }
                        b'\n' => *this.at_line_start = true,
                        b'\r' => {
                            if *this.at_line_start {
                                buffered = 0;
                                *this.at_line_start = false;
                            } else {
                                *this.at_line_start = true;
                            }
                            *this.after_cr = true;
                        }
                        _ => {
                            *this.after_cr = false;
                            *this.at_line_start = false;
                        }
                    }
                    if buffered > *this.max_event_size {
                        *this.buffered = buffered;
                        *this.finished = true;
                        return Poll::Ready(Some(Err(SseInputError::EventTooLarge {
                            max_event_size: *this.max_event_size,
                        })));
                    }
                }
                *this.buffered = buffered;
                Poll::Ready(Some(Ok(bytes)))
            }
        }
    }
}

pin_project! {
    /// An adapter that decodes a byte stream into SSE events.
    pub struct SseStream<S, E>
    where
        S: Stream<Item = Result<Bytes, E>>,
        E: SseStreamError,
    {
        #[pin]
        inner: SseByteStream<SizeLimited<S>>,
        _err: PhantomData<E>,
    }
}

impl<S, E> SseStream<S, E>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: SseStreamError,
{
    /// Decode with the default single-event limit,
    /// [`DEFAULT_MAX_EVENT_SIZE`].
    pub fn new(stream: S) -> Self {
        Self::with_max_event_size(stream, DEFAULT_MAX_EVENT_SIZE)
    }

    /// Decode with an explicit single-event limit in bytes.
    pub fn with_max_event_size(stream: S, max_event_size: usize) -> Self {
        Self {
            inner: SseByteStream::new(SizeLimited {
                inner: stream,
                max_event_size,
                buffered: 0,
                at_line_start: false,
                after_cr: false,
                finished: false,
            }),
            _err: PhantomData,
        }
    }
}

impl<S, E> Stream for SseStream<S, E>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: SseStreamError,
{
    type Item = Result<SseEvent, SseError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self.project();
        loop {
            match ready!(this.inner.as_mut().poll_next(cx)) {
                None => return Poll::Ready(None),
                Some(Err(error)) => {
                    return Poll::Ready(Some(Err(map_input_error::<E>(error))));
                }
                Some(Ok(block)) => {
                    // Dispatch only blocks that carried at least one `data`
                    // line (`dataLines > 0` upstream).
                    let Some(data) = block.data else { continue };
                    return Poll::Ready(Some(Ok(SseEvent {
                        event: block.event.filter(|event| !event.is_empty()),
                        data,
                        id: block.id,
                        retry: block.retry,
                    })));
                }
            }
        }
    }
}
