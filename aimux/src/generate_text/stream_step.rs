//! Streamed step state, content collector, and bounded provider pump.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::{Stream, StreamExt};
use tokio::sync::mpsc;

use super::convert_content::ms_between;
use super::step_result::{StepResponseMetadata, StepResultPerformance};
use super::text_stream_part::TextStreamPart;
use super::usage::{LanguageModelUsage, add_language_model_usage, as_language_model_usage};
use crate::util::timeout;
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::result::GenerateContent;
use aimux_provider::shared::SharedHeaders;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReasonUnified, ProviderMetadata, Warning};

/// Matches the AI SDK's `isOutputChunk`: only chunks containing model output
/// start or reset the first/chunk output timers.
pub(super) fn is_output_chunk<C, A, R>(part: &StreamPart<C, A, R>) -> bool {
    match part {
        StreamPart::TextDelta { delta, .. }
        | StreamPart::ReasoningDelta { delta, .. }
        | StreamPart::ToolInputDelta { delta, .. } => !delta.is_empty(),
        StreamPart::ToolCall(_) | StreamPart::File(_) | StreamPart::ReasoningFile(_) => true,
        _ => false,
    }
}

/// The state of the streamed step: what `stream-text.ts:2736-2780` keeps
/// per step, plus the output timing of `stream-language-model-call.ts:441-460`.
pub(super) struct StreamStep {
    pub(super) started: bool,
    pub(super) warnings: Vec<Warning>,
    /// A finish or error chunk arrived.
    pub(super) terminal: bool,
    pub(super) saw_output: bool,
    pub(super) finish_reason: FinishReasonUnified,
    raw_finish_reason: Option<String>,
    usage: LanguageModelUsage,
    provider_metadata: Option<ProviderMetadata>,
    response: aimux_provider::types::ResponseMetadata,
    call_started: Instant,
    first_output_ms: Option<f64>,
    previous_output: Option<Instant>,
    chunk_gaps_ms: Vec<f64>,
    /// The model call's performance, known once its finish chunk arrived.
    model_call_performance: Option<StepResultPerformance>,
}

impl StreamStep {
    pub(super) fn new(
        call_started: Instant,
        response: aimux_provider::types::ResponseMetadata,
    ) -> Self {
        Self {
            started: false,
            warnings: Vec::new(),
            terminal: false,
            saw_output: false,
            finish_reason: FinishReasonUnified::Other,
            raw_finish_reason: None,
            usage: LanguageModelUsage::default(),
            provider_metadata: None,
            response,
            call_started,
            first_output_ms: None,
            previous_output: None,
            chunk_gaps_ms: Vec::new(),
            model_call_performance: None,
        }
    }

    /// Output timing by arrival time (`stream-language-model-call.ts:450-460`).
    pub(super) fn record_chunk(&mut self, part: &StreamPart, arrived: Instant) {
        if !is_output_chunk(part) {
            return;
        }
        self.saw_output = true;
        if self.first_output_ms.is_none() {
            self.first_output_ms = Some(ms_between(self.call_started, arrived));
        } else if let Some(previous) = self.previous_output {
            self.chunk_gaps_ms.push(ms_between(previous, arrived));
        }
        self.previous_output = Some(arrived);
    }

    /// `model-call-response-metadata` (stream-text.ts:2962-2968).
    pub(super) fn response_metadata(&mut self, metadata: aimux_provider::types::ResponseMetadata) {
        if metadata.id.is_some() {
            self.response.id = metadata.id;
        }
        if metadata.timestamp.is_some() {
            self.response.timestamp = metadata.timestamp;
        }
        if metadata.model_id.is_some() {
            self.response.model_id = metadata.model_id;
        }
    }

    /// The finish chunk: usage and the model call's performance
    /// (`stream-language-model-call.ts:593-624`, stream-text.ts:2971-2983).
    pub(super) fn finish(
        &mut self,
        finish_reason: aimux_provider::types::FinishReason,
        usage: &aimux_provider::types::Usage,
        provider_metadata: Option<ProviderMetadata>,
        arrived: Instant,
    ) {
        self.terminal = true;
        self.finish_reason = finish_reason.unified;
        self.raw_finish_reason = finish_reason.raw;
        self.usage = as_language_model_usage(usage);
        self.provider_metadata = provider_metadata;
        self.model_call_performance = Some(StepResultPerformance::new(
            &self.usage,
            ms_between(self.call_started, arrived),
            0.0,
            self.first_output_ms,
            &self.chunk_gaps_ms,
        ));
    }

    /// The `finish-step` and `finish` parts (stream-text.ts:3032-3048,
    /// :3128-3134). Without a finish chunk the model call's performance
    /// stays zero (`createModelCallPerformance`, :2755-2767).
    pub(super) fn into_parts(
        self,
        headers: Option<SharedHeaders>,
        step_started: Instant,
    ) -> (TextStreamPart, TextStreamPart) {
        let mut performance = self.model_call_performance.unwrap_or_default();
        performance.step_time_ms = ms_between(step_started, Instant::now());
        let total_usage = add_language_model_usage(&LanguageModelUsage::default(), &self.usage);
        (
            TextStreamPart::FinishStep {
                response: StepResponseMetadata {
                    id: self.response.id.unwrap_or_default(),
                    timestamp: self
                        .response
                        .timestamp
                        .unwrap_or_else(aimux_provider::timestamp::Timestamp::now),
                    model_id: self.response.model_id.unwrap_or_default(),
                    headers,
                },
                usage: self.usage,
                performance,
                finish_reason: self.finish_reason,
                raw_finish_reason: self.raw_finish_reason.clone(),
                provider_metadata: self.provider_metadata,
            },
            TextStreamPart::Finish {
                finish_reason: self.finish_reason,
                raw_finish_reason: self.raw_finish_reason,
                total_usage,
            },
        )
    }
}

/// The provider content of a streamed model call, collected as upstream
/// collects `rawModelCallContent` (`stream-language-model-call.ts:434`): text
/// and reasoning blocks by id (`upsertTextContentPart`, `:892-953`), the
/// other content parts as they arrive (`:583`, `:692`, `:734`, `:761`,
/// `:836-842`).
#[derive(Default)]
pub(super) struct StreamedContent {
    pub(super) content: Vec<GenerateContent>,
    text: HashMap<String, usize>,
    reasoning: HashMap<String, usize>,
}

impl StreamedContent {
    pub(super) fn observe(&mut self, part: &StreamPart) {
        match part {
            StreamPart::TextStart {
                id,
                provider_metadata,
            } => self.upsert_text(id, None, provider_metadata.as_ref()),
            StreamPart::TextDelta {
                id,
                delta,
                provider_metadata,
            } => self.upsert_text(id, Some(delta), provider_metadata.as_ref()),
            StreamPart::TextEnd {
                id,
                provider_metadata,
            } => {
                self.upsert_text(id, None, provider_metadata.as_ref());
                self.text.remove(id);
            }
            StreamPart::ReasoningStart {
                id,
                provider_metadata,
            } => self.upsert_reasoning(id, None, provider_metadata.as_ref()),
            StreamPart::ReasoningDelta {
                id,
                delta,
                provider_metadata,
            } => self.upsert_reasoning(id, Some(delta), provider_metadata.as_ref()),
            StreamPart::ReasoningEnd {
                id,
                provider_metadata,
            } => {
                self.upsert_reasoning(id, None, provider_metadata.as_ref());
                self.reasoning.remove(id);
            }
            StreamPart::File(file) => self.content.push(GenerateContent::File(file.clone())),
            StreamPart::ReasoningFile(file) => self
                .content
                .push(GenerateContent::ReasoningFile(file.clone())),
            StreamPart::ToolCall(call) => {
                self.content.push(GenerateContent::ToolCall(call.clone()))
            }
            StreamPart::ToolApprovalRequest(request) => self
                .content
                .push(GenerateContent::ToolApprovalRequest(request.clone())),
            StreamPart::ToolResult(result) => self
                .content
                .push(GenerateContent::ToolResult(result.clone())),
            StreamPart::Custom {
                kind,
                provider_metadata,
            } => self.content.push(GenerateContent::Custom {
                kind: kind.clone(),
                provider_metadata: provider_metadata.clone(),
            }),
            StreamPart::Source(source) => {
                self.content.push(GenerateContent::Source(source.clone()))
            }
            _ => {}
        }
    }

    fn upsert_text(
        &mut self,
        id: &str,
        delta: Option<&str>,
        provider_metadata: Option<&ProviderMetadata>,
    ) {
        let index = match self.text.get(id) {
            Some(&idx) => idx,
            None => {
                let idx = self.content.len();
                self.content.push(GenerateContent::Text {
                    text: String::new(),
                    provider_metadata: provider_metadata.cloned(),
                });
                self.text.insert(id.to_owned(), idx);
                idx
            }
        };
        if let GenerateContent::Text {
            text,
            provider_metadata: metadata,
        } = &mut self.content[index]
        {
            text.push_str(delta.unwrap_or_default());
            if provider_metadata.is_some() {
                metadata.clone_from(&provider_metadata.cloned());
            }
        }
    }

    fn upsert_reasoning(
        &mut self,
        id: &str,
        delta: Option<&str>,
        provider_metadata: Option<&ProviderMetadata>,
    ) {
        let index = match self.reasoning.get(id) {
            Some(&idx) => idx,
            None => {
                let idx = self.content.len();
                self.content.push(GenerateContent::Reasoning(
                    aimux_provider::result::ReasoningOutput {
                        text: String::new(),
                        provider_metadata: provider_metadata.cloned(),
                    },
                ));
                self.reasoning.insert(id.to_owned(), idx);
                idx
            }
        };
        if let GenerateContent::Reasoning(reasoning) = &mut self.content[index] {
            reasoning.text.push_str(delta.unwrap_or_default());
            if provider_metadata.is_some() {
                reasoning.provider_metadata = provider_metadata.cloned();
            }
        }
    }
}

pub(super) fn remove_active_part(active: &mut Vec<String>, id: &str) -> bool {
    active
        .iter()
        .position(|part| part == id)
        .is_some_and(|index| {
            active.swap_remove(index);
            true
        })
}

/// A malformed individual frame does not prove that the transport is dead:
/// SSE framing lets a later event still be valid. `Finish` and transport/Core
/// errors are terminal so the stream is not polled past a dead source.
fn is_terminal_item(item: &Result<StreamPart, AiMuxError>) -> bool {
    matches!(item, Ok(StreamPart::Finish { .. }))
        || matches!(item, Err(error) if !error.is_recoverable_stream_error())
}

/// Aborts the stream pump task when the returned stream is dropped, so an
/// abandoned stream leaves no task driving the provider connection.
pub(super) struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) type PumpItem = (Instant, Result<StreamPart, AiMuxError>);
pub(super) type OverflowError = Arc<Mutex<Option<(Instant, AiMuxError)>>>;

pub(super) fn spawn_stream_pump(
    mut provider_stream: impl Stream<Item = Result<StreamPart, AiMuxError>> + Unpin + Send + 'static,
    pump_abort: Option<AbortSignal>,
    operation_deadline: Option<timeout::TimeoutDeadline>,
    first_chunk_deadline: Option<timeout::TimeoutDeadline>,
    chunk_ms: Option<u64>,
) -> (AbortOnDrop, mpsc::Receiver<PumpItem>, OverflowError) {
    const STREAM_PUMP_CHANNEL_CAPACITY: usize = 256;
    let (tx, rx) = mpsc::channel(STREAM_PUMP_CHANNEL_CAPACITY);
    let overflow_error: OverflowError = Arc::new(Mutex::new(None));
    let pump_overflow_error = overflow_error.clone();
    let pump = tokio::spawn(async move {
        let mut chunk_deadline = first_chunk_deadline;
        let send_terminal_err = |tx: &mpsc::Sender<PumpItem>,
                                 overflow: &Mutex<Option<(Instant, AiMuxError)>>,
                                 ts: Instant,
                                 err: AiMuxError| {
            if let Err(mpsc::error::TrySendError::Full((_, Err(err)))) = tx.try_send((ts, Err(err)))
            {
                *overflow
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((ts, err));
            }
        };

        loop {
            let next = tokio::select! {
                biased;
                // Dropping the provider stream cancels the in-flight HTTP
                // exchange; the consumer side reports the abort.
                () = timeout::wait_for_abort(pump_abort.as_ref()) => break,
                () = timeout::wait_for_deadline(operation_deadline) => {
                    send_terminal_err(
                        &tx,
                        &pump_overflow_error,
                        Instant::now(),
                        operation_deadline
                            .expect("operation deadline future only resolves for a deadline")
                            .error(),
                    );
                    break;
                }
                () = timeout::wait_for_deadline(chunk_deadline) => {
                    send_terminal_err(
                        &tx,
                        &pump_overflow_error,
                        Instant::now(),
                        chunk_deadline
                            .expect("chunk deadline future only resolves for a deadline")
                            .error(),
                    );
                    break;
                }
                item = provider_stream.next() => item,
            };

            let Some(item) = next else { break };
            let arrived = Instant::now();
            let terminal = is_terminal_item(&item);
            let is_output = matches!(&item, Ok(part) if is_output_chunk(part));

            // Fast path: if the bounded channel has space, enqueue immediately
            // without awaiting or perturbing timers. Only when the 256-slot
            // channel is full do we await consumer backpressure.
            match tx.try_send((arrived, item)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => break,
                Err(mpsc::error::TrySendError::Full(pending_item)) => {
                    let send_started = Instant::now();
                    let send_res = tokio::select! {
                        biased;
                        () = timeout::wait_for_abort(pump_abort.as_ref()) => break,
                        () = timeout::wait_for_deadline(operation_deadline) => {
                            send_terminal_err(
                                &tx,
                                &pump_overflow_error,
                                Instant::now(),
                                operation_deadline
                                    .expect("operation deadline future only resolves for a deadline")
                                    .error(),
                            );
                            break;
                        }
                        res = tx.send(pending_item) => res,
                    };
                    if send_res.is_err() {
                        break;
                    }
                    if !is_output && let Some(deadline) = &mut chunk_deadline {
                        let blocked_dur = Instant::now().saturating_duration_since(send_started);
                        if let Some(shifted) = deadline.at.checked_add(blocked_dur) {
                            deadline.at = shifted;
                        }
                    }
                }
            }
            if terminal {
                break;
            }
            if is_output {
                chunk_deadline = match chunk_ms
                    .map(|duration_ms| timeout::TimeoutDeadline::from_now("Chunk", duration_ms))
                    .transpose()
                {
                    Ok(deadline) => deadline,
                    Err(error) => {
                        send_terminal_err(&tx, &pump_overflow_error, Instant::now(), error);
                        break;
                    }
                };
            }
        }
    });
    (AbortOnDrop(pump), rx, overflow_error)
}

/// Convert a triggered caller abort signal into a stream `Abort` part.
pub(super) fn aborted_stream_part(abort_signal: Option<&AbortSignal>) -> TextStreamPart {
    let error = abort_signal.map_or_else(
        || AiMuxError::Aborted("request aborted".into()),
        AiMuxError::from_abort_signal,
    );
    TextStreamPart::Abort {
        reason: Some(error.to_string()),
    }
}

/// Convert an expired stream/operation deadline into its `AiMuxError::Timeout`.
pub(super) fn exceeded_deadline_error(deadline: Option<timeout::TimeoutDeadline>) -> AiMuxError {
    deadline.map_or_else(
        || AiMuxError::Timeout("operation deadline exceeded".into()),
        timeout::TimeoutDeadline::error,
    )
}

/// Track active text/reasoning part ids and report missing start events
/// (`stream-text.ts:1540-1636`).
pub(super) fn check_active_stream_part(
    part: &TextStreamPart,
    active_text: &mut Vec<String>,
    active_reasoning: &mut Vec<String>,
) -> Option<String> {
    match part {
        TextStreamPart::TextStart { id, .. } => {
            if !active_text.contains(id) {
                active_text.push(id.clone());
            }
            None
        }
        TextStreamPart::TextDelta { id, .. } => {
            (!active_text.contains(id)).then(|| format!("text part {id} not found"))
        }
        TextStreamPart::TextEnd { id, .. } => {
            (!remove_active_part(active_text, id)).then(|| format!("text part {id} not found"))
        }
        TextStreamPart::ReasoningStart { id, .. } => {
            if !active_reasoning.contains(id) {
                active_reasoning.push(id.clone());
            }
            None
        }
        TextStreamPart::ReasoningDelta { id, .. } => {
            (!active_reasoning.contains(id)).then(|| format!("reasoning part {id} not found"))
        }
        TextStreamPart::ReasoningEnd { id, .. } => (!remove_active_part(active_reasoning, id))
            .then(|| format!("reasoning part {id} not found")),
        _ => None,
    }
}
