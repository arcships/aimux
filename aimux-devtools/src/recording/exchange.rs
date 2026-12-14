//! Schema 3 HTTP exchange DTO types (RFC-0048 §3).

use aimux_provider_utils::{ExchangePhase, FetchErrorKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::recording::schema::{Captured, ModelCallRef};

/// Exchange phase relative to the enclosing operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RecordedExchangePhase {
    Prepare,
    Model,
    Auxiliary,
}

impl From<ExchangePhase> for RecordedExchangePhase {
    fn from(value: ExchangePhase) -> Self {
        match value {
            ExchangePhase::Prepare => Self::Prepare,
            ExchangePhase::Model => Self::Model,
            ExchangePhase::Auxiliary => Self::Auxiliary,
        }
    }
}

/// Fixed observation boundary marker for Schema 3 HTTP exchanges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExchangeBoundary {
    #[default]
    TransportLeaf,
}

/// One ordered HTTP header entry; `value` is omitted when withheld by policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedHeader {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Observed transport-leaf HTTP request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExchangeRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<RecordedHeader>,
    pub body: Captured<String>,
}

/// Observed transport-leaf HTTP response head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExchangeResponse {
    pub status: u16,
    pub headers: Vec<RecordedHeader>,
}

/// One raw response body chunk with microsecond offset from exchange start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResponseChunk {
    pub offset_us: u64,
    pub data: String,
}

/// Relative microsecond timestamps measured from exchange start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExchangeTiming {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_head_offset_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_offset_us: Option<u64>,
}

/// Coarse transport error classification recorded on failed exchanges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TransportErrorKind {
    Connect,
    Timeout,
    Aborted,
    Io,
    Other,
}

impl From<FetchErrorKind> for TransportErrorKind {
    fn from(value: FetchErrorKind) -> Self {
        match value {
            FetchErrorKind::Connect => Self::Connect,
            FetchErrorKind::Timeout => Self::Timeout,
            FetchErrorKind::Aborted => Self::Aborted,
            FetchErrorKind::Io => Self::Io,
            FetchErrorKind::Other => Self::Other,
        }
    }
}

/// How a completed HTTP exchange finished at the transport or protocol layer
/// (RFC-0051 §7.1, RFC-0048 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CompletionReason {
    Eof,
    ProtocolMarker,
    Redirect,
}

/// Terminal state of one HTTP exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ExchangeTerminal {
    Completed { by: CompletionReason },
    Error { kind: TransportErrorKind },
    Abandoned,
}

/// Byte counts recorded when body capture stops at `RECORDING_BODY_BUDGET`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TruncationInfo {
    pub original_bytes: u64,
    pub captured_bytes: u64,
}

/// One transport-leaf HTTP exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exchange {
    pub exchange_id: String,
    pub phase: RecordedExchangePhase,
    pub model_call: ModelCallRef,
    pub exchange_index: u32,
    pub boundary: ExchangeBoundary,
    pub request: ExchangeRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ExchangeResponse>,
    pub chunks: Captured<Vec<ResponseChunk>>,
    pub timing: ExchangeTiming,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<ExchangeTerminal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<TruncationInfo>,
}
