//! RFC-0023: 调用上下文录制(P1 — 数据模型 + Recorder trait + 门控 + JsonlRecorder)。
//!
//! 录制一次 `generate_text`/`stream_text`/`decide` 调用的三层完整上下文:
//! ① 输入侧(prompt + options)、② 配置侧(provider 身份)、③ HTTP 侧(wire 交换)。
//!
//! 关键性质(按 2026-08-06 定稿):
//! - **call_id 关联**:一次逻辑调用一个 `call_id`(与 RFC-0015/24/25 语义一致,
//!   区别于 HTTP 请求级 ID 与跨服务 trace)。
//! - **默认关闭**:不调 `init_recording`,热路径 = 1 读锁 + clone(次 ns 级)。
//! - **隐私受控**:api_key / Authorization / cookie 系恒脱敏(contains 式,含 `x-goog-api-key`);
//!   token 不再 contains(曾误伤 `max_output_tokens` 等用量字段),仅精确脱敏凭据字段;
//!   `InputRecord.options` 序列化前递归脱敏。
//! - **completion barrier**:outcome 与全部 exchange(流式含终结)齐才写行。
//! - **专用 writer thread + oneshot flush**:同步 `flush()` 阻塞至落盘,不依赖运行时。
//! - **recorder 快照绑定**:层 A 入口取一次 `Arc<dyn Recorder>` 随调用,禁止各点重读。

use aimux_provider::language_model_message::LanguageModelPrompt;
use aimux_provider::options::CallOptions;
use futures::Stream;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ── 数据模型(三层 + call_id 关联;schema 版本)────────────────────────────

/// 录制格式版本(用于未来字段迁移与绑定层兼容)。
///
/// Schema 2, as released aimux writes it: the V4 layers keep it until the
/// full schema 3 of the alignment doc (§4.3) lands with the last layers.
pub const RECORDING_SCHEMA: u32 = 2;

/// Reads `schema`: 1 and 2, the schemas released aimux versions write, load;
/// any other value is refused with a clear error. No schema 3 recording was
/// ever released.
fn deserialize_known_schema<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let schema = u32::deserialize(deserializer)?;
    if (1..=RECORDING_SCHEMA).contains(&schema) {
        Ok(schema)
    } else {
        Err(serde::de::Error::custom(format!(
            "unsupported recording schema {schema}: only schemas 1 to {RECORDING_SCHEMA} \
             are readable"
        )))
    }
}

/// Reads `InputRecord.prompt`. A prompt this version cannot read, such as
/// one written by aimux 0.5 or earlier with a system message whose content is
/// a part array, loads as empty so the recording still loads;
/// [`InputRecord::unreadable_prompt`] then says why, and replay refuses it.
fn deserialize_prompt<'de, D>(deserializer: D) -> Result<LanguageModelPrompt, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

fn recording_version_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = u32::json_schema(generator);
    if generator.contract().is_deserialize() {
        schema.insert("minimum".into(), 1.into());
        schema.insert("maximum".into(), RECORDING_SCHEMA.into());
    }
    schema
}

fn recorded_prompt_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    if generator.contract().is_serialize() {
        generator.subschema_for::<LanguageModelPrompt>()
    } else {
        generator.subschema_for::<serde_json::Value>()
    }
}

/// Operation stored in a unified recording. Older recordings are language calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingOperation {
    #[default]
    LanguageModel,
    Decision,
}

impl RecordingOperation {
    fn is_language_model(&self) -> bool {
        *self == Self::LanguageModel
    }
}

/// 一次完整调用的录制记录(三层 + call_id 关联)。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    /// 格式版本。Written as [`RECORDING_SCHEMA`]; schemas 1 and 2 are read.
    /// Recordings written by aimux 0.5 and earlier also carry a configuration
    /// snapshot under `provider` (base URL, key source, profile, provider
    /// options), which is ignored, and write the envelope's keys snake_case
    /// (`call_id`, `recorded_at`, ...), which are read as aliases of the
    /// camelCase keys this version writes.
    #[serde(deserialize_with = "deserialize_known_schema")]
    #[schemars(schema_with = "recording_version_schema")]
    pub schema: u32,
    /// 暴露逻辑调用 ID,关联三层。
    #[serde(alias = "call_id")]
    pub call_id: String,
    /// ISO 8601 时间戳。
    #[serde(alias = "recorded_at")]
    pub recorded_at: String,

    /// ① 输入侧:调用参数(prompt + options)。
    pub input: InputRecord,

    /// ② 配置侧:provider 身份与配置。
    pub provider: ProviderRecord,

    /// ③ HTTP 侧:实际 wire 交换(per-attempt 一条)。
    pub exchanges: Vec<HttpExchange>,

    /// 最终结果摘要(状态 + finish_reason + usage)。
    pub outcome: OutcomeRecord,

    /// wire 是否完整(流式 body 未补全时为 false;由 writer 标记)。A call
    /// that lost an event (full queue, writer gone) or was marked
    /// inconsistent (duplicate attempt, unmatched update) is never complete.
    #[serde(default)]
    pub complete: bool,
    /// 传输层封闭信号:层 B 声明"不再有 exchange"(P1:层 A 收尾自动发;
    /// P2:由层 B 发送)。false = 仍可能来 exchange(记录暂不可定稿)。
    #[serde(default, alias = "transport_closed")]
    pub transport_closed: bool,

    /// 会话归组(RFC-0024 P3):所在会话 id。None = 未归组(无 session_id 且
    /// 推断关闭)。由 `Recorder::record_session` 填充,写入 InputRecord 之前
    /// 或之后均可(writer 端按 call_id 合并)。
    #[serde(default, alias = "session_id", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 会话内步号(0 起,由 SessionStore 分配)。与 `session_id` 同生命周期。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
}

impl Recording {
    /// 以 call_id 开一条新录制(字段由事件流填充)。
    #[must_use]
    pub fn new(call_id: &str, input: InputRecord, provider: ProviderRecord) -> Self {
        Self {
            schema: RECORDING_SCHEMA,
            call_id: call_id.to_string(),
            recorded_at: iso8601_now(),
            input,
            provider,
            exchanges: Vec::new(),
            outcome: OutcomeRecord::default(),
            complete: false,
            transport_closed: false,
            session_id: None,
            step: None,
        }
    }

    /// completion barrier:input ✅ + outcome ✅ + 传输层已封闭 + 全部 exchange
    /// 已终结。缺封闭信号时(层 B 未发)不提前写出,防止 outcome 先到时误以为
    /// "无 exchange"而早写;缺 input(事件先于 Input 到达的占位条目,或 Input
    /// 被 drop-newest 丢弃)同样不得定稿——否则会写出 complete=true 但 input
    /// 为空占位的失真取证记录(RFC-0023 §3.1 completion barrier)。
    ///
    /// 权衡:合法的空 prompt 调用(`prompt: Vec::new()`)与"input 丢失"在此
    /// 不可区分,会落到 shutdown 兜底以 incomplete 写出——取证失真远轻于
    /// 反向错误(空占位被标 complete),可接受。
    /// Decision input uses its explicit operation marker and question map;
    /// it does not fabricate a language prompt to satisfy this barrier.
    fn ready(&self) -> bool {
        self.transport_closed
            && self.outcome.status != OutcomeStatus::Pending
            && (!self.input.prompt.is_empty()
                || (self.input.operation == RecordingOperation::Decision
                    && self.input.options["questions"]
                        .as_object()
                        .is_some_and(|q| !q.is_empty())))
            && self.exchanges.iter().all(|e| e.finalized)
    }

    /// Whether an `InputRecord` has arrived for this recording (distinguishing
    /// real calls from out-of-order `entry_or_init` placeholders whose
    /// `prompt` is empty and `options` is `Value::Null`).
    fn has_input(&self) -> bool {
        !self.input.prompt.is_empty() || !self.input.options.is_null()
    }

    /// Tier-1 eviction candidate: an out-of-order placeholder with neither
    /// `InputRecord` nor any recorded `HttpExchange`.
    fn is_empty_placeholder(&self) -> bool {
        !self.has_input() && self.exchanges.is_empty()
    }

    /// Tier-2 eviction candidate: an entry missing `InputRecord` (e.g. layer-B
    /// orphan exchange) or whose transport/outcome has already terminated while
    /// waiting on an unmatched barrier condition. Active in-flight calls
    /// (`has_input() && !transport_closed && outcome.status == Pending`) return
    /// `false` so they are protected ahead of placeholders and stalled entries.
    fn is_inactive_or_missing_input(&self) -> bool {
        !self.has_input() || self.transport_closed || self.outcome.status != OutcomeStatus::Pending
    }
}

/// ① 输入侧:完整调用参数,足以重建 generate_text 调用。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InputRecord {
    #[serde(default, skip_serializing_if = "RecordingOperation::is_language_model")]
    pub operation: RecordingOperation,
    /// 完整 prompt(消息数组,含 ContentPart::Image 等多模态)。Loads as
    /// empty when this version cannot read it ([`Self::unreadable_prompt`]).
    #[serde(deserialize_with = "deserialize_prompt")]
    #[schemars(schema_with = "recorded_prompt_schema")]
    pub prompt: LanguageModelPrompt,
    /// 序列化的 CallOptions(abort_signal 已 serde skip),
    /// 加上所在操作的 `max_retries` / `timeout` / `session_id`
    /// (`OperationSettings`);headers/provider_options 已递归脱敏。
    pub options: serde_json::Value,
}

impl InputRecord {
    /// 从 CallOptions 提取输入侧快照(options 序列化后递归脱敏)。
    ///
    /// The retry count, the timeout and the session id are operation
    /// settings, not call options. They are taken from the operation the
    /// call runs in ([`crate::operation::OperationSettings::current`]) and
    /// written under the keys they had as call options, so the record still
    /// rebuilds the whole `generate_text` call.
    #[must_use]
    pub fn from_call_options(options: &CallOptions) -> Self {
        let mut value = serde_json::to_value(options).unwrap_or(serde_json::Value::Null);
        if let (serde_json::Value::Object(map), Ok(serde_json::Value::Object(settings))) = (
            &mut value,
            serde_json::to_value(
                crate::operation::OperationSettings::current().unwrap_or_default(),
            ),
        ) {
            map.extend(settings);
        }
        Self {
            operation: RecordingOperation::LanguageModel,
            prompt: options.prompt.clone(),
            options: redact_json(value),
        }
    }

    /// The input of a decision: the options of `decide`. What a model supports
    /// is a property of the model, looked up again on replay (as
    /// `DecisionModelV4.supportedQuestionTypes`,
    /// `@ai-sdk/provider@4.0.22 src/decision-model/v4/decision-model-v4.ts:11`),
    /// so no capability snapshot is recorded.
    #[must_use]
    pub fn from_decision_options(options: &crate::decide::DecideOptions) -> Self {
        Self {
            operation: RecordingOperation::Decision,
            prompt: Vec::new(),
            options: redact_json(serde_json::to_value(options).unwrap_or_default()),
        }
    }

    /// Why the recorded prompt cannot be replayed, when it cannot: the
    /// recorded options hold a prompt this version does not read (one written
    /// by aimux 0.5 or earlier, for example with a system message whose
    /// content is a part array). `prompt` then loaded as empty.
    #[must_use]
    pub fn unreadable_prompt(&self) -> Option<String> {
        if !self.prompt.is_empty() {
            return None;
        }
        let recorded = self.options.get("prompt")?;
        if recorded.as_array().is_none_or(Vec::is_empty) {
            return None;
        }
        serde_json::from_value::<LanguageModelPrompt>(recorded.clone())
            .err()
            .map(|e| e.to_string())
    }
}

/// ② 配置侧:provider 身份(请求回放重建用)。
///
/// 只记身份,不记配置:回放时按 `provider_id` + `model_id` 重新构建 model,
/// 凭证与 base URL 只来自环境/registry(RFC-0036 §3.3)。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRecord {
    /// provider 名(registry 名),回放重建的查找键,如 "openai"、"deepseek"。
    /// Empty in a recording written by aimux 0.5 or earlier, which has none
    /// ([`Self::registry_id`]).
    #[serde(default, alias = "provider_id")]
    pub provider_id: String,
    /// `model.provider()`,如 "openai.chat"。
    pub provider: String,
    /// `model.model_id()`,如 "gpt-4o"。
    #[serde(alias = "model_id")]
    pub model_id: String,
}

impl ProviderRecord {
    /// 显式给出三项身份。
    #[must_use]
    pub fn new(provider_id: &str, provider: &str, model_id: &str) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            provider: provider.to_string(),
            model_id: model_id.to_string(),
        }
    }

    /// `provider_id`, the registry name live replay rebuilds the model from.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` when the recording has none: aimux 0.5 and earlier
    /// record the model's `provider()` and its configuration instead, so such
    /// a recording is replayed by passing the model to `replay_with_model`.
    pub fn registry_id(&self) -> Result<&str, aimux_provider::error::AiMuxError> {
        if self.provider_id.is_empty() {
            return Err(aimux_provider::error::AiMuxError::invalid_argument(
                format!(
                    "replay: the recording of `{}` has no provider_id (recordings written by \
                 aimux 0.5 or earlier carry none), so the model cannot be rebuilt from a \
                 registry; pass the model to replay_with_model",
                    self.provider
                ),
            ));
        }
        Ok(&self.provider_id)
    }

    /// 由 model 的 `provider()` / `model_id()` 构造:`provider_id` 暂取
    /// `provider()` 字符串的首段(`"openai.chat"` → `"openai"`);registry
    /// 名接入后由其填写。
    #[must_use]
    pub fn from_model(provider: &str, model_id: &str) -> Self {
        let provider_id = provider.split('.').next().unwrap_or_default();
        Self::new(provider_id, provider, model_id)
    }
}

/// ③ HTTP 侧:单次 attempt 的 wire 交换。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpExchange {
    /// Composite step this exchange belongs to (e.g. `router[0]:openai/gpt-4o`
    /// or `moa.ref[1]:...`). `None` for a plain, non-composite operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Core operation attempt, starting at 1. Attempt numbers are unique
    /// across the whole call, including composite child steps, so
    /// `(attempt, exchange_index)` alone still identifies an exchange.
    pub attempt: u32,
    /// HTTP exchange within the operation attempt, starting at 1.
    #[serde(default, alias = "exchange_index")]
    pub exchange_index: u32,
    pub request: HttpRecord,
    /// None = 请求失败未获响应。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ResponseRecord>,
    pub timing: TimingRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 流式:该 exchange 是否已终结(收到 response 补全)。非流式恒 true。
    #[serde(default = "default_finalized")]
    pub finalized: bool,
}

fn default_finalized() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpRecord {
    pub method: String,
    pub url: String,
    /// 敏感头(authorization/cookie/含 api-key/key/x-amz-security-token 等)已脱敏为 "\[REDACTED\]"。
    #[schemars(with = "Vec<[String; 2]>")]
    pub headers: Vec<(String, String)>,
    /// 明文(脱敏后);None = 无 body。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResponseRecord {
    pub status: u16,
    #[schemars(with = "Vec<[String; 2]>")]
    pub headers: Vec<(String, String)>,
    /// 非流式:完整 JSON;流式:原始 SSE 拼接文本(上限截断)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(
        default,
        alias = "stream_chunks",
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_chunks: Option<usize>,
    /// 首字节延迟(流式)。
    #[serde(default, alias = "ttfb_ms", skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TimingRecord {
    /// ms 级延迟,TS 用 number(远小于 2^53,避免 bigint)。
    #[serde(alias = "latency_ms")]
    pub latency_ms: u64,
    #[serde(default, alias = "ttfb_ms", skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u64>,
}

/// 调用终结状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    /// 未到(内部哨兵,不作为最终输出)。
    #[default]
    Pending,
    Success,
    /// 调用失败(非流式 err / 流式 Error part / item Err)。
    Error,
    /// 流式:EOF 前未见 Finish(协议不完整)。
    Incomplete,
    /// 流式:消费方提前 drop。
    Cancelled,
}

/// 最终结果摘要。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeRecord {
    /// The result `decide` returned (`DecideResult`), independent of a
    /// provider's wire format.
    #[serde(
        default,
        alias = "decision_result",
        skip_serializing_if = "Option::is_none"
    )]
    pub decision_result: Option<serde_json::Value>,
    pub status: OutcomeStatus,
    #[serde(
        default,
        alias = "finish_reason",
        skip_serializing_if = "Option::is_none"
    )]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Lossless structured domain error. In particular, `RetryError.errors`
    /// keeps the complete attempt history rather than only its display text.
    #[serde(
        default,
        alias = "error_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub error_value: Option<serde_json::Value>,
    /// 序列化的 Usage。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
}

impl OutcomeRecord {
    fn redacted(&self) -> Self {
        let mut outcome = self.clone();
        outcome.decision_result = outcome.decision_result.map(redact_json);
        outcome.error_value = outcome.error_value.map(redact_json);
        outcome
    }
    /// 成功:最终步骤的 finish reason 与用户层 usage(`LanguageModelUsage`)。
    /// 非流式与流式共用,两条路径录制的 usage 形状一致。
    #[must_use]
    pub fn success(
        finish_reason: aimux_provider::types::FinishReasonUnified,
        usage: &crate::generate_text::LanguageModelUsage,
    ) -> Self {
        Self {
            status: OutcomeStatus::Success,
            finish_reason: serde_json::to_value(finish_reason)
                .ok()
                .and_then(|v| v.as_str().map(std::string::ToString::to_string)),
            error: None,
            error_value: None,
            decision_result: None,
            usage: serde_json::to_value(usage).ok(),
        }
    }

    /// 失败(非流式 / 流式立即失败)。
    #[must_use]
    pub fn from_error(e: &aimux_provider::error::AiMuxError) -> Self {
        Self {
            status: OutcomeStatus::Error,
            finish_reason: None,
            error: Some(e.to_string()),
            error_value: serde_json::to_value(e).ok(),
            decision_result: None,
            usage: None,
        }
    }
}

// ── Recorder trait(快照:一次调用绑定一个实例)──────────────────────────

/// 录制器初始化/刷盘错误(A9/N4:把原本静默/panic 的失败显式暴露为 `Result`)。
///
/// 注意:`Recorder::flush` 仍返回 `()` 以兼容 FFI/绑定/既有测试调用点
/// (`rec.flush()`);需要观测写失败时改用 [`Recorder::try_flush`]。
#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    /// `create_dir_all` 失败(`try_new`)。
    #[error("recording init failed for {path}: {source}")]
    Init {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// 打开 jsonl 文件失败(`try_new`)。
    #[error("failed to open recording file {path}: {source}")]
    OpenFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// 派生 writer 线程失败(`try_new`,替代原 `.expect` panic)。
    #[error("failed to spawn recording writer thread: {source}")]
    Spawn {
        #[source]
        source: std::io::Error,
    },
    /// writer 线程已退出(通道断),flush 无法送达。
    #[error("recording writer thread unavailable")]
    WriterGone,
    /// flush 在 30s 内未收到 writer 回执。
    #[error("recording flush timed out")]
    FlushTimeout,
    /// writer 写行 / flush 失败(首个错误,粘性)。此前磁盘满等 I/O 失败被
    /// 静默丢弃且 `try_flush` 仍返回 `Ok`,违反"flush 阻塞至落盘"契约。
    #[error("recording write failed: {0}")]
    Write(String),
}

/// 录制器 trait。
pub trait Recorder: Send + Sync {
    /// Optional backend inspection for Rust adapters; custom recorders may opt out.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// 录制输入侧 + 配置侧最小信息(层 A 入口调用)。
    fn record_input(&self, call_id: &str, options: &CallOptions, provider: &str, model_id: &str);
    /// Custom recorders can opt into decision input capture. Built-in recorders
    /// store it in the same Input event and completion barrier as language calls.
    fn record_decision_input(
        &self,
        _call_id: &str,
        _options: &crate::decide::DecideOptions,
        _provider: &str,
        _model_id: &str,
    ) {
    }
    /// 录制会话归组信息(RFC-0024 P3):session_id + 会话内步号。
    ///
    /// 默认空实现(不参与录制的 Recorder 无需关心);开启录制且调用被归组
    /// 时,`generate_text`/`stream_text` 入口调用它。
    fn record_session(&self, _call_id: &str, _session_id: &str, _step: u32) {}
    /// 录制配置侧身份(`ProviderRecord`:provider_id / provider / model_id)。
    fn record_provider(&self, call_id: &str, snapshot: &ProviderRecord);
    /// 录制单次 HTTP 交换(层 B http.rs 调用,per-attempt 一条)。
    fn record_exchange(&self, call_id: &str, exchange: &HttpExchange);
    /// 流式响应终结时归档该次 exchange(补 body/status/ttfb + 可选 error)。
    /// `error` 非空时合并到该 exchange 而非新增一条(保持 attempt 唯一)。
    fn record_exchange_update(
        &self,
        call_id: &str,
        attempt: u32,
        exchange_index: u32,
        response: &ResponseRecord,
        error: Option<String>,
    );
    /// 录制最终结果(层 A 入口调用)。
    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord);
    /// 声明传输层封闭:该 call 不再会有 exchange(层 B;P1 层 A 收尾调用)。
    fn record_transport_closed(&self, call_id: &str) {
        let _ = call_id;
    }
    /// 同步 flush:阻塞到全部已写行落盘(oneshot 回执),关闭前调用确保不丢。
    ///
    /// 返回 `()` 以兼容既有调用点(FFI `aimux_recording_flush`、绑定、测试)。
    /// 失败( writer 退出 / 超时)被静默吞掉;需观测写失败请用 [`try_flush`](Self::try_flush)。
    fn flush(&self);
    /// 显式 flush:同 [`flush`](Self::flush) 但把 writer 退出/超时等写失败作为
    /// `Result` 返回(A9/N4)。默认 `Ok(())`(无 I/O 的实现,如 `RingRecorder`)。
    ///
    /// # Errors
    ///
    /// The default (I/O-free) implementation always returns `Ok(())`;
    /// file-backed implementations return `RecordingError` on write or timeout
    /// failures.
    fn try_flush(&self) -> Result<(), RecordingError> {
        Ok(())
    }
}

// ── 全局门控(关闭时热路径 ≈1 读锁;支持替换/关闭/测试隔离)────────────

static RECORDER: RwLock<Option<Arc<dyn Recorder>>> = RwLock::new(None);

/// 一次调用的录制上下文(RFC R7 快照绑定):层 A 入口构造一次,
/// 作为 operation 作用域的值([`RecordingContext::scope`])传到底层,
/// `HttpRequest` 构造时取一次([`RecordingContext::current`]);
/// 禁止各录制点重读全局 recorder。它和 `OperationSettings` 一样不是模型调用
/// 选项(docs/aisdk-architecture-alignment.md §3.1, §3.5)。
#[derive(Clone)]
pub struct RecordingContext {
    pub call_id: String,
    pub recorder: Arc<dyn Recorder>,
    attempt_allocator: Arc<AtomicU32>,
    current_attempt: Arc<AtomicU32>,
    exchange_index: Arc<AtomicU32>,
    step: Option<Arc<str>>,
}

impl RecordingContext {
    #[must_use]
    pub fn new(call_id: impl Into<String>, recorder: Arc<dyn Recorder>) -> Self {
        Self {
            call_id: call_id.into(),
            recorder,
            attempt_allocator: Arc::new(AtomicU32::new(0)),
            current_attempt: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            step: None,
        }
    }

    /// Derive a context for one composite child step (Router child, MoA
    /// reference, or aggregator). The allocator stays shared with the parent
    /// so attempt numbers are unique across the whole call, while the current
    /// attempt and exchange counter are local to the child. An interleaved
    /// sibling cannot relabel an exchange that belongs to an in-flight attempt.
    #[must_use]
    pub fn child(&self, step: impl Into<String>) -> Self {
        Self {
            call_id: self.call_id.clone(),
            recorder: self.recorder.clone(),
            attempt_allocator: self.attempt_allocator.clone(),
            current_attempt: Arc::new(AtomicU32::new(0)),
            exchange_index: Arc::new(AtomicU32::new(0)),
            step: Some(Arc::from(step.into())),
        }
    }

    /// The composite step label for exchanges recorded through this context.
    #[must_use]
    pub fn step(&self) -> Option<String> {
        self.step.as_deref().map(str::to_owned)
    }

    /// Begin the next Core operation attempt and reset its exchange counter.
    #[must_use]
    pub fn start_attempt(&self) -> u32 {
        let attempt = self.attempt_allocator.fetch_add(1, Ordering::AcqRel) + 1;
        self.current_attempt.store(attempt, Ordering::Release);
        self.exchange_index.store(0, Ordering::Release);
        attempt
    }

    /// Allocate the next exchange identity for the current attempt.
    /// Direct provider-SPI calls that bypass Core are recorded as attempt 1.
    #[must_use]
    pub fn next_exchange(&self) -> (u32, u32) {
        let attempt = self.current_attempt.load(Ordering::Acquire).max(1);
        let exchange_index = self.exchange_index.fetch_add(1, Ordering::AcqRel) + 1;
        (attempt, exchange_index)
    }
}

impl std::fmt::Debug for RecordingContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingContext")
            .field("call_id", &self.call_id)
            .field("recorder", &"..")
            .finish()
    }
}

tokio::task_local! {
    static CURRENT_CONTEXT: Option<RecordingContext>;
}

impl RecordingContext {
    /// The recording context of the operation (or composite child step) the
    /// current task runs in. `None` outside a scope, inside a `None` scope, or
    /// when recording is off.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT_CONTEXT.try_with(Clone::clone).ok().flatten()
    }

    /// Run `future` with `context` as the current recording context. A `None`
    /// context hides an outer one. A task spawned inside the future does not
    /// inherit it.
    pub async fn scope<F: Future>(context: Option<Self>, future: F) -> F::Output {
        CURRENT_CONTEXT.scope(context, future).await
    }

    /// `stream` with `context` current during every poll, so a request made
    /// while the stream is consumed, from any task, is recorded under it.
    pub fn scope_stream<S: Stream + Unpin>(context: Option<Self>, stream: S) -> ScopedStream<S> {
        ScopedStream { context, stream }
    }
}

/// A stream polled inside a recording scope ([`RecordingContext::scope_stream`]).
pub struct ScopedStream<S> {
    context: Option<RecordingContext>,
    stream: S,
}

impl<S: Stream + Unpin> Stream for ScopedStream<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        let this = self.get_mut();
        CURRENT_CONTEXT.sync_scope(this.context.clone(), || {
            Pin::new(&mut this.stream).poll_next(cx)
        })
    }
}

/// 注册/替换/关闭全局录制器。传 None 关闭。
pub fn init_recording(recorder: Option<Arc<dyn Recorder>>) {
    let previous = match RECORDER.write() {
        Ok(mut current) => std::mem::replace(&mut *current, recorder),
        Err(_) => None,
    };
    // A recorder's final Arc can join its writer; release the state lock first.
    drop(previous);
}

/// Detach only the matching active recorder, returning it for cleanup outside the lock.
/// Existing call snapshots retain their strong references.
#[must_use]
pub fn detach_recording_if(expected: &Arc<dyn Recorder>) -> Option<Arc<dyn Recorder>> {
    let mut current = RECORDER.write().ok()?;
    if current
        .as_ref()
        .is_some_and(|active| Arc::ptr_eq(active, expected))
    {
        current.take()
    } else {
        None
    }
}

/// 从当前全局 recorder 生成一次调用的 context(关闭时 None)。
/// 层 A 入口:先读一次,再用 `context && ctx.start()` 记录 ①+②。
pub fn context(call_id: impl Into<String>) -> Option<RecordingContext> {
    recorder().map(|recorder| RecordingContext::new(call_id, recorder))
}

/// 热路径检查(关闭时 None,≈1 读锁 + 1 次 Arc clone)。
///
/// **快照语义**:层 A 入口调用一次并随 `call_id` 传到底层;
/// 禁止各录制点重读全局 recorder(中途替换会拆散同一条 Recording)。
pub fn recorder() -> Option<Arc<dyn Recorder>> {
    RECORDER.read().ok()?.clone()
}

// ── call_id 生成 ──────────────────────────────────────────────────────────

static CALL_SEQ: AtomicU64 = AtomicU64::new(0);

/// 生成进程级唯一 call_id(`call-{ns}-{seq}`;与 session.rs 同构)。
pub(crate) fn new_call_id() -> String {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("call-{ns}-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed))
}

// ── 脱敏（recording / logging / public error context 共用）─────────────

/// 敏感键判断:受保护头/参数名(值将恒脱敏)。
///
/// 这是 recording、logging 和 public error context 的唯一敏感键策略。
/// 名字先 lowercase,再去掉 `-`/`_` 后匹配:以 `key`/`token`/`auth` 结尾
/// (`x-api-key`、`X-Prodia-Key`、`Ocp-Apim-Subscription-Key`、
/// `x-portkey-virtual-key`、`helicone-auth`),含 `apikey`/`secret`
/// (`x-api-secret`),含 `authorization`,以及 `cookie`/`set-cookie`。
/// 调用方可经 `ProviderHeaders.user`/`CallOptions.headers` 配置任意名字的
/// 凭据头,故按后缀宽匹配(#459);代价是 `X-Key`、`monkey` 以及缓存路由键
/// `prompt_cache_key`/`promptCacheKey` 这类非凭据名字也会被脱敏。
///
/// **token 不用 contains**——教训:`contains("token")` 会误伤
/// `max_output_tokens`/`prompt_tokens`/`completion_tokens` 这类正常用量字段名
/// (LLM 用量统计,非凭据),导致录制里这些值被无端替换成 `[REDACTED]`。
#[must_use]
pub fn is_sensitive_key(name: &str) -> bool {
    // Fast stack-only ASCII path for normal header / JSON key lengths (<= 128 B).
    let bytes = name.as_bytes();
    if bytes.len() <= 128 {
        let mut n_buf = [0u8; 128];
        let mut sq_buf = [0u8; 128];
        let mut sq_len = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            let low = b.to_ascii_lowercase();
            n_buf[i] = low;
            if low != b'-' && low != b'_' {
                sq_buf[sq_len] = low;
                sq_len += 1;
            }
        }
        let n = &n_buf[..bytes.len()];
        let squashed = &sq_buf[..sq_len];
        return n == b"cookie"
            || n == b"set-cookie"
            || squashed.ends_with(b"key")
            || squashed.ends_with(b"token")
            || squashed.ends_with(b"auth")
            || contains_subslice(squashed, b"secret")
            || contains_subslice(n, b"authorization")
            || contains_subslice(squashed, b"apikey");
    }
    let n = name.to_ascii_lowercase();
    let squashed: String = n.chars().filter(|c| *c != '-' && *c != '_').collect();
    n == "cookie"
        || n == "set-cookie"
        || squashed.ends_with("key")
        || squashed.ends_with("token")
        || squashed.ends_with("auth")
        || squashed.contains("secret")
        || n.contains("authorization")
        || squashed.contains("apikey")
}

#[inline]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// 递归脱敏(JSON 中含敏感键的项值替换为 `[REDACTED]`)。
/// 覆盖 `CallOptions.headers`/`provider_options` 任意层级。
pub(crate) fn redact_json(mut value: serde_json::Value) -> serde_json::Value {
    redact_json_in_place(&mut value);
    value
}

fn redact_json_in_place(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_sensitive_key(k) {
                    *v = serde_json::Value::String("[REDACTED]".into());
                } else {
                    redact_json_in_place(v);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                redact_json_in_place(item);
            }
        }
        _ => {}
    }
}

// ── JsonlRecorder(专用 writer thread;completion barrier;oneshot flush)──

/// writer 事件(单消费者线程合并).
enum RecordEvent {
    Input {
        call_id: String,
        input: InputRecord,
        provider: ProviderRecord,
    },
    /// 会话归组信息(RFC-0024 P3):所在会话 + 会话内步号。
    Session {
        call_id: String,
        session_id: String,
        step: u32,
    },
    Provider {
        call_id: String,
        provider: ProviderRecord,
    },
    Exchange {
        call_id: String,
        exchange: HttpExchange,
    },
    ExchangeUpdate {
        call_id: String,
        attempt: u32,
        exchange_index: u32,
        response: ResponseRecord,
        error: Option<String>,
    },
    Outcome {
        call_id: String,
        outcome: OutcomeRecord,
    },
    /// 传输层封闭:该调用不再会有 exchange(层 B 发;P1 由层 A 收尾发)。
    TransportClosed { call_id: String },
    /// 刷盘命令;完成后经 ack 回执(SyncSender,容量 0 即 rendezvous)。
    /// 回执携带粘性写错误状态:writer 端发生过的 I/O 失败以
    /// `Err(RecordingError::Write)` 暴露给 `try_flush`。
    Flush {
        ack: SyncSender<Result<(), RecordingError>>,
    },
}

impl RecordEvent {
    /// The call this event belongs to; `None` for `Flush`, which is never
    /// dropped (it is sent with a blocking send).
    fn call_id(&self) -> Option<&str> {
        match self {
            Self::Input { call_id, .. }
            | Self::Session { call_id, .. }
            | Self::Provider { call_id, .. }
            | Self::Exchange { call_id, .. }
            | Self::ExchangeUpdate { call_id, .. }
            | Self::Outcome { call_id, .. }
            | Self::TransportClosed { call_id } => Some(call_id),
            Self::Flush { .. } => None,
        }
    }
}

/// JsonlRecorder 事件通道容量(有界,A4):防止 writer 跟不上时录制热路径
/// 无界堆积内存。满时 **drop-newest** 并递增 `dropped` 计数(经
/// [`JsonlRecorder::dropped_count`] 可查),保持 `send_ev` 非阻塞;writer
/// 已断开时同样丢弃并计数(失败可查而非静默)。
const JSONL_CHANNEL_CAPACITY: usize = 1024;

/// 每条完整 `Recording` 一行 jsonl;分片按 call_id 在专用线程合并。
/// 热路径仅 mpsc `try_send`(非阻塞,A4 有界 + drop-newest),I/O 全部在专用线程。
pub struct JsonlRecorder {
    tx: Option<SyncSender<RecordEvent>>,
    dir: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
    /// 有界通道满 / writer 断开或被淘汰 call 的尾随事件被丢弃时的总计数(可查)。
    dropped: Arc<AtomicU64>,
    /// writer 端因超过 `JSONL_PENDING_MAX` 提前以 `Incomplete` 落盘淘汰的调用计数。
    pending_evicted: Arc<AtomicU64>,
    /// Calls that lost an event to `dropped` or were evicted from `pending`.
    /// Shared with the writer, which never marks such a call `complete`
    /// (RFC-0023 completion barrier).
    lossy: Arc<Mutex<HashSet<String>>>,
    /// 被标记为不一致的 call_id(C4-7:重复 attempt / update 未命中或歧义)。
    /// 存于 recorder 侧而非 `Recording` 字段——后者被 `replay.rs` 以全字段
    /// 字面量构造,新增 serde 字段会破坏其它模块编译,故用旁路集合标记。
    inconsistent: Arc<Mutex<HashSet<String>>>,
    /// writer 的首个写失败(粘性):`try_flush` 据此返回
    /// [`RecordingError::Write`],磁盘满等 I/O 错误不再静默。
    write_error: Arc<Mutex<Option<String>>>,
}

impl JsonlRecorder {
    /// 显式构造(`try_new`,A9/N4):`create_dir_all` / 打开文件 / 派生 writer
    /// 线程失败均返回 `Err`(替代原 `.ok()` 静默与 `.expect` panic)。
    /// 文件:`{dir}/recordings.jsonl`。
    ///
    /// # Errors
    ///
    /// Returns `RecordingError::Init` / `OpenFile` / `Spawn` when creating the
    /// directory, opening `recordings.jsonl`, or spawning the writer thread fails.
    pub fn try_new(dir: impl Into<PathBuf>) -> Result<Self, RecordingError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|source| RecordingError::Init {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join("recordings.jsonl");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| RecordingError::OpenFile {
                path: path.clone(),
                source,
            })?;
        let w = BufWriter::new(file);
        let (tx, rx) = sync_channel::<RecordEvent>(JSONL_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let pending_evicted = Arc::new(AtomicU64::new(0));
        let inconsistent = Arc::new(Mutex::new(HashSet::new()));
        let lossy = Arc::new(Mutex::new(HashSet::new()));
        let damaged = DamagedCalls {
            inconsistent: inconsistent.clone(),
            lossy: lossy.clone(),
            dropped: dropped.clone(),
            pending_evicted: pending_evicted.clone(),
        };
        let write_error = Arc::new(Mutex::new(None));
        let writer_write_error = write_error.clone();
        let handle = std::thread::Builder::new()
            .name("aimux-recording".into())
            .spawn(move || writer_loop(rx, w, damaged, writer_write_error))
            .map_err(|source| RecordingError::Spawn { source })?;
        Ok(Self {
            tx: Some(tx),
            dir,
            thread: Some(handle),
            dropped,
            pending_evicted,
            lossy,
            inconsistent,
            write_error,
        })
    }

    /// Create a recorder in `dir` and start its writer thread.
    /// Delegates to [`JsonlRecorder::try_new`]; on failure this infallible Rust
    /// constructor returns a disabled recorder that silently discards events.
    /// The ops `recorder.create` path uses `try_new` and reports initialization errors.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self::try_new(dir.clone()).unwrap_or_else(|_| Self::disabled(dir))
    }

    /// 降级 recorder:writer 不可用,事件入队即丢(`send_ev` no-op)。
    fn disabled(dir: PathBuf) -> Self {
        Self {
            tx: None,
            dir,
            thread: None,
            dropped: Arc::new(AtomicU64::new(0)),
            pending_evicted: Arc::new(AtomicU64::new(0)),
            lossy: Arc::new(Mutex::new(HashSet::new())),
            inconsistent: Arc::new(Mutex::new(HashSet::new())),
            write_error: Arc::new(Mutex::new(None)),
        }
    }

    /// 事件入队(有界 `try_send`;满或 writer 断开 → drop-newest 并计数)。
    fn send_ev(&self, ev: RecordEvent) {
        if let Some(tx) = &self.tx {
            send_or_drop(tx, ev, &self.dropped, &self.lossy);
        }
    }

    /// 有界通道溢出 / writer 断开或已淘汰 call 的后续事件被丢弃的总数(A4,可查)。
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// writer 端因超过 `JSONL_PENDING_MAX` 被提前淘汰并以 `Incomplete` 落盘的调用总数。
    #[must_use]
    pub fn pending_evicted_count(&self) -> u64 {
        self.pending_evicted.load(Ordering::Relaxed)
    }

    /// 因丢事件或被提前从 `pending` 淘汰而标记为有损 (`lossy`) 的 `call_id`(排序以稳定测试)。
    #[must_use]
    pub fn lossy_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lossy.lock().unwrap().iter().cloned().collect();
        v.sort();
        v
    }

    /// 被标记为不一致的 call_id(C4-7,诊断用;排序以稳定测试)。
    #[must_use]
    pub fn inconsistent_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.inconsistent.lock().unwrap().iter().cloned().collect();
        v.sort();
        v
    }

    /// 显式 flush(A9/N4):把 writer 退出 / 超时 / **写失败** 作为 `Result`
    /// 返回。阻塞至落盘——writer 端发生过的首个 I/O 错误会让本次(及后续)
    /// flush 返回 [`RecordingError::Write`],磁盘满不再静默。
    ///
    /// # Errors
    ///
    /// Returns [`RecordingError::Write`] when the writer hit an I/O error,
    /// `WriterGone` when the writer thread has exited, and `FlushTimeout` when the
    /// flush deadline expires.
    pub fn try_flush(&self) -> Result<(), RecordingError> {
        let Some(tx) = &self.tx else {
            // The writer is gone, but it may have recorded a terminal write
            // error into the shared slot before exiting (shutdown drain) —
            // surface the specific failure over the generic WriterGone.
            return Err(self.write_error.lock().unwrap().as_ref().map_or_else(
                || RecordingError::WriterGone,
                |msg| RecordingError::Write(msg.clone()),
            ));
        };
        let (ack_tx, ack_rx) = sync_channel::<Result<(), RecordingError>>(0);
        // Flush 事件必须送达 writer(不可 drop-newest),故用阻塞 send 等待空位;
        // writer 断开时立即返回 Err。30s 回执超时兜底 writer 卡死。
        tx.send(RecordEvent::Flush { ack: ack_tx })
            .map_err(|_| RecordingError::WriterGone)?;
        match ack_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(status) => status,
            Err(_) => Err(RecordingError::FlushTimeout),
        }
    }

    /// recorder 侧可见的 writer 粘性首错(如 ENOSPC),无则 `None`。
    /// 与 writer 线程共享;首次写行/flush 失败时写入。
    #[must_use]
    pub fn last_write_error(&self) -> Option<String> {
        self.write_error.lock().unwrap().clone()
    }

    /// 录制文件路径。
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join("recordings.jsonl")
    }
}

impl Drop for JsonlRecorder {
    fn drop(&mut self) {
        // 先主动断开发送端:writer 消费完残留事件后由 Disconnected 触发
        // 兜底写 incomplete 并退出;随后 join 保证落盘完成。
        if let Some(tx) = self.tx.take() {
            drop(tx);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Recorder for JsonlRecorder {
    fn record_decision_input(
        &self,
        call_id: &str,
        options: &crate::decide::DecideOptions,
        provider: &str,
        model_id: &str,
    ) {
        self.send_ev(RecordEvent::Input {
            call_id: call_id.to_owned(),
            input: InputRecord::from_decision_options(options),
            provider: ProviderRecord::from_model(provider, model_id),
        });
    }
    fn record_input(&self, call_id: &str, options: &CallOptions, provider: &str, model_id: &str) {
        self.send_ev(RecordEvent::Input {
            call_id: call_id.to_string(),
            input: InputRecord::from_call_options(options),
            provider: ProviderRecord::from_model(provider, model_id),
        });
    }

    fn record_session(&self, call_id: &str, session_id: &str, step: u32) {
        self.send_ev(RecordEvent::Session {
            call_id: call_id.to_string(),
            session_id: session_id.to_string(),
            step,
        });
    }

    fn record_provider(&self, call_id: &str, snapshot: &ProviderRecord) {
        self.send_ev(RecordEvent::Provider {
            call_id: call_id.to_string(),
            provider: snapshot.clone(),
        });
    }

    fn record_exchange(&self, call_id: &str, exchange: &HttpExchange) {
        self.send_ev(RecordEvent::Exchange {
            call_id: call_id.to_string(),
            exchange: exchange.clone(),
        });
    }

    fn record_exchange_update(
        &self,
        call_id: &str,
        attempt: u32,
        exchange_index: u32,
        response: &ResponseRecord,
        error: Option<String>,
    ) {
        self.send_ev(RecordEvent::ExchangeUpdate {
            call_id: call_id.to_string(),
            attempt,
            exchange_index,
            response: response.clone(),
            error,
        });
    }

    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord) {
        self.send_ev(RecordEvent::Outcome {
            call_id: call_id.to_string(),
            outcome: outcome.redacted(),
        });
    }

    fn record_transport_closed(&self, call_id: &str) {
        self.send_ev(RecordEvent::TransportClosed {
            call_id: call_id.to_string(),
        });
    }

    /// 兼容 flush:委托 [`try_flush`](JsonlRecorder::try_flush) 并吞掉错误
    /// (FFI/绑定/既有测试以 `rec.flush()` 调用,需保持 `()` 返回)。
    fn flush(&self) {
        let _ = JsonlRecorder::try_flush(self);
    }

    fn try_flush(&self) -> Result<(), RecordingError> {
        JsonlRecorder::try_flush(self)
    }
}

/// JsonlRecorder writer 端未完成分片上限:防止异常未终结调用无界驻留内存。
/// 超限时将最旧未完成条目以 `complete=false` (`OutcomeStatus::Incomplete`) 落盘淘汰。
const JSONL_PENDING_MAX: usize = 128;
const JSONL_EVICTED_TRACK_MAX: usize = 2048;

#[derive(Default)]
struct EvictedCallTracker {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl EvictedCallTracker {
    fn contains(&self, call_id: &str) -> bool {
        self.set.contains(call_id)
    }

    fn insert(
        &mut self,
        call_id: String,
        damaged: &DamagedCalls,
        pending: &HashMap<String, Recording>,
    ) {
        if self.set.contains(&call_id) {
            return;
        }
        while self.order.front().is_some_and(|id| !self.set.contains(id)) {
            self.order.pop_front();
        }
        if self.order.len() > JSONL_EVICTED_TRACK_MAX.saturating_mul(2) {
            self.order.retain(|id| self.set.contains(id));
            if self.order.capacity() > JSONL_EVICTED_TRACK_MAX.saturating_mul(4) {
                self.order
                    .shrink_to(JSONL_EVICTED_TRACK_MAX.saturating_mul(2));
            }
        }
        while self.set.len() >= JSONL_EVICTED_TRACK_MAX {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if self.set.remove(&old) && !pending.contains_key(&old) {
                damaged.unmark_lossy(&old);
            }
        }
        self.order.push_back(call_id.clone());
        self.set.insert(call_id);
    }
}

/// Select the next pending `call_id` to evict when `pending` reaches capacity:
/// 1. Oldest empty placeholder (`!has_input() && exchanges.is_empty()`).
/// 2. Oldest entry missing `InputRecord` or whose transport/outcome has already
///    terminated (`!has_input() || transport_closed || outcome.status != Pending`).
/// 3. Oldest active in-flight call (FIFO fallback when all entries are active).
fn pop_next_pending_eviction_id(
    pending: &HashMap<String, Recording>,
    pending_order: &mut VecDeque<String>,
) -> Option<String> {
    while pending_order
        .front()
        .is_some_and(|id| !pending.contains_key(id))
    {
        pending_order.pop_front();
    }
    if let Some(pos) = pending_order
        .iter()
        .position(|id| pending.get(id).is_some_and(Recording::is_empty_placeholder))
    {
        return pending_order.remove(pos);
    }
    if let Some(pos) = pending_order.iter().position(|id| {
        pending
            .get(id)
            .is_some_and(Recording::is_inactive_or_missing_input)
    }) {
        return pending_order.remove(pos);
    }
    while let Some(id) = pending_order.pop_front() {
        if pending.contains_key(&id) {
            return Some(id);
        }
    }
    pending.keys().next().cloned()
}

/// 兜底建条目:事件先于 Input 到达(纯层 B/乱序)时,以空 input 占位,并受 `JSONL_PENDING_MAX` 约束。
fn entry_or_init<'a>(
    w: &mut impl Write,
    pending: &'a mut HashMap<String, Recording>,
    pending_order: &mut VecDeque<String>,
    evicted_calls: &mut EvictedCallTracker,
    call_id: &str,
    damaged: &DamagedCalls,
    write_error: &Mutex<Option<String>>,
) -> &'a mut Recording {
    if !pending.contains_key(call_id) {
        evict_jsonl_pending_if_needed(
            w,
            pending,
            pending_order,
            evicted_calls,
            damaged,
            write_error,
        );
        pending_order.push_back(call_id.to_string());
        pending.insert(
            call_id.to_string(),
            Recording::new(
                call_id,
                InputRecord {
                    operation: Default::default(),
                    prompt: Vec::new(),
                    options: serde_json::Value::Null,
                },
                ProviderRecord::from_model("", ""),
            ),
        );
    }
    pending.get_mut(call_id).expect("just inserted or present")
}

fn evict_jsonl_pending_if_needed(
    w: &mut impl Write,
    pending: &mut HashMap<String, Recording>,
    pending_order: &mut VecDeque<String>,
    evicted_calls: &mut EvictedCallTracker,
    damaged: &DamagedCalls,
    write_error: &Mutex<Option<String>>,
) {
    while pending_order
        .front()
        .is_some_and(|id| !pending.contains_key(id))
    {
        pending_order.pop_front();
    }
    if pending_order.len() > JSONL_PENDING_MAX.saturating_mul(2) {
        pending_order.retain(|id| pending.contains_key(id));
        if pending_order.capacity() > JSONL_PENDING_MAX.saturating_mul(4) {
            pending_order.shrink_to(JSONL_PENDING_MAX.saturating_mul(2));
        }
    }
    while pending.len() >= JSONL_PENDING_MAX {
        let Some(old) = pop_next_pending_eviction_id(pending, pending_order) else {
            break;
        };
        if let Some(mut rec) = pending.remove(&old) {
            damaged.note_pending_evicted(&old);
            evicted_calls.insert(old, damaged, pending);
            rec.complete = false;
            if rec.outcome.status == OutcomeStatus::Pending {
                rec.outcome.status = OutcomeStatus::Incomplete;
            }
            write_line(w, rec, write_error);
        }
    }
}

/// writer 线程:按 call_id 合并分片;completion barrier 后写一行。
///
/// 文件已由 [`JsonlRecorder::try_new`] 打开并作为 `BufWriter` 传入(A9/N4:
/// 打开失败在 `try_new` 走 `Result`,而非此处静默早退)。`damaged` 为与
/// recorder 共享的旁路集合:C4-7 检测到的不一致 call_id 由这里标记,丢过事件的
/// call_id 由发送端标记;两者写出时都不标 `complete`。
fn writer_loop(
    rx: Receiver<RecordEvent>,
    mut w: impl Write,
    damaged: DamagedCalls,
    write_error: Arc<Mutex<Option<String>>>,
) {
    let mut pending: HashMap<String, Recording> = HashMap::new();
    let mut pending_order: VecDeque<String> = VecDeque::new();
    let mut evicted_calls = EvictedCallTracker::default();

    while let Ok(ev) = rx.recv() {
        match ev {
            RecordEvent::Input {
                call_id,
                input,
                provider,
            } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                // C4-6:Input 仅在当前 provider 仍为空占位时填充最小 provider,
                // 避免乱序(Provider 先到)时把已写入的完整快照覆盖回最小值。
                if let Some(rec) = pending.get_mut(&call_id) {
                    rec.input = input;
                    if rec.provider.provider.is_empty() {
                        rec.provider = provider;
                    }
                } else {
                    evict_jsonl_pending_if_needed(
                        &mut w,
                        &mut pending,
                        &mut pending_order,
                        &mut evicted_calls,
                        &damaged,
                        &write_error,
                    );
                    pending_order.push_back(call_id.clone());
                    pending.insert(call_id.clone(), Recording::new(&call_id, input, provider));
                }
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            RecordEvent::Session {
                call_id,
                session_id,
                step,
            } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                let rec = entry_or_init(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &mut evicted_calls,
                    &call_id,
                    &damaged,
                    &write_error,
                );
                rec.session_id = Some(session_id);
                rec.step = Some(step);
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            // C4-6:用 entry_or_init(而非 get_mut)兜底建条目,保证乱序
            // (先于 Input 到达)的 Provider 快照不丢。
            RecordEvent::Provider { call_id, provider } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                entry_or_init(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &mut evicted_calls,
                    &call_id,
                    &damaged,
                    &write_error,
                )
                .provider = provider;
            }
            RecordEvent::Exchange { call_id, exchange } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                // C4-7:同 (call_id, attempt) 重复 → 合并骨架并标记 inconsistent。
                let rec = entry_or_init(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &mut evicted_calls,
                    &call_id,
                    &damaged,
                    &write_error,
                );
                if insert_exchange(rec, exchange) {
                    mark_inconsistent(&damaged.inconsistent, &call_id);
                }
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            RecordEvent::ExchangeUpdate {
                call_id,
                attempt,
                exchange_index,
                response,
                error,
            } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                // C4-7:要求恰好一个匹配 attempt;0 或 >1 → 标记 inconsistent,
                // 不静默 patch 第一条。
                let rec = entry_or_init(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &mut evicted_calls,
                    &call_id,
                    &damaged,
                    &write_error,
                );
                if !matches!(
                    apply_exchange_update(rec, attempt, exchange_index, response, error),
                    UpdateMatch::Patched
                ) {
                    mark_inconsistent(&damaged.inconsistent, &call_id);
                }
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            RecordEvent::TransportClosed { call_id } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                // RecordingOutcomeStream 与 HTTP 层各发一次;已写出的 call 不再
                // 建空占位(#460)。
                let Some(rec) = pending.get_mut(&call_id) else {
                    continue;
                };
                rec.transport_closed = true;
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            RecordEvent::Outcome { call_id, outcome } => {
                if !pending.contains_key(&call_id) && evicted_calls.contains(&call_id) {
                    damaged.note_dropped_evicted_event(&call_id);
                    continue;
                }
                entry_or_init(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &mut evicted_calls,
                    &call_id,
                    &damaged,
                    &write_error,
                )
                .outcome = outcome;
                try_finalize(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &call_id,
                    &damaged,
                    &write_error,
                );
            }
            RecordEvent::Flush { ack } => {
                write_ready_all(
                    &mut w,
                    &mut pending,
                    &mut pending_order,
                    &damaged,
                    &write_error,
                );
                if let Err(e) = w.flush() {
                    note_write_error(&write_error, &e);
                }
                // 阻塞 send:rendezvous 语义,确保 ack 一定被调用方收到;
                // ack 携带粘性写错误,磁盘满等失败对 try_flush 可见。
                let status = match write_error.lock().unwrap().as_ref() {
                    Some(msg) => Err(RecordingError::Write(msg.clone())),
                    None => Ok(()),
                };
                let _ = ack.send(status);
            }
        }
    }

    // 所有 sender 已 drop:兜底把残余 pending 作为 incomplete 写出。
    for (_, rec) in pending.drain() {
        let mut rec = rec;
        rec.complete = false;
        if rec.outcome.status == OutcomeStatus::Pending {
            rec.outcome.status = OutcomeStatus::Incomplete;
        }
        write_line(&mut w, rec, &write_error);
    }
    if let Err(e) = w.flush() {
        note_write_error(&write_error, &e);
    }
}

/// Calls whose recording cannot be complete, shared between a
/// [`JsonlRecorder`] and its writer: `inconsistent` (C4-7, marked by the
/// writer), `lossy` (an event was dropped or the call was evicted from
/// `pending`), and counters for dropped events and pending evictions.
struct DamagedCalls {
    inconsistent: Arc<Mutex<HashSet<String>>>,
    lossy: Arc<Mutex<HashSet<String>>>,
    dropped: Arc<AtomicU64>,
    pending_evicted: Arc<AtomicU64>,
}

impl DamagedCalls {
    /// Record that `call_id` was evicted from `pending` before completion:
    /// mark it `lossy` and increment `pending_evicted`.
    fn note_pending_evicted(&self, call_id: &str) {
        self.pending_evicted.fetch_add(1, Ordering::Relaxed);
        self.mark_lossy(call_id);
    }

    /// Record that a trailing event for an already-evicted `call_id` was dropped:
    /// increment `dropped` and ensure `call_id` stays marked `lossy`.
    fn note_dropped_evicted_event(&self, call_id: &str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        self.mark_lossy(call_id);
    }

    fn mark_lossy(&self, call_id: &str) {
        if let Ok(mut set) = self.lossy.lock()
            && !set.contains(call_id)
        {
            set.insert(call_id.to_string());
        }
    }

    fn unmark_lossy(&self, call_id: &str) {
        if let Ok(mut set) = self.lossy.lock() {
            set.remove(call_id);
        }
    }

    /// Whether `call_id` lost an event or was marked inconsistent. Its
    /// `lossy` mark is cleared: the call is being written now.
    fn take(&self, call_id: &str) -> bool {
        let lossy = self
            .lossy
            .lock()
            .map(|mut set| set.remove(call_id))
            .unwrap_or(true);
        let inconsistent = self
            .inconsistent
            .lock()
            .map(|set| set.contains(call_id))
            .unwrap_or(true);
        lossy || inconsistent
    }
}

/// 若该 call 的所有分片到齐(barrier 满足)则写出;丢过事件或被标记不一致的
/// call 写为 `complete=false`,其余标记 complete=true。
fn try_finalize(
    w: &mut impl Write,
    pending: &mut HashMap<String, Recording>,
    pending_order: &mut VecDeque<String>,
    call_id: &str,
    damaged: &DamagedCalls,
    write_error: &Mutex<Option<String>>,
) {
    if pending.get(call_id).map(Recording::ready).unwrap_or(false)
        && let Some(mut rec) = pending.remove(call_id)
    {
        while pending_order
            .front()
            .is_some_and(|id| !pending.contains_key(id))
        {
            pending_order.pop_front();
        }
        if pending_order.len() > JSONL_PENDING_MAX.saturating_mul(2) {
            pending_order.retain(|id| pending.contains_key(id));
            if pending_order.capacity() > JSONL_PENDING_MAX.saturating_mul(4) {
                pending_order.shrink_to(JSONL_PENDING_MAX.saturating_mul(2));
            }
        }
        if !rec.exchanges.is_empty() || rec.transport_closed {
            rec.complete = !damaged.take(call_id);
        }
        write_line(w, rec, write_error);
    }
}

/// flush:写出所有 barrier 已满足的 call,`complete` 规则同 [`try_finalize`]。
fn write_ready_all(
    w: &mut impl Write,
    pending: &mut HashMap<String, Recording>,
    pending_order: &mut VecDeque<String>,
    damaged: &DamagedCalls,
    write_error: &Mutex<Option<String>>,
) {
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, r)| r.ready())
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(mut rec) = pending.remove(&id) {
            rec.complete = !damaged.take(&id);
            write_line(w, rec, write_error);
        }
    }
    pending_order.retain(|id| pending.contains_key(id));
}

fn write_line(w: &mut impl Write, rec: Recording, write_error: &Mutex<Option<String>>) {
    match serde_json::to_string(&rec) {
        Ok(mut line) => {
            // 每行落盘,保证崩溃前已写行可见;失败记入粘性错误槽,
            // 由 try_flush 显式暴露。记录连同换行一次写出:超过 BufWriter
            // 容量的行若分两次写,同目录上重叠的 recorder 会插进中间(#465)。
            line.push('\n');
            if let Err(e) = w.write_all(line.as_bytes()).and_then(|()| w.flush()) {
                note_write_error(write_error, &e);
            }
        }
        Err(e) => note_write_error(write_error, &e),
    }
}

/// 记录首个写失败(粘性):后续 flush 据此返回 [`RecordingError::Write`]。
fn note_write_error(slot: &Mutex<Option<String>>, e: &impl std::fmt::Display) {
    let mut guard = slot.lock().unwrap();
    if guard.is_none() {
        *guard = Some(e.to_string());
    }
}

// ── 合并/一致性 helper(C4-7)─────────────────────────────────────────────

/// `record_exchange_update` 的匹配结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateMatch {
    /// 恰好一个 attempt 匹配,已 patch。
    Patched,
    /// 无匹配骨架。
    NotFound,
    /// 多个匹配(重复 attempt),不静默 patch 第一条。
    Ambiguous,
}

/// 插入一条 exchange;若同 attempt 已存在则合并骨架并返回 `true`(调用方标记
/// inconsistent)。合并时保留已补全的 response/error/finalized(除非新骨架带值),
/// 避免重复插入导致的重复条目或更新丢失。
fn insert_exchange(rec: &mut Recording, exchange: HttpExchange) -> bool {
    if let Some(existing) = rec
        .exchanges
        .iter_mut()
        .find(|e| e.attempt == exchange.attempt && e.exchange_index == exchange.exchange_index)
    {
        merge_exchange(existing, &exchange);
        true
    } else {
        rec.exchanges.push(exchange);
        false
    }
}

fn merge_exchange(existing: &mut HttpExchange, new: &HttpExchange) {
    existing.request = new.request.clone();
    existing.timing = new.timing.clone();
    if new.response.is_some() {
        existing.response = new.response.clone();
    }
    if new.error.is_some() {
        existing.error = new.error.clone();
    }
    // 不回退已终结状态:新骨架 finalized=true 才推进,避免重复骨架把已补全的打成未终结。
    if new.finalized {
        existing.finalized = true;
    }
}

/// 把 exchange 更新应用到恰好一个匹配 attempt;0 或 >1 匹配时不 patch,返回
/// `NotFound`/`Ambiguous` 供调用方标记 inconsistent(C4-7:不得静默 patch 第一条)。
fn apply_exchange_update(
    rec: &mut Recording,
    attempt: u32,
    exchange_index: u32,
    response: ResponseRecord,
    error: Option<String>,
) -> UpdateMatch {
    let matches: Vec<usize> = rec
        .exchanges
        .iter()
        .enumerate()
        .filter(|(_, e)| e.attempt == attempt && e.exchange_index == exchange_index)
        .map(|(i, _)| i)
        .collect();
    match matches.len() {
        0 => UpdateMatch::NotFound,
        1 => {
            let ex = &mut rec.exchanges[matches[0]];
            ex.response = Some(response);
            if let Some(err) = error {
                ex.error = Some(err);
            }
            ex.finalized = true;
            UpdateMatch::Patched
        }
        _ => UpdateMatch::Ambiguous,
    }
}

/// 标记 call_id 不一致(共享旁路集合;锁中毒时静默跳过,不影响写路径)。
fn mark_inconsistent(set: &Mutex<HashSet<String>>, call_id: &str) {
    if let Ok(mut g) = set.lock() {
        g.insert(call_id.to_string());
    }
}

// ── 有界 channel send(A4:drop-newest + 计数)─────────────────────────────

/// 有界 `try_send`:满(drop-newest)或 writer 断开时丢弃事件并递增 `dropped`,
/// 保持热路径非阻塞且失败可查(而非静默 `let _ = tx.send(...)`)。丢弃事件所属
/// 的 call 记入 `lossy`,writer 不会把它写成 `complete=true`。
fn send_or_drop(
    tx: &SyncSender<RecordEvent>,
    ev: RecordEvent,
    dropped: &AtomicU64,
    lossy: &Mutex<HashSet<String>>,
) {
    if let Err(err) = tx.try_send(ev) {
        // err 持有未入队事件:记下它的 call_id 后丢弃,保持非阻塞。
        let (TrySendError::Full(ev) | TrySendError::Disconnected(ev)) = err;
        if let Some(call_id) = ev.call_id()
            && let Ok(mut set) = lossy.lock()
        {
            set.insert(call_id.to_string());
        }
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

// ── 工具 ───────────────────────────────────────────────────────────────────

/// 当前 UTC 时间,RFC 3339 格式(毫秒精度,`...Z`)。
fn iso8601_now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_rfc3339_utc(d)
}

/// 由 `duration_since(UNIX_EPOCH)` 计算 RFC 3339 UTC(`YYYY-MM-DDTHH:MM:SS.mmmZ`)。
///
/// N11:原实现 `format!("{:?}", d)` 产出非 RFC3339(`t123s`),回放/审计无法解析。
/// 本 crate 未引入 chrono/humantime,故手写 Howard Hinnant `civil_from_days`
/// 算法(与 `session::rfc3339_now` 同格式同算法),纯整数运算,无 panic。
fn format_rfc3339_utc(d: Duration) -> String {
    let secs = d.as_secs() as i64;
    let millis = d.subsec_millis();
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let hms = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        hms / 3600,
        (hms % 3600) / 60,
        hms % 60,
    )
}

/// 自 1970-01-01 起的天数 → (year, month, day)。`z >= 0` 对当前纪元恒成立。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ── RingRecorder(P6:内存有界 ring;同 RingTraceStore 样式各自实现)────────

/// 默认 ring 容量(与 RFC-0023 §3.5 对齐:2048 条)。
pub const DEFAULT_RING_CAPACITY: usize = 2048;

/// 内存有界录制器:分片按 `call_id` 合并,completion barrier 满足后入 ring,
/// FIFO 淘汰最旧(默认 2048 条),丢弃计数对外可查。**不落盘**。
///
/// 与 [`crate::trace::RingTraceStore`] 同款样式(Mutex + VecDeque +
/// with_capacity + export_jsonl),不共用类型。适用进程内近端调试 / 测试,
/// 无需文件 I/O;落盘用 [`JsonlRecorder`]。
pub struct RingRecorder {
    inner: Mutex<RingInner>,
}

/// pending 上限(独立于 ring cap 的绝对上界,A3):防止未完成分片无界堆积。
/// 取 `cap * 2`(饱和,至少 2),既与 ring 规模联动又保证测试可用小 cap 触发。
fn ring_pending_max(cap: usize) -> usize {
    cap.saturating_mul(2).max(2)
}

struct RingInner {
    cap: usize,
    /// pending 上限(A3):超过即淘汰最旧 pending → 转 incomplete 入 ring。
    pending_max: usize,
    /// pending 插入顺序(淘汰最旧用;finalize/remove 不主动摘除,惰性清理)。
    pending_order: VecDeque<String>,
    /// 未完成分片(barrier 未满足),按 call_id 合并。
    pending: HashMap<String, Recording>,
    /// 已完成录制(ready 后迁入),FIFO ring。
    completed: VecDeque<Recording>,
    /// ring 超容淘汰计数(队列语义:bounded + drop-newest 可查)。
    dropped: u64,
    /// pending 超限淘汰计数(A3,可查)。
    pending_evicted: u64,
    /// 被标记为不一致的 call_id(C4-7)。
    inconsistent: HashSet<String>,
}

impl RingRecorder {
    /// 默认容量(2048 条)。
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        assert!(cap > 0, "RingRecorder capacity must be > 0");
        Self {
            inner: Mutex::new(RingInner {
                cap,
                pending_max: ring_pending_max(cap),
                pending_order: VecDeque::new(),
                pending: HashMap::new(),
                completed: VecDeque::with_capacity(cap),
                dropped: 0,
                pending_evicted: 0,
                inconsistent: HashSet::new(),
            }),
        }
    }

    /// 已完成录制条数。
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().completed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 尚未完成(仍等待分片)的 call 数。
    pub fn pending_count(&self) -> usize {
        self.inner.lock().unwrap().pending.len()
    }

    /// FIFO 淘汰丢弃计数(bounded + drop-newest 对外可查)。
    pub fn dropped_count(&self) -> u64 {
        self.inner.lock().unwrap().dropped
    }

    /// pending 超限淘汰计数(A3,可查)。
    pub fn pending_evicted_count(&self) -> u64 {
        self.inner.lock().unwrap().pending_evicted
    }

    /// 被标记为不一致的 call_id(C4-7,排序以稳定测试)。
    pub fn inconsistent_call_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .inner
            .lock()
            .unwrap()
            .inconsistent
            .iter()
            .cloned()
            .collect();
        v.sort();
        v
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending.clear();
        inner.pending_order.clear();
        inner.completed.clear();
        inner.inconsistent.clear();
        inner.dropped = 0;
        inner.pending_evicted = 0;
    }

    /// 导出全部已完成录制(每行一个 `Recording`)。pending 未完成条目不导出
    /// (但被 A3 淘汰的 pending 会以 incomplete 形式进 ring,可导出)。
    ///
    /// # Errors
    ///
    /// Returns an I/O error (JSON serialization failures included) when
    /// serializing a record or writing a line fails.
    pub fn export_jsonl(&self, w: &mut impl Write) -> std::io::Result<()> {
        let inner = self.inner.lock().unwrap();
        for rec in &inner.completed {
            let line = serde_json::to_string(rec).map_err(std::io::Error::other)?;
            writeln!(w, "{line}")?;
        }
        Ok(())
    }

    /// 全部已完成录制(最旧在前)。Web 控制台列表用(RFC-0029)。
    pub fn completed(&self) -> Vec<Recording> {
        self.inner
            .lock()
            .unwrap()
            .completed
            .iter()
            .cloned()
            .collect()
    }

    /// 按 `call_id` 取一条已完成录制。Web 控制台详情用(RFC-0029)。
    pub fn get(&self, call_id: &str) -> Option<Recording> {
        self.inner
            .lock()
            .unwrap()
            .completed
            .iter()
            .find(|r| r.call_id == call_id)
            .cloned()
    }
}

impl RingInner {
    /// 取或建 pending 条目(有界,A3):新 call_id 触发惰性清理 + 必要时淘汰最旧。
    fn entry_or_init_bounded(&mut self, call_id: &str) -> &mut Recording {
        if !self.pending.contains_key(call_id) {
            self.evict_pending_if_needed();
            self.pending_order.push_back(call_id.to_string());
            self.pending.insert(
                call_id.to_string(),
                Recording::new(
                    call_id,
                    InputRecord {
                        operation: Default::default(),
                        prompt: Vec::new(),
                        options: serde_json::Value::Null,
                    },
                    ProviderRecord::from_model("", ""),
                ),
            );
        }
        self.pending
            .get_mut(call_id)
            .expect("just inserted or present")
    }

    /// 惰性清理已终结的顺序条目,再淘汰最旧 pending 直到低于上限(A3)。
    /// 淘汰的 pending 转 `complete=false` 的 incomplete 记录入 ring(不静默丢)。
    fn evict_pending_if_needed(&mut self) {
        while self
            .pending_order
            .front()
            .is_some_and(|id| !self.pending.contains_key(id))
        {
            self.pending_order.pop_front();
        }
        if self.pending_order.len() > self.pending_max.saturating_mul(2) {
            self.pending_order
                .retain(|id| self.pending.contains_key(id));
            if self.pending_order.capacity() > self.pending_max.saturating_mul(4) {
                self.pending_order
                    .shrink_to(self.pending_max.saturating_mul(2));
            }
        }
        while self.pending.len() >= self.pending_max {
            let Some(old) = pop_next_pending_eviction_id(&self.pending, &mut self.pending_order)
            else {
                break;
            };
            if let Some(mut rec) = self.pending.remove(&old) {
                rec.complete = false;
                if rec.outcome.status == OutcomeStatus::Pending {
                    rec.outcome.status = OutcomeStatus::Incomplete;
                }
                self.pending_evicted += 1;
                self.push(rec);
            }
        }
    }

    /// 合并一个已 ready 的分片(barrier 满足则入 ring)。
    /// A call marked inconsistent is stored with `complete=false`.
    fn finalize(&mut self, call_id: &str) {
        if self.pending.get(call_id).is_some_and(Recording::ready)
            && let Some(mut rec) = self.pending.remove(call_id)
        {
            while self
                .pending_order
                .front()
                .is_some_and(|id| !self.pending.contains_key(id))
            {
                self.pending_order.pop_front();
            }
            if self.pending_order.len() > self.pending_max.saturating_mul(2) {
                self.pending_order
                    .retain(|id| self.pending.contains_key(id));
                if self.pending_order.capacity() > self.pending_max.saturating_mul(4) {
                    self.pending_order
                        .shrink_to(self.pending_max.saturating_mul(2));
                }
            }
            if !rec.exchanges.is_empty() || rec.transport_closed {
                rec.complete = !self.inconsistent.contains(call_id);
            }
            self.push(rec);
        }
    }

    /// FIFO ring 追加;超容淘汰最旧并计数。
    fn push(&mut self, rec: Recording) {
        if self.completed.len() >= self.cap {
            if let Some(evicted) = self.completed.pop_front()
                && !self.pending.contains_key(&evicted.call_id)
                && !self.completed.iter().any(|r| r.call_id == evicted.call_id)
            {
                self.inconsistent.remove(&evicted.call_id);
                if self.inconsistent.capacity() > self.cap.saturating_mul(4)
                    && self.inconsistent.len() <= self.cap
                {
                    self.inconsistent.shrink_to(self.cap.saturating_mul(2));
                }
            }
            self.dropped += 1;
        }
        self.completed.push_back(rec);
    }

    fn mark_inconsistent(&mut self, call_id: &str) {
        self.inconsistent.insert(call_id.to_string());
    }
}

impl Default for RingRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder for RingRecorder {
    fn record_decision_input(
        &self,
        call_id: &str,
        options: &crate::decide::DecideOptions,
        provider: &str,
        model_id: &str,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let rec = inner.entry_or_init_bounded(call_id);
        rec.input = InputRecord::from_decision_options(options);
        if rec.provider.provider.is_empty() {
            rec.provider = ProviderRecord::from_model(provider, model_id);
        }
    }
    fn record_input(&self, call_id: &str, options: &CallOptions, provider: &str, model_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        // C4-6 + A3:有界建条目;Input 仅在 provider 仍为空占位时填最小 provider,
        // 避免乱序(Provider 先到)覆盖完整快照。
        let rec = inner.entry_or_init_bounded(call_id);
        rec.input = InputRecord::from_call_options(options);
        if rec.provider.provider.is_empty() {
            rec.provider = ProviderRecord::from_model(provider, model_id);
        }
    }

    /// RFC-0024 会话归组写入 pending 条目(与 JsonlRecorder 同语义)。
    /// 乱序到达安全:session/step 独立于 input/provider 字段,直接覆盖。
    fn record_session(&self, call_id: &str, session_id: &str, step: u32) {
        let mut inner = self.inner.lock().unwrap();
        let rec = inner.entry_or_init_bounded(call_id);
        rec.session_id = Some(session_id.to_string());
        rec.step = Some(step);
    }

    fn record_provider(&self, call_id: &str, snapshot: &ProviderRecord) {
        let mut inner = self.inner.lock().unwrap();
        // C4-6:entry_or_init_bounded 兜底建条目,保证乱序 Provider 快照不丢。
        inner.entry_or_init_bounded(call_id).provider = snapshot.clone();
    }

    fn record_exchange(&self, call_id: &str, exchange: &HttpExchange) {
        let mut inner = self.inner.lock().unwrap();
        // C4-7:同 attempt 重复 → 合并并标记 inconsistent。
        let rec = inner.entry_or_init_bounded(call_id);
        if insert_exchange(rec, exchange.clone()) {
            inner.mark_inconsistent(call_id);
        }
        inner.finalize(call_id);
    }

    fn record_exchange_update(
        &self,
        call_id: &str,
        attempt: u32,
        exchange_index: u32,
        response: &ResponseRecord,
        error: Option<String>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        // C4-7:要求恰好一个匹配;0 或 >1 → 标记 inconsistent,不静默 patch 第一条。
        let rec = inner.entry_or_init_bounded(call_id);
        if !matches!(
            apply_exchange_update(rec, attempt, exchange_index, response.clone(), error),
            UpdateMatch::Patched
        ) {
            inner.mark_inconsistent(call_id);
        }
        inner.finalize(call_id);
    }

    fn record_outcome(&self, call_id: &str, outcome: &OutcomeRecord) {
        let mut inner = self.inner.lock().unwrap();
        inner.entry_or_init_bounded(call_id).outcome = outcome.redacted();
        inner.finalize(call_id);
    }

    fn record_transport_closed(&self, call_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        // 同 JSONL writer:已收进 completed 的 call 不再建空占位(#460)。
        if let Some(rec) = inner.pending.get_mut(call_id) {
            rec.transport_closed = true;
            inner.finalize(call_id);
        }
    }

    /// 内存模式:把 barrier 已满足的 pending 全部收进 completed(对应
    /// JsonlRecorder 的 write_ready_all),无落盘等待。
    fn flush(&self) {
        let mut inner = self.inner.lock().unwrap();
        let ids: Vec<String> = inner
            .pending
            .iter()
            .filter(|(_, r)| r.ready())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(mut rec) = inner.pending.remove(&id) {
                rec.complete = !inner.inconsistent.contains(&id);
                inner.push(rec);
            }
        }
    }

    /// 内存录制无 I/O,flush 不会失败:委托 [`flush`](Self::flush) 后返回 `Ok`。
    fn try_flush(&self) -> Result<(), RecordingError> {
        RingRecorder::flush(self);
        Ok(())
    }
}

// ── 流式 outcome 观测(B4:流结束时终结,含 drop/EOF 兜底)────────────────

/// 流式观测包装器:终结时记录 `OutcomeRecord`。
///
/// 终结语义:
/// - `StreamPart::Finish` → `Success`(finish_reason/usage 写入)
/// - `StreamPart::Error` → `Error`
/// - 流 item `Err` → `Error`
/// - EOF 前未见 Finish → `Incomplete`
/// - 消费方提前 drop(未终结)→ `Cancelled`
///
/// 只做观测,不改流内容。
pub struct RecordingOutcomeStream<S> {
    inner: S,
    recorder: Option<Arc<dyn Recorder>>,
    call_id: String,
    /// 已记录终结。
    recorded: bool,
    /// Provider error 事件先到时挂起的 outcome:尾随的 Finish 仍携带 usage
    /// (计费证据),在终结时合并写入,而不是在 error 事件处立即定稿丢掉它。
    pending: Option<OutcomeRecord>,
}

impl<S> RecordingOutcomeStream<S> {
    /// 用层 A 入口取的 recorder 快照绑定流(全局替换不影响本次调用)。
    pub fn new(inner: S, recorder: Option<Arc<dyn Recorder>>, call_id: impl Into<String>) -> Self {
        Self {
            inner,
            recorder,
            call_id: call_id.into(),
            recorded: false,
            pending: None,
        }
    }

    /// 写出挂起的 provider error outcome(若有);首个错误定性不变。
    fn flush_pending(&mut self) -> bool {
        if let Some(pending) = self.pending.take() {
            self.record(&pending);
            true
        } else {
            false
        }
    }

    fn record(&mut self, outcome: &OutcomeRecord) {
        if !self.recorded {
            self.recorded = true;
            if let Some(rec) = &self.recorder {
                rec.record_outcome(&self.call_id, outcome);
                // P1: 流终结即传输层封闭(barrier 前提;P2 改由层 B 发)。
                rec.record_transport_closed(&self.call_id);
            }
        }
    }
}

enum StreamOutcome<'a> {
    Finish(
        aimux_provider::types::FinishReasonUnified,
        crate::generate_text::LanguageModelUsage,
    ),
    Error(&'a aimux_provider::AiMuxError),
    Other,
}

trait RecordingStreamPart {
    fn recording_outcome(&self) -> StreamOutcome<'_>;
}

impl<C, A, R> RecordingStreamPart for aimux_provider::stream_part::StreamPart<C, A, R> {
    fn recording_outcome(&self) -> StreamOutcome<'_> {
        match self {
            Self::Finish {
                finish_reason,
                usage,
                ..
            } => StreamOutcome::Finish(
                finish_reason.unified,
                crate::generate_text::as_language_model_usage(usage),
            ),
            Self::Error { error } => StreamOutcome::Error(error),
            _ => StreamOutcome::Other,
        }
    }
}

impl RecordingStreamPart for crate::generate_text::TextStreamPart {
    fn recording_outcome(&self) -> StreamOutcome<'_> {
        match self {
            Self::Finish {
                finish_reason,
                total_usage,
                ..
            } => StreamOutcome::Finish(*finish_reason, total_usage.clone()),
            Self::Error { error } => StreamOutcome::Error(error),
            _ => StreamOutcome::Other,
        }
    }
}

impl<S, P> futures::Stream for RecordingOutcomeStream<S>
where
    S: futures::Stream<Item = Result<P, aimux_provider::AiMuxError>> + Unpin,
    P: RecordingStreamPart,
{
    type Item = Result<P, aimux_provider::AiMuxError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        let inner = std::pin::Pin::new(&mut this.inner);
        match inner.poll_next(cx) {
            std::task::Poll::Ready(Some(Ok(part))) => {
                match part.recording_outcome() {
                    StreamOutcome::Finish(finish_reason, usage) => {
                        let this = self.as_mut().get_mut();
                        if let Some(mut pending) = this.pending.take() {
                            // Provider error 已定性;尾随 Finish 补上 usage。
                            pending.usage = serde_json::to_value(&usage).ok();
                            this.record(&pending);
                        } else {
                            this.record(&OutcomeRecord::success(finish_reason, &usage));
                        }
                    }
                    StreamOutcome::Error(error) => {
                        let this = self.as_mut().get_mut();
                        if !this.recorded && this.pending.is_none() {
                            this.pending = Some(OutcomeRecord {
                                status: OutcomeStatus::Error,
                                finish_reason: None,
                                error: Some(error.to_string()),
                                error_value: serde_json::to_value(error).ok(),
                                decision_result: None,
                                usage: None,
                            });
                        }
                    }
                    _ => {}
                }
                std::task::Poll::Ready(Some(Ok(part)))
            }
            std::task::Poll::Ready(Some(Err(e))) => {
                if e.is_recoverable_stream_error() {
                    if !this.recorded && this.pending.is_none() {
                        this.pending = Some(OutcomeRecord {
                            status: OutcomeStatus::Error,
                            finish_reason: None,
                            error: Some(e.to_string()),
                            error_value: serde_json::to_value(&e).ok(),
                            decision_result: None,
                            usage: None,
                        });
                    }
                    return std::task::Poll::Ready(Some(Err(e)));
                }
                // 挂起的 provider error 先定性(首个错误胜出,与旧行为一致)。
                if !this.flush_pending() {
                    let outcome = OutcomeRecord {
                        status: OutcomeStatus::Error,
                        finish_reason: None,
                        error: Some(e.to_string()),
                        error_value: serde_json::to_value(&e).ok(),
                        decision_result: None,
                        usage: None,
                    };
                    this.record(&outcome);
                }
                std::task::Poll::Ready(Some(Err(e)))
            }
            std::task::Poll::Ready(None) => {
                if !this.flush_pending() {
                    let outcome = OutcomeRecord {
                        status: OutcomeStatus::Incomplete,
                        finish_reason: None,
                        error: None,
                        error_value: None,
                        decision_result: None,
                        usage: None,
                    };
                    this.record(&outcome);
                }
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<S> Drop for RecordingOutcomeStream<S> {
    fn drop(&mut self) {
        if !self.recorded && !self.flush_pending() {
            let outcome = OutcomeRecord {
                status: OutcomeStatus::Cancelled,
                finish_reason: None,
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            };
            self.record(&outcome);
        }
    }
}

// ── 测试 ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::GenerateTextOptions;

    struct CaptureRecorder(std::sync::Mutex<Vec<OutcomeRecord>>);

    impl Recorder for CaptureRecorder {
        fn record_input(&self, _: &str, _: &CallOptions, _: &str, _: &str) {}
        fn record_provider(&self, _: &str, _: &ProviderRecord) {}
        fn record_exchange(&self, _: &str, _: &HttpExchange) {}
        fn record_exchange_update(
            &self,
            _: &str,
            _: u32,
            _: u32,
            _: &ResponseRecord,
            _: Option<String>,
        ) {
        }
        fn record_outcome(&self, _: &str, outcome: &OutcomeRecord) {
            self.0.lock().unwrap().push(outcome.clone());
        }
        fn flush(&self) {}
    }

    type PartResult = Result<aimux_provider::stream_part::StreamPart, aimux_provider::AiMuxError>;
    type CapturedStream = RecordingOutcomeStream<
        futures::stream::Chain<
            futures::stream::Iter<std::vec::IntoIter<PartResult>>,
            futures::stream::Pending<PartResult>,
        >,
    >;

    fn capture_stream(parts: Vec<PartResult>, recorder: &Arc<CaptureRecorder>) -> CapturedStream {
        use futures::StreamExt as _;
        let dyn_recorder: Arc<dyn Recorder> = recorder.clone();
        RecordingOutcomeStream::new(
            futures::stream::iter(parts).chain(futures::stream::pending()),
            Some(dyn_recorder),
            "call-1",
        )
    }

    fn provider_error_part()
    -> Result<aimux_provider::stream_part::StreamPart, aimux_provider::AiMuxError> {
        Ok(aimux_provider::stream_part::StreamPart::Error {
            error: aimux_provider::AiMuxError::other("provider error"),
        })
    }

    #[tokio::test]
    async fn a_recording_context_is_current_only_inside_its_scope_and_stream() {
        use futures::StreamExt as _;

        let recorder: Arc<dyn Recorder> =
            Arc::new(CaptureRecorder(std::sync::Mutex::new(Vec::new())));
        let context = RecordingContext::new("call-1", recorder);
        let call_id = || RecordingContext::current().map(|context| context.call_id);
        assert_eq!(call_id(), None);

        let (inside, hidden) = RecordingContext::scope(Some(context.clone()), async {
            let hidden = RecordingContext::scope(None, async { call_id() }).await;
            (call_id(), hidden)
        })
        .await;
        assert_eq!(inside.as_deref(), Some("call-1"));
        assert_eq!(hidden, None);

        let child = context.child("router[0]:p/m");
        let seen: Vec<_> = RecordingContext::scope_stream(
            Some(child),
            futures::stream::iter(0..2)
                .map(|_| RecordingContext::current().and_then(|context| context.step())),
        )
        .collect()
        .await;
        assert_eq!(seen, vec![Some("router[0]:p/m".to_owned()); 2]);
        assert_eq!(call_id(), None);
    }

    #[tokio::test]
    async fn provider_error_outcome_keeps_usage_from_trailing_finish() {
        use futures::StreamExt as _;

        let recorder = Arc::new(CaptureRecorder(std::sync::Mutex::new(Vec::new())));
        let finish = Ok(aimux_provider::stream_part::StreamPart::Finish {
            finish_reason: aimux_provider::types::FinishReason {
                unified: aimux_provider::types::FinishReasonUnified::Error,
                raw: None,
            },
            usage: aimux_provider::types::Usage::default(),
            provider_metadata: None,
        });
        let mut stream = capture_stream(vec![provider_error_part(), finish], &recorder);
        let _ = stream.next().await;
        let _ = stream.next().await;
        drop(stream);

        let outcomes = recorder.0.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, OutcomeStatus::Error);
        assert_eq!(outcomes[0].error.as_deref(), Some("provider error"));
        assert!(outcomes[0].usage.is_some(), "trailing Finish usage kept");
    }

    #[tokio::test]
    async fn provider_error_outcome_is_flushed_when_the_stream_is_dropped_early() {
        use futures::StreamExt as _;

        let recorder = Arc::new(CaptureRecorder(std::sync::Mutex::new(Vec::new())));
        let mut stream = capture_stream(vec![provider_error_part()], &recorder);
        let _ = stream.next().await;
        drop(stream);

        let outcomes = recorder.0.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, OutcomeStatus::Error);
        assert_eq!(outcomes[0].error.as_deref(), Some("provider error"));
    }

    #[tokio::test]
    async fn recoverable_frame_error_waits_for_the_trailing_finish() {
        use futures::StreamExt as _;

        let recorder = Arc::new(CaptureRecorder(std::sync::Mutex::new(Vec::new())));
        let finish = Ok(aimux_provider::stream_part::StreamPart::Finish {
            finish_reason: aimux_provider::types::FinishReason {
                unified: aimux_provider::types::FinishReasonUnified::Stop,
                raw: Some("stop".into()),
            },
            usage: aimux_provider::types::Usage::default(),
            provider_metadata: None,
        });
        let mut stream = capture_stream(
            vec![
                Err(aimux_provider::AiMuxError::json_parse("bad frame")),
                finish,
            ],
            &recorder,
        );

        assert!(matches!(
            stream.next().await,
            Some(Err(aimux_provider::AiMuxError::JsonParse { .. }))
        ));
        assert!(recorder.0.lock().unwrap().is_empty());
        assert!(matches!(
            stream.next().await,
            Some(Ok(aimux_provider::stream_part::StreamPart::Finish { .. }))
        ));

        let outcomes = recorder.0.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, OutcomeStatus::Error);
        assert!(outcomes[0].usage.is_some());
    }

    fn sample_options() -> CallOptions {
        GenerateTextOptions {
            temperature: Some(0.7),
            ..Default::default()
        }
        .into_call_options(
            crate::prompt::convert_to_language_model_prompt(
                &[crate::message::ModelMessage::user("ping")],
                None,
                None,
            )
            .unwrap(),
        )
    }

    #[test]
    fn gate_is_off_by_default() {
        assert!(recorder().is_none());
    }

    #[test]
    fn call_id_is_unique() {
        let a = new_call_id();
        let b = new_call_id();
        assert_ne!(a, b);
        assert!(a.starts_with("call-"));
    }

    #[test]
    fn input_record_serializes_options_without_internal_fields() {
        let mut opts = sample_options();
        opts.abort_signal = Some(aimux_provider::AbortSignal::new());
        let rec = InputRecord::from_call_options(&opts);
        let v = &rec.options;
        assert!(v.get("callId").is_none());
        assert!(v.get("abortSignal").is_none());
    }

    #[test]
    fn sensitive_key_matching_is_separator_and_case_insensitive() {
        for key in [
            "token",
            "access_token",
            "accessToken",
            "access-token",
            "x-access-token",
            "refreshToken",
            "id_token",
            "x-amz-security-token",
            "Authorization",
            "x-api-key",
            "apiKey",
            "X-Prodia-Key",
            "Ocp-Apim-Subscription-Key",
            "ocp_apim_subscription_key",
            // #459: configured gateway credential headers.
            "x-portkey-virtual-key",
            "helicone-auth",
            "x-api-secret",
        ] {
            assert!(is_sensitive_key(key), "{key} must be redacted");
        }
        // Usage counters carry no credentials and must stay loggable.
        for key in ["maxTokens", "inputTokens", "outputTokens", "model"] {
            assert!(!is_sensitive_key(key), "{key} must stay visible");
        }
    }

    #[test]
    fn redact_json_hides_sensitive_values_everywhere() {
        let v = serde_json::json!({
            "headers": {
                "Authorization": "Bearer sk-abc",
                "X-Request-Id": "ok",
                "x-goog-api-key": "gkey",
                "x-amz-security-token": "sts-tok"
            },
            "providerOptions": {
                "headers": { "Cookie": "s=1" },
                "openai": {
                    "api_key": "sk-secret",
                    "token": "bearer-secret",
                    "access_token": "oauth-secret"
                }
            },
            // 用量字段名含 "token" 子串,但非凭据——contains("token") 曾误伤。
            "usage": {
                "maxOutputTokens": 4096,
                "inputTokens": 10,
                "outputTokens": 20
            },
            "temperature": 0.5,
        });
        let r = redact_json(v);
        assert_eq!(r["headers"]["Authorization"], "[REDACTED]");
        assert_eq!(r["headers"]["x-goog-api-key"], "[REDACTED]");
        assert_eq!(r["headers"]["x-amz-security-token"], "[REDACTED]");
        assert_eq!(r["headers"]["X-Request-Id"], "ok");
        assert_eq!(r["providerOptions"]["headers"]["Cookie"], "[REDACTED]");
        assert_eq!(r["providerOptions"]["openai"]["api_key"], "[REDACTED]");
        assert_eq!(r["providerOptions"]["openai"]["token"], "[REDACTED]");
        assert_eq!(r["providerOptions"]["openai"]["access_token"], "[REDACTED]");
        // 含 "token" 子串的用量字段不再被误脱敏(回归 contains("token"))。
        assert_eq!(r["usage"]["maxOutputTokens"], 4096);
        assert_eq!(r["usage"]["inputTokens"], 10);
        assert_eq!(r["usage"]["outputTokens"], 20);
        assert_eq!(r["temperature"], 0.5);
    }

    #[test]
    fn recording_round_trips() {
        let rec = Recording::new(
            "call-1",
            InputRecord::from_call_options(&sample_options()),
            ProviderRecord::from_model("openai", "gpt-4o"),
        );
        let json = serde_json::to_string(&rec).unwrap();
        let back: Recording = serde_json::from_str(&json).unwrap();
        assert_eq!(back.call_id, "call-1");
        assert_eq!(back.schema, RECORDING_SCHEMA);
        assert_eq!(back.provider.provider, "openai");
    }

    #[test]
    fn recording_operation_round_trips_kebab_case() {
        for (operation, wire) in [
            (RecordingOperation::LanguageModel, "language-model"),
            (RecordingOperation::Decision, "decision"),
        ] {
            let value = serde_json::to_value(operation).unwrap();
            assert_eq!(value, serde_json::json!(wire));
            assert_eq!(
                serde_json::from_value::<RecordingOperation>(value).unwrap(),
                operation
            );
        }

        let input = InputRecord::from_call_options(&sample_options());
        let value = serde_json::to_value(input).unwrap();
        assert!(value.get("operation").is_none());
    }

    /// Recordings are written as schema 2, as master writes them. Schemas 1
    /// and 2 (what released versions write) are read; any other schema,
    /// including the never-released 3, is refused with a clear error.
    #[test]
    fn schema_two_is_written_and_released_schemas_are_read() {
        let rec = Recording::new(
            "call-1",
            InputRecord::from_call_options(&sample_options()),
            ProviderRecord::from_model("openai.chat", "gpt-4o"),
        );
        let json = serde_json::to_value(&rec).unwrap();
        assert_eq!(json["schema"], 2);
        for schema in [1, 2] {
            let mut value = json.clone();
            value["schema"] = schema.into();
            let back: Recording = serde_json::from_value(value).unwrap();
            assert_eq!(back.schema, schema);
        }
        for schema in [0, 3, 4] {
            let mut value = json.clone();
            value["schema"] = schema.into();
            let err = serde_json::from_value::<Recording>(value)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(&format!("unsupported recording schema {schema}")),
                "{err}"
            );
        }
    }

    /// Fields only this version writes are optional when reading, fields
    /// only master writes are ignored, master's snake_case envelope keys are
    /// read (this version writes them camelCase), and a prompt this version
    /// cannot read loads as empty with the reason kept for replay.
    #[test]
    fn a_master_shaped_record_loads() {
        let system = serde_json::json!([{
            "role": "system",
            "content": [{"type": "text", "text": "Be brief."}],
            "provider_options": null
        }]);
        let line = serde_json::json!({
            "schema": 2,
            "call_id": "c",
            "recorded_at": "2026-10-13T00:00:00.000Z",
            "input": {"prompt": system, "options": {"prompt": system}},
            "provider": {
                "provider": "openai",
                "model_id": "gpt-4o",
                "base_url": "https://api.openai.com/v1",
                "profile": null,
                "provider_options": null
            },
            "exchanges": [{
                "attempt": 1,
                "exchange_index": 1,
                "request": {"method": "POST", "url": "https://api.openai.com/v1/chat/completions", "headers": []},
                "response": {"status": 200, "headers": [], "stream_chunks": 3, "ttfb_ms": 5},
                "timing": {"latency_ms": 9, "ttfb_ms": 5}
            }],
            "outcome": {
                "status": "success",
                "finish_reason": "stop",
                "error": null,
                "error_value": {"kind": "x"},
                "decision_result": {"answers": {}},
                "usage": null
            },
            "transport_closed": true,
            "session_id": "s"
        });
        let rec: Recording = serde_json::from_value(line).unwrap();
        assert_eq!(rec.call_id, "c");
        assert_eq!(rec.recorded_at, "2026-10-13T00:00:00.000Z");
        assert_eq!(rec.provider.provider_id, "");
        assert_eq!(rec.provider.model_id, "gpt-4o");
        assert!(rec.provider.registry_id().is_err());
        assert!(rec.input.prompt.is_empty());
        assert!(rec.input.unreadable_prompt().is_some());
        assert!(!rec.complete);
        assert!(rec.transport_closed);
        assert_eq!(rec.session_id.as_deref(), Some("s"));
        let exchange = &rec.exchanges[0];
        assert_eq!(exchange.exchange_index, 1);
        let response = exchange.response.as_ref().unwrap();
        assert_eq!(
            (response.stream_chunks, response.ttfb_ms),
            (Some(3), Some(5))
        );
        assert_eq!(
            (exchange.timing.latency_ms, exchange.timing.ttfb_ms),
            (9, Some(5))
        );
        assert_eq!(rec.outcome.finish_reason.as_deref(), Some("stop"));
        assert!(rec.outcome.error_value.is_some() && rec.outcome.decision_result.is_some());

        // Written back with this version's camelCase keys, still schema 2.
        let written = serde_json::to_value(&rec).unwrap();
        assert_eq!(written["schema"], 2);
        assert_eq!(written["callId"], "c");
        assert_eq!(written["provider"]["modelId"], "gpt-4o");
        assert_eq!(written["exchanges"][0]["timing"]["latencyMs"], 9);
        assert_eq!(written["outcome"]["finishReason"], "stop");
        assert!(written.get("call_id").is_none());
    }

    #[test]
    fn jsonl_flush_writes_complete_line_blocking() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        rec.record_input("call-flush-1", &sample_options(), "openai", "gpt-4o");
        rec.record_outcome(
            "call-flush-1",
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: Some("stop".into()),
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        // 层 B 缺失的 P1 语义:收尾声明传输封闭,barrier 才满足。
        rec.record_transport_closed("call-flush-1");
        // flush 阻塞直到落盘:无需轮询。
        rec.flush();
        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.call_id, "call-flush-1");
        assert_eq!(parsed.outcome.status, OutcomeStatus::Success);
        assert!(parsed.exchanges.is_empty()); // 无 exchange 也算 ready(非流式仅层 A)

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── #110:barrier input 条件 + writer I/O 错误可见 ──────────────────────

    #[test]
    fn barrier_requires_input_record() {
        // 事件先于 Input 到达(或 Input 被 drop-newest 丢弃)的占位条目:
        // 即便 outcome + transport_closed 都到齐,也不得定稿。
        let mut rec = Recording::new(
            "call-x",
            InputRecord {
                operation: Default::default(),
                prompt: Vec::new(),
                options: serde_json::Value::Null,
            },
            ProviderRecord::from_model("openai", "gpt-4o"),
        );
        rec.transport_closed = true;
        rec.outcome = OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            error: None,
            error_value: None,
            decision_result: None,
            usage: None,
        };
        assert!(!rec.ready(), "empty-prompt placeholder must not finalize");
        rec.input = InputRecord::from_call_options(&sample_options());
        assert!(rec.ready(), "real input satisfies the barrier");
    }

    #[test]
    fn missing_input_writes_incomplete_on_shutdown() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-noinput-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        // 只来 outcome + transport_closed,Input 事件丢失(模拟 drop-newest)。
        rec.record_outcome(
            "call-noinput",
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: Some("stop".into()),
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        rec.record_transport_closed("call-noinput");
        rec.flush();
        // flush 不应定稿(barrier 缺 input);shutdown 兜底写出 incomplete。
        drop(rec);
        let content = std::fs::read_to_string(dir.join("recordings.jsonl")).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert!(
            !parsed.complete,
            "must not be marked complete without input"
        );
        assert!(parsed.input.prompt.is_empty());
        assert_eq!(parsed.outcome.status, OutcomeStatus::Success);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #460: the HTTP layer closes the transport again after
    /// `RecordingOutcomeStream` has finalized the call; that must not write a
    /// second, empty line.
    #[test]
    fn a_second_transport_close_writes_no_extra_line() {
        let dir =
            std::env::temp_dir().join(format!("aimux-rec-second-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        rec.record_input("call-twice", &sample_options(), "openai", "gpt-4o");
        rec.record_outcome("call-twice", &success_outcome());
        rec.record_transport_closed("call-twice");
        rec.record_transport_closed("call-twice");
        drop(rec);
        let content = std::fs::read_to_string(dir.join("recordings.jsonl")).unwrap();
        assert_eq!(content.lines().count(), 1, "{content}");

        let ring = RingRecorder::new();
        ring.record_input("call-twice", &sample_options(), "openai", "gpt-4o");
        ring.record_outcome("call-twice", &success_outcome());
        ring.record_transport_closed("call-twice");
        ring.record_transport_closed("call-twice");
        assert_eq!(ring.pending_count(), 0);
        assert_eq!(ring.completed().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #465: two recorders on one directory write records larger than the
    /// `BufWriter` capacity; no line may be split by the other's writes.
    #[test]
    fn overlapping_recorders_never_interleave_large_records() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-overlap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let recorders: Vec<_> = (0..2)
            .map(|_| JsonlRecorder::try_new(&dir).unwrap())
            .collect();
        let options = CallOptions::new(
            crate::prompt::convert_to_language_model_prompt(
                &[crate::message::ModelMessage::user("x".repeat(16_384))],
                None,
                None,
            )
            .unwrap(),
        );
        for index in 0..128 {
            for (writer, recorder) in recorders.iter().enumerate() {
                let id = format!("writer-{writer}-{index}");
                recorder.record_input(&id, &options, "openai", "test-model");
                recorder.record_outcome(&id, &success_outcome());
                recorder.record_transport_closed(&id);
            }
        }
        for recorder in &recorders {
            recorder.try_flush().unwrap();
        }
        drop(recorders);
        let content = std::fs::read_to_string(dir.join("recordings.jsonl")).unwrap();
        assert_eq!(content.lines().count(), 256);
        for line in content.lines() {
            serde_json::from_str::<Recording>(line).unwrap();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 恒定失败的 sink:模拟磁盘满(ENOSPC)等 writer I/O 错误。
    struct FailingWriter;

    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("simulated disk full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("simulated disk full"))
        }
    }

    #[test]
    fn try_flush_reports_writer_io_error() {
        let (tx, rx) = sync_channel(16);
        let write_error = Arc::new(Mutex::new(None));
        let handle = {
            let w_err = write_error.clone();
            std::thread::spawn(move || writer_loop(rx, FailingWriter, damaged_calls(), w_err))
        };

        tx.send(RecordEvent::Input {
            call_id: "c1".into(),
            input: InputRecord::from_call_options(&sample_options()),
            provider: ProviderRecord::from_model("openai", "gpt-4o"),
        })
        .unwrap();
        tx.send(RecordEvent::TransportClosed {
            call_id: "c1".into(),
        })
        .unwrap();
        tx.send(RecordEvent::Outcome {
            call_id: "c1".into(),
            outcome: OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: Some("stop".into()),
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        })
        .unwrap();

        let (ack_tx, ack_rx) = sync_channel(0);
        tx.send(RecordEvent::Flush { ack: ack_tx }).unwrap();
        let status = ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("flush ack within timeout");
        assert!(
            matches!(&status, Err(RecordingError::Write(m)) if m.contains("disk full")),
            "expected Err(Write) carrying the io error, got {status:?}"
        );

        drop(tx);
        handle.join().unwrap();
        // 粘性:错误状态在 writer 侧保留,后续 flush 继续报错。
        assert!(write_error.lock().unwrap().is_some());
    }

    // ── RFC-0024 P3: session 归组信息进 Recording ─────────────────────────

    #[test]
    fn record_session_writes_session_fields_to_jsonl() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-sess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        rec.record_input("call-sess-1", &sample_options(), "openai", "gpt-4o");
        // session 事件可在 Input 之后到达(writer 按 call_id 合并)。
        rec.record_session("call-sess-1", "sess-abc", 3);
        rec.record_outcome(
            "call-sess-1",
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: Some("stop".into()),
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        rec.record_transport_closed("call-sess-1");
        rec.flush();

        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.session_id.as_deref(), Some("sess-abc"));
        assert_eq!(parsed.step, Some(3));
        // 序列化时 null 省略:只有归组的调用才带这两个字段。
        assert!(content.contains("\"sessionId\":\"sess-abc\""));
        assert!(content.contains("\"step\":3"));
    }

    #[test]
    fn ungrouped_recording_omits_session_fields_and_old_jsonl_parses() {
        // 未归组:session 字段为 None 且序列化时省略(skip_serializing_if)。
        let rec = Recording::new(
            "call-1",
            InputRecord::from_call_options(&sample_options()),
            ProviderRecord::from_model("openai", "gpt-4o"),
        );
        let json = serde_json::to_string(&rec).unwrap();
        assert!(!json.contains("sessionId"), "ungrouped must omit: {json}");
        assert!(!json.contains("\"step\""), "ungrouped must omit: {json}");

        // 旧 jsonl(无 session 字段)仍能反序列化(serde default)。
        let old_json = serde_json::to_string(&{
            let mut r = serde_json::to_value(&rec).unwrap();
            r.as_object_mut()
                .unwrap()
                .insert("transportClosed".into(), serde_json::json!(true));
            r
        })
        .unwrap();
        let back: Recording = serde_json::from_str(&old_json).unwrap();
        assert_eq!(back.session_id, None);
        assert_eq!(back.step, None);
    }

    #[test]
    fn exchange_update_is_attached_to_correct_attempt() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        rec.record_input("call-x2", &sample_options(), "openai", "gpt-4o");
        // attempt 0 骨架 + attempt 1 补全。
        rec.record_exchange(
            "call-x2",
            &HttpExchange {
                step: None,
                attempt: 0,
                exchange_index: 0,
                request: HttpRecord {
                    method: "post".into(),
                    url: "u".into(),
                    headers: vec![("authorization".into(), "[REDACTED]".into())],
                    body: Some("{}".into()),
                },
                response: None,
                timing: TimingRecord {
                    latency_ms: 1,
                    ttfb_ms: None,
                },
                error: None,
                finalized: false,
            },
        );
        rec.record_exchange_update(
            "call-x2",
            0,
            0,
            &ResponseRecord {
                status: 200,
                headers: vec![],
                body: Some("{\"ok\":true}".into()),
                stream_chunks: Some(1),
                ttfb_ms: None,
            },
            None,
        );
        rec.record_outcome(
            "call-x2",
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: None,
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        rec.record_transport_closed("call-x2");
        rec.flush();

        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.exchanges.len(), 1);
        assert_eq!(parsed.exchanges[0].response.as_ref().unwrap().status, 200);
        assert!(parsed.exchanges[0].finalized);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_patches_existing_exchange_not_duplicate() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-errpatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        rec.record_input("call-errp", &sample_options(), "openai", "gpt-4o");
        rec.record_exchange(
            "call-errp",
            &HttpExchange {
                step: None,
                attempt: 3,
                exchange_index: 0,
                request: HttpRecord {
                    method: "post".into(),
                    url: "u".into(),
                    headers: vec![],
                    body: Some("{}".into()),
                },
                response: Some(ResponseRecord {
                    status: 200,
                    headers: vec![],
                    body: None,
                    stream_chunks: None,
                    ttfb_ms: None,
                }),
                timing: TimingRecord {
                    latency_ms: 1,
                    ttfb_ms: None,
                },
                error: None,
                finalized: false,
            },
        );
        // 流中途 error → patch 到同一条(骨架),带 body 补全 + error(S1)。
        rec.record_exchange_update(
            "call-errp",
            3,
            0,
            &ResponseRecord {
                status: 200,
                headers: vec![],
                body: Some(r#"{"partial":true}"#.into()),
                stream_chunks: Some(1),
                ttfb_ms: Some(12),
            },
            Some("mid-stream error".to_string()),
        );
        rec.record_transport_closed("call-errp");
        rec.record_outcome(
            "call-errp",
            &OutcomeRecord {
                status: OutcomeStatus::Error,
                finish_reason: None,
                error: Some("mid-stream".into()),
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        rec.flush();
        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        // 只有 1 条 exchange(骨架 patch,不重复)。
        assert_eq!(
            parsed.exchanges.len(),
            1,
            "error must patch same attempt, not duplicate"
        );
        assert_eq!(parsed.exchanges[0].attempt, 3);
        let ex = &parsed.exchanges[0];
        assert!(ex.finalized);
        assert_eq!(ex.error.as_deref(), Some("mid-stream error"));
        // body 补全 + ttfb 保留。
        assert!(
            ex.response
                .as_ref()
                .unwrap()
                .body
                .as_deref()
                .unwrap()
                .contains("partial")
        );
        assert_eq!(ex.response.as_ref().unwrap().ttfb_ms, Some(12));
        // error 已 patch 进骨架 + finalized + closed → wire 完整 → complete。
        assert!(parsed.complete, "finalized exchange + closed -> complete");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn barrier_waits_for_transport_closed_and_marks_complete() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-btc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        rec.record_input("call-btc-1", &sample_options(), "openai", "gpt-4o");
        rec.record_outcome(
            "call-btc-1",
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: None,
                error: None,
                error_value: None,
                decision_result: None,
                usage: None,
            },
        );
        // outcome 已到但未封闭:flush 不应写出(无写行,文件为空)。
        rec.flush();
        let content = std::fs::read_to_string(rec.path()).unwrap();
        assert!(
            content.trim().is_empty(),
            "must not write before transport closed"
        );

        // 封闭后写出,且 complete=true。
        rec.record_transport_closed("call-btc-1");
        rec.flush();
        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.call_id, "call-btc-1");
        assert!(
            parsed.complete,
            "fully-finalized recording must be complete"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incomplete_outcome_flushes_on_shutdown() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-test3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let rec = JsonlRecorder::new(&dir);
            rec.record_input("call-orphan", &sample_options(), "openai", "gpt-4o");
            // 无 outcome:drop 触发断开 + join,writer 兜底写 incomplete(确定性)。
        }
        let content = std::fs::read_to_string(dir.join("recordings.jsonl"))
            .expect("disconnected fallback must write the incomplete line");
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.outcome.status, OutcomeStatus::Incomplete);
        assert!(
            !parsed.complete,
            "fallback line must not be marked complete"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── RingRecorder(P6)───────────────────────────────────────────────────

    fn sample_exchange() -> HttpExchange {
        HttpExchange {
            step: None,
            attempt: 0,
            exchange_index: 0,
            request: HttpRecord {
                method: "post".into(),
                url: "https://api.openai.com/v1/chat/completions".into(),
                headers: vec![],
                body: Some("{}".into()),
            },
            response: Some(ResponseRecord {
                status: 200,
                headers: vec![],
                body: Some("{\"ok\":true}".into()),
                stream_chunks: None,
                ttfb_ms: None,
            }),
            timing: TimingRecord {
                latency_ms: 1,
                ttfb_ms: None,
            },
            error: None,
            finalized: true,
        }
    }

    fn success_outcome() -> OutcomeRecord {
        OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            error: None,
            error_value: None,
            decision_result: None,
            usage: None,
        }
    }

    /// 驱动一条完整调用:input + exchange + outcome + transport_closed。
    fn drive_full_call(rec: &RingRecorder, call_id: &str) {
        rec.record_input(call_id, &sample_options(), "openai", "gpt-4o");
        rec.record_exchange(call_id, &sample_exchange());
        rec.record_outcome(call_id, &success_outcome());
        rec.record_transport_closed(call_id);
    }

    #[test]
    fn ring_merges_shards_and_finalizes_on_barrier() {
        let ring = RingRecorder::new();
        drive_full_call(&ring, "call-a");
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.pending_count(), 0);

        let mut buf = Vec::new();
        ring.export_jsonl(&mut buf).unwrap();
        let parsed: Recording =
            serde_json::from_str(std::str::from_utf8(&buf).unwrap().trim()).unwrap();
        assert_eq!(parsed.call_id, "call-a");
        assert_eq!(parsed.exchanges.len(), 1);
        assert_eq!(parsed.outcome.status, OutcomeStatus::Success);
        assert!(parsed.complete);
    }

    #[test]
    fn ring_records_session_fields_and_get_by_call_id() {
        let ring = RingRecorder::new();
        ring.record_input("call-s", &sample_options(), "openai", "gpt-4o");
        ring.record_session("call-s", "sess-1", 3);
        ring.record_outcome("call-s", &success_outcome());
        ring.record_transport_closed("call-s");
        ring.flush();

        let rec = ring
            .get("call-s")
            .expect("recording retrievable by call_id");
        assert_eq!(rec.session_id.as_deref(), Some("sess-1"));
        assert_eq!(rec.step, Some(3));

        let all = ring.completed();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].call_id, "call-s");
        assert!(ring.get("missing").is_none());
    }

    #[test]
    fn ring_keeps_incomplete_in_pending_until_closed() {
        let ring = RingRecorder::new();
        ring.record_input("call-x", &sample_options(), "openai", "gpt-4o");
        ring.record_outcome("call-x", &success_outcome());
        // outcome 已到但 transport 未封闭:仍 pending,不进 completed。
        ring.flush();
        assert_eq!(ring.len(), 0);
        assert_eq!(ring.pending_count(), 1);

        ring.record_transport_closed("call-x");
        ring.flush();
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.pending_count(), 0);
    }

    #[test]
    fn ring_evicts_oldest_and_counts_drops() {
        let ring = RingRecorder::with_capacity(2);
        drive_full_call(&ring, "call-1");
        drive_full_call(&ring, "call-2");
        drive_full_call(&ring, "call-3");
        assert_eq!(ring.len(), 2, "ring is bounded");
        assert_eq!(ring.dropped_count(), 1, "oldest evicted and counted");

        // 淘汰的是最旧的 call-1。
        let mut buf = Vec::new();
        ring.export_jsonl(&mut buf).unwrap();
        let lines: Vec<&str> = std::str::from_utf8(&buf)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("call-2"));
        assert!(lines[1].contains("call-3"));
    }

    #[test]
    fn ring_flush_finalizes_ready_pending() {
        let ring = RingRecorder::new();
        ring.record_input("call-f", &sample_options(), "openai", "gpt-4o");
        ring.record_outcome("call-f", &success_outcome());
        ring.record_transport_closed("call-f");
        // 不主动 flush 前,exchange 无但 barrier 已满足(无 exchange 也算 ready)——
        // record_outcome/closed 路径已 finalize;此处验证 flush 幂等(不重复入 ring)。
        ring.flush();
        ring.flush();
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn ring_clear_resets_everything() {
        let ring = RingRecorder::with_capacity(2);
        drive_full_call(&ring, "call-1");
        ring.record_input("call-p", &sample_options(), "openai", "gpt-4o"); // pending
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.pending_count(), 1);

        ring.clear();
        assert_eq!(ring.len(), 0);
        assert_eq!(ring.pending_count(), 0);
        assert_eq!(ring.dropped_count(), 0);
    }

    // ── N11:RFC 3339 时间戳 ────────────────────────────────────────────────

    /// `civil_from_days` 的逆运算(独立实现,交叉验证 `format_rfc3339_utc`)。
    fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = (if y >= 0 { y } else { y - 399 }) / 400;
        let yoe = (y - era * 400) as u64;
        let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
        let doy = (153 * mp + 2) / 5 + d as u64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    }

    /// 解析 `format_rfc3339_utc` 产物 → (总秒数, 毫秒)。None = 格式不符。
    fn parse_rfc3339_secs(s: &str) -> Option<(i64, u32)> {
        let b = s.as_bytes();
        if s.len() < 24
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b'T'
            || b[13] != b':'
            || b[16] != b':'
            || b[19] != b'.'
            || !s.ends_with('Z')
        {
            return None;
        }
        let year: i64 = s[0..4].parse().ok()?;
        let month: u32 = s[5..7].parse().ok()?;
        let day: u32 = s[8..10].parse().ok()?;
        let hour: u64 = s[11..13].parse().ok()?;
        let min: u64 = s[14..16].parse().ok()?;
        let sec: u64 = s[17..19].parse().ok()?;
        let millis: u32 = s[20..s.len() - 1].parse().ok()?;
        let total =
            days_from_civil(year, month, day) * 86_400 + (hour * 3600 + min * 60 + sec) as i64;
        Some((total, millis))
    }

    #[test]
    fn format_rfc3339_utc_is_valid_rfc3339() {
        // epoch。
        assert_eq!(
            format_rfc3339_utc(Duration::ZERO),
            "1970-01-01T00:00:00.000Z"
        );
        // 1_700_000_000s(独立 days_from_civil 交叉验证)。
        let d = Duration::from_secs(1_700_000_000);
        let s = format_rfc3339_utc(d);
        assert_eq!(s.len(), 24);
        assert!(s.ends_with('Z'));
        let (secs, millis) = parse_rfc3339_secs(&s).expect("must parse");
        assert_eq!(secs, 1_700_000_000);
        assert_eq!(millis, 0);
        // 毫秒精度保留。
        let (s2, m2) =
            parse_rfc3339_secs(&format_rfc3339_utc(Duration::from_millis(12_345))).unwrap();
        assert_eq!((s2, m2), (12, 345));
        // iso8601_now() 同格式。
        let now = iso8601_now();
        assert!(parse_rfc3339_secs(&now).is_some(), "now not rfc3339: {now}");
    }

    // ── A4:有界 channel + drop-newest 计数 ────────────────────────────────

    #[test]
    fn send_or_drop_counts_overflow() {
        // 容量 1 + 不消费:第 1 条入队,后两条 Full → drop-newest 并计数。
        let (tx, rx) = sync_channel::<RecordEvent>(1);
        let dropped = AtomicU64::new(0);
        let lossy = Mutex::new(HashSet::new());
        let ev = |call_id: &str| RecordEvent::TransportClosed {
            call_id: call_id.into(),
        };
        send_or_drop(&tx, ev("a"), &dropped, &lossy);
        send_or_drop(&tx, ev("b"), &dropped, &lossy);
        send_or_drop(&tx, ev("c"), &dropped, &lossy);
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        // The calls that lost an event are remembered; the queued one is not.
        let mut lossy: Vec<String> = lossy.into_inner().unwrap().into_iter().collect();
        lossy.sort();
        assert_eq!(lossy, ["b", "c"]);
        assert!(rx.try_recv().is_ok()); // 第 1 条仍在
        assert!(rx.try_recv().is_err()); // 无更多
    }

    fn damaged_calls() -> DamagedCalls {
        DamagedCalls {
            inconsistent: Arc::new(Mutex::new(HashSet::new())),
            lossy: Arc::new(Mutex::new(HashSet::new())),
            dropped: Arc::new(AtomicU64::new(0)),
            pending_evicted: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A writer target the test can read back while the writer thread owns it.
    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SharedBuf {
        /// `complete` of each written recording, by call id.
        fn complete_by_call(&self) -> HashMap<String, bool> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .lines()
                .map(|line| {
                    let rec: Recording = serde_json::from_str(line).unwrap();
                    (rec.call_id, rec.complete)
                })
                .collect()
        }
    }

    fn input_event(call_id: &str) -> RecordEvent {
        RecordEvent::Input {
            call_id: call_id.into(),
            input: InputRecord::from_call_options(&sample_options()),
            provider: ProviderRecord::from_model("openai", "gpt-4o"),
        }
    }

    /// The rest of a call after its input: one finished exchange, the
    /// outcome and the transport close. The writer finalizes the call on the
    /// last of them when the input arrived first.
    fn rest_of_call(call_id: &str) -> Vec<RecordEvent> {
        vec![
            RecordEvent::Exchange {
                call_id: call_id.into(),
                exchange: sample_exchange(),
            },
            RecordEvent::Outcome {
                call_id: call_id.into(),
                outcome: success_outcome(),
            },
            RecordEvent::TransportClosed {
                call_id: call_id.into(),
            },
        ]
    }

    /// S2-5 (doc §4.3 completion barrier): a call that lost an event to the
    /// full queue is written with `complete=false`, both when its last event
    /// finalizes it (`try_finalize`) and when a flush writes it
    /// (`write_ready_all`, the input arriving last). An intact call in the
    /// same writer stays `complete=true`.
    #[test]
    fn a_call_that_lost_an_event_is_never_complete() {
        let (tx, rx) = sync_channel::<RecordEvent>(1);
        let damaged = damaged_calls();
        let dropped = AtomicU64::new(0);
        // The queue holds one event and the writer is not running yet, so the
        // session events of "finalized" and "flushed" are dropped.
        tx.send(input_event("finalized")).unwrap();
        for call_id in ["finalized", "flushed"] {
            let session = RecordEvent::Session {
                call_id: call_id.into(),
                session_id: "s".into(),
                step: 0,
            };
            send_or_drop(&tx, session, &dropped, &damaged.lossy);
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 2);

        let out = SharedBuf::default();
        let writer = {
            let out = out.clone();
            let write_error = Arc::new(Mutex::new(None));
            std::thread::spawn(move || writer_loop(rx, out, damaged, write_error))
        };
        for ev in rest_of_call("finalized") {
            tx.send(ev).unwrap();
        }
        tx.send(input_event("intact")).unwrap();
        for ev in rest_of_call("intact") {
            tx.send(ev).unwrap();
        }
        for ev in rest_of_call("flushed") {
            tx.send(ev).unwrap();
        }
        tx.send(input_event("flushed")).unwrap();
        let (ack_tx, ack_rx) = sync_channel(0);
        tx.send(RecordEvent::Flush { ack: ack_tx }).unwrap();
        ack_rx.recv().unwrap().unwrap();

        let complete = out.complete_by_call();
        assert_eq!(complete.get("finalized"), Some(&false), "{complete:?}");
        assert_eq!(complete.get("flushed"), Some(&false), "{complete:?}");
        assert_eq!(complete.get("intact"), Some(&true), "{complete:?}");
        drop(tx);
        writer.join().unwrap();
    }

    /// S2-5: a call marked inconsistent (C4-7: a duplicate attempt, or an
    /// update that matches no exchange) is written with `complete=false` on
    /// both write paths.
    #[test]
    fn an_inconsistent_call_is_never_complete() {
        let (tx, rx) = sync_channel::<RecordEvent>(64);
        let damaged = damaged_calls();
        let out = SharedBuf::default();
        let writer = {
            let out = out.clone();
            let write_error = Arc::new(Mutex::new(None));
            std::thread::spawn(move || writer_loop(rx, out, damaged, write_error))
        };
        let duplicate = |call_id: &str| RecordEvent::Exchange {
            call_id: call_id.into(),
            exchange: sample_exchange(),
        };
        // Finalized by its last event: a duplicate exchange first.
        tx.send(input_event("finalized")).unwrap();
        tx.send(duplicate("finalized")).unwrap();
        for ev in rest_of_call("finalized") {
            tx.send(ev).unwrap();
        }
        // Written by the flush: an update that matches no exchange, input last.
        tx.send(RecordEvent::ExchangeUpdate {
            call_id: "flushed".into(),
            attempt: 7,
            exchange_index: 0,
            response: resp_status(200),
            error: None,
        })
        .unwrap();
        for ev in rest_of_call("flushed") {
            tx.send(ev).unwrap();
        }
        tx.send(input_event("flushed")).unwrap();
        let (ack_tx, ack_rx) = sync_channel(0);
        tx.send(RecordEvent::Flush { ack: ack_tx }).unwrap();
        ack_rx.recv().unwrap().unwrap();

        let complete = out.complete_by_call();
        assert_eq!(complete.get("finalized"), Some(&false), "{complete:?}");
        assert_eq!(complete.get("flushed"), Some(&false), "{complete:?}");
        drop(tx);
        writer.join().unwrap();
    }

    /// S2-5 for the ring: an inconsistent call is stored with
    /// `complete=false` when it finalizes and when a flush collects it.
    #[test]
    fn ring_inconsistent_call_is_never_complete() {
        let ring = RingRecorder::new();
        // Finalized by its last event, after a duplicate exchange.
        ring.record_input("finalized", &sample_options(), "openai", "gpt-4o");
        ring.record_exchange("finalized", &sample_exchange());
        ring.record_exchange("finalized", &sample_exchange());
        ring.record_outcome("finalized", &success_outcome());
        ring.record_transport_closed("finalized");
        // Collected by flush: an update that matches nothing, input last.
        ring.record_exchange_update("flushed", 7, 0, &resp_status(200), None);
        ring.record_outcome("flushed", &success_outcome());
        ring.record_transport_closed("flushed");
        ring.record_input("flushed", &sample_options(), "openai", "gpt-4o");
        ring.flush();
        drive_full_call(&ring, "intact");

        let complete: HashMap<String, bool> = ring
            .completed()
            .into_iter()
            .map(|rec| (rec.call_id, rec.complete))
            .collect();
        assert_eq!(complete.get("finalized"), Some(&false), "{complete:?}");
        assert_eq!(complete.get("flushed"), Some(&false), "{complete:?}");
        assert_eq!(complete.get("intact"), Some(&true), "{complete:?}");
    }

    #[test]
    fn jsonl_dropped_count_starts_zero() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        assert_eq!(rec.dropped_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── A9/N4:try_new / try_flush ──────────────────────────────────────────

    #[test]
    fn jsonl_try_new_fails_on_invalid_dir() {
        let blocker =
            std::env::temp_dir().join(format!("aimux-rec-blocker-{}", std::process::id()));
        let _ = std::fs::remove_file(&blocker);
        std::fs::write(&blocker, b"x").unwrap();
        // blocker 是文件 → create_dir_all(blocker/sub) 失败 → Err(Init)。
        let res = JsonlRecorder::try_new(blocker.join("sub"));
        assert!(
            matches!(res, Err(RecordingError::Init { .. })),
            "expected Init, got {:?}",
            res.as_ref().err()
        );
        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn jsonl_try_flush_ok_and_disabled_err() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-tf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        rec.record_input("c", &sample_options(), "openai", "gpt-4o");
        rec.record_outcome("c", &success_outcome());
        rec.record_transport_closed("c");
        assert!(rec.try_flush().is_ok());
        let content = std::fs::read_to_string(rec.path()).unwrap();
        assert!(content.contains("\"callId\":\"c\""));
        let _ = std::fs::remove_dir_all(&dir);

        // 非法目录 → new 降级(tx=None)→ try_flush 返回 WriterGone。
        let blocker =
            std::env::temp_dir().join(format!("aimux-rec-blocker2-{}", std::process::id()));
        let _ = std::fs::remove_file(&blocker);
        std::fs::write(&blocker, b"x").unwrap();
        let disabled = JsonlRecorder::new(blocker.join("sub"));
        assert!(matches!(
            disabled.try_flush(),
            Err(RecordingError::WriterGone)
        ));
        let _ = std::fs::remove_file(&blocker);
    }

    // ── A3:RingRecorder pending 有界 ───────────────────────────────────────

    #[test]
    fn ring_pending_evicts_oldest_when_bounded() {
        let ring = RingRecorder::with_capacity(2); // pending_max = 4
        for i in 1..=5u32 {
            ring.record_input(&format!("call-{i}"), &sample_options(), "openai", "gpt-4o");
        }
        assert_eq!(ring.pending_count(), 4, "pending bounded to 4");
        assert_eq!(ring.len(), 1, "oldest evicted into ring as incomplete");
        assert_eq!(ring.pending_evicted_count(), 1);

        let mut buf = Vec::new();
        ring.export_jsonl(&mut buf).unwrap();
        let parsed: Recording =
            serde_json::from_str(std::str::from_utf8(&buf).unwrap().trim()).unwrap();
        assert_eq!(parsed.call_id, "call-1", "oldest (call-1) evicted");
        assert!(!parsed.complete, "evicted pending → incomplete");
        assert_eq!(parsed.outcome.status, OutcomeStatus::Incomplete);
    }

    // ── C4-6:Provider 先于 Input 不丢 ─────────────────────────────────────

    fn full_provider() -> ProviderRecord {
        ProviderRecord::new("openai", "openai.chat", "gpt-4o")
    }

    #[test]
    fn ring_provider_before_input_preserved() {
        let ring = RingRecorder::new();
        ring.record_provider("c", &full_provider()); // 乱序:Provider 先到
        ring.record_input("c", &sample_options(), "minimal", "minimal-model");
        ring.record_outcome("c", &success_outcome());
        ring.record_transport_closed("c");

        let mut buf = Vec::new();
        ring.export_jsonl(&mut buf).unwrap();
        let parsed: Recording =
            serde_json::from_str(std::str::from_utf8(&buf).unwrap().trim()).unwrap();
        assert_eq!(
            parsed.provider.provider, "openai.chat",
            "explicit record preserved, not overwritten by the input-derived one"
        );
        assert_eq!(parsed.provider.provider_id, "openai");
        assert_eq!(parsed.provider.model_id, "gpt-4o");
    }

    #[test]
    fn jsonl_provider_before_input_preserved() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-pbi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        rec.record_provider("c", &full_provider()); // 乱序:Provider 先到
        rec.record_input("c", &sample_options(), "minimal", "minimal-model");
        rec.record_outcome("c", &success_outcome());
        rec.record_transport_closed("c");
        rec.flush();
        let content = std::fs::read_to_string(rec.path()).unwrap();
        let parsed: Recording = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(parsed.provider.provider_id, "openai");
        assert_eq!(parsed.provider.provider, "openai.chat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── C4-7:重复 attempt / update 匹配语义 ────────────────────────────────

    fn resp_status(status: u16) -> ResponseRecord {
        ResponseRecord {
            status,
            headers: vec![],
            body: None,
            stream_chunks: None,
            ttfb_ms: None,
        }
    }

    fn skeleton_at(attempt: u32) -> HttpExchange {
        HttpExchange {
            step: None,
            attempt,
            exchange_index: 1,
            request: HttpRecord {
                method: "post".into(),
                url: "u".into(),
                headers: vec![],
                body: None,
            },
            response: None,
            timing: TimingRecord {
                latency_ms: 1,
                ttfb_ms: None,
            },
            error: None,
            finalized: false,
        }
    }

    fn empty_recording(call_id: &str) -> Recording {
        Recording::new(
            call_id,
            InputRecord {
                operation: Default::default(),
                prompt: Vec::new(),
                options: serde_json::Value::Null,
            },
            ProviderRecord::from_model("", ""),
        )
    }

    #[test]
    fn interleaved_child_attempts_keep_local_attempt_and_exchange_counters() {
        let recorder: Arc<dyn Recorder> =
            Arc::new(CaptureRecorder(std::sync::Mutex::new(Vec::new())));
        let root = RecordingContext::new("call-1", recorder);
        let _ = root.start_attempt(); // root operation attempt = 1

        let a = root.child("router[0]:mock/a");
        let b = root.child("router[1]:mock/b");
        assert_eq!(a.step().as_deref(), Some("router[0]:mock/a"));
        assert_eq!(root.step(), None);

        // Attempt numbers stay unique across the whole call (shared counter),
        // so (attempt, exchange_index) still identifies an exchange without
        // keying on step.
        let a1 = a.start_attempt();
        let b1 = b.start_attempt();
        let mut attempts = vec![a1, b1];
        attempts.sort_unstable();
        attempts.dedup();
        assert_eq!(attempts.len(), 2);

        // Starting b after a must not relabel a's in-flight exchange.
        assert_eq!(a.next_exchange(), (a1, 1));
        assert_eq!(b.next_exchange(), (b1, 1));
        assert_eq!(root.next_exchange(), (1, 1));

        // Each child owns its exchange counter: one child's start_attempt
        // reset cannot race another child's in-flight attempt.
        let a2 = a.start_attempt(); // resets only a's local exchange counter
        assert_eq!(a.next_exchange(), (a2, 1));
        assert_eq!(b.next_exchange(), (b1, 2));
    }

    #[test]
    fn insert_exchange_and_apply_update_match_semantics() {
        let mut rec = empty_recording("c");

        // 新 attempt → 插入(false)。
        assert!(!insert_exchange(&mut rec, skeleton_at(0)));
        assert!(!insert_exchange(&mut rec, skeleton_at(1)));
        assert_eq!(rec.exchanges.len(), 2);

        // 同 attempt 重复 → 合并(true),条目数不变,response/error/finalized 合并进。
        let mut dup = skeleton_at(0);
        dup.response = Some(resp_status(500));
        dup.error = Some("dup".into());
        dup.finalized = true;
        assert!(insert_exchange(&mut rec, dup));
        assert_eq!(rec.exchanges.len(), 2);
        let e0 = rec.exchanges.iter().find(|e| e.attempt == 0).unwrap();
        assert_eq!(e0.response.as_ref().unwrap().status, 500);
        assert!(e0.finalized);
        assert_eq!(e0.error.as_deref(), Some("dup"));

        // apply:1 匹配 → Patched。
        assert_eq!(
            apply_exchange_update(&mut rec, 1, 1, resp_status(200), None),
            UpdateMatch::Patched
        );
        assert_eq!(
            rec.exchanges
                .iter()
                .find(|e| e.attempt == 1)
                .unwrap()
                .response
                .as_ref()
                .unwrap()
                .status,
            200
        );

        // apply:0 匹配 → NotFound。
        assert_eq!(
            apply_exchange_update(&mut rec, 9, 0, resp_status(200), None),
            UpdateMatch::NotFound
        );

        // apply:2 匹配(手动塞重复)→ Ambiguous,不 patch 任何一条。
        rec.exchanges.push(skeleton_at(1));
        assert_eq!(
            apply_exchange_update(&mut rec, 1, 1, resp_status(503), Some("amb".into())),
            UpdateMatch::Ambiguous
        );
        assert!(
            rec.exchanges
                .iter()
                .filter(|e| e.attempt == 1)
                .all(|e| e.response.as_ref().is_none_or(|r| r.status != 503))
        );
    }

    #[test]
    fn ring_duplicate_attempt_marks_inconsistent_and_merges() {
        let ring = RingRecorder::new();
        ring.record_input("c", &sample_options(), "openai", "gpt-4o");
        ring.record_exchange("c", &sample_exchange()); // attempt 0
        ring.record_exchange("c", &sample_exchange()); // 重复 attempt 0 → 合并 + 标记
        assert!(ring.inconsistent_call_ids().contains(&"c".to_string()));

        // 合并后仍只有 1 条 attempt=0;补齐 barrier 后导出验证。
        ring.record_outcome("c", &success_outcome());
        ring.record_transport_closed("c");
        let mut buf = Vec::new();
        ring.export_jsonl(&mut buf).unwrap();
        let parsed: Recording =
            serde_json::from_str(std::str::from_utf8(&buf).unwrap().trim()).unwrap();
        assert_eq!(parsed.exchanges.len(), 1, "duplicate merged, not appended");
        assert_eq!(parsed.exchanges[0].attempt, 0);
    }

    #[test]
    fn ring_update_not_found_marks_inconsistent() {
        let ring = RingRecorder::new();
        ring.record_input("c", &sample_options(), "openai", "gpt-4o");
        // 无骨架直接 update → 0 匹配 → 标记 inconsistent,不静默丢弃。
        ring.record_exchange_update("c", 0, 0, &resp_status(200), None);
        assert!(ring.inconsistent_call_ids().contains(&"c".to_string()));
        assert_eq!(
            ring.pending_count(),
            1,
            "call still pending, no exchange created"
        );
    }

    #[test]
    fn jsonl_duplicate_attempt_marks_inconsistent() {
        let dir = std::env::temp_dir().join(format!("aimux-rec-dup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);
        rec.record_input("c", &sample_options(), "openai", "gpt-4o");
        rec.record_exchange("c", &sample_exchange());
        rec.record_exchange("c", &sample_exchange()); // 重复 attempt 0
        rec.flush();
        assert!(rec.inconsistent_call_ids().contains(&"c".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn replacing_a_stalled_recorder_releases_the_state_lock_before_cleanup() {
        struct StalledRecorder {
            entered: std::sync::mpsc::Sender<bool>,
            resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl Recorder for StalledRecorder {
            fn record_input(&self, _: &str, _: &CallOptions, _: &str, _: &str) {}
            fn record_provider(&self, _: &str, _: &ProviderRecord) {}
            fn record_exchange(&self, _: &str, _: &HttpExchange) {}
            fn record_exchange_update(
                &self,
                _: &str,
                _: u32,
                _: u32,
                _: &ResponseRecord,
                _: Option<String>,
            ) {
            }
            fn record_outcome(&self, _: &str, _: &OutcomeRecord) {}
            fn flush(&self) {}
        }
        impl Drop for StalledRecorder {
            fn drop(&mut self) {
                let _ = self.entered.send(RECORDER.try_read().is_ok());
                let _ = self
                    .resume
                    .get_mut()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(3));
            }
        }
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        init_recording(Some(Arc::new(StalledRecorder {
            entered: entered_tx,
            resume: std::sync::Mutex::new(resume_rx),
        })));
        let replacement = std::thread::spawn(|| init_recording(None));
        let unlocked_in_drop = entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let concurrent_snapshot_unlocked = RECORDER.try_read().is_ok();
        resume_tx.send(()).unwrap();
        replacement.join().unwrap();
        assert!(unlocked_in_drop);
        assert!(concurrent_snapshot_unlocked);
    }

    #[test]
    fn jsonl_pending_overflow_evicts_placeholders_before_active_calls() {
        let dir =
            std::env::temp_dir().join(format!("aimux-rec-priority-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        // Start an active in-flight streaming call FIRST (oldest in pending_order).
        rec.record_input("active-1", &sample_options(), "openai", "gpt-4o");
        let mut inflight_ex = sample_exchange();
        inflight_ex.finalized = false;
        inflight_ex.response = None;
        rec.record_exchange("active-1", &inflight_ex);

        // Flood with JSONL_PENDING_MAX + 5 orphan placeholder events (no Input, no Exchange).
        let orphan_total = JSONL_PENDING_MAX + 5;
        for i in 0..orphan_total {
            rec.record_session(&format!("orphan-{i}"), "sess-1", i as u32);
        }

        // Now complete active-1. Because placeholders were evicted ahead of active-1,
        // active-1 must still be in pending and finalize as complete=true.
        rec.record_exchange_update("active-1", 0, 0, &resp_status(200), None);
        rec.record_outcome("active-1", &success_outcome());
        rec.record_transport_closed("active-1");
        rec.flush();

        // 1 active + (JSONL_PENDING_MAX + 5) orphans = JSONL_PENDING_MAX + 6 -> 6 orphans evicted.
        assert_eq!(rec.pending_evicted_count(), 6);
        assert_eq!(rec.dropped_count(), 0);
        let lossy = rec.lossy_call_ids();
        assert!(!lossy.contains(&"active-1".to_string()));
        for i in 0..6 {
            assert!(
                lossy.contains(&format!("orphan-{i}")),
                "orphan-{i} should be marked lossy on eviction"
            );
        }

        let content = std::fs::read_to_string(rec.path()).unwrap();
        let rows: Vec<Recording> = content
            .lines()
            .map(|l| serde_json::from_str::<Recording>(l).unwrap())
            .collect();
        let active_rows: Vec<&Recording> =
            rows.iter().filter(|r| r.call_id == "active-1").collect();
        assert_eq!(active_rows.len(), 1, "active-1 written exactly once");
        assert!(active_rows[0].complete, "active-1 must complete intact");
        assert_eq!(active_rows[0].outcome.status, OutcomeStatus::Success);

        drop(rec);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_late_events_including_input_for_evicted_call_are_dropped_and_counted() {
        let dir = std::env::temp_dir().join(format!(
            "aimux-rec-evicted-late-input-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = JsonlRecorder::new(&dir);

        // Create an out-of-order placeholder for "evicted-0", then overflow JSONL_PENDING_MAX
        // with active calls so "evicted-0" is evicted to disk as Incomplete.
        rec.record_session("evicted-0", "sess-0", 0);
        for i in 0..JSONL_PENDING_MAX {
            rec.record_input(&format!("call-{i}"), &sample_options(), "openai", "gpt-4o");
        }
        rec.flush();
        assert_eq!(rec.pending_evicted_count(), 1);
        assert!(rec.lossy_call_ids().contains(&"evicted-0".to_string()));

        // Now send late Input + Exchange + Outcome + TransportClosed for "evicted-0".
        // None of them may re-insert "evicted-0" or write a duplicate row, and all 4
        // must be counted in dropped_count().
        rec.record_input("evicted-0", &sample_options(), "openai", "gpt-4o");
        rec.record_exchange("evicted-0", &sample_exchange());
        rec.record_outcome("evicted-0", &success_outcome());
        rec.record_transport_closed("evicted-0");
        rec.flush();

        assert_eq!(
            rec.dropped_count(),
            4,
            "all 4 late events (including Input) for evicted-0 must be counted as dropped"
        );
        assert!(rec.lossy_call_ids().contains(&"evicted-0".to_string()));

        drop(rec);
        let content = std::fs::read_to_string(dir.join("recordings.jsonl")).unwrap();
        let evicted_rows: Vec<Recording> = content
            .lines()
            .map(|l| serde_json::from_str::<Recording>(l).unwrap())
            .filter(|r| r.call_id == "evicted-0")
            .collect();
        assert_eq!(
            evicted_rows.len(),
            1,
            "late Input must not produce a second partial row for evicted-0"
        );
        assert!(!evicted_rows[0].complete);
        assert_eq!(evicted_rows[0].outcome.status, OutcomeStatus::Incomplete);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
