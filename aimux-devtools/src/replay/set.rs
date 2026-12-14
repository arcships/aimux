//! Validated Schema 3 recording set and prompt similarity selection (RFC-0048 §5.1).

use std::collections::HashSet;

use aimux_provider::language_model_message::{
    AssistantPart, LanguageModelMessage, LanguageModelPrompt, UserPart,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::recording::{
    RECORDING_IN_FLIGHT_LIMIT, RECORDING_LINE_LIMIT, Recording, RecordingOperation,
    parse_recording_line, validate_recording,
};
use crate::replay::ReplayError;

/// Resource limits enforced by [`ReplaySet::load`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimits {
    pub max_line_bytes: usize,
    pub max_total_bytes: usize,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            max_line_bytes: RECORDING_LINE_LIMIT,
            max_total_bytes: RECORDING_IN_FLIGHT_LIMIT,
        }
    }
}

/// Prompt similarity strategy for [`ReplaySet::select`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Similarity {
    Score,
    Prefix,
}

/// Transport exchange matching mode (RFC-0048 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExchangeMatcher {
    #[default]
    Exact,
    Sequential,
}

/// Validated, immutable collection of Schema 3 recordings with unique `callId`s.
#[derive(Debug, Clone)]
pub struct ReplaySet {
    recordings: Vec<Recording>,
}

impl ReplaySet {
    /// Parses and strictly validates every non-empty Schema 3 JSONL line in `jsonl`.
    ///
    /// # Errors
    /// Returns [`ReplayError`] on schema mismatch, invalid syntax/invariants, duplicate `callId`, empty input, or limit violations.
    pub fn load(jsonl: &str, limits: ReplayLimits) -> Result<Self, ReplayError> {
        if jsonl.len() > limits.max_total_bytes {
            return Err(ReplayError::ReplayResourceLimit {
                what: format!(
                    "recordingsJsonl size {} exceeds max_total_bytes ({})",
                    jsonl.len(),
                    limits.max_total_bytes
                ),
            });
        }
        let mut recordings = Vec::new();
        let mut seen_ids = HashSet::new();
        for (idx, raw_line) in jsonl.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec = parse_recording_line(trimmed, line_no, limits.max_line_bytes)?;
            if !seen_ids.insert(rec.call_id.clone()) {
                return Err(ReplayError::InvalidFixture {
                    line: line_no,
                    message: format!("duplicate callId '{}'", rec.call_id),
                });
            }
            recordings.push(rec);
        }
        if recordings.is_empty() {
            return Err(ReplayError::InvalidFixture {
                line: 1,
                message: "recordingsJsonl contains no recordings".to_owned(),
            });
        }
        Ok(Self { recordings })
    }

    /// Validates an in-memory vector of Schema 3 recordings into a [`ReplaySet`].
    ///
    /// # Errors
    /// Returns [`ReplayError`] if `recordings` is empty, contains duplicate `callId`s, or fails Schema 3 validation.
    pub fn from_recordings(recordings: Vec<Recording>) -> Result<Self, ReplayError> {
        if recordings.is_empty() {
            return Err(ReplayError::InvalidFixture {
                line: 1,
                message: "recording set must not be empty".to_owned(),
            });
        }
        let mut seen_ids = HashSet::new();
        for (idx, rec) in recordings.iter().enumerate() {
            let line_no = idx + 1;
            validate_recording(rec, line_no)?;
            if !seen_ids.insert(rec.call_id.clone()) {
                return Err(ReplayError::InvalidFixture {
                    line: line_no,
                    message: format!("duplicate callId '{}'", rec.call_id),
                });
            }
        }
        Ok(Self { recordings })
    }

    #[must_use]
    pub fn recordings(&self) -> &[Recording] {
        &self.recordings
    }

    /// Looks up a validated recording by exact `call_id`.
    ///
    /// # Errors
    /// Returns [`ReplayError::ReplayMiss`] if `call_id` is not in the set.
    pub fn get(&self, call_id: &str) -> Result<&Recording, ReplayError> {
        self.recordings
            .iter()
            .find(|r| r.call_id == call_id)
            .ok_or_else(|| ReplayError::ReplayMiss {
                summary: format!("callId '{call_id}' not found in replay set"),
            })
    }

    /// Selects a language-model scenario by prompt similarity with deterministic
    /// lexicographic `callId` tie-breaking (RFC-0041 §7, RFC-0048 §5.1).
    ///
    /// # Errors
    /// Returns [`ReplayError::ReplayMiss`] if no eligible recording matches `prompt`.
    pub fn select(
        &self,
        prompt: &LanguageModelPrompt,
        by: Similarity,
    ) -> Result<&Recording, ReplayError> {
        match by {
            Similarity::Score => self.select_by_score(prompt),
            Similarity::Prefix => self.select_by_prefix(prompt),
        }
    }

    fn select_by_score(&self, prompt: &LanguageModelPrompt) -> Result<&Recording, ReplayError> {
        let mut best: Option<(&Recording, u64)> = None;
        for rec in &self.recordings {
            if rec.operation != RecordingOperation::LanguageModel {
                continue;
            }
            let Some(input) = rec.input.as_captured() else {
                continue;
            };
            let score = prompt_score(prompt, &input.prompt);
            if score == 0 {
                continue;
            }
            let is_better = match best {
                None => true,
                Some((prev, prev_score)) => {
                    score > prev_score || (score == prev_score && rec.call_id < prev.call_id)
                }
            };
            if is_better {
                best = Some((rec, score));
            }
        }
        best.map(|(rec, _)| rec)
            .ok_or_else(|| ReplayError::ReplayMiss {
                summary: "no score-matching language-model recording for prompt".to_owned(),
            })
    }

    fn select_by_prefix(&self, prompt: &LanguageModelPrompt) -> Result<&Recording, ReplayError> {
        let mut best: Option<(&Recording, usize)> = None;
        for rec in &self.recordings {
            if rec.operation != RecordingOperation::LanguageModel {
                continue;
            }
            let Some(input) = rec.input.as_captured() else {
                continue;
            };
            if input.prompt.is_empty() {
                continue;
            }
            let common = prompt
                .iter()
                .zip(input.prompt.iter())
                .take_while(|(a, b)| same_message_content(a, b))
                .count();
            if common < input.prompt.len() {
                continue;
            }
            let is_better = match best {
                None => true,
                Some((prev, prev_common)) => {
                    common > prev_common || (common == prev_common && rec.call_id < prev.call_id)
                }
            };
            if is_better {
                best = Some((rec, common));
            }
        }
        best.map(|(rec, _)| rec)
            .ok_or_else(|| ReplayError::ReplayMiss {
                summary: "no prefix-matching language-model recording for prompt".to_owned(),
            })
    }
}

fn prompt_score(query: &LanguageModelPrompt, recorded: &LanguageModelPrompt) -> u64 {
    let common = query
        .iter()
        .zip(recorded.iter())
        .take_while(|(a, b)| same_message_content(a, b))
        .count();
    let min_len = query.len().min(recorded.len());
    let lcp: u64 = if min_len == 0 {
        0
    } else {
        let idx = common.min(min_len - 1);
        match (query.get(idx), recorded.get(idx)) {
            (Some(a), Some(b)) => message_text(a)
                .bytes()
                .zip(message_text(b).bytes())
                .take_while(|(x, y)| x == y)
                .count() as u64,
            _ => 0,
        }
    };
    (common as u64) * 100 + lcp
}

fn message_text(m: &LanguageModelMessage) -> String {
    match m {
        LanguageModelMessage::System { content, .. } => content.clone(),
        LanguageModelMessage::User { content, .. } => match content.first() {
            Some(UserPart::Text(part)) => part.text.clone(),
            _ => serde_json::to_string(content).unwrap_or_default(),
        },
        LanguageModelMessage::Assistant { content, .. } => match content.first() {
            Some(AssistantPart::Text(part)) => part.text.clone(),
            _ => serde_json::to_string(content).unwrap_or_default(),
        },
        LanguageModelMessage::Tool { content, .. } => {
            serde_json::to_string(content).unwrap_or_default()
        }
    }
}

fn same_message_content(a: &LanguageModelMessage, b: &LanguageModelMessage) -> bool {
    match (a, b) {
        (
            LanguageModelMessage::System { content: a, .. },
            LanguageModelMessage::System { content: b, .. },
        ) => a == b,
        (
            LanguageModelMessage::User { content: a, .. },
            LanguageModelMessage::User { content: b, .. },
        ) => a == b,
        (
            LanguageModelMessage::Assistant { content: a, .. },
            LanguageModelMessage::Assistant { content: b, .. },
        ) => a == b,
        (
            LanguageModelMessage::Tool { content: a, .. },
            LanguageModelMessage::Tool { content: b, .. },
        ) => a == b,
        _ => false,
    }
}
