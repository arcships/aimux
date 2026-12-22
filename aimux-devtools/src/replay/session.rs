//! Transport-level offline replay session and `ReplayFetch` (RFC-0048 §5).

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use aimux_provider::content::FilePartData;
use aimux_provider::decision_model::{DecisionState, DecisionStatePart};
use aimux_provider::language_model_message::{
    LanguageModelMessage, ToolPart, ToolResultContent, ToolResultOutput, UserPart,
};
use aimux_provider::shared::FileData;
use aimux_provider::{AbortSignal, SourceError};
use aimux_provider_utils::{
    ExchangePolicyLookup, Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse,
};
use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::recording::{
    Captured, ExchangeTerminal, InputRecord, RecordedExchangePhase, Recording, TransportErrorKind,
    validate_recording,
};
use crate::replay::matcher::{
    PreparedExchange, build_normalizer_string, exchange_model_provider, match_request,
};
use crate::replay::{ExchangeMatcher, ReplayError};

/// Summary returned by [`ReplaySession::verify_consumed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySummary {
    pub consumed: usize,
    pub total: usize,
    pub matcher: ExchangeMatcher,
    pub normalizer: String,
}

/// Returns `true` when `input` references external HTTP(S) media URLs whose
/// offline replay would require network downloads (RFC-0048 §9).
#[must_use]
pub fn input_has_url_media(input: &InputRecord) -> bool {
    if prompt_has_url_media(&input.prompt) {
        return true;
    }
    if let Some(prompt_val) = input.options.get("prompt")
        && let Ok(prompt) = serde_json::from_value::<Vec<LanguageModelMessage>>(prompt_val.clone())
        && prompt_has_url_media(&prompt)
    {
        return true;
    }
    if let Some(state_val) = input.options.get("state")
        && let Ok(state) = serde_json::from_value::<DecisionState>(state_val.clone())
        && decision_state_has_url_media(&state)
    {
        return true;
    }
    json_has_external_image_url(&input.options)
}

fn decision_state_has_url_media(state: &DecisionState) -> bool {
    let DecisionState::Parts(parts) = state else {
        return false;
    };
    parts.iter().any(|part| match part {
        DecisionStatePart::File { data, .. } => file_part_data_has_network_url(data),
        DecisionStatePart::Text { .. } | DecisionStatePart::Json { .. } => false,
    })
}

fn file_part_data_has_network_url(data: &FilePartData) -> bool {
    match data {
        FilePartData::Tagged(FileData::Url { url, .. }) => is_network_url(url),
        FilePartData::String(raw) => is_network_url(raw),
        FilePartData::Tagged(_) | FilePartData::Reference(_) => false,
    }
}

fn prompt_has_url_media(prompt: &[LanguageModelMessage]) -> bool {
    for msg in prompt {
        match msg {
            LanguageModelMessage::User { content, .. } => {
                for part in content {
                    if let UserPart::File(file) = part
                        && matches!(file.data, FileData::Url { .. })
                    {
                        return true;
                    }
                }
            }
            LanguageModelMessage::Tool { content, .. } => {
                for part in content {
                    if let ToolPart::ToolResult(result) = part
                        && let ToolResultOutput::Content { value, .. } = &result.output
                    {
                        for item in value {
                            if let ToolResultContent::File(file) = item
                                && matches!(file.data, FileData::Url { .. })
                            {
                                return true;
                            }
                        }
                    }
                }
            }
            LanguageModelMessage::System { .. } | LanguageModelMessage::Assistant { .. } => {}
        }
    }
    false
}

fn json_has_external_image_url(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(url)) = map.get("url")
                && is_network_url(url)
                && (map.get("type").and_then(Value::as_str) == Some("url")
                    || map.contains_key("mediaType")
                    || map.contains_key("detail"))
            {
                return true;
            }
            map.values().any(json_has_external_image_url)
        }
        Value::Array(items) => items.iter().any(json_has_external_image_url),
        _ => false,
    }
}

fn is_network_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

struct SessionState {
    consumed: Vec<bool>,
    first_error: Option<ReplayError>,
}

struct SessionInner {
    recording: Recording,
    matcher: ExchangeMatcher,
    normalizer: String,
    prepared: Vec<PreparedExchange>,
    state: Mutex<SessionState>,
    cancelled: AtomicBool,
}

impl SessionInner {
    fn record_error(&self, err: ReplayError) {
        let mut state = self.state.lock().unwrap();
        if state.first_error.is_none() {
            state.first_error = Some(err);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Stateful per-scenario offline HTTP transport replay session (RFC-0048 §5.1).
///
/// One session serves one recorded call (including retries and multi-model
/// composite sub-calls via shared [`ReplaySession::fetch`]). Holds no global state.
#[derive(Clone)]
pub struct ReplaySession {
    inner: Arc<SessionInner>,
}

impl std::fmt::Debug for ReplaySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplaySession")
            .field("call_id", &self.inner.recording.call_id)
            .field("matcher", &self.inner.matcher)
            .field("normalizer", &self.inner.normalizer)
            .finish_non_exhaustive()
    }
}

impl ReplaySession {
    /// Creates an offline replay session for `recording` after validating
    /// Schema 3 structure, recomputing `replayability(policy)`, and verifying
    /// eligibility for `matcher`.
    ///
    /// # Errors
    /// Returns [`ReplayError`] if the recording fails validation, contains URL
    /// media inputs requiring downloads, is not mock-replayable, or fails
    /// `Exact` matcher preconditions.
    pub fn new(
        recording: Recording,
        matcher: ExchangeMatcher,
        policy: ExchangePolicyLookup,
    ) -> Result<Self, ReplayError> {
        validate_recording(&recording, 1)?;
        if let Some(input) = recording.input.as_captured()
            && input_has_url_media(input)
        {
            return Err(ReplayError::ReplayNotPossible {
                reasons: vec!["input:url-download-unsupported".to_owned()],
            });
        }
        let replayability = recording.replayability(policy);
        if !replayability.mock {
            return Err(ReplayError::ReplayNotPossible {
                reasons: replayability.reasons,
            });
        }
        if matcher == ExchangeMatcher::Exact {
            let exact_reasons: Vec<String> = replayability
                .reasons
                .iter()
                .filter(|r| r.starts_with("exact:"))
                .cloned()
                .collect();
            if !exact_reasons.is_empty() {
                return Err(ReplayError::ReplayNotPossible {
                    reasons: exact_reasons,
                });
            }
        }

        let normalizer = build_normalizer_string(&recording, matcher, policy);
        let mut prepared = Vec::with_capacity(recording.exchanges.len());
        for ex in &recording.exchanges {
            let model_provider = exchange_model_provider(&recording, ex);
            let ep = policy(model_provider);
            let parsed_url = Url::parse(&ex.request.url).ok();
            let request_body = match &ex.request.body {
                Captured::Captured { value } => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(value)
                        .map_err(|e| ReplayError::InvalidFixture {
                            line: 1,
                            message: format!(
                                "exchange {} request body base64: {e}",
                                ex.exchange_id
                            ),
                        })?;
                    Some(bytes)
                }
                _ => None,
            };
            let response_chunks = match &ex.chunks {
                Captured::Captured { value } => {
                    let mut decoded = Vec::with_capacity(value.len());
                    for (idx, chunk) in value.iter().enumerate() {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(&chunk.data)
                            .map_err(|e| ReplayError::InvalidFixture {
                                line: 1,
                                message: format!(
                                    "exchange {} chunk[{idx}] base64: {e}",
                                    ex.exchange_id
                                ),
                            })?;
                        decoded.push(Bytes::from(bytes));
                    }
                    decoded
                }
                _ => Vec::new(),
            };
            prepared.push(PreparedExchange {
                policy: ep,
                parsed_url,
                request_body,
                response_chunks,
            });
        }

        let count = recording.exchanges.len();
        Ok(Self {
            inner: Arc::new(SessionInner {
                recording,
                matcher,
                normalizer,
                prepared,
                state: Mutex::new(SessionState {
                    consumed: vec![false; count],
                    first_error: None,
                }),
                cancelled: AtomicBool::new(false),
            }),
        })
    }

    /// Returns a leaf [`FetchFunction`] backed strictly by this session (never performs network I/O).
    #[must_use]
    pub fn fetch(&self) -> FetchFunction {
        Arc::new(ReplayFetch {
            inner: self.inner.clone(),
        })
    }

    /// Cancels this replay session, causing subsequent fetch calls and in-flight
    /// body stream reads to fail with `FetchError::Aborted` and record `ReplayCancelled`.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.record_error(ReplayError::ReplayCancelled);
    }

    /// Returns the underlying validated Schema 3 [`Recording`].
    #[must_use]
    pub fn recording(&self) -> &Recording {
        &self.inner.recording
    }

    /// Returns the first replay engine error recorded on this session, if any.
    #[must_use]
    pub fn first_error(&self) -> Option<ReplayError> {
        self.inner.state.lock().unwrap().first_error.clone()
    }

    /// Verifies that every `phase: "model"` exchange was consumed and no engine
    /// error occurred during replay.
    ///
    /// # Errors
    /// Returns the first recorded [`ReplayError`] or [`ReplayError::ReplayUnusedExchange`].
    pub fn verify_consumed(&self) -> Result<ReplaySummary, ReplayError> {
        let state = self.inner.state.lock().unwrap();
        if let Some(err) = state.first_error.clone() {
            return Err(err);
        }
        let mut total = 0usize;
        let mut consumed = 0usize;
        let mut unused = Vec::new();
        for (idx, ex) in self.inner.recording.exchanges.iter().enumerate() {
            if ex.phase != RecordedExchangePhase::Model {
                continue;
            }
            total += 1;
            if state.consumed[idx] {
                consumed += 1;
            } else {
                unused.push(ex.exchange_id.clone());
            }
        }
        if !unused.is_empty() {
            return Err(ReplayError::ReplayUnusedExchange {
                exchange_ids: unused,
            });
        }
        Ok(ReplaySummary {
            consumed,
            total,
            matcher: self.inner.matcher,
            normalizer: self.inner.normalizer.clone(),
        })
    }
}

struct ReplayFetch {
    inner: Arc<SessionInner>,
}

#[async_trait]
impl Fetch for ReplayFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        if self.inner.is_cancelled() {
            self.inner.record_error(ReplayError::ReplayCancelled);
            return Err(FetchError::Aborted);
        }
        if request.signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            return Err(FetchError::Aborted);
        }

        let matched_idx = {
            let mut state = self.inner.state.lock().unwrap();
            match match_request(
                &request,
                &self.inner.recording.exchanges,
                &self.inner.prepared,
                &state.consumed,
                self.inner.matcher,
            ) {
                Ok(idx) => {
                    state.consumed[idx] = true;
                    idx
                }
                Err(err) => {
                    let wire_msg = format!("{}: {err}", err.code());
                    if state.first_error.is_none() {
                        state.first_error = Some(err);
                    }
                    return Err(FetchError::Other(SourceError::from(wire_msg)));
                }
            }
        };

        let exchange = &self.inner.recording.exchanges[matched_idx];
        let Some(resp_head) = &exchange.response else {
            let kind = match exchange.terminal {
                Some(ExchangeTerminal::Error { kind }) => kind,
                _ => TransportErrorKind::Other,
            };
            return Err(replayed_fetch_error(kind));
        };

        let status = StatusCode::from_u16(resp_head.status).map_err(|e| {
            FetchError::Other(SourceError::from(format!(
                "invalid recorded HTTP status {}: {e}",
                resp_head.status
            )))
        })?;
        let mut headers = HeaderMap::new();
        for h in &resp_head.headers {
            let Some(val) = h.value.as_deref() else {
                continue;
            };
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(h.name.as_bytes()),
                HeaderValue::from_str(val),
            ) {
                headers.append(name, value);
            }
        }

        let body = ReplayBodyStream {
            inner: self.inner.clone(),
            exchange_id: exchange.exchange_id.clone(),
            chunks: self.inner.prepared[matched_idx].response_chunks.clone(),
            next_chunk: 0,
            terminal: exchange.terminal,
            terminal_emitted: false,
            signal: request.signal,
        }
        .boxed();

        Ok(FetchResponse {
            status,
            headers,
            url: request.url,
            body,
        })
    }
}

struct ReplayBodyStream {
    inner: Arc<SessionInner>,
    exchange_id: String,
    chunks: Vec<Bytes>,
    next_chunk: usize,
    terminal: Option<ExchangeTerminal>,
    terminal_emitted: bool,
    signal: Option<AbortSignal>,
}

impl Stream for ReplayBodyStream {
    type Item = Result<Bytes, FetchError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.terminal_emitted {
            return Poll::Ready(None);
        }
        if self.inner.is_cancelled() {
            self.inner.record_error(ReplayError::ReplayCancelled);
            self.terminal_emitted = true;
            return Poll::Ready(Some(Err(FetchError::Aborted)));
        }
        if self.signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            self.terminal_emitted = true;
            return Poll::Ready(Some(Err(FetchError::Aborted)));
        }
        if self.next_chunk < self.chunks.len() {
            let chunk = self.chunks[self.next_chunk].clone();
            self.next_chunk += 1;
            return Poll::Ready(Some(Ok(chunk)));
        }
        self.terminal_emitted = true;
        match self.terminal {
            Some(ExchangeTerminal::Completed { .. }) | None => Poll::Ready(None),
            Some(ExchangeTerminal::Error { kind }) => {
                Poll::Ready(Some(Err(replayed_fetch_error(kind))))
            }
            Some(ExchangeTerminal::Abandoned) => {
                let err = ReplayError::ReplayBeyondRecording {
                    exchange_id: self.exchange_id.clone(),
                };
                let msg = format!("{}: {err}", err.code());
                self.inner.record_error(err);
                Poll::Ready(Some(Err(FetchError::Other(SourceError::from(msg)))))
            }
        }
    }
}

fn replayed_fetch_error(kind: TransportErrorKind) -> FetchError {
    match kind {
        TransportErrorKind::Connect => {
            FetchError::Connect(SourceError::from("replayed connect error"))
        }
        TransportErrorKind::Timeout => FetchError::Timeout,
        TransportErrorKind::Aborted => FetchError::Aborted,
        TransportErrorKind::Io => FetchError::Io(SourceError::from("replayed io error")),
        TransportErrorKind::Other => FetchError::Other(SourceError::from("replayed other error")),
    }
}
