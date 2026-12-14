//! Strict Schema 3 parser, structural validator, and `replayability` recomputation
//! (RFC-0048 §3).

use std::collections::{HashMap, HashSet};

use aimux_provider_utils::{ExchangePolicyLookup, HeaderClass};
use base64::Engine;

use crate::recording::exchange::{Exchange, ExchangeTerminal, RecordedExchangePhase};
use crate::recording::schema::{
    Captured, ModelCallRef, OutcomeStatus, RECORDING_SCHEMA, Recording, RecordingOperation,
    Replayability,
};
use crate::replay::ReplayError;

fn invalid(line: usize, message: impl Into<String>) -> ReplayError {
    ReplayError::InvalidFixture {
        line,
        message: message.into(),
    }
}

/// Parses one JSONL line strictly as Schema 3, checking `schema` before full
/// field deserialization and validating all structural invariants.
pub(crate) fn parse_recording_line(
    raw: &str,
    line: usize,
    max_line_bytes: usize,
) -> Result<Recording, ReplayError> {
    if raw.len() > max_line_bytes {
        return Err(ReplayError::ReplayResourceLimit {
            what: format!(
                "line {line} length {} exceeds max_line_bytes ({max_line_bytes})",
                raw.len()
            ),
        });
    }
    let probe: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| invalid(line, format!("invalid JSON: {e}")))?;
    let obj = probe
        .as_object()
        .ok_or_else(|| invalid(line, "recording line must be a JSON object"))?;
    let schema_val = obj
        .get("schema")
        .ok_or_else(|| invalid(line, "missing required field `schema`"))?;
    let found = schema_val
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| invalid(line, "field `schema` must be an unsigned integer"))?;
    if found != RECORDING_SCHEMA {
        return Err(ReplayError::UnsupportedRecordingSchema { found });
    }

    let recording: Recording =
        serde_json::from_str(raw).map_err(|e| invalid(line, e.to_string()))?;
    validate_recording(&recording, line)?;
    Ok(recording)
}

/// Enforces every RFC-0048 §3 structural invariant on a deserialized [`Recording`].
pub(crate) fn validate_recording(rec: &Recording, line: usize) -> Result<(), ReplayError> {
    if rec.schema != RECORDING_SCHEMA {
        return Err(ReplayError::UnsupportedRecordingSchema { found: rec.schema });
    }
    if rec.call_id.is_empty() {
        return Err(invalid(line, "callId must not be empty"));
    }
    if rec.input.is_not_applicable() {
        return Err(invalid(line, "input must not be not-applicable"));
    }
    if rec.complete && !rec.transport_closed {
        return Err(invalid(
            line,
            "complete recording requires transportClosed=true",
        ));
    }

    // Validate modelCalls uniqueness, attempt >= 1, parent existence, and acyclicity.
    let mut call_parents: HashMap<ModelCallRef, Option<ModelCallRef>> =
        HashMap::with_capacity(rec.model_calls.len());
    for call in &rec.model_calls {
        if call.attempt == 0 {
            return Err(invalid(
                line,
                format!("modelCall ({}, 0) attempt must be >= 1", call.seq),
            ));
        }
        let key = ModelCallRef {
            seq: call.seq,
            attempt: call.attempt,
        };
        if call_parents.insert(key, call.parent).is_some() {
            return Err(invalid(
                line,
                format!("duplicate modelCall ({}, {})", call.seq, call.attempt),
            ));
        }
    }
    for &key in call_parents.keys() {
        let mut cursor = key;
        let mut visited = HashSet::new();
        visited.insert(cursor);
        while let Some(parent) = call_parents.get(&cursor).copied().flatten() {
            if !call_parents.contains_key(&parent) {
                return Err(invalid(
                    line,
                    format!(
                        "modelCall ({}, {}) references missing parent ({}, {})",
                        cursor.seq, cursor.attempt, parent.seq, parent.attempt
                    ),
                ));
            }
            if !visited.insert(parent) {
                return Err(invalid(
                    line,
                    format!(
                        "cyclic modelCall parent involving ({}, {})",
                        parent.seq, parent.attempt
                    ),
                ));
            }
            cursor = parent;
        }
    }

    // Validate exchanges.
    let mut last_index_by_call: HashMap<ModelCallRef, u32> = HashMap::new();
    for ex in &rec.exchanges {
        validate_exchange(
            ex,
            rec.complete,
            &call_parents,
            &mut last_index_by_call,
            line,
        )?;
    }

    // Validate outcome not-applicable invariants.
    match rec.outcome.status {
        OutcomeStatus::Error => {
            if rec.outcome.error_detail.is_not_applicable() {
                return Err(invalid(
                    line,
                    "outcome.errorDetail must not be not-applicable when status is error",
                ));
            }
        }
        _ => {
            if rec.outcome.error_detail.is_captured() {
                return Err(invalid(
                    line,
                    "outcome.errorDetail must not be captured when status is not error",
                ));
            }
        }
    }
    let expect_decision_result = rec.operation == RecordingOperation::Decision
        && rec.outcome.status == OutcomeStatus::Success;
    if expect_decision_result {
        if rec.outcome.decision_result.is_not_applicable() {
            return Err(invalid(
                line,
                "outcome.decisionResult must not be not-applicable on successful decision",
            ));
        }
    } else if rec.outcome.decision_result.is_captured() {
        return Err(invalid(
            line,
            "outcome.decisionResult must not be captured outside successful decisions",
        ));
    }

    Ok(())
}

fn validate_exchange(
    ex: &Exchange,
    recording_complete: bool,
    model_calls: &HashMap<ModelCallRef, Option<ModelCallRef>>,
    last_index_by_call: &mut HashMap<ModelCallRef, u32>,
    line: usize,
) -> Result<(), ReplayError> {
    if !model_calls.contains_key(&ex.model_call) {
        return Err(invalid(
            line,
            format!(
                "exchange {} references missing modelCall ({}, {})",
                ex.exchange_id, ex.model_call.seq, ex.model_call.attempt
            ),
        ));
    }
    if ex.exchange_index == 0 {
        return Err(invalid(
            line,
            format!("exchange {} has exchangeIndex 0", ex.exchange_id),
        ));
    }
    let expected_id = format!(
        "{}.{}.{}",
        ex.model_call.seq, ex.model_call.attempt, ex.exchange_index
    );
    if ex.exchange_id != expected_id {
        return Err(invalid(
            line,
            format!(
                "exchangeId '{}' does not match '{expected_id}'",
                ex.exchange_id
            ),
        ));
    }
    let prev = last_index_by_call.get(&ex.model_call).copied();
    let monotonic = match prev {
        None => ex.exchange_index == 1,
        Some(prev_idx) => ex.exchange_index > prev_idx,
    };
    if !monotonic {
        return Err(invalid(
            line,
            format!(
                "exchange {} index {} is not strictly increasing from 1 within ({}, {})",
                ex.exchange_id, ex.exchange_index, ex.model_call.seq, ex.model_call.attempt
            ),
        ));
    }
    last_index_by_call.insert(ex.model_call, ex.exchange_index);

    if let Captured::Captured { value } = &ex.request.body {
        decode_strict_base64(value).map_err(|e| {
            invalid(
                line,
                format!("exchange {} request body base64: {e}", ex.exchange_id),
            )
        })?;
    }

    if let Some(trunc) = ex.truncated
        && trunc.captured_bytes > trunc.original_bytes
    {
        return Err(invalid(
            line,
            format!(
                "exchange {} capturedBytes {} exceeds originalBytes {}",
                ex.exchange_id, trunc.captured_bytes, trunc.original_bytes
            ),
        ));
    }

    if recording_complete && (ex.terminal.is_none() || ex.timing.terminal_offset_us.is_none()) {
        return Err(invalid(
            line,
            format!(
                "complete recording exchange {} lacks terminal or terminalOffsetUs",
                ex.exchange_id
            ),
        ));
    }
    if ex.terminal.is_some() && ex.timing.terminal_offset_us.is_none() {
        return Err(invalid(
            line,
            format!(
                "exchange {} has terminal without terminalOffsetUs",
                ex.exchange_id
            ),
        ));
    }
    if ex.terminal.is_none() && ex.timing.terminal_offset_us.is_some() {
        return Err(invalid(
            line,
            format!(
                "exchange {} has terminalOffsetUs without terminal",
                ex.exchange_id
            ),
        ));
    }

    match &ex.response {
        None => {
            if ex.timing.response_head_offset_us.is_some() {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} has responseHeadOffsetUs without response",
                        ex.exchange_id
                    ),
                ));
            }
            if !ex.chunks.is_not_applicable() {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} without response must have chunks=not-applicable",
                        ex.exchange_id
                    ),
                ));
            }
            if let Some(term) = ex.terminal
                && !matches!(term, ExchangeTerminal::Error { .. })
            {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} terminated without response must have terminal.type=error",
                        ex.exchange_id
                    ),
                ));
            }
        }
        Some(_) => {
            if ex.chunks.is_not_applicable() {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} with response must not have chunks=not-applicable",
                        ex.exchange_id
                    ),
                ));
            }
        }
    }

    if let (Some(head), Some(term)) = (
        ex.timing.response_head_offset_us,
        ex.timing.terminal_offset_us,
    ) && head > term
    {
        return Err(invalid(
            line,
            format!(
                "exchange {} responseHeadOffsetUs ({head}) > terminalOffsetUs ({term})",
                ex.exchange_id
            ),
        ));
    }

    if let Captured::Captured { value: chunks } = &ex.chunks {
        let mut prev_offset: Option<u64> = None;
        for (idx, chunk) in chunks.iter().enumerate() {
            decode_strict_base64(&chunk.data).map_err(|e| {
                invalid(
                    line,
                    format!("exchange {} chunk[{idx}] base64: {e}", ex.exchange_id),
                )
            })?;
            if let Some(head) = ex.timing.response_head_offset_us
                && chunk.offset_us < head
            {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} chunk[{idx}] offsetUs < responseHeadOffsetUs",
                        ex.exchange_id
                    ),
                ));
            }
            if let Some(prev) = prev_offset
                && chunk.offset_us < prev
            {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} chunk[{idx}] offsetUs decreased",
                        ex.exchange_id
                    ),
                ));
            }
            if let Some(term) = ex.timing.terminal_offset_us
                && chunk.offset_us > term
            {
                return Err(invalid(
                    line,
                    format!(
                        "exchange {} chunk[{idx}] offsetUs > terminalOffsetUs",
                        ex.exchange_id
                    ),
                ));
            }
            prev_offset = Some(chunk.offset_us);
        }
    }

    Ok(())
}

fn decode_strict_base64(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    base64::engine::general_purpose::STANDARD.decode(input)
}

impl Recording {
    /// Recomputes mock and live replayability directly from recorded structure
    /// and `policy`, ignoring the stored `self.replayability` field (RFC-0048 §3).
    #[must_use]
    pub fn replayability(&self, policy: ExchangePolicyLookup) -> Replayability {
        let mut mock = true;
        let mut live = true;
        let mut reasons: Vec<String> = Vec::new();
        let mut push_reason = |reason: String| {
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        };

        if !self.complete {
            mock = false;
            push_reason("incomplete".to_owned());
        }
        if !self.transport_closed {
            mock = false;
            push_reason("transport-open".to_owned());
        }

        let model_exchanges: Vec<&Exchange> = self
            .exchanges
            .iter()
            .filter(|ex| ex.phase == RecordedExchangePhase::Model)
            .collect();
        if model_exchanges.is_empty() {
            mock = false;
            push_reason("no-model-exchanges".to_owned());
        }

        for ex in model_exchanges {
            let model_provider = self
                .model_calls
                .iter()
                .find(|mc| mc.seq == ex.model_call.seq && mc.attempt == ex.model_call.attempt)
                .map_or(self.target.model.provider.as_str(), |mc| {
                    mc.model.provider.as_str()
                });
            let ep = policy(model_provider);

            if ex.terminal.is_none() {
                mock = false;
                push_reason(format!("unfinished:{}", ex.exchange_id));
            }
            if ex.truncated.is_some() {
                mock = false;
                push_reason(format!("truncated:{}", ex.exchange_id));
            }
            let chunks_ok = match &ex.chunks {
                Captured::Captured { .. } => true,
                Captured::NotApplicable => {
                    ex.response.is_none()
                        && matches!(ex.terminal, Some(ExchangeTerminal::Error { .. }))
                }
                Captured::Forbidden { .. } | Captured::Missing { .. } => false,
            };
            if !chunks_ok {
                mock = false;
                push_reason(format!(
                    "chunks:{}:{}",
                    ex.exchange_id,
                    ex.chunks.reason_slug()
                ));
            }

            // Exact-only preconditions: do not block transport-level Sequential mock.
            match &ex.request.body {
                Captured::Captured { .. } | Captured::NotApplicable => {}
                Captured::Forbidden { .. } | Captured::Missing { .. } => {
                    push_reason(format!(
                        "exact:{}:body:{}",
                        ex.exchange_id,
                        ex.request.body.reason_slug()
                    ));
                }
            }
            for header in &ex.request.headers {
                if header.value.is_none() {
                    match ep.classify_header(&header.name) {
                        HeaderClass::Authentication | HeaderClass::ProvenNonsemantic => {}
                        HeaderClass::Semantic | HeaderClass::Unregistered => {
                            push_reason(format!(
                                "exact:{}:header:{}",
                                ex.exchange_id,
                                header.name.to_ascii_lowercase()
                            ));
                        }
                    }
                }
            }
        }

        if !self.input.is_captured() {
            live = false;
            push_reason(format!("operation:input:{}", self.input.reason_slug()));
        }

        Replayability {
            mock,
            live,
            reasons,
        }
    }
}
