# RFC-0051：调用观测接口与 `aimux-devtools` 集成

> **Status**: Draft
>
> **Date**: 2026-12-02
>
> **Scope**: 定稿 [RFC-0044](0044-crate-layering-and-dependency-inversion.md) §4.1 留给后续 RFC 的调用层观测契约、日志初始化归属与 `aimux-devtools` 组装边界，作为 **RFC-0044 C5a / C5b / C6a / C6b**（删除 4 个进程全局单例、替换 `TraceLayer`、新建 `aimux-devtools` 并清零 `aimux-providers -> aimux-core` 边）与 **[#270](https://github.com/arcships/aimux/issues/270)**（[RFC-0048](0048-recording-schema-3-and-transport-replay.md) 录制 schema 3 与传输回放）的唯一前置设计文档。本文在 §7.1 登记一处对 RFC-0048 §3/§5.3 的前置微调（schema 3 `terminal` 区分协议完成与真正 `abandoned`），其余录制线格式归 RFC-0048，不改变 `aimux-ops` 与 7 种语言绑定的线协议。注：原 RFC-0044 **C7（`aimux-core` 改名 `aimux`）已取消**，工作区保留 `aimux-core` 目录与 `aimux_core` crate 名（文中既有架构表述中的 `aimux` 库层均指 `aimux-core`）。公开破坏与行为变化见 §8.3 登记，Rust 宿主升级指南见 §8.4：运行时行为变化两处（删除 `AIMUX_SESSION_INFER` 环境变量、`tracing-subscriber` 自动初始化迁出 `aimux-provider-utils` 进入 `aimux-devtools::logging`）；纯 Rust 源码层破坏项归属首个尚未发布的破坏性版本（与 RFC-0044 C1–C6 拆 crate 窗口对齐，任何 `0.7.x` 补丁发布均不包含这些移除项）。
>
> **Baseline**: `origin/master@e207cddb0`（已合入 RFC-0044 C1 `#551`、C2 `#552`、C3 `#553`；文中 `文件:行号` 均指该提交）。
>
> **Related**: [对齐文档](../docs/aisdk-architecture-alignment.md) §2、§3.5、§3.6、§4.6、§7.3、§8、§9.1（D3、D4、D6、D27、D31、C8、I4）、[RFC-0014](0014-logging.md)、[RFC-0015](0015-cache-trace-audit.md)、[RFC-0023](0023-runtime-request-recording.md)、[RFC-0024](0024-session-aggregation.md)、[RFC-0039](0039-ops-bindings-contract.md)（Gap G-a，[实现说明](../docs/rfc-0039-implementation.md)）、[RFC-0041](0041-replay-governance.md)、[RFC-0043](0043-size-performance-budgets.md)、[RFC-0044](0044-crate-layering-and-dependency-inversion.md)（[#276](https://github.com/arcships/aimux/issues/276)）、[RFC-0048](0048-recording-schema-3-and-transport-replay.md)（[#270](https://github.com/arcships/aimux/issues/270)）、[RFC-0050](0050-rust-call-path-overhead.md)、[#328](https://github.com/arcships/aimux/issues/328)。

---

## 1. 决策摘要

| 编号 | 决定 | 后果 |
|---|---|---|
| O1 | 采用**混合边界（方案 C）**：结构化调用观测走 Layer 4 同步借用型 `CallObserver` + task-local `CallScope`，传输叶子观测沿用 C3 Layer 2 `FetchObserver` + `DiagnosticScope`，`tracing` 仅负责 emit-only 日志与分布式 span | `aimux` 不依赖 `tracing-subscriber` 或 `aimux-devtools`；无观测者时无输入序列化、无每交换体拷贝、不包裹额外流层（仅保留 `StepResult.call_id` 与 `DiagnosticScope` 固定一次开销）；符合对齐文档 D27 |
| O2 | `DiagnosticScope` 增加不可变值语义的 `with_on_close`（`Arc<ScopeCloseGuard>`）与 `inherited_observer_count`（`with_operation_observers`），并修正 `next_attempt()` 复用 `(seq, 1)` 交换计数器避免 `Prepare` 与 attempt 1 冲突；`InFlightExchangeGuard`、`ObservedBodyStream`、`CallGuard` 均以局部 `take()` + 显式后置 `drop()` 释放引用 | 保证进程内回调偏序 `∀e: on_exchange_finished(e) ≺ on_transport_closed` 且非 panic 路径 `on_call_finished ≺ on_transport_closed`；同步后端（`RingRecorder`、`Devtools::active_sessions`）在 `on_transport_closed` 直接单点终结回收；有界队列后端（`JsonlRecorder`）正常无丢弃时一次定稿，仍保留 `JSONL_PENDING_MAX` 淘汰与 `flush`/shutdown 兜底应对 drop-newest 队列满丢弃（RFC-0048 §3） |
| O3 | `CallInput<'a>` 与 `CallOutcome<'a>` 纯借用覆盖全部 9 个模态（11 个公开操作入口，另 `generate_object` 转发 `generate_text`）；根条目 `(0, 1)` 在 `enter_operation` 发出，后续重试与子模型 attempt 经单一 `observation::run_attempt` 发出 `ModelCallEvent` | `#270` 落地时 `aimux-provider` / `aimux-provider-utils` / `aimux` 三层零改动；准备阶段失败也能写出结构合法的 `modelCalls`；同步修复 `generate_video` 并发 batch/poll `seq` 冲突与 `stream_transcribe` 缺失 scope/attempt 两处现网缺口 |
| O4 | 缓存审计保留对齐文档 D6 的 `LanguageModelMiddleware` 边界：由 `aimux-devtools::trace::TraceMiddleware` 直接实现 `wrap_generate` / `wrap_stream`，删除 `TraceLayer` 与非上游钩子 `LanguageModelMiddleware::wrap_model` | `LanguageModelMiddleware` 100% 对齐上游 V4；C5/C6 预留 `TraceOptions.audit_family: Option<ProviderFamily>`，厂商 descriptor 注入（`AuditMetadataResolver`，I4）留独立小 PR（T1） |
| O5 | 删除 `aimux-core` 的 4 个进程全局量（`RECORDER`、`SESSION_STORE`、`SESSION_INFERER`、`INFER_ENV_CHECKED`）与 `AIMUX_SESSION_INFER` 环境变量；`OperationSettings.session_id` 保持纯字符串透传，未挂载 `aimux-devtools` 时不执行 session 归组与推断 | `aimux` 零观测全局单例；正式登记覆盖对齐文档 §3.5（关闭观测时仍推断）与 C8，并更新 RFC-0041 `:59` |
| O6 | `aimux-devtools` 提供单一宿主组装入口 `Devtools`，统一协调 `Recorder` + `SessionTracker { SessionStore, infer: bool }`；在途 `call_id -> resolved_session_id` 映射在 `on_transport_closed` 同步删除（含 panic unwind） | `aimux` 不再调用 `SessionStore` 或 `Recorder::record_session`；推断出的 `session_id` 同时关联到 `Recording` 与 `TraceRecord` |
| O7 | `aimux-provider-utils/src/logging.rs` 按职责拆分（L1）：纯脱敏与 `AIMUX_LOG_BODY` 留在 `aimux-provider-utils::redaction`，`tracing-subscriber` 初始化与 `AIMUX_LOG`/`AIMUX_LOG_LEVEL` 在 C6a 一步迁入 `aimux-devtools::logging` | `aimux-provider`、`aimux-provider-utils`、`aimux`、`aimux-providers` 四个库 crate 零 `tracing-subscriber` 依赖；`post_to_api` 删除每请求 env 检查 |
| O8 | `aimux-ops` 改为按 `Owner`（`CProcess` / `Node(u64)` / `Python(u64)`）持有 `OwnerDevtools`（含共享 `active_sessions` 句柄供 `middleware.create` 读取），随 `HandleRegistry::release_owner` 自动回收，并在 ops 调用边界注入 `CallScope` 与 `CallTargetRef` | 关闭 RFC-0039 Gap G-a；修复 `sessionStore.create { infer }` 覆盖全局状态缺陷；7 语言绑定线协议零破坏 |
| O9 | `aimux-provider-utils`（`ObservedFetch`）保持 100% 协议无关，仅发射 `Eof` / `Error` / `Abandoned`；C3 协议完成判定（`recording_observer/sse_completion.rs` 的 `SseCompletionTracker` 与 `is_redirect_status`）在 C6a 随 `recording_observer` 整体迁入 `aimux-devtools` 并在 `#270` 复用；前置修订 RFC-0048 §3/§5.3 使 schema 3 `terminal` 区分 `{ type: "completed", by: "eof" \| "protocol-marker" \| "redirect" }` 与 `{ type: "abandoned" }` | 防止 `stream_text` / 3xx 重定向在 `#270` 回放中因提前释放流被误记 `abandoned` 或误报 `ReplayBeyondRecording`，同时保留真正早退流回放与 `ReplayBeyondRecording` 检出能力（§7.1） |
| O10 | 将 `#[doc(hidden)]` task-local `provider_response_body_preference()` / `scope_response_body_preference()` 从 `aimux-core/src/generate_text/call.rs:354-364` 下沉至 `aimux-provider-utils/src/response_handler.rs`（紧邻 `create_json_response_handler_with_body`），在 C6a 一并迁出 `aimux-providers/src/replay.rs`、`test_support/replay.rs::mount_recording` 与 5 个录制/回放 provider 测试（C6b 清零 `[dev-dependencies] aimux-core`） | 不污染 V4 `CallOptions` 线协议 DTO，不把数据面响应裁剪耦合进 `DiagnosticScope`；C6a 即彻底切断 `aimux-providers -> aimux-core` 普通依赖与 `aimux-devtools` 全部依赖并解锁 `#270`（§5.4） |

---

## 2. 现状与未闭环耦合

`origin/master@e207cddb0` 已完成 RFC-0044 C1–C3：传输层已删除 `RecordingContext`，改为通过 `aimux-provider-utils` 的 `DiagnosticScope`（`aimux-provider-utils/src/diagnostic_scope.rs:107`）与 `ObservedFetch` / `FetchObserver`（`aimux-provider-utils/src/fetch_observer.rs:104`、`:127`）在叶子 `Fetch` 观测 HTTP 交换。当前阻塞 C5 / C6 与 `#270` 的遗留耦合与现网缺陷集中在 8 处：

1. **4 个进程全局单例与 1 个隐藏环境变量仍在 `aimux-core`**：
   - `RECORDER`（`aimux-core/src/recording.rs:623`）及 `init_recording`（`:626`）、`detach_recording_if`（`:638`）、`recorder()`（`:722`）；
   - `SESSION_STORE`（`aimux-core/src/session.rs:317`）、`SESSION_INFERER`（`:318`）、`INFER_ENV_CHECKED`（`:319`）及 `AIMUX_SESSION_INFER`（`:355`），外加重复的 `session::CALL_SEQ`（`:403`，与 `recording::CALL_SEQ` `:728` 重复）。
2. **调用入口硬编码录制、会话桥接与手动传输封闭调用**：
   - `generate_text/call.rs:194`、`:221-241`、`:270-272`、`:339-350`，`generate_text/stream_text.rs:110`、`:140-165`、`:460` 与 `decide/mod.rs:139-146`、`:194-208` 直接读取全局 `RECORDER` / `SESSION_STORE`，并把 `SessionStore::append` 返回的 `step` 转传给 `Recorder::record_session`。
   - `record_transport_closed` 散落在 5 处手动调用（`call.rs:227`、`stream_text.rs:146`、`decide/mod.rs:206`、`recording_observer.rs:270`/`:293`、`recording.rs:2195`），`Recording::ready()`（`recording.rs:184`）维护双门条件且无法区分空 prompt 与缺失 input；`RecordingOutcomeStream`（`recording.rs:2156`）未显式处理 `TextStreamPart::Abort`（`stream_text.rs:292`），导致中止流落入 `OutcomeStatus::Incomplete`。
3. **C3 `Prepare` 阶段与 attempt 1 存在 `exchangeId` 冲突**：
   - `DiagnosticScope::new` 初始为 `seq = 0, attempt = 1, attempt_allocator = 0, exchange_index = 0`（`diagnostic_scope.rs:135-142`）。`call.rs:200` 在 `with_phase(Prepare)` 下下载产生 `exchangeId = "0.1.1"`，随后 `retry.rs:124` 调 `next_attempt()` 同样分配 `attempt = 1` 且 `for_attempt`（`diagnostic_scope.rs:219`）重置 `exchange_index = 0`，导致首个模型请求再次产生 `"0.1.1"`，违反 RFC-0048 §3 同一 `modelCall` 内 `exchangeIndex` 严格递增的要求（`rfc/0048:145`）。
4. **`TraceLayer` 破坏 `LanguageModelMiddleware` 上游契约**：
   - `aimux-core/src/trace/layer.rs:123`（`impl LanguageModel` `:574`）作为独立装饰器存在，迫使 `aimux-provider/src/language_model_middleware.rs:26` 保留非上游钩子 `wrap_model`（仅 `aimux-ops/src/ops/handles.rs:217-240` 与 `wrap_language_model.rs:27` 使用）。
5. **`aimux-provider-utils/src/logging.rs` 绑定了 workspace 唯一的 `tracing-subscriber` 依赖**：
   - `cargo tree --invert tracing-subscriber` 实测确认，`aimux-provider-utils` 是整个 workspace 唯一引入 `tracing-subscriber`（含 `env-filter`）的 crate；且 `post_to_api.rs:201` 每次 HTTP 请求调用 `auto_init_from_env()`，`http.rs:307` 每次请求无条件调用 `body_logging_enabled()` 读环境变量。
6. **`aimux-ops` 跨 `Owner` 泄漏录制与会话状态（RFC-0039 Gap G-a）**：
   - `aimux-ops/src/ops/recording.rs:293`、`:305` 与 `aimux-ops/src/ops/session.rs:142`、`:150` 直接写 `aimux-core` 进程全局量；同进程多个 Node `Env` 或 Python 解释器会互相覆盖，且 `sessionStore.create { infer }`（`session.rs:142`）在 `attach` 前即改写全局 `SESSION_INFERER`。
7. **多模态 scope 审计发现 2 处现网缺口**：
   - `generate_video/mod.rs:120-264`：多 batch 并发（`try_join_all`）的 `do_start` 与循环中的 `do_status` 共用根 `seq = 0` scope，导致并发 batch 共享同一个 `attempt_allocator` 且把状态轮询混作重试；结尾 `VideoData::Url` 下载（`:161`）运行在 `ExchangePhase::Model` 下。
   - `transcribe/stream_transcribe.rs:18-30`：未建立 `DiagnosticScope`，也不经过 `util/retry.rs`，传输观测与调用观测均未接线。
8. **`aimux-providers` 仍存在通往 `aimux-core` 的未清零依赖边**：
   - `[dependencies] aimux-core`（`aimux-providers/Cargo.toml:19`）在生产与 `test-support` 代码中共 4 类引用：① `aimux-providers/src/replay.rs:17-18`（`rebuild_decision_provider`:26、`rebuild_provider`:58）；② 4 处厂商调用 `aimux_core::generate::provider_response_body_preference()`（`anthropic/language_model.rs:1332`、`bedrock/chat_language_model.rs:111`、`google/language_model.rs:183`、`openai/chat/chat_language_model.rs:182`，均直接传给 `aimux_provider_utils::create_json_response_handler_with_body`）；③ `aimux-providers/src/default_providers.rs:12,:462` 两处 rustdoc 链接；④ `test-support` feature 下的 `aimux-providers/src/test_support/replay.rs:93,:95`（`mount_recording` 直接接收 `aimux_core::recording::Recording` / `HttpExchange`）。
   - `[dev-dependencies] aimux-core`（`aimux-providers/Cargo.toml:54`）被 5 个录制/回放测试（`src/openai/tests/evaluation.rs:290-292`、`tests/decision_failure_e2e_test.rs`、`tests/decision_recording_test.rs`、`tests/jev_test.rs`、`tests/runtime_decision_test.rs`）以及 10 个 `src/*/tests/*.rs` + 17 个非录制 `tests/*.rs` 测试引用（违反 RFC-0044 §3.3 `:217` 禁下层 dev-depend 上层规则）。

---

## 3. 方案取舍与目标分层

### 3.1 方案对比

| 维度 | 方案 A：纯 `tracing` Span / Layer（类 Rig） | 方案 B：纯 Typed `CallObserver`（弱化/移除 `tracing`） | **方案 C（采纳）：Typed `CallObserver` + `FetchObserver` 处理结构化观测，`tracing` 仅负责日志与分布式 Span** |
|---|---|---|---|
| **零依赖膨胀** | 差：录制与 session 需要 `tracing-subscriber` `Registry`/`Layer` 扩展或字段序列化 | 好：`aimux` 零新依赖 | **好**：4 个核心库 crate 零 `tracing-subscriber`，仅保留 emit-only `tracing` 宏 |
| **借用与热路径开销（RFC-0050）** | 差：`tracing::Value` 不能借用 `&LanguageModelPrompt` / `&CallOptions` / `&AiMuxError` / `&Bytes`；`CapturePolicy::Metadata` 与 `SessionInferer` 结构化前缀比对必须提前序列化或经 `Any` 绕行 | 极好：无观测者时仅一次 task-local 检查，无输入序列化与每交换体拷贝 | **极好**：无观测者时仅一次 task-local 检查，无输入序列化、无每交换体拷贝、不包裹额外流层；`Metadata` 策略零序列化 |
| **异步流与 Drop 终结语义** | 差：`tracing::Span` 跟随 `Future::poll` enter/exit，无法建模跨 task 的流消费、`Drop` 中止与 `spawn_stream_pump` 并发关闭 | 好：同步 `CallObserver` 支持 `Drop` 确定性回调 | **极好**：同步不可失败回调支持 `Drop`（`Cancelled`）与 RAII `CloseGuard`（`on_transport_closed`） |
| **多观测者组合与 `Owner` 隔离（G-a）** | 差：`set_global_default` 进程唯一；`with_default` 遮蔽宿主 subscriber，无法支持 ops 按 `Owner` 动态 `attach`/`stop` | 好：task-local `CallScope` 按调用 / 按 `Owner` 隔离 | **极好**：`CallScope` 隔离多观测者与多 `Owner`，`tracing` 不干扰宿主全局 subscriber |
| **7 语言绑定与生态兼容** | 破坏 `recorder.attach` / `sessionStore.attach` 动态语义 | 破坏 RFC-0014 `tracing` span 树（OTel 接入退化） | **完整兼容**：ops/FFI/7 绑定线协议零破坏且关闭 G-a；Rust 宿主仍获 `tracing` span 树 |
| **对齐文档 D6 / D27** | 违反 D27（telemetry 与 tracing channel 分离） | 符合 D27，需另补日志契约 | **完全一致**：符合 D4、D6、D27，且删除 `TraceLayer` 与非上游 `wrap_model` |

### 3.2 目标分层与数据流

```text
Host (Pure Rust / aimux-ops[per-Owner] / aimux-web / aimux-cli / aimux-replay)
  │  构造 Devtools { recorder?, session_tracker? } + 可选 target_ref (ops Metadata::Sources)
  │  在调用边界进入 CallScope::new([devtools.observer()]).with_target_ref(...)
  │  对需要缓存审计的叶子/子模型调用 wrap_language_model(model, &[TraceMiddleware])
  ▼
Layer 5: aimux-devtools  (依赖 aimux, aimux-provider-utils；不依赖 aimux-providers / aimux-ops)
  ├── Devtools (单一协调入口，实现 CallObserver，零进程全局单例)
  │     ├── SessionTracker { SessionStore, infer: bool } ← 解析 (session_id, step) 并写入 Recorder 与 active_sessions
  │     └── Recorder (C6a 迁入，含 recording_observer/sse_completion；#270 替换为 schema 3 并复用协议完成判定)
  ├── trace::{TraceMiddleware, RingTraceStore, fingerprint, verdict} ← 实现标准 LanguageModelMiddleware
  ├── logging::{init_logging, configure_logging, auto_init_from_env} ← 独占 tracing-subscriber (AIMUX_LOG/AIMUX_LOG_LEVEL)
  └── replay::{ReplaySet, ReplaySession, ReplayFetch}                ← #270 落地传输回放
  ▲ (依赖反转：实现 Layer 4 CallObserver + Layer 2 FetchObserver + Layer 1 LanguageModelMiddleware)
Layer 4: aimux (原 aimux-core；零录制/会话全局量，零 tracing-subscriber，零 devtools 依赖)
  ├── observation::{CallObserver, CallScope, CallTargetRef, OperationKind, CallGuard, run_attempt}
  ├── 全部 11 个公开操作入口（+ generate_object 转发）→ 统一走 enter_operation(...) + Observed*Stream（仅非空时包裹）
  ├── util/retry.rs → 每次 attempt 走 observation::run_attempt(...) 发射 ModelCallEvent
  └── composite/{router,moa}.rs → 沿用 C3 DiagnosticScope::child(step_label, model)
  ▼
Layer 2: aimux-provider-utils (emit-only tracing，零 tracing-subscriber，不依赖 aimux)
  ├── DiagnosticScope (task-local: call_id, (seq, attempt, parent), exchange_index,
  │                    observers + inherited_observer_count, Option<Arc<ScopeCloseGuard>>)
  ├── ObservedFetch → FetchObserver::{on_request_started, on_response_head,
  │                                   on_response_chunk, on_exchange_finished} (100% 协议无关)
  ├── response_handler::{create_json_response_handler_with_body, provider_response_body_preference,
  │                      scope_response_body_preference} (#[doc(hidden)]，切断 providers -> core 边)
  └── redaction::{is_sensitive_key, redact_json, sanitize_url, redact_error_context, redact_body, AIMUX_LOG_BODY}
  ▼
Layer 1: aimux-provider (零依赖，纯 V4 规范；删除 LanguageModelMiddleware::wrap_model)
```

---

## 4. 核心接口设计

### 4.1 Layer 1：`aimux-provider`

删除 `LanguageModelMiddleware::wrap_model`（`aimux-provider/src/language_model_middleware.rs:26`）与 `aimux-core/src/middleware/wrap_language_model.rs:27` 的调用。`LanguageModelMiddleware` 仅保留与上游 V4 一致的 `override_provider`、`override_model_id`、`override_supported_urls`、`transform_params`、`wrap_generate`、`wrap_stream`。

### 4.2 Layer 2：`aimux-provider-utils` 最小增强

在 C3 已落地的 `DiagnosticScope` 与 `ObservedFetch` 上仅增加三项最小改动，均保持**不可变值语义（immutable value update）**：

```rust
// aimux-provider-utils/src/diagnostic_scope.rs
pub(crate) struct ScopeCloseGuard {
    on_close: Option<Box<dyn FnOnce() + Send + Sync>>,
    _prev: Option<Arc<ScopeCloseGuard>>,
}

impl Drop for ScopeCloseGuard {
    fn drop(&mut self) {
        if let Some(on_close) = self.on_close.take() {
            on_close();
        }
    }
}

pub struct DiagnosticScope {
    // ... C3 已有字段不变 ...
    /// `observers[..inherited_observer_count]` 为宿主经 `DiagnosticScope::new` 直挂的原始
    /// FetchObserver，跨 `nested()` 继承；`observers[inherited_observer_count..]` 为当前操作
    /// 由 `with_operation_observers` 注入的 FetchObserver，`nested()` 时截断清空。
    inherited_observer_count: usize,
    observers: Arc<[Arc<dyn FetchObserver>]>,
    /// 本次操作（单一 call_id）的传输封闭守卫；无观测者时为 `None`（零额外分配）。
    close_guard: Option<Arc<ScopeCloseGuard>>,
}

impl DiagnosticScope {
    /// 构造根 scope：`inherited_observer_count = observers.len()`，`close_guard = None`。
    /// 注意：宿主直挂原始 FetchObserver 用此构造；`enter_operation` 附加操作级 observer
    /// 必须先建 `without_observers(call_id)`（`inherited_observer_count = 0`）或从已有 scope
    /// 克隆，再调 `with_operation_observers`，不得把操作级 observer 传入 `new`。
    pub fn new(
        call_id: impl Into<Arc<str>>,
        observers: impl Into<Arc<[Arc<dyn FetchObserver>]>>,
    ) -> Self;

    /// 值语义构造新 `DiagnosticScope`：在 `observers[inherited_observer_count..]` 之后
    /// 追加操作级 FetchObserver（保持 `inherited_observer_count` 不变），并按薄数据指针
    /// `std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))` 对已存在项去重（避免多个
    /// `CallObserver` 返回同一个 `Arc<dyn FetchObserver>` 时重复记录）。
    /// 不原地修改外层宿主持有的 `DiagnosticScope`；`additional` 为空时零分配返回 `self`。
    #[must_use]
    pub fn with_operation_observers(
        mut self,
        additional: &[Arc<dyn FetchObserver>],
    ) -> Self;

    /// 值语义构造新 `DiagnosticScope`，绑定本次操作的全新 `Arc<ScopeCloseGuard>`，
    /// 若已有前任 `close_guard` 则移入 `_prev` 字段按内先于外组合释放（零闭包嵌套）。
    /// 不原地修改外层宿主持有的 `DiagnosticScope`：宿主在同一外层 scope 下串行执行
    /// 多次操作时，外层 scope 自身不持有任何 `CloseGuard`，各次操作的 `CloseGuard` 独立释放。
    #[must_use]
    pub fn with_on_close(
        mut self,
        on_close: impl FnOnce() + Send + Sync + 'static,
    ) -> Self;

    /// 同步 poll 路径绑定当前 task-local `DiagnosticScope`。
    pub fn sync_scope<R>(scope: Option<Self>, f: impl FnOnce() -> R) -> R;

    /// 推进本 `seq` 的 attempt 计数器（`1, 2, ...`）：
    /// - 首次调用（`attempt == 1`）复用当前 `(seq, 1)` 已有的 `exchange_index` 计数器
    ///   （使同一 `(0, 1)` 下的 `Prepare` 交换与 attempt 1 模型交换编号连续递增，修复 §2 第 3 点冲突）；
    /// - 后续调用（`attempt >= 2`）按 `for_attempt(attempt)` 分配全新的 `exchange_index` 计数器。
    /// 克隆同一个 `close_guard`（`Arc::clone`）与完整 `observers`。
    #[must_use]
    pub fn next_attempt(&self) -> Self;

    /// 派生同 `call_id` 新操作帧（保留 `observers`/`inherited_observer_count`/`close_guard`，
    /// 重置 `seq`/`attempt`/`parent`/`step_label`/`phase` 与全部原子计数器，供同一外层 scope 串行调用隔离计数）。
    #[must_use]
    pub fn for_operation(&self, operation: impl Into<Arc<str>>, model: DiagnosticModel) -> Self;

    /// 派生嵌套操作 scope（新 `call_id`、`parent_call_id = Some(self.call_id)`）：
    /// - 仅继承 `observers[..inherited_observer_count]`（为 0 时直接复用 `empty_observers()`，零分配）；
    /// - 重置 `close_guard = None`（不继承外层操作的封闭守卫）。
    #[must_use]
    pub fn nested(&self, call_id: impl Into<Arc<str>>) -> Self;

    // `child()` 克隆同一个 `close_guard`（`Arc::clone`）以及完整 `observers` 与 `inherited_observer_count`。
}
```

`ObservedFetch` 热路径的快速返回（`aimux-provider-utils/src/fetch_observer.rs:191-196` `has_observers()` 检查）与单次 `Arc` 克隆（`:206` `observers_arc()`）保持不变；进入 `observe_exchange_with_scope` 时额外克隆 `close_guard = scope.close_guard_arc()` 存入 `InFlightExchangeGuard`（并在 `disarm()` 时转移到 `ObservedBodyStream`），且在两者的 `finish()` 中用显式局部释放控制释放点：

```rust
// aimux-provider-utils/src/fetch_observer.rs
fn finish(&mut self, terminal: FetchExchangeTerminal) {
    let close_guard = self.close_guard.take();
    if let (Some(meta), Some(observers)) = (self.meta.take(), self.observers.take()) {
        let offset = self.started.elapsed();
        for observer in observers.iter() {
            observer.on_exchange_finished(&meta, offset, &terminal);
        }
    }
    // 显式释放，不依赖结构体字段声明顺序（即使 observer panic，局部 drop 仍后置于回调之后）。
    drop(close_guard);
}
```

### 4.3 Layer 4：`aimux::observation` 最小正交接口

`aimux/src/observation.rs` 定义 1 个 trait、1 个 task-local scope 与借用型事件枚举，全部同步、不可失败：

```rust
// aimux/src/observation.rs
use std::future::Future;
use std::sync::Arc;

use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingResult};
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::{ImageCallOptions, ImageResult};
use aimux_provider::options::CallOptions;
use aimux_provider::reranking_model::{RerankingCallOptions, RerankingResult};
use aimux_provider::search_model::{SearchCallOptions, SearchResult};
use aimux_provider::speech_model::{SpeechCallOptions, SpeechResult};
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionResult, TranscriptionStreamOptions,
};
use aimux_provider::types::FinishReasonUnified;
use aimux_provider::video_model::{VideoCallOptions, VideoResult};
use aimux_provider_utils::{DiagnosticModel, FetchObserver, ModelCallAttempt};

use crate::decide::{DecideOptions, DecideResult};
use crate::generate_text::LanguageModelUsage;
use crate::operation::OperationSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OperationKind {
    LanguageModel,
    Decision,
    Embedding,
    Image,
    Speech,
    Transcription,
    TranscriptionStream,
    Video,
    Rerank,
    Search,
}

impl OperationKind {
    /// 写入 `DiagnosticScope::operation()` 与 `tracing` span 的稳定操作名。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LanguageModel => "language-model",
            Self::Decision => "decision",
            Self::Embedding => "embedding",
            Self::Image => "image-model",
            Self::Speech => "speech-model",
            Self::Transcription => "transcription-model",
            Self::TranscriptionStream => "transcription-stream",
            Self::Video => "video-model",
            Self::Rerank => "reranking-model",
            Self::Search => "search-model",
        }
    }
}

/// 宿主提供的可寻址模型引用（如 `aimux-ops` 句柄的单一 `Metadata::Sources` `ModelRef`）。
/// `aimux` 不解释 `method`，仅透传给 `CallStartEvent`；嵌套操作自动清空，不跨调用传播。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTargetRef {
    pub namespace: Arc<str>,
    pub key: Arc<str>,
    pub method: Arc<str>,
    pub model_id: Arc<str>,
}

pub struct CallStartEvent<'a> {
    pub call_id: &'a str,
    pub parent_call_id: Option<&'a str>,
    pub operation: OperationKind,
    pub model: &'a DiagnosticModel,
    pub target_ref: Option<&'a CallTargetRef>,
    pub settings: &'a OperationSettings,
}

/// 覆盖全部 9 个模态（11 个公开入口，含 `stream_transcribe`）的借用型输入视图，零拷贝。
#[non_exhaustive]
pub enum CallInput<'a> {
    LanguageModel { options: &'a CallOptions, settings: &'a OperationSettings },
    Decision { options: &'a DecideOptions },
    Embedding { options: &'a EmbeddingCallOptions },
    Image { options: &'a ImageCallOptions },
    Speech { options: &'a SpeechCallOptions },
    Transcription { options: &'a TranscriptionCallOptions },
    /// 在 `model.do_stream(options)` 消费 `options` 前借用一次（不触碰 `audio` 流字段）。
    TranscriptionStream { options: &'a TranscriptionStreamOptions },
    Video { options: &'a VideoCallOptions },
    Rerank { options: &'a RerankingCallOptions },
    Search { options: &'a SearchCallOptions },
}

pub struct CallInputEvent<'a> {
    pub call_id: &'a str,
    pub input: CallInput<'a>,
}

pub struct ModelCallEvent<'a> {
    pub call_id: &'a str,
    pub model_call: ModelCallAttempt,
    pub parent: Option<ModelCallAttempt>,
    pub step_label: Option<&'a str>,
    pub model: Option<&'a DiagnosticModel>,
}

/// 覆盖全部 9 个模态的借用型终态视图，零拷贝。
#[non_exhaustive]
pub enum CallOutcome<'a> {
    LanguageModel { finish_reason: FinishReasonUnified, usage: &'a LanguageModelUsage },
    Decision { result: &'a DecideResult },
    Embedding { result: &'a EmbeddingResult },
    Image { result: &'a ImageResult },
    Speech { result: &'a SpeechResult },
    Transcription { result: &'a TranscriptionResult },
    /// 对应 `TranscriptionStreamPart::Finish { text: String, duration_in_seconds }`
    /// (`aimux-provider/src/transcription_model.rs:352`)。
    TranscriptionStream { text: &'a str, duration_in_seconds: Option<f64> },
    Video { result: &'a VideoResult },
    Rerank { result: &'a RerankingResult },
    Search { result: &'a SearchResult },
    Error {
        error: &'a AiMuxError,
        usage: Option<&'a LanguageModelUsage>,
    },
    Cancelled,
    Incomplete,
}

pub struct CallFinishEvent<'a> {
    pub call_id: &'a str,
    pub outcome: CallOutcome<'a>,
}

/// 非阻塞、不可失败（不得 panic）的调用层观测 trait。
pub trait CallObserver: Send + Sync + 'static {
    /// 可选传输叶子观测器：操作入口自动注入本次操作的 `DiagnosticScope`，
    /// 宿主只需注册一次 `CallObserver`。实现应返回可复用的共享 `Arc`。
    fn fetch_observer(&self) -> Option<Arc<dyn FetchObserver>> { None }

    /// 操作入口触发（位于 `prepare_prompt` / `transcribe` 下载之前）。
    fn on_call_started(&self, _event: &CallStartEvent<'_>) {}

    /// 标准化输入就绪后触发（位于 `prepare_prompt` / `transcribe` 下载与输入校验之后、
    /// 模型调用之前）。前置准备失败时不触发，便于录制器区分 `missing` 与策略禁止。
    fn on_call_input(&self, _event: &CallInputEvent<'_>) {}

    /// 每次逻辑模型调用 attempt 进入时触发（根 `(0, 1)` 在 `enter_operation` 触发；
    /// 后续重试 `attempt >= 2`、组合子模型与 video batch/poll 在 `run_attempt` 触发）。
    fn on_model_call(&self, _event: &ModelCallEvent<'_>) {}

    /// 操作产出终态时触发一次（非流式在返回前触发；流式在 `Finish` / 不可恢复错误 /
    /// `Abort` / EOF / `Drop` 触发）。
    fn on_call_finished(&self, _event: &CallFinishEvent<'_>) {}

    /// RAII 封闭信号：该 `call_id` 全部 `on_exchange_finished` 与（非 panic 时）
    /// `on_call_finished` 均已返回后在进程内恰好触发一次。不得 panic。
    fn on_transport_closed(&self, _call_id: &str) {}
}

#[derive(Clone)]
pub struct CallScope { /* Active { observers, target_ref } | Silenced */ }

impl CallScope {
    pub fn new(observers: impl Into<Arc<[Arc<dyn CallObserver>]>>) -> Self;
    /// 显式静默：`scope()` 同时清空 `DiagnosticScope` 与屏蔽外层 `CallScope`。
    pub fn none() -> Self;
    pub fn with_target_ref(self, target_ref: CallTargetRef) -> Self;
    /// 在当前 `CallScope`（若为 `Active`）上追加 observer；若对 `none()` 调用则升级为仅含该 observer 的 `Active`。
    pub fn with_additional_observer(self, observer: Arc<dyn CallObserver>) -> Self;
    pub fn current() -> Option<Self>;
    pub async fn scope<F: Future>(self, future: F) -> F::Output;
}
```

#### `OperationKind` 全部 10 变体映射表（11 个公开入口 + `generate_object`）

| `OperationKind` | 公开入口 | `DiagnosticScope::operation()` / `tracing` 字符串 | RFC-0048 schema 3 `operation` 字段 |
|---|---|---|---|
| `LanguageModel` | `generate_text`、`stream_text`（另 deprecated `generate_object` 转发 `generate_text`） | `"language-model"` | `"language-model"`（录制） |
| `Decision` | `decide` | `"decision"` | `"decision"`（录制） |
| `Embedding` | `embed` | `"embedding"` | 不录制（schema 3 忽略；未来升版可接入） |
| `Image` | `generate_image` | `"image-model"` | 不录制（同上） |
| `Speech` | `generate_speech` | `"speech-model"` | 不录制（同上） |
| `Transcription` | `transcribe` | `"transcription-model"` | 不录制（同上） |
| `TranscriptionStream` | `stream_transcribe` | `"transcription-stream"` | 不录制（RFC-0048 §9 明确不含 WebSocket 录制，不与 schema 3 冲突） |
| `Video` | `generate_video` | `"video-model"` | 不录制（同上） |
| `Rerank` | `rerank` | `"reranking-model"` | 不录制（同上） |
| `Search` | `search` | `"search-model"` | 不录制（同上） |

**大二进制载荷零拷贝约束**：`ImageCallOptions::{files, mask}`、`ImageResult::images`、`SpeechResult::audio`、`TranscriptionCallOptions::audio`（`Prepare` 下载后的 `AudioInput::Binary`）与 `VideoResult::videos` 均可能含 MB 级字节。因 `CallInput<'a>` / `CallOutcome<'a>` 全程借用，不录制该模态或策略为 `metadata` 的观察者仅匹配枚举分支即返回，O(1) 不触碰字节切片；未来全模态 payload 录制可在借用切片上先校验 6 MiB / 8 MiB 预算再编码，避免分配巨型 `serde_json::Value`。

### 4.4 `on_transport_closed` 双侧 happens-before 不变量与队列投递边界

定义三条进程内回调不变量：

- **H1（传输回调先于封闭回调）**：`∀ exchange e: on_exchange_finished(e) ≺ on_transport_closed(call_id)`
- **H2（结果回调先于封闭回调）**：所有非 panic 路径（正常返回、包含准备阶段 `?` 在内的所有 `Err(e)` 返回、future 被 `select!` 取消、流 `Finish`/终结错误/`Abort`/EOF/提前 `Drop`）下 `on_call_finished(call_id, outcome) ≺ on_transport_closed(call_id)`
- **H3（Panic 进程内零泄漏）**：任意位置 panic unwind 时，`on_transport_closed(call_id)` 在进程内仍恰好触发一次

**显式释放与防 `?` 逃逸构造（`aimux/src/observation.rs` `CallGuard`）**：

```rust
pub(crate) struct CallGuard {
    call_id: Arc<str>,
    observers: Arc<[Arc<dyn CallObserver>]>,
    scope: Option<DiagnosticScope>, // 持有本次操作的根 Arc<ScopeCloseGuard>
    finished: bool,
}

impl CallGuard {
    /// 非流式统一收口：把包含 `prepare_prompt`/下载/校验/模型调用/输出解析的整个
    /// `Result<T, AiMuxError>` 体放入单次调用，消除 `?` 提前返回绕过 `finish` 被误判为 `Cancelled` 的可能。
    pub(crate) fn finish_result<T>(
        self,
        result: &Result<T, AiMuxError>,
        on_ok: impl FnOnce(&T) -> CallOutcome<'_>,
    ) {
        match result {
            Ok(value) => self.finish(on_ok(value)),
            Err(error) => self.finish(CallOutcome::Error(error)),
        }
    }

    fn finish_inner(&mut self, outcome: CallOutcome<'_>) {
        if self.finished { return; }
        self.finished = true;
        let scope = self.scope.take();
        if !self.observers.is_empty() {
            let event = CallFinishEvent { call_id: &self.call_id, outcome };
            for obs in self.observers.iter() { obs.on_call_finished(&event); }
        }
        // 显式释放：严格后置于全部 on_call_finished 返回之后，不依赖结构体字段顺序。
        drop(scope);
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if !self.finished {
            if std::thread::panicking() {
                self.finished = true;
                drop(self.scope.take());
            } else {
                // 仅在 future 被外部 select!/drop 取消，或流未终结即被 drop 时触发
                self.finish_inner(CallOutcome::Cancelled);
            }
        }
    }
}
```

对于流式入口（`stream_text`、`stream_transcribe`），整个建流阶段（含 `prepare_prompt`、`do_stream`）同样包装在单个 `Result<StreamSetup, AiMuxError>` 块中：返回 `Err(e)` 时显式调用 `guard.finish(CallOutcome::Error(&e))`（不得让 `?` 落入 `Drop` 变成 `Cancelled`）；返回 `Ok(setup)` 时把 `guard` 所有权移入 `ObservedTextStream` / `ObservedTranscriptionStream`。

**全 4 条执行路径逐条验证**：

| 路径 | `Arc<ScopeCloseGuard>` 归零时序 | 成立不变量 |
|---|---|---|
| **① 非流式**（`generate_text` / `decide` / 其余 7 模态）正常返回、`Err` 返回或 future 取消 drop | 正常/错误（含 `prepare_prompt` 与 `transcribe` 下载失败）：整个操作体返回 `Result` 后 `guard` 仍持最后 1 份 `Arc` → `guard.finish_result` 先发 `on_call_finished(Ok/Error)` 再 `drop(scope)` → 归 0 触发 `on_transport_closed`。future 在 `.await` 被取消：`InFlightExchangeGuard::drop` 先发 `on_exchange_finished(Abandoned)` 再 `drop(close_guard)`，`CallGuard::drop` 先发 `on_call_finished(Cancelled)` 再 `drop(scope)`；最后释放的一侧使 `Arc` 计数归 0 并触发 `on_transport_closed` | H1 ∧ H2 |
| **② 流式正常完成**（`stream_text` / `stream_transcribe`；`stream_step.rs:425` 见 `Finish` 即 `break` 退出泵，`stream_text.rs:454-456` 在 `rx.recv() == None` 后经 `step.into_parts`（`:454`）依次 yield `FinishStep`（`:455`）与 `Finish`（`:456`）） | 若泵先退出：`ObservedBodyStream` 发 `on_exchange_finished` 后释放 `Arc`，`ScopedDiagnosticStream` 释放 `Arc`，此时 `ObservedTextStream` 内 `guard` 仍持 1 份 `Arc` → 消费端 poll 到 `Finish` 时 `guard.finish_inner` 先发 `on_call_finished` 再 `drop(scope)` → 归 0 触发 `on_transport_closed`。若消费端先于泵释放 `scope`：refcount 仍 ≥ 1，待泵释放 `ObservedBodyStream` 与 `stream_scope` 后归 0 触发 `on_transport_closed` | H1 ∧ H2 |
| **③ 流式提前 Drop / `Abort`** | `ObservedTextStream::drop` 先调 `finalize_on_drop()`（发挂起 `Error` 或 `Cancelled`，再 `drop(guard.scope)`），随后 `self.inner` drop 触发 `_pump: AbortOnDrop::drop` 取消泵任务 → 泵 unwind 释放 `ObservedBodyStream`（发 `on_exchange_finished(Abandoned)` 后 `drop(close_guard)`）与 `stream_scope` → 归 0 触发 `on_transport_closed`。遇到 `TextStreamPart::Abort`（`stream_text.rs:292`）时 `ObservedTextStream` 立即以 `CallOutcome::Cancelled` 终结 `guard`（修正现行误标 `Incomplete` 缺陷） | H1 ∧ H2 |
| **④ 任意位置 Panic Unwind**（provider / middleware / `prepare_prompt` / 泵 / 消费端） | 栈展开依次释放全部 `InFlightExchangeGuard` / `ObservedBodyStream`（均先发 `on_exchange_finished(Abandoned)` 再 `drop(close_guard)`）与 `CallGuard`（`panicking() == true` 跳过 `Cancelled` 直接 `drop(scope)`），最后一个 `Arc` 归 0 触发 `on_transport_closed`。`CallObserver` 契约禁止 `on_transport_closed` panic（互斥锁用 `unwrap_or_else(PoisonError::into_inner)`，channel 用 `try_send`） | H1 ∧ H3 |

**同步后端 vs 有界异步队列（`JsonlRecorder`）投递边界说明**：
- `Arc::drop` 的 `Release`/`Acquire` 同步栅栏保证回调**执行顺序**严格满足 H1/H2/H3：
  - **同步内存结构（`RingRecorder`、`Devtools::active_sessions`）**：无队列丢弃，回调直接加锁生效，`on_transport_closed(call_id)` 是唯一终结落盘与表项回收点，零泄漏。
  - **有界 drop-newest 通道后端（`JsonlRecorder`，RFC-0048 §3 `:150` 保留 4096 队列 + `try_send` 非阻塞语义）**：所有**已成功入队**的事件遵循 FIFO 顺序，故未发生队满丢弃时 `TransportClosed` 严格最后出队并一次定稿（无需再在 5 处手动调用 `record_transport_closed`）；若高并发背压导致 `TransportClosed` 本身被 `try_send` 丢弃，则由既有 `DamagedCalls` 标记 + `JSONL_PENDING_MAX` 有界淘汰 + `flush`/shutdown 兜底刷出为 `complete: false` 记录，避免 `pending` 永久滞留。

### 4.5 双 task-local 组合矩阵（`CallScope` × `DiagnosticScope` × 嵌套）

`enter_operation(kind, model, settings)` 按以下 6 场景矩阵精确构造新 `DiagnosticScope` 与内层 `CallScope`：

| 场景 | 外层 `CallScope` | 外层 `DiagnosticScope` | 新 `DiagnosticScope` 构造方式与状态 | 内层执行时的 `CallScope` |
|---|---|---|---|---|
| **1. 裸 Rust 调用** | 未设 | `None` | `DiagnosticScope::without_observers(new_call_id)`：`inherited = 0`，`observers = []`，`close_guard = None`（`ObservedFetch` 直通，不包裹 `Observed*Stream`） | 未设 |
| **2. 仅直挂 `DiagnosticScope([raw])`** | 未设 | `Some(outer)`（`op = None`） | 复用 `outer.call_id`，完整保留 `observers = [raw]`（`inherited = 1`），`close_guard = None` | 未设 |
| **3. 仅挂 `CallScope([devA], Some(ref))`** | `Active([devA], Some(ref))` | `None` | 先调 `DiagnosticScope::without_observers(new_call_id)`（`inherited = 0`），再调 `.with_operation_observers(&[devA.fetch]).with_on_close(...)` → `inherited = 0`、`observers = [devA.fetch]` + 独立 `CloseGuard(C1)` | **`Active([devA], None)`（清空 `target_ref`）** |
| **4. 混挂 `DiagnosticScope([raw])` + `CallScope([devA], Some(ref))`** | `Active([devA], Some(ref))` | `Some(outer)`（`op = None`） | 复用 `outer.call_id`，基于 `outer.clone()` 值语义调 `.with_operation_observers(&[devA.fetch]).with_on_close(...)` → `inherited = 1`、`observers = [raw, devA.fetch]` + 独立 `CloseGuard(C1)`；不修改外层 `outer` | **`Active([devA], None)`（清空 `target_ref`）** |
| **5. 嵌套操作**（如宿主自定义 `ToolCallRepair` 回调或宿主工具回调内再调 `generate_text`） | `Active([devA], None)` 或内层替换为 `Active([devB], None)`（亦含 `with_additional_observer` 多观测者） | `Some(outer)`（`op = Some`, `C1`） | `outer.nested(C2)` 截断外层 `devA.fetch` 仅留 `[raw]` 并置 `close_guard = None`，再按当前 `CallScope` 调 `.with_operation_observers(...)`（按 `ptr::addr_eq` 去重，确保同一 `FetchObserver` 不重复挂载，且替换成 `devB` 时不向 `devA` 泄漏孤立 exchange）+ 独立 `CloseGuard(C2)` | `Active([devA/B], None)` |
| **6. 显式静默 `CallScope::none()`** | `Silenced` | 任意 | `CallScope::none().scope(fut)` 同时置 `DiagnosticScope::scope(None, ...)` + `CURRENT_CALL_SCOPE = Silenced` → 内层操作与直调 `Fetch` 均 `observers = []` 完全静默 | `Silenced` |

**Row 2 / Row 4 的不可变性与 `call_id` 唯一性契约**：
- `DiagnosticScope::with_on_close` 与 `with_operation_observers` 均为不可变值更新，外层 `DiagnosticScope([raw])` 本身不持有任何 `CloseGuard`。因此仅使用原始 `FetchObserver`（无 `Recorder`）的宿主在同一外层 `DiagnosticScope([raw])` 下串行跑多次操作时，每次操作的 `CloseGuard` 各自独立释放，互不阻塞。
- 依据 RFC-0048 §3（`rfc/0048:142`），同一份 JSONL 录制中出现重复 `callId` 属于 `InvalidFixture`。由于 Row 2 / Row 4 沿用 C3 语义（`recording.rs:693`）复用外层 `outer.call_id` 以支持宿主显式指定单次调用的 `call_id`，**当 `Recorder` 处于激活状态时，一个显式 `DiagnosticScope::new(fixed_id, [raw])` 仅对应一次操作**；需要以共享观测者串行或并发运行多次操作并分配各自唯一 `call_id` 时，宿主应通过 `CallScope` 注册观测者（或每次操作构造独立 `DiagnosticScope`）。

### 4.6 `on_model_call` 全路径审计与统一触发原语

为同时保证准备阶段失败（§2 第 3 点 / RFC-0048 §3 `:144`）与多步/组合/重试场景的 `modelCalls` 引用完整性，分工如下：

1. **根条目 `(seq = 0, attempt = 1)`**：由 `enter_operation` 在 `on_call_started` 之后、任何 `Prepare` 下载之前发射一次 `ModelCallEvent { call_id, model_call: (0, 1), parent: None, step_label: None, model: Some(&root_model) }`。这样即便 `prepare_prompt` 或 `transcribe` 下载失败未进入模型调用，该阶段发出的 `(0, 1)` 交换在 `modelCalls` 中也有对应条目。
2. **后续重试与全部子模型调用**：定义单一内部原语 `aimux::observation::run_attempt`：
   ```rust
   /// 模型调用 attempt 统一入口（`util/retry.rs` 循环体调用）：
   /// 1. `attempt_scope = DiagnosticScope::current().map(|s| s.next_attempt())`；
   /// 2. 仅当 `CallScope` 处于 `Active` 且 `observers` 非空（显式排除 `CallScope::none()` / `Silenced`），
   ///    且 `(attempt_scope.seq() > 0 || attempt_scope.attempt() > 1)` 时，发射 `ModelCallEvent`
   ///    （`(0, 1)` 已由 `enter_operation` 发射，不重复发射）；
   /// 3. 在 `DiagnosticScope::scope(attempt_scope, future)` 内执行 `future`。
   pub(crate) async fn run_attempt<F: Future>(future: F) -> F::Output;
   ```

全量审计 `aimux-core/src` 全部 `model.do_*` 路径后的接线清单：

| 路径 | 接线方式 | `modelCalls` 与 `parent` 完整性 |
|---|---|---|
| `generate_text`（单步构造，`call.rs:337`、`step_result.rs:10`；含 `generate_object` 转发）、`stream_text`、`decide`、`embed`、`generate_image`、`generate_speech`、`transcribe`、`rerank`、`search` | `enter_operation` 发射 `(0, 1)`；`util/retry.rs:121-143` 统一改调 `observation::run_attempt`（attempt 1 复用 `(0, 1)` 交换计数器，attempt ≥ 2 发射 `(0, attempt)`） | 准备阶段失败、0-exchange mock、重试均无缺口，且无 `"0.1.1"` 交换 ID 冲突 |
| `RouterModel`（`composite/router.rs:185,229,252`）、`MoaModel`（`composite/moa.rs:155,219,251`）及任意多层嵌套组合 | 外层 `(0, a)` 已先发射；子模型进入 `DiagnosticScope::child(step_label, child_model)`（`seq >= 1`, `parent = Some((p_seq, p_attempt))`）+ 子 `retries.retry`（内部 `run_attempt` 对 `seq > 0` 全部 `attempt >= 1` 发射） | 归纳保证 `parent` 已先于子条目发射，无悬空引用 |
| **`generate_video`（`generate_video/mod.rs:120-264` 修复）** | `enter_operation` 发射 `(0, 1)`；各 batch 派生 `scope.child("video.batch[{i}].start", model)` 与 `scope.child("video.batch[{i}].poll[{k}]", model)` 再各自走 `retries.retry`；结尾 `VideoData::Url` 下载（`:161`）在根 `(0, 1)` 下显式切入 `ExchangePhase::Auxiliary` | 消除并发 batch `attempt` 冲突与轮询混入重试，且 `parent = Some((0, 1))` 与 `exchangeIndex` 均严格合法 |
| **`stream_transcribe`（`transcribe/stream_transcribe.rs:18-30` 补齐）** | 接入 `enter_operation(OperationKind::TranscriptionStream, ...)`（发射 `(0, 1)`）+ `ObservedTranscriptionStream`（仅 `Active` observers 非空时包裹） | 与 `stream_text` 共享同一 `CallGuard` 终结契约 |

---

## 5. `aimux-devtools` 统一组装、缓存审计与日志

> **路径说明（C5b vs C6a）**：本节代码注释展示 C6a 建包后的最终路径 `aimux-devtools/src/...`。在 C5b 阶段（尚未新建 `aimux-devtools` crate），`Devtools` / `SessionTracker` 暂置于 `aimux-core/src/devtools.rs`，`TraceMiddleware` 暂置于 `aimux-core/src/trace/middleware.rs`（取代 `trace/layer.rs`），`logging` 暂留 `aimux-provider-utils`；C6a 将上述模块连同 `recording_observer/sse_completion.rs` 整体机械迁入 `aimux-devtools/src/`。

### 5.1 `Devtools` 单一协调入口（零全局状态）

```rust
// 最终路径: aimux-devtools/src/lib.rs（C5b 暂置于 aimux-core/src/devtools.rs）
#[derive(Clone, Default)]
pub struct ActiveSessions(Arc<Mutex<HashMap<String, String>>>);

pub struct SessionTracker { /* Arc<SessionStore> + Mutex<SessionInferer> (infer 默认 false) */ }

pub struct Devtools {
    recorder: Option<Arc<dyn Recorder>>,
    session: Option<Arc<SessionTracker>>,
    /// 在途 `call_id -> resolved_session_id`，供 `TraceMiddleware` 关联推断会话。
    /// 封装锁与毒锁恢复，避免外部直接持锁跨 `.await`；`insert`/`remove` 保持 `pub(crate)`。
    /// 契约：在 `on_transport_closed(call_id)` 同步删除（含 panic unwind），进程内零泄漏。
    active_sessions: ActiveSessions,
}

impl Devtools {
    pub fn builder() -> DevtoolsBuilder; // 含 active_sessions(ActiveSessions) 绑定外部共享表
    /// 返回单个 `Arc<dyn CallObserver>`：
    /// - `fetch_observer()` 返回 `Recorder` 的可复用 `Arc<dyn FetchObserver>`；
    /// - `on_call_input` 中对 `CallInput::LanguageModel { options, settings }` 直接读取
    ///   `settings.session_id`（不依赖隐式 task-local），由 `SessionTracker` 解析
    ///   （显式优先，否则若 `infer == true` 对 `&options.prompt` 强前缀匹配）→ 写入
    ///   `SessionStore` → 登记 `active_sessions[call_id]` → 直接把 `(session_id, step)`
    ///   写入 `Recorder`；
    /// - `on_transport_closed(call_id)` 同步执行 `active_sessions.remove(call_id)`，
    ///   再通知 `Recorder` 终结。
    pub fn observer(&self) -> Arc<dyn CallObserver>;
    pub async fn scope<F: Future>(&self, future: F) -> F::Output;
    pub fn active_sessions(&self) -> ActiveSessions;
    pub fn trace_middleware(&self, options: TraceOptions) -> Arc<dyn LanguageModelMiddleware>;
    /// 同步刷盘底层录制器；不提供消费型 `close(self)`，最终落盘与后台写线程 join 由最后一份 `Arc<dyn Recorder>` 的 `Drop` 决定。
    pub fn flush(&self);
    pub fn try_flush(&self) -> Result<(), RecordingError>;
}
```

### 5.2 缓存审计：`TraceMiddleware` 取代 `TraceLayer`（T1）

```rust
// 最终路径: aimux-devtools/src/trace/middleware.rs（C5b 暂置于 aimux-core/src/trace/middleware.rs）
#[derive(Debug, Clone)]
pub struct DefaultSession {
    pub session_id: String,
    pub key: [u8; 32],
}

pub struct TraceOptions {
    pub store: Arc<dyn TraceSink>,
    pub scope_name: Option<String>,
    pub audit_mode: TraceAuditMode,
    /// 成对配置默认会话与 32 字节指纹盐（对应现行 `TraceLayer::with_default_session(id, key)`，
    /// `trace/layer.rs:197`），通过类型杜绝只设其一的非法组合。
    pub default_session: Option<DefaultSession>,
    /// 预留显式审计族覆盖（对齐文档 §3.6）；为 `None` 时暂沿用 `verdict_matrix::for_provider`
    /// (`trace/verdict.rs:235`)。厂商 descriptor 注入与去子串猜测（`AuditMetadataResolver`，I4，
    /// 对齐文档 §9.1 `:1489`）留独立小 PR，不纳入 C5/C6。
    pub audit_family: Option<ProviderFamily>,
}

pub struct TraceMiddleware { /* ... + 可选共享 active_sessions 查找句柄 */ }

impl TraceMiddleware {
    pub fn new(options: TraceOptions) -> Self;
    /// 关联 `Devtools` / `OwnerDevtools` 的在途 `active_sessions` 表，使推断会话写入 `TraceRecord`。
    #[must_use]
    pub fn with_active_sessions(self, active_sessions: Arc<Mutex<HashMap<String, String>>>) -> Self;
}

#[async_trait]
impl LanguageModelMiddleware for TraceMiddleware {
    async fn wrap_generate(
        &self,
        _params: &CallOptions,
        model: &dyn LanguageModel,
        do_generate: &(dyn Fn() -> BoxFuture<'_, Result<GenerateResult, AiMuxError>> + Send + Sync),
        _do_stream: &(dyn Fn() -> BoxFuture<'_, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<GenerateResult, AiMuxError>;

    async fn wrap_stream(
        &self,
        _params: &CallOptions,
        model: &dyn LanguageModel,
        _do_generate: &(dyn Fn() -> BoxFuture<'_, Result<GenerateResult, AiMuxError>> + Send + Sync),
        do_stream: &(dyn Fn() -> BoxFuture<'_, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<StreamResult, AiMuxError>;
}
```

- `call_id` 读取 `DiagnosticScope::current()`（无 scope 时回退 `TRACE_SEQ`）；
- `session_id` 解析顺序：显式 `OperationSettings::current().session_id` → 若绑定了 `active_sessions` 则查 `active_sessions[call_id]` → `default_session.session_id`（未挂 `Devtools` 时平滑回退）。
- 保留 `TraceRecordingStream` Drop-guard（测量 TTFT 与提前 drop 补录）与 `BoundedSessionTracker`（256 会话有界 FIFO）。

### 5.3 日志与 `tracing-subscriber` 边界（L1）

- **`aimux-provider-utils`**（emit-only `tracing`）：
  - `logging.rs` 中的 `redact_error_context`（`:175`）、`redact_request_values`（`:223`）、`redact_body`（`:160`）以及 emit 侧正文开关 `body_logging_enabled`（`AIMUX_LOG_BODY`，`:118-122`）并入 `aimux-provider-utils/src/redaction.rs`。
  - `http.rs:307` 改为 `if tracing::enabled!(target: "aimux_provider_utils::http", tracing::Level::TRACE) && body_logging_enabled()` 短路检查，避免未启用 `trace` 时每请求读环境变量。
  - C6a 时删除 `post_to_api.rs:201` 的 `auto_init_from_env()`，并从 `aimux-provider-utils/Cargo.toml` 移除 `tracing-subscriber` 依赖。
- **`aimux`**（emit-only `tracing`）：
  - 保留 RFC-0014 span/event（`generate`、`generate_end`、`retry`），在操作 span 上统一附带 `call_id` 字段；零 `tracing-subscriber` 依赖。
- **`aimux-devtools::logging`**（独占 `tracing-subscriber`，C6a 一步迁入）：
  - 承接 `init_logging`、`configure_logging`、`logging_initialized`、`requested_logging_level`、`LoggingFrozen`、`auto_init_from_env`、`CaptureWriter` 及 `AIMUX_LOG` / `AIMUX_LOG_LEVEL` 环境变量解析（保留 RFC-0014 优先级与幂等语义）。
  - `aimux-ops/src/ops/runtime.rs:167` 与 `aimux-ops` 首次 dispatch、`aimux-cli`、`aimux-web` 改调 `aimux_devtools::logging`。

### 5.4 `provider_response_body_preference()` 归属与 `aimux-providers` 全部向上边清零

全量扫描 `origin/master@e207cddb0` 下 `aimux-providers/` 对 `aimux-core` 的全部引用后，确认除 `replay.rs` 外还有一处隐藏的运行时向上边——`aimux_core::generate::provider_response_body_preference()`（定义于 `aimux-core/src/generate_text/call.rs:354-364`，作用域绑定于 `:376-378`，经 `generate_text/mod.rs:22` 导出）。4 个厂商实现都在构造响应处理器时直接把它传给 `aimux_provider_utils::create_json_response_handler_with_body`（`aimux-provider-utils/src/response_handler.rs:284`）：
- `aimux-providers/src/anthropic/language_model.rs:1332`（`.unwrap_or(true)`）
- `aimux-providers/src/bedrock/chat_language_model.rs:111`（`== Some(true)`）
- `aimux-providers/src/google/language_model.rs:183`（`.unwrap_or(true)`）
- `aimux-providers/src/openai/chat/chat_language_model.rs:182`（`.unwrap_or(true)`）

三个候选落点对比：
1. **放进 `aimux_provider::options::CallOptions`（不采纳）**：`CallOptions` 是上游 V4 公开线协议 DTO（对齐文档 §8.1），加入 aimux 私有内存优化字段（`retain_response_body`）会偏离上游 V4 契约并影响序列化/codegen。
2. **放进 `DiagnosticScope`（不采纳）**：`DiagnosticScope` 只承载观测与诊断关联；响应体是否二次解析为 `raw_value` 属于功能数据面裁剪，混入诊断作用域会在 `CallScope::none()` 或无观测者时引入语义耦合。
3. **下沉至 `aimux-provider-utils/src/response_handler.rs`（采纳，C6a 落地）**：紧邻唯一消费函数 `create_json_response_handler_with_body(retain_body: bool)` 放置 10 行 `#[doc(hidden)]` task-local：
   ```rust
   // aimux-provider-utils/src/response_handler.rs
   tokio::task_local! {
       static PROVIDER_RESPONSE_BODY: bool;
   }

   #[doc(hidden)]
   #[must_use]
   pub fn provider_response_body_preference() -> Option<bool> {
       PROVIDER_RESPONSE_BODY.try_with(|include| *include).ok()
   }

   #[doc(hidden)]
   pub async fn scope_response_body_preference<F: std::future::Future>(
       retain_body: bool,
       future: F,
   ) -> F::Output {
       PROVIDER_RESPONSE_BODY.scope(retain_body, future).await
   }
   ```
   - `aimux-core/src/generate_text/call.rs:354-364` 与 `generate_text/mod.rs:22` 直接删除（遵循 RFC-0044 L1 不留兼容重导出），`call.rs:376` 改为调 `aimux_provider_utils::scope_response_body_preference(response_body, model.do_generate(call_options))`；
   - 上述 4 处厂商调用仅改导入前缀为 `aimux_provider_utils::provider_response_body_preference()`，零新依赖、零 V4 DTO 变化。

**`aimux-providers` 剩余全部 `aimux-core` 依赖边清零清单（按 C6a / C6b 分批收口）**：
- **C6a（移除 `[dependencies] aimux-core`（`aimux-providers/Cargo.toml:19`）并清零全部 `aimux-devtools` 引用，立即解锁 `#270`）**：
  1. `provider_response_body_preference()` 4 处厂商调用按上文改走 `aimux_provider_utils`；
  2. `aimux-providers/src/replay.rs`（`rebuild_decision_provider`:26、`rebuild_provider`:58）迁入 `aimux-ops`（`#270` 删除）；
  3. `aimux-providers/src/default_providers.rs:12,:462` 两处 `` [`aimux_core::create_provider_registry`] `` 改为纯代码文本 `` `aimux::create_provider_registry` ``（保证 `cargo doc` 不依赖 `aimux-core`）；
  4. `aimux-providers/src/test_support/replay.rs:93,:95` 的 `mount_recording`（接收 `&aimux_core::recording::Recording` / `HttpExchange`）连同 5 个使用录制/回放类型的测试（`src/openai/tests/evaluation.rs` 录制/回放用例、`tests/decision_failure_e2e_test.rs`、`tests/decision_recording_test.rs`、`tests/jev_test.rs`、`tests/runtime_decision_test.rs`）迁入 `aimux-ops/tests/`（对齐 RFC-0048 §7 `:320` 与 §10 `:374`）；`aimux-providers/src/test_support/replay.rs` 仅保留不依赖 `aimux-core` 的 cassette 回放工具（`mount_cassettes`）。
- **C6b（移除 `[dev-dependencies] aimux-core`（`aimux-providers/Cargo.toml:54`），可与 `#270` 并行）**：
  - 将剩余 9 个 `src/*/tests/*.rs`（连同 `openai/tests/evaluation.rs` 非录制用例，按 RFC-0044 §3.3 `:217` 迁至 `aimux-core` / `aimux-ops` 集成测试或改直调 provider trait；原 `open_responses/tests/responses/language_model.rs` 已于 `#555` 改用 `aimux_provider::error::AiMuxError`）与 17 个非录制 `tests/*.rs` 迁离 `aimux-core`，并收紧 `scripts/check_crate_deps.py` 规则 9 覆盖 `dev` 依赖。

---

## 6. 宿主接入与 7 语言绑定（关闭 RFC-0039 Gap G-a）

1. **纯 Rust 宿主**：
   - 未引入 `aimux-devtools` 时直接调 `aimux::generate_text` / `stream_text` / `decide` → `CallScope::current()` 为 `None`，无输入序列化、无每交换体拷贝、不包裹 `Observed*Stream`。
   - 引入 `aimux-devtools` 时用 `devtools.scope(generate_text(...)).await`；多测试并发各自建独立 `Devtools`，消除 `#[serial]`。
2. **`aimux-ops`（服务 C / Go / Java / Kotlin / Swift / Flutter / Node / Python）**：
   - 在 `aimux-ops` 内新增按 `Owner` 索引的附加表 `OwnerDevtools { recorder: Option<Arc<RecorderHandle>>, session: Option<Arc<SessionTracker>>, active_sessions: Arc<Mutex<HashMap<String, String>>> }`，并在 `HandleRegistry::release_owner(owner)`（`aimux-ops/src/handle.rs:214`）同步移除该 `owner` 条目。
   - `sessionStore.create { infer }`（`ops/session.rs:134`）创建持有独立 `(SessionStore, infer: bool)` 的 `SessionTracker` 句柄（不再写全局 `SESSION_INFERER`）；`sessionStore.attach` 与 `recorder.attach` / `recorder.stop` 仅更新 `ctx.owner` 槽位（`stop` 仍用 `Arc::ptr_eq` 仅卸下自身）。
   - `ops/text.rs`、`ops/decision.rs`、`ops/modalities.rs` 调用 `aimux` 前统一执行：从 `ctx.owner` 取 `OwnerDevtools` 构建 `CallScope`；若目标句柄在 `Metadata::Sources`（`ops/registry.rs:412`）仅有唯一 `ModelRef`（`:233`），转换为 `CallTargetRef` 附加到 `CallScope`（多来源如 `wrap`/`router` 时缺省，符合 RFC-0048 §7）。
   - `middleware.create { kind: "trace" }`（`ops/handles.rs:178-240`）构造 `TraceMiddleware::new(opts).with_active_sessions(owner_devtools.active_sessions())`：即使 `middleware.create` 早于 `sessionStore.attach` 调用，两者仍共享同一个 per-`Owner` `active_sessions` 句柄，保证推断出的 `session_id` 写入 `TraceRecord`。
   - **对外线协议与 7 绑定零破坏**，正式关闭 RFC-0039 Gap **G-a**（`aimux-ops/src/manifest.rs:246`、`docs/rfc-0039-implementation.md:435`）。
3. **工具（`aimux-web` / `aimux-cli` / `aimux-replay`）**：
   - `tools/aimux-web/src/state.rs:116-117` 删除 `init_recording`/`init_session_store`，`AppState` 持有 `Devtools`，handler 外包 `state.devtools.scope(...)`，`AppState::traced`（`:137`）改用 `wrap_language_model(model, &[state.devtools.trace_middleware(...)], None, None)`。
   - `aimux-cli` 与 `aimux-replay` 同步改为显式 `TraceMiddleware` / `Devtools::scope`。

---

## 7. 无缝承接 RFC-0048（`#270`）

本 RFC 落地（C5a + C5b + C6a）后，`#270` 实现 schema 3 写入侧与传输回放时 **`aimux-provider`、`aimux-provider-utils`、`aimux` 三层零代码改动、零过渡适配**：

| RFC-0048 §3 / §4.1 要求 | 本文承接机制 |
|---|---|
| `callId`、`operation`、`target.model`、`target.modelRef` | `CallStartEvent { call_id, operation, model, target_ref }`；`ops` 从单一 `ModelRef` 转 `CallTargetRef`，`devtools` 存为 `RecordedModelRef` |
| `input: Captured<{ prompt, options }>` 区分 `forbidden: capture-policy` 与 `missing: not-observed` | `on_call_started` 先于 `prepare_prompt`/`transcribe` 下载、`on_call_input` 后于准备；准备失败缺 `on_call_input` 且经 `finish_result` 产出真实 `Error` → `missing: not-observed`；`metadata` 策略不序列化借用输入 → `forbidden: capture-policy` |
| `modelCalls` 含 `seq 0` 与全部子调用，`parent` 无悬空引用且 `exchangeIndex` 严格递增 | `enter_operation` 发射 `(0, 1)`、`run_attempt` 发射后续重试与子调用、`next_attempt()` 复用 `(0, 1)` 计数器消除 `Prepare` 与 attempt 1 的 `"0.1.1"` 冲突 |
| `sessionId`、`sessionStep` | `Devtools` 内由 `SessionTracker` 一次解析并同步写入 `SessionStore`、`Recorder` 与 `active_sessions` |
| 叶子传输交换（原始字节、响应头、有序分块、终态与协议完成分类） | `CallObserver::fetch_observer()` 自动接入 C3 `ObservedFetch`；`aimux-devtools` 写入侧复用 `recording_observer/sse_completion.rs` 分类 `FetchExchangeTerminal` → schema 3 `terminal`（§7.1） |
| `outcome`（`error.name` + `errorDetail` 溯源校验 + `decisionResult`） | `CallFinishEvent` 直接借用 `&AiMuxError` / `&LanguageModelUsage` / `&DecideResult` |
| 完成屏障（`complete` + `transportClosed`） | `on_transport_closed(call_id)` 保证已投递事件严格后置；`JsonlRecorder` 保留 `JSONL_PENDING_MAX` 淘汰与 `flush`/shutdown 兜底应对 drop-newest 队满 |

### 7.1 `FetchExchangeTerminal` + C3 协议完成判定 → schema 3 `terminal` 映射与归属

**问题根因（C3 现网行为）**：`ObservedFetch`（Layer 2）只观察原始 HTTP 字节流与 body 生命周期，因此以下两类**正常完成的调用**都会向 `FetchObserver::on_exchange_finished` 发射 `FetchExchangeTerminal::Abandoned`：
1. **3xx 重定向**：`send_following_redirects` 读取 3xx 响应头与 `Location` 后直接丢弃重定向响应体而不 drain，触发 `ObservedBodyStream::drop` → `Abandoned`；
2. **正常流式完成**：`stream_text` 的 `spawn_stream_pump`（`aimux-core/src/generate_text/stream_step.rs:425-427`）收到 `StreamPart::Finish` 即 `break` 并 drop `ObservedBodyStream`（未再 poll 底层 TCP 流至 `Poll::Ready(None)`），同样触发 `Abandoned`。

C3 的 `RecorderFetchObserver`（`aimux-core/src/recording_observer.rs:240-256`、`:375-377`）引入了 `is_redirect_status(status)` 与 `aimux-core/src/recording_observer/sse_completion.rs:25-60,:197-243`（`SseCompletionTracker` 主体/`is_complete` 与 `inspect_event`，识别 OpenAI `[DONE]`、Anthropic `message_stop`、Responses `response.completed` / `response.incomplete`、Cohere `message-end`、Gemini 非 unspecified `finishReason`/`blockReason` + `usageMetadata`）来区分“协议已完整结束的 `Abandoned`”与“真正中途放弃的 `Abandoned`”。若 `#270` 丢弃该判定而把所有 `Abandoned` 原样写入 schema 3，正常 `stream_text` 与 3xx 重定向在直接 `do_stream` 读穿 `[DONE]` 或读取重定向体时会误报 `ReplayBeyondRecording`，造成 C3 P2 回归。

**Crate 归属**：
- **Layer 2（`aimux-provider-utils`）**：`ObservedFetch` 保持 **100% 协议无关**，只发射原始 `FetchExchangeTerminal::{Eof, Error { kind, message }, Abandoned}`，绝不在传输层解析厂商 SSE 帧。
- **Layer 5（`aimux-devtools`）**：C6a 将 `aimux-core/src/recording_observer.rs` 与 `aimux-core/src/recording_observer/sse_completion.rs` 迁入 `aimux-devtools`；`#270` Step 3 落地 schema 3 时已删除 schema 2 适配层并将 `SseCompletionTracker`、`is_sse_candidate`、`is_redirect_status`、`classify_exchange_terminal` 保留在 `aimux-devtools/src/recording/sse_completion.rs` 中由 schema 3 `RecorderFetchObserver` 直接复用（后续扩展 NDJSON / Bedrock eventstream 等协议完成判定也全部留在 `aimux-devtools`，不改动下层 crate）。

**schema 3 `terminal` 修订（已随 `#270` Step 3 同步修订 RFC-0048 §3 `:121` 与 §5.3 `:284`，位于 `:364` 发版冻结之前）**：

```text
terminal?:
  | { type: "completed", by: "eof" | "protocol-marker" | "redirect" }
  | { type: "error", kind: "connect" | "timeout" | "aborted" | "io" | "other" }
  | { type: "abandoned" }
```

**写入映射、`replayability` 与 `ReplayFetch` 回放行为矩阵**：

| `ObservedFetch` 原始输入 | `response_head` 与 `aimux-devtools` 协议完成判定 | schema 3 `terminal` | `replayability.mock`（RFC-0048 §3 `:141`） | `ReplayFetch` 回放行为（RFC-0048 §5.3 `:284`） |
|---|---|---|---|---|
| `FetchExchangeTerminal::Eof` | 有 `response_head` | `{ "type": "completed", "by": "eof" }` | 允许（需 `complete && transportClosed && !truncated && chunks == captured`） | 返回 `status`/`headers`/已录 `chunks`，随后正常结束（`Poll::Ready(None)`） |
| `FetchExchangeTerminal::Abandoned` | 有 `response_head` 且 `is_redirect_status(status)`（`301\|302\|303\|307\|308`） | `{ "type": "completed", "by": "redirect" }` | 允许（同上） | 返回 3xx `status`/`headers`/已录 `chunks`，随后正常结束（不因后续 drain 误报 `ReplayBeyondRecording`） |
| `FetchExchangeTerminal::Abandoned` | 有 `response_head`、`200..300` 且 `SseCompletionTracker::is_complete()` | `{ "type": "completed", "by": "protocol-marker" }` | 允许（同上） | 返回 `status`/`headers`/已录 `chunks`，随后正常结束（兼容 `stream_text` 与直接 `do_stream` 读至 EOF，防止 C3 P2 回归） |
| `FetchExchangeTerminal::Abandoned` | 有 `response_head`，非 3xx 且 `!SseCompletionTracker::is_complete()`（消费端 `take(N)` 提前 drop、`chunk_ms` 超时中断、或未登记协议如 Bedrock eventstream 在 `Finish` 处断开） | `{ "type": "abandoned" }` | 允许（按 RFC-0048 §3 `:141` 与 §5.3 `:284`，保留早退流与未登记流协议的回放能力；`complete` 仍为 `true`） | 吐完已录 `chunks` 后若调用方继续 poll，返回 `FetchError::Other("ReplayBeyondRecording: …")` 并记 `ReplayError::ReplayBeyondRecording { exchange_id }`（不可重试；回放调用方在同一位置停读则通过） |
| `FetchExchangeTerminal::Abandoned` | **无** `response_head`（请求 future 在响应头前被 `select!`/取消 drop，`recording_observer.rs:274`） | `{ "type": "error", "kind": "aborted" }` | 允许（`chunks: not-applicable`，严格满足 RFC-0048 §3 `:146`“无响应已终结交换只能是 `error` 终态”） | `fetch()` 直接返回 `FetchError::Aborted`（不可重试） |
| `FetchExchangeTerminal::Error { kind, .. }` | 有或无 `response_head` | `{ "type": "error", "kind": "connect"\|"timeout"\|"aborted"\|"io"\|"other" }` | 允许（无 `response_head` 时 `chunks: not-applicable`） | 无响应头时 `fetch()` 直接返回对应 `kind` 的 `FetchError`；有响应头时先吐已录 `chunks` 再吐对应 `FetchError`（保留原可重试性） |

> 注：`ObservedFetch` 仅在收到 `response_head` 之后创建的 `ObservedBodyStream` 上发射 `Eof`；若自定义/合成观察事件出现无 `response_head` 的 `Eof`，写入侧映射为 `{ "type": "error", "kind": "other" }` 以保持 RFC-0048 §3 `:146` 读取不变量。

---

## 8. 减法清单、实施切分与文档同步

### 8.1 删除清单

- 4 个进程全局单例：`RECORDER`、`SESSION_STORE`、`SESSION_INFERER`、`INFER_ENV_CHECKED`，及其注册/查询函数 `init_recording`、`detach_recording_if`、`recorder()`、`init_session_store`、`session_store()`、`init_session_infer`、`session_inferer()`、`resolve_session_id`、全局 `session_calls()` / `list_sessions()`（含 `aimux-core/src/lib.rs:95-98` 根重导出）；
- 公开环境变量 `AIMUX_SESSION_INFER` 与重复计数器 `session::CALL_SEQ`（`aimux` 保留单一 `observation::CALL_SEQ` 供 `StepResult.call_id` (`step_result.rs:225`) 与 `DiagnosticScope` 使用）；
- `TraceLayer`（`aimux-core/src/trace/layer.rs:123`）与 `LanguageModelMiddleware::wrap_model`（`aimux-provider/src/language_model_middleware.rs:26`、`wrap_language_model.rs:27`）；
- `recording::{operation_scope, unrecorded_operation_scope, RecordingOutcomeStream}` 与 5 处手动 `record_transport_closed` 调用；
- `aimux-provider-utils` 的 `tracing-subscriber` 依赖与 `post_to_api.rs:201` 的 `auto_init_from_env()`（C6a 随 `logging` 迁出）；
- `aimux-core/src/generate_text/call.rs:354-364` 与 `generate_text/mod.rs:22` 的 `provider_response_body_preference`（C6a 下沉至 `aimux-provider-utils/src/response_handler.rs`，不留兼容重导出），以及 `aimux-providers` 对 `aimux-core` 的全部依赖边（C6a 清零 `[dependencies]`，C6b 清零 `[dev-dependencies]`）；
- `aimux-ops` 进程全局捕获限制（RFC-0039 Gap G-a）。

### 8.2 实施顺序（严格对齐 RFC-0044 §6，按可独立编译与易审粒度拆分 C5a/C5b 与 C6a/C6b）

| 步骤 | PR 内容 | 依赖 | 备注 |
|---|---|---|---|
| **RFC-0051** | 本文档审定合入 | C3（`e207cddb0`） | 纯设计文档，不含实现代码 |
| **RFC-0044 C5a** | **观测原语、全模态入口接线与不变量测试**：① `aimux-provider-utils` 补 `ScopeCloseGuard`、`inherited_observer_count`、`with_on_close`/`with_operation_observers`（含 `ptr::addr_eq` 去重）、修正 `next_attempt()` 复用 `(seq, 1)` 计数器、拆分纯脱敏与 `AIMUX_LOG_BODY` 至 `redaction.rs` 并加 `tracing::enabled!(TRACE)` 短路；② `aimux-core` 新增 `observation` 模块并接通全部 11 个公开入口（含修复 `generate_video` 并发 batch/poll `seq` 与 `Auxiliary` 下载、补齐 `stream_transcribe` scope）及 `util/retry.rs`（`run_attempt`）；③ 落地 §9.1 Gate 3 的 4 路径 + panic unwind、6 场景组合、全模态 `ModelCallEvent`/`exchangeId` 与无观测者零拷贝测试 | RFC-0051 | **独立编译且既有录制/会话/ops 行为零回归**；暂保留旧 4 全局量、`TraceLayer` 与 `wrap_model`，降低单 PR 评审面 |
| **RFC-0044 C5b** | **去 4 全局量、`TraceMiddleware` 与全消费方切换**：① `aimux-provider` 删 `wrap_model`（`language_model_middleware.rs:26`、`wrap_language_model.rs:27`）；② `aimux-core/src/trace/middleware.rs` 替换 `TraceLayer`，`aimux-core/src/devtools.rs` 新增 `Devtools` / `SessionTracker`，删除 4 全局量、`AIMUX_SESSION_INFER`、`lib.rs:95-98` 旧重导出、`operation_scope`/`RecordingOutcomeStream` 与 5 处手动 `record_transport_closed`；③ `aimux-ops` 落地 per-`Owner` `OwnerDevtools`（关闭 G-a）、`CallTargetRef` 注入、`middleware.create` 关联 `active_sessions`、清理 `ops/recording.rs:2` / `ops/session.rs:141` 旧注释并同步更新 `OpDescriptor::source_symbols`（`ops/handles.rs:350`、`ops/session.rs:72`、`ops/recording.rs:382-393`）与 `ops/tests/recording.rs:58`；④ 同步迁移 4 个 `aimux-providers` `init_recording` 测试（`src/openai/tests/evaluation.rs:757`、`tests/decision_failure_e2e_test.rs:51`、`tests/decision_recording_test.rs`、`tests/runtime_decision_test.rs`）、`aimux-web`/`aimux-cli`/`aimux-replay`、Node/Python 独立 workspace、§8.3 文档（含在 `rfc/0044:243` 回链 RFC-0051）及 §9.1 Gate 5 `v0.7.0` 迁移验证 crate | C5a | 单 PR 改完所有消费方（对齐文档 D31）；`wrap_model` 删除与 `TraceLayer -> TraceMiddleware` 同 PR 保持编译闭环；暂不新建 `aimux-devtools` crate、不搬 `logging` subscriber |
| **RFC-0044 C6a** | **新建 `aimux-devtools`、日志迁出、切断 `aimux-providers` 普通依赖并解锁 `#270`**：① 新建 `aimux-devtools` crate 并登记 `quality/size-budgets.json`（RFC-0043）；② 将 `recording`、`recording_observer`（**含 `recording_observer/sse_completion.rs`**）、`replay`、`decision_replay`、`session`、`trace`、`devtools` 机械搬入 `aimux-devtools`；③ 将 `logging` subscriber 初始化（`AIMUX_LOG` / `AIMUX_LOG_LEVEL` 与 `tracing-subscriber` 依赖）从 `aimux-provider-utils` 一步迁入 `aimux-devtools::logging`，删除 `post_to_api.rs:201` 的 `auto_init_from_env()`，更新 `aimux-ops` 首次 dispatch/`runtime.configure` 与 CLI/Web；④ 切断 `aimux-providers` 对 `aimux-core` 普通依赖与 `aimux-devtools` 全部依赖（§5.4）：下沉 `provider_response_body_preference` 至 `aimux-provider-utils/src/response_handler.rs` 并改 4 处厂商与 `call.rs:376`，迁 `aimux-providers/src/replay.rs` 至 `aimux-ops`，改 `default_providers.rs:12,:462` doc 链接，迁 `test_support/replay.rs:93,:95` `mount_recording` + 5 个录制/回放 provider 测试至 `aimux-ops/tests/`，删除 `aimux-providers/Cargo.toml:19` 的 `[dependencies] aimux-core`；⑤ 同步更新 `aimux-ops` 中指向 `aimux_core` / `aimux_provider_utils::logging` 的 `OpDescriptor::source_symbols`（`runtime.rs:57`、`replay.rs:72,:91`、`trace.rs:230-285`、`handles.rs:350`）并搬移 core 录制/回放/trace/session/logging 集成测试；⑥ 在 `scripts/check_crate_deps.py` 落地规则 7–11 及 `scripts/tests/test_check_crate_deps.py` 单测（§9.1 Gate 1） | C5b | 纯机械搬移，不改运行语义；**合入后立即解锁 `#270`** |
| **RFC-0044 C6b** | **清零 `aimux-providers` `[dev-dependencies] aimux-core`**：将剩余 9 个 `src/*/tests/*.rs` 与 17 个非录制 `tests/*.rs` 迁离 `aimux-core`（对齐 RFC-0044 §3.3 `:217`），删除 `aimux-providers/Cargo.toml:54`，并在 `scripts/check_crate_deps.py` 将规则 9 收紧为禁止 `aimux-providers` 任何依赖类型（含 `dev`）指向 `aimux-core` | C6a | 可与 `#270` 并行推进，不阻塞 `#270` |
| **`#270`（RFC-0048）** | Step 3 已落地 schema 3 写入侧与读取侧（按 §7.1 复用 `recording/sse_completion.rs`，删除 schema 2 与 `rebuild_provider`）；Step 4 落地传输层回放 | C6a | `aimux-provider-utils` 仅增 `ExchangePolicy`；`aimux-provider` / `aimux-core` 零改动 |

### 8.3 文档同步与登记差异（随 C5 / C6 PR 同步更新）

- **公开行为与 Rust API 破坏登记（首个破坏性发布版本：`0.8.0`，待维护者最终确认）**：
  - **版本边界**：`aimux-core 0.7.0` 已发布至 crates.io（如 `arcships/dim` 已锁定 `0.7.0`，且 `v0.7.0` 源码仍导出 session / recording 全局辅助函数）。因此下述移除项**不得**进入任何 `0.7.x` 维护/补丁发布（避免破坏 `^0.7.0` 下游消费者），而是与 RFC-0044 C1–C6 拆 crate 破坏性窗口对齐（注：原 RFC-0044 C7 `aimux-core -> aimux` 改名已取消，保留 `aimux-core`；`ROADMAP.md` 与 `aimux-ops` / 7 语言绑定线协议保持零破坏）；
  - 删除 `AIMUX_SESSION_INFER` 环境变量（改为 `Devtools` / `SessionTracker` 显式配置项，默认关闭）；
  - `tracing-subscriber` 自动初始化（`AIMUX_LOG` / `AIMUX_LOG_LEVEL` / `init_logging`）迁入 `aimux-devtools::logging`（`AIMUX_LOG_BODY` 留在 `aimux-provider-utils::redaction`）；仅依赖 `aimux-providers` / `aimux` 的纯 Rust 宿主需自行初始化 subscriber；
  - 纯 Rust 破坏性删除（`0.8.0` 窗口，不留兼容 re-export）：移除 `aimux-core/src/lib.rs:95-98` 的全局 session API、`recording::{init_recording, detach_recording_if, recorder}`、`trace::TraceLayer` 与 `aimux_provider::LanguageModelMiddleware::wrap_model`；`SessionStore`、`SessionInferer`、`Recorder`、`TraceMiddleware` 与 `Devtools` 于 C6a 起由 `aimux-devtools` 导出。
- **对 RFC-0044 的修订登记**：
  - RFC-0044 §4（`rfc/0044:233`）原称“两个 `CALL_SEQ` 随各自模块去 devtools”，本文修订为：`aimux::observation` 保留单一 `CALL_SEQ`（`StepResult.call_id` (`step_result.rs:225`) 与 `DiagnosticScope` 在无 devtools 时仍需唯一 `call_id`，见 RFC-0050 §2.1），删除重复的 `session::CALL_SEQ`，`TRACE_SEQ` 随 `trace` 迁入 `aimux-devtools`。
  - 随 C5b PR 更新 `rfc/0044-crate-layering-and-dependency-inversion.md:243`，将“等后续 RFC 定稿再做”回链至本文（RFC-0051）；随 C6a PR 更新 RFC-0044 §3.3（`rfc/0044:219`）中 `tests/common/replay.rs:93` 的现行路径说明（`src/test_support/replay.rs:93` 随 5 个录制/回放 provider 测试整体迁至 `aimux-ops/tests/`）。
- **对 RFC-0048 的前置修订登记（已随 `#270` Step 3 写入侧 PR 同步更新 `rfc/0048-recording-schema-3-and-transport-replay.md`）**：
  - RFC-0048 §3（`rfc/0048:121`）与 §5.3（`rfc/0048:284`）：在 schema 3 发版冻结（`rfc/0048:364`）前，将 `terminal` 从 `{ type: "eof" } | { type: "error", ... } | { type: "abandoned" }` 修订为 `{ type: "completed", by: "eof" | "protocol-marker" | "redirect" } | { type: "error", ... } | { type: "abandoned" }`，明确无 `response_head` 的 `Abandoned` 映射为 `{ type: "error", kind: "aborted" }` 以保持 `:146` 读取不变量，且 3 种 `completed` 在 `ReplayFetch` 均以正常 EOF 结束（详见 §7.1）。
- **对齐文档 `docs/aisdk-architecture-alignment.md`**：
  - 覆盖 §3.5（`:655-664`）与 §5（`:1089`）“关闭观测时 session 推断仍执行”：未挂载 `aimux-devtools` 时不执行 session 归组与推断；`aimux-ops` 按 `Owner` 挂载，绑定语义不变。
  - 覆盖 C8（`:219`）与 §3.6（`:713`）的 2026-10-13 修订（“`SessionInferer` 留在 `aimux`”）：`SessionInferer` 与 `SessionStore` 整体归入 `aimux-devtools::SessionTracker`，`aimux` 仅透传 `OperationSettings.session_id`。
  - 更新 §9.1（`:1485`、`:1488`）：`:1485` 改记 `DiagnosticScope` / `CallScope` / seq 分配器已交付（`OperationRuntime` 由 `CallScope` + `DiagnosticScope` 取代），删除 `:1488`（`TraceMiddleware` 取代 `TraceLayer`）；**保留 `:1489`（去 `verdict` 子串匹配 / `AuditMetadataResolver`）待后续 T1/I4 独立 PR 关闭**。
- **RFC-0039 & RFC-0041**：
  - 在 `docs/rfc-0039-implementation.md:435` 与 `aimux-ops/src/manifest.rs:246` 关闭 Gap **G-a**；
  - 更新 `rfc/0041-replay-governance.md:59`（删除“`aimux` 拥有 `SessionInferer` 注册接口”，改为 `aimux-devtools` 的 `SessionTracker` 配置项）。
- **RFC-0014 / RFC-0024 / README / `docs/api/`**：同步删除 `AIMUX_SESSION_INFER` 与全局 `init_recording` / `init_session_store` 示例，补充 `aimux-devtools::logging` 与 `Devtools::scope` 用法。

### 8.4 Rust 宿主升级指南（`0.7.0 → 0.8.0` Migration Guide）

下列对照给出已发布 `v0.7.0` 公开调用面迁至 C6a 建包后最终导入路径的逐项改法（RFC-0044 C7 已取消，调用层 crate 保持 `aimux-core` / `aimux_core`）；`aimux-ops` 与 7 语言绑定无需更改线协议或外部调用方式。

#### 1. 录制接入（`init_recording` → `Devtools::scope`）

```rust
// 0.7.0（进程全局单例）
use aimux_core::recording::{RingRecorder, init_recording};
let ring = Arc::new(RingRecorder::new());
init_recording(Some(ring.clone()));
let res = aimux_core::generate_text(model.as_ref(), "hello", opts).await?;
init_recording(None);

// 0.8.0（显式作用域，并发隔离、无全局状态）
use aimux_devtools::{Devtools, recording::RingRecorder};
let ring = Arc::new(RingRecorder::new());
let devtools = Devtools::builder().recorder(ring.clone()).build();
let res = devtools
    .scope(aimux_core::generate_text(model.as_ref(), "hello", opts))
    .await?;
```

#### 2. 会话归组与前缀推断（`init_session_store` / `AIMUX_SESSION_INFER` → `Devtools::builder().session_store`）

```rust
// 0.7.0（进程全局存储 + 隐藏环境变量或全局开关）
// AIMUX_SESSION_INFER=1
use aimux_core::{SessionStore, init_session_infer, init_session_store, list_sessions, session_calls};
let store = Arc::new(SessionStore::new());
init_session_store(store.clone());
init_session_infer(true);
let _ = aimux_core::generate_text(model.as_ref(), "hello", opts).await?;
let all = list_sessions();
let calls = session_calls("s-1");

// 0.8.0（显式句柄配置，删除 AIMUX_SESSION_INFER；直接查询句柄）
use aimux_devtools::{Devtools, session::SessionStore};
let store = Arc::new(SessionStore::new());
let devtools = Devtools::builder()
    .session_store(store.clone(), /* infer */ true)
    .build();
let _ = devtools
    .scope(aimux_core::generate_text(model.as_ref(), "hello", opts))
    .await?;
let all = store.list_sessions();
let calls = store.session_calls("s-1");
```

说明：未挂载 `Devtools` 时，`aimux_core::generate_text` / `stream_text` 不执行会话归组与前缀推断（`GenerateTextOptions.session_id` 仅作纯字段保留）。同时需要录制与会话归组时，在同一个 `Devtools::builder()` 上链式调用 `.recorder(ring).session_store(store, infer)` 即可自动关联 `(session_id, sessionStep)`。

#### 3. 缓存审计（`TraceLayer` / `wrap_model` → `TraceMiddleware`）

```rust
// 0.7.0（TraceLayer 装饰器）
use aimux_core::trace::{RingTraceStore, TraceLayer};
let trace_store = Arc::new(RingTraceStore::new());
let traced = Arc::new(
    TraceLayer::new(model, trace_store.clone())
        .with_scope_name("openai.chat @ https://custom.example/v1")
        .with_rules_auditor(true),
);

// 0.8.0（标准 LanguageModelMiddleware；经 devtools 构造时自动关联推断 session_id）
use aimux_core::middleware::wrap_language_model;
use aimux_devtools::trace::{RingTraceStore, TraceAuditMode, TraceOptions};
let trace_store = Arc::new(RingTraceStore::new());
let mw = devtools.trace_middleware(TraceOptions {
    store: trace_store.clone(),
    scope_name: Some("openai.chat @ https://custom.example/v1".into()),
    audit_mode: TraceAuditMode::Strict,
    default_session: None,
    audit_family: None,
});
let traced = wrap_language_model(model, &[mw], None, None);
```

说明：不需要 `Devtools` 会话关联时可直接构造 `TraceMiddleware::new(opts)`。曾依赖非上游 `LanguageModelMiddleware::wrap_model` 的自定义中间件，直接改为实现标准的 `wrap_generate` / `wrap_stream`。

#### 4. 日志初始化（`aimux_provider_utils::init_logging` → `aimux_devtools::logging` 或宿主自有 subscriber）

```rust
// 0.7.0（provider-utils 隐式绑定 tracing-subscriber，且在 HTTP 调用时懒读 AIMUX_LOG）
aimux_provider_utils::init_logging("debug");

// 0.8.0 方式 A：接入 aimux-devtools 的宿主显式初始化（支持 AIMUX_LOG / AIMUX_LOG_LEVEL）
aimux_devtools::logging::init_logging("debug");
// 或按环境变量惰性初始化：
aimux_devtools::logging::auto_init_from_env();

// 0.8.0 方式 B：仅依赖 aimux / aimux-providers 的纯 Rust 服务，使用宿主自身 tracing-subscriber
// tracing_subscriber::fmt().with_env_filter("aimux=debug").init();
```

说明：`AIMUX_LOG_BODY=1` 仍留在 `aimux-provider-utils::redaction`，只要宿主 subscriber 启用了 `aimux_provider_utils::http=trace` 即生效。

---

## 9. 验收门禁与不采纳项

### 9.1 验收门禁

1. **按步骤绑定的依赖边与 `tracing-subscriber` 检查（扩展现有 `scripts/check_crate_deps.py`，基于 `cargo metadata` 并同步补充 `scripts/tests/test_check_crate_deps.py` 单测）**：
   - **C5a / C5b 门禁**：C5a 通过 §9.1 第 3 条全部观测原语、多模态与零拷贝测试且既有测试零回归；C5b 满足 `aimux-core` 零 4 全局量与 `AIMUX_SESSION_INFER`、`aimux-provider` 零 `wrap_model`、`aimux-ops` 零全局 attach；
   - **C6a 门禁（在 `scripts/check_crate_deps.py:5-19` 现有规则 1–6 基础上新增规则 7–11）**：
     - **规则 7**：`aimux-core`（原 C7 改名 `aimux` 已取消）的直接与传递依赖（normal/dev/build）均不得包含 `aimux-devtools`；
     - **规则 8**：`aimux-devtools` 的内部工作区依赖（normal/dev/build 及传递闭包）仅允许 `aimux-provider`、`aimux-provider-utils`、`aimux-core`，不得依赖 `aimux-providers`、`aimux-ops`、`aimux-ffi` 或 `tools/*`；
     - **规则 9（C6a 生效，C6b 收紧）**：`aimux-providers` 的非 dev 依赖闭包（normal/build）不得包含 `aimux-core`，且全部依赖类型（normal/dev/build 及传递闭包）不得包含 `aimux-devtools`；**C6b** 合入后将 `aimux-core` 禁令收紧至 normal/dev/build 全量；
     - **规则 10**：四个核心库 crate（`aimux-provider`、`aimux-provider-utils`、`aimux-core`、`aimux-providers`）的非 dev 传递依赖闭包均不得包含 `tracing-subscriber`；
     - **规则 11（扩展现有规则 6 `check_no_core_reexports`）**：L1 禁止兼容重导出检查同步覆盖禁止 `aimux-core` 重导出 `aimux_devtools`，以及禁止 `aimux-devtools` 对下层 crate 做兼容重导出。
2. **全局可变状态检查（RFC-0044 §8 第 2 条，C5b 生效）**：
   - `aimux` 中不存在 `RECORDER`、`SESSION_STORE`、`SESSION_INFERER`、`INFER_ENV_CHECKED` 与 `AIMUX_SESSION_INFER`；仅保留 `observation::CALL_SEQ`（单调原子计数器，无共享业务状态）及允许列表内的上游对等项。
3. **不变量与边界测试矩阵（C5a / C5b 必含；C6a 保留通过并补齐 `provider_response_body_preference` 与 `sse_completion` 回归测试）**：
   - **双侧 happens-before 4 路径 + panic unwind**：验证非流式（含 `prepare_prompt` `?` 失败返 `Error` 而非 `Cancelled`、以及 `select!` 取消）、流式正常完成（泵先退与消费先退两序）、流式提前 `Drop` / `Abort`、以及 provider/泵/消费端 panic unwind 下均满足 H1/H2/H3，且 `Devtools::active_sessions` 为空；验证 `JsonlRecorder` 队满丢弃 `TransportClosed` 时 `JSONL_PENDING_MAX` 淘汰 / `flush` 兜底不泄漏；
   - **6 场景双 task-local 组合测试**：覆盖混挂 `DiagnosticScope([raw])` + `CallScope`、同一外层 `DiagnosticScope([raw])` 下串行两次操作各自独立触发 `CloseGuard`、`with_additional_observer` 共享同一 `FetchObserver` 去重不重复触发、嵌套操作不重复触发 `FetchObserver` 且不泄漏 `target_ref`、内层替换 `CallScope` 不向旧 recorder 泄漏孤立 exchange、`CallScope::none()` 完全静默；
   - **全模态 `ModelCallEvent` 与 `exchangeId` 递增测试**：覆盖 `prepare_prompt` 下载 + attempt 1 模型调用在 `(0, 1)` 下 `exchangeIndex` 连续递增（`0.1.1` → `0.1.2`）、`prepare_prompt` 失败仍含 `(0, 1)` `modelCalls` 条目、`RouterModel`、`MoaModel`、嵌套组合、0-exchange mock、`generate_video` 多 batch 并发 + 轮询 + `Auxiliary` 下载、`stream_transcribe`；
   - **多 `Owner` 隔离与 `TraceMiddleware` 会话关联测试（`aimux-ops`，C5b）**：`Owner::Node(1)` 与 `Owner::Node(2)` 各自 `recorder.attach` / `sessionStore.attach` 并发调用互不串扰，`middleware.create` 早于 `sessionStore.attach` 仍能将推断 `session_id` 写入 `TraceRecord`，`release_owner` 自动解绑回收；
   - **无观测者热路径检查（C5a）**：无 `CallScope` 时 `stream_text` 不包裹 `ObservedTextStream`、`ObservedFetch` 走零拷贝直通；
   - **协议完成分类与 `provider_response_body_preference` 回归（C6a / `#270`）**：C6a 验证 `aimux_provider_utils::scope_response_body_preference` 在 4 个厂商实现（`anthropic`、`bedrock`、`google`、`openai/chat`）下与迁移前等价，且 `aimux-devtools` 内的 `SseCompletionTracker` + `is_redirect_status` 测试全绿；`#270` 按 §7.1 矩阵覆盖全部 6 种 `FetchExchangeTerminal` → schema 3 `terminal` 映射与 `ReplayFetch` 行为（含 `protocol-marker`/`redirect` 正常 EOF、真正 `abandoned` 触发 `ReplayBeyondRecording`、无响应头 `Abandoned` → `error(aborted)`）。
4. **体积与生成物门禁**：C5a / C5b / C6a / C6b 均通过 `cargo run -p aimux-codegen -- --check`、Node/Python workspace 编译与 `quality/size-budgets.json`（RFC-0043）校验。
5. **下游 Rust 消费者迁移验证与绑定线协议零破坏（C5b / C6a 必含）**：构造一个对应已发布 `v0.7.0` 公开调用面（覆盖 `generate_text` / `stream_text`、录制、会话归组与前缀推断、`TraceLayer` 缓存审计、`init_logging` / `AIMUX_LOG`）的小型示例/验证 crate，按 §8.4 `0.7.0 → 0.8.0` 迁移指南改写后编译并端到端运行通过；同时校验 `aimux-ops` 契约测试与 7 语言绑定线协议零破坏（`cargo test -p aimux-ops` 与 `cargo run -p aimux-codegen -- --check`）。

### 9.2 不采纳项

- **不采纳：把 `CallObserver` 设为 `async_trait`**。`CallGuard::drop` 与 `ObservedTextStream::drop` 在 Rust 中严格同步；async 回调会迫使 `Drop` 路径 `tokio::spawn` 孤儿任务破坏 `flush()` 与 H2 顺序，并给每次调用增加 `BoxFuture` 分配（违背 RFC-0050）。未来若需上游 `experimental_telemetry` 异步 integration，可在 `CallObserver` 之上通过有界通道异步桥接，不污染基础原语。
- **不采纳：把 `CallObserver` 下沉进 `aimux-provider-utils`**。`aimux-provider-utils` 属于传输工具层（被全部 48 个厂商依赖），下沉 `OperationSettings` / `DecideOptions` / `LanguageModelUsage` 会破坏五层依赖方向。
- **不采纳：用 `tracing_subscriber::Layer` 承载录制与 Session 归组**。无法借用结构化 Rust 类型、无法按 `Owner` 动态隔离且遮蔽宿主全局 subscriber（§3.1）。
- **不采纳：在 C5/C6 同步改造 30+ 厂商 descriptor 注入 `AuditMetadataResolver`（I4）**。按决策 T1 留独立小 PR，保持 C5/C6 变更面收敛、可审。
