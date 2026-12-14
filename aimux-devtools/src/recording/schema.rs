//! Schema 3 recording DTO definitions (RFC-0048 §3).
//!
//! All JSON keys are camelCase, union tags are kebab-case, and every struct
//! rejects unknown fields (`deny_unknown_fields`).

use std::borrow::Cow;

use aimux_provider::language_model_message::LanguageModelPrompt;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};

use crate::recording::exchange::{Exchange, ResponseChunk};

/// Schema 3 recording format version.
pub const RECORDING_SCHEMA: u32 = 3;

/// Maximum serialized JSONL line size shared by writer and reader (8 MiB, RFC-0048 §3).
pub const RECORDING_LINE_LIMIT: usize = 8 * 1024 * 1024;

/// Per-recording base64 body + chunks budget before truncation (6 MiB, RFC-0048 §3).
pub const RECORDING_BODY_BUDGET: usize = 6 * 1024 * 1024;

/// Maximum in-flight / completed byte budget for bounded recorders (64 MiB, RFC-0041 §4.2).
pub const RECORDING_IN_FLIGHT_LIMIT: usize = 64 * 1024 * 1024;

fn deserialize_schema_3<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let schema = u32::deserialize(deserializer)?;
    if schema == RECORDING_SCHEMA {
        Ok(schema)
    } else {
        Err(serde::de::Error::custom(format!(
            "unsupported recording schema {schema}: only schema {RECORDING_SCHEMA} is supported"
        )))
    }
}

fn recording_version_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = u32::json_schema(generator);
    if generator.contract().is_deserialize() {
        schema.insert("minimum".into(), RECORDING_SCHEMA.into());
        schema.insert("maximum".into(), RECORDING_SCHEMA.into());
    }
    schema
}

/// Recording capture policy (RFC-0048 §3 / §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CapturePolicy {
    /// Captures structure, timing, headers allowlist, and status only; forbids payload values.
    Metadata,
    /// Captures eligible inputs, request bodies, response chunks, and verified error/decision payloads.
    #[default]
    Payload,
}

/// Recorded operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingOperation {
    #[default]
    LanguageModel,
    Decision,
}

/// Reason a field value was withheld by capture or sensitivity policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ForbiddenReason {
    CapturePolicy,
    SensitiveField,
    UnknownMedia,
    Unparsed,
    UnverifiedText,
}

impl ForbiddenReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CapturePolicy => "capture-policy",
            Self::SensitiveField => "sensitive-field",
            Self::UnknownMedia => "unknown-media",
            Self::Unparsed => "unparsed",
            Self::UnverifiedText => "unverified-text",
        }
    }
}

/// Reason an otherwise eligible field value is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MissingReason {
    SizeLimit,
    Dropped,
    NotObserved,
}

impl MissingReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SizeLimit => "size-limit",
            Self::Dropped => "dropped",
            Self::NotObserved => "not-observed",
        }
    }
}

/// Explicit four-state value wrapper distinguishing captured data, policy
/// refusal, loss/limit absence, and structural non-applicability (RFC-0048 §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Captured<T> {
    Captured { value: T },
    Forbidden { reason: ForbiddenReason },
    Missing { reason: MissingReason },
    NotApplicable,
}

impl<T> Captured<T> {
    #[must_use]
    pub fn as_captured(&self) -> Option<&T> {
        match self {
            Self::Captured { value } => Some(value),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_captured(&self) -> bool {
        matches!(self, Self::Captured { .. })
    }

    #[must_use]
    pub fn is_not_applicable(&self) -> bool {
        matches!(self, Self::NotApplicable)
    }

    #[must_use]
    pub fn reason_slug(&self) -> &'static str {
        match self {
            Self::Captured { .. } => "captured",
            Self::Forbidden { reason } => reason.as_str(),
            Self::Missing { reason } => reason.as_str(),
            Self::NotApplicable => "not-applicable",
        }
    }
}

/// Assigns a clean PascalCase JSON Schema definition name to each `Captured<T>` instantiation.
pub trait CapturedSchemaName: JsonSchema {
    const CAPTURED_SCHEMA_NAME: &'static str;
}

impl CapturedSchemaName for InputRecord {
    const CAPTURED_SCHEMA_NAME: &'static str = "CapturedInput";
}

impl CapturedSchemaName for String {
    const CAPTURED_SCHEMA_NAME: &'static str = "CapturedBase64";
}

impl CapturedSchemaName for Vec<ResponseChunk> {
    const CAPTURED_SCHEMA_NAME: &'static str = "CapturedChunks";
}

impl CapturedSchemaName for ErrorDetail {
    const CAPTURED_SCHEMA_NAME: &'static str = "CapturedErrorDetail";
}

impl CapturedSchemaName for serde_json::Value {
    const CAPTURED_SCHEMA_NAME: &'static str = "CapturedJsonValue";
}

impl<T: CapturedSchemaName> JsonSchema for Captured<T> {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed(T::CAPTURED_SCHEMA_NAME)
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Owned(format!(
            "aimux_devtools::recording::{}",
            T::CAPTURED_SCHEMA_NAME
        ))
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let value_schema = generator.subschema_for::<T>().to_value();
        let forbidden_reason = generator.subschema_for::<ForbiddenReason>().to_value();
        let missing_reason = generator.subschema_for::<MissingReason>().to_value();
        schemars::json_schema!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "captured" },
                        "value": value_schema
                    },
                    "required": ["type", "value"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "forbidden" },
                        "reason": forbidden_reason
                    },
                    "required": ["type", "reason"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "missing" },
                        "reason": missing_reason
                    },
                    "required": ["type", "reason"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "not-applicable" }
                    },
                    "required": ["type"],
                    "additionalProperties": false
                }
            ]
        })
    }
}

/// Structured registry model reference stored on `Recording.target.modelRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedModelRef {
    pub namespace: String,
    pub key: String,
    pub method: String,
    pub model_id: String,
}

/// Provider/model identity pair (`model.provider()`, `model.model_id()`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedModel {
    pub provider: String,
    pub model_id: String,
}

/// Operation target metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordingTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_ref: Option<RecordedModelRef>,
    pub model: RecordedModel,
}

/// Captured operation input payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputRecord {
    pub prompt: LanguageModelPrompt,
    pub options: serde_json::Value,
}

impl InputRecord {
    /// Captures prompt and serialized options from a `CallOptions` value.
    #[must_use]
    pub fn from_call_options(options: &aimux_provider::options::CallOptions) -> Self {
        Self {
            prompt: options.prompt.clone(),
            options: serde_json::to_value(options).unwrap_or(serde_json::Value::Null),
        }
    }
}

/// Reference to one logical `(seq, attempt)` entry in `Recording.modelCalls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCallRef {
    pub seq: u64,
    pub attempt: u32,
}

/// One logical model-call attempt in the operation call tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCallRecord {
    pub seq: u64,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ModelCallRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_label: Option<String>,
    pub model: RecordedModel,
}

/// Terminal operation status persisted in Schema 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeStatus {
    Success,
    Error,
    #[default]
    Incomplete,
    Cancelled,
}

/// Minimal structural error identity persisted under every capture policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedOutcomeError {
    pub name: String,
}

/// Provenance-verified error message and structured AI SDK error value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorDetail {
    pub message: String,
    pub value: serde_json::Value,
}

/// Operation outcome summary with payload-bearing fields wrapped in [`Captured`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutcomeRecord {
    pub status: OutcomeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RecordedOutcomeError>,
    pub error_detail: Captured<ErrorDetail>,
    pub decision_result: Captured<serde_json::Value>,
}

impl OutcomeRecord {
    /// Builds a successful language-model outcome.
    #[must_use]
    pub fn success(
        finish_reason: aimux_provider::types::FinishReasonUnified,
        usage: &aimux_core::generate_text::LanguageModelUsage,
    ) -> Self {
        Self {
            status: OutcomeStatus::Success,
            finish_reason: serde_json::to_value(finish_reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned)),
            usage: serde_json::to_value(usage).ok(),
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        }
    }

    /// Builds a cancelled outcome.
    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            status: OutcomeStatus::Cancelled,
            finish_reason: None,
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        }
    }

    /// Builds an incomplete outcome.
    #[must_use]
    pub fn incomplete() -> Self {
        Self {
            status: OutcomeStatus::Incomplete,
            finish_reason: None,
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        }
    }
}

impl Default for OutcomeRecord {
    fn default() -> Self {
        Self::incomplete()
    }
}

/// Computed replayability flags and machine-readable reason codes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replayability {
    pub mock: bool,
    pub live: bool,
    pub reasons: Vec<String>,
}

/// Complete Schema 3 recording envelope for one operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Recording {
    #[serde(deserialize_with = "deserialize_schema_3")]
    #[schemars(schema_with = "recording_version_schema")]
    pub schema: u32,
    pub call_id: String,
    pub recorded_at: String,
    pub operation: RecordingOperation,
    pub target: RecordingTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_step: Option<u32>,
    pub capture_policy: CapturePolicy,
    pub input: Captured<InputRecord>,
    pub model_calls: Vec<ModelCallRecord>,
    pub exchanges: Vec<Exchange>,
    pub outcome: OutcomeRecord,
    pub complete: bool,
    pub transport_closed: bool,
    pub replayability: Replayability,
}
