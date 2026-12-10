//! Incremental SSE protocol-completion detector for schema-2 recording.
//!
//! Used exclusively by [`super::RecorderFetchObserver`] to distinguish a
//! transport stream dropped after a confirmed protocol finish (`[DONE]`,
//! Anthropic `message_stop`, Responses `response.completed` /
//! `response.incomplete`, Cohere `message-end`, or Gemini
//! `finishReason`/`blockReason` + `usageMetadata`) from an incomplete drop
//! such as a core stream chunk timeout.

use serde_json::Value;

const MAX_SSE_EVENT_BYTES: usize = 256 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[derive(Debug, Clone, Copy)]
enum LineState {
    Empty,
    Prefix { matched: u8 },
    DataAfterColon,
    DataBody,
    SkipLine,
}

#[derive(Debug)]
pub(super) struct SseCompletionTracker {
    bom_state: BomState,
    skip_lf: bool,
    line_state: LineState,
    event_data: Vec<u8>,
    has_data: bool,
    event_oversized: bool,
    saw_google_finish: bool,
    saw_google_usage: bool,
    completed: bool,
}

#[derive(Debug, Clone, Copy)]
enum BomState {
    Pending { matched: u8 },
    Done,
}

impl SseCompletionTracker {
    pub(super) fn new() -> Self {
        Self {
            bom_state: BomState::Pending { matched: 0 },
            skip_lf: false,
            line_state: LineState::Empty,
            event_data: Vec::new(),
            has_data: false,
            event_oversized: false,
            saw_google_finish: false,
            saw_google_usage: false,
            completed: false,
        }
    }

    pub(super) fn is_complete(&self) -> bool {
        self.completed
    }

    pub(super) fn push(&mut self, chunk: &[u8]) {
        if self.completed {
            return;
        }
        for &byte in chunk {
            if self.completed {
                return;
            }
            match self.bom_state {
                BomState::Pending { matched } => {
                    let idx = usize::from(matched);
                    if byte == UTF8_BOM[idx] {
                        let next = matched + 1;
                        if usize::from(next) == UTF8_BOM.len() {
                            self.bom_state = BomState::Done;
                        } else {
                            self.bom_state = BomState::Pending { matched: next };
                        }
                        continue;
                    }
                    self.bom_state = BomState::Done;
                    for &prev in &UTF8_BOM[..idx] {
                        self.push_byte(prev);
                        if self.completed {
                            return;
                        }
                    }
                    self.push_byte(byte);
                }
                BomState::Done => self.push_byte(byte),
            }
        }
    }

    fn push_byte(&mut self, byte: u8) {
        if byte == b'\n' {
            if self.skip_lf {
                self.skip_lf = false;
                return;
            }
            self.finish_line();
            return;
        }
        if byte == b'\r' {
            self.skip_lf = true;
            self.finish_line();
            return;
        }
        self.skip_lf = false;

        match self.line_state {
            LineState::Empty => {
                if byte == b'd' {
                    self.line_state = LineState::Prefix { matched: 1 };
                } else {
                    self.line_state = LineState::SkipLine;
                }
            }
            LineState::Prefix { matched } => {
                const DATA_PREFIX: &[u8; 5] = b"data:";
                let idx = usize::from(matched);
                if byte == DATA_PREFIX[idx] {
                    let next = matched + 1;
                    if usize::from(next) == DATA_PREFIX.len() {
                        self.begin_data_field();
                        self.line_state = LineState::DataAfterColon;
                    } else {
                        self.line_state = LineState::Prefix { matched: next };
                    }
                } else {
                    self.line_state = LineState::SkipLine;
                }
            }
            LineState::DataAfterColon => {
                self.line_state = LineState::DataBody;
                if byte != b' ' {
                    self.append_event_byte(byte);
                }
            }
            LineState::DataBody => self.append_event_byte(byte),
            LineState::SkipLine => {}
        }
    }

    fn begin_data_field(&mut self) {
        if self.has_data {
            self.append_event_byte(b'\n');
        } else {
            self.has_data = true;
        }
    }

    fn append_event_byte(&mut self, byte: u8) {
        if self.event_oversized {
            return;
        }
        if self.event_data.len() >= MAX_SSE_EVENT_BYTES {
            self.event_oversized = true;
            self.event_data.clear();
            return;
        }
        self.event_data.push(byte);
    }

    fn finish_line(&mut self) {
        match self.line_state {
            LineState::Empty => {
                if self.has_data
                    && !self.event_oversized
                    && let Ok(data) = std::str::from_utf8(&self.event_data)
                    && inspect_event(
                        data,
                        &mut self.saw_google_finish,
                        &mut self.saw_google_usage,
                    )
                {
                    self.completed = true;
                }
                self.event_data.clear();
                self.has_data = false;
                self.event_oversized = false;
            }
            LineState::Prefix { matched: 4 } => {
                // Bare `data` line without colon carries an empty data field.
                self.begin_data_field();
            }
            LineState::Prefix { .. }
            | LineState::DataAfterColon
            | LineState::DataBody
            | LineState::SkipLine => {}
        }
        self.line_state = LineState::Empty;
    }
}

fn inspect_event(data: &str, saw_google_finish: &mut bool, saw_google_usage: &mut bool) -> bool {
    if data == "[DONE]" {
        return true;
    }
    if !data.starts_with('{')
        || !(data.contains("\"type\"")
            || data.contains("\"usageMetadata\"")
            || data.contains("\"candidates\"")
            || data.contains("\"promptFeedback\""))
    {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return false;
    };

    if matches!(
        value.get("type").and_then(Value::as_str),
        Some("message_stop" | "response.completed" | "response.incomplete" | "message-end")
    ) {
        return true;
    }

    if value.get("usageMetadata").is_some_and(|u| !u.is_null()) {
        *saw_google_usage = true;
    }
    let has_google_finish = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("finishReason"))
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.is_empty() && reason != "FINISH_REASON_UNSPECIFIED")
        || value
            .get("promptFeedback")
            .and_then(|feedback| feedback.get("blockReason"))
            .and_then(Value::as_str)
            .is_some_and(|reason| {
                !reason.is_empty()
                    && reason != "BLOCK_REASON_UNSPECIFIED"
                    && reason != "BLOCKED_REASON_UNSPECIFIED"
            });
    if has_google_finish {
        *saw_google_finish = true;
    }
    *saw_google_finish && *saw_google_usage
}
