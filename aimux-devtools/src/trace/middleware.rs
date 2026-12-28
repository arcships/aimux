//! `TraceMiddleware` — standard [`LanguageModelMiddleware`] cache-hit probe (RFC-0015 / RFC-0051).
//!
//! Replaces the retired `TraceLayer` model decorator and `wrap_model` escape hatch
//! with standard `wrap_generate` and `wrap_stream` hooks.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::BoxFuture;

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::Usage;

use crate::devtools::ActiveSessions;

use super::hash;
use super::store::{TraceAuditMode, TraceSink};
use super::stream_guard::{
    BoundedSessionTracker, RecordCtx, RequestCtx, TraceRecordingStream, monotonic_origin,
};
use super::verdict::{JudgmentInput, ProviderFamily, Verdict, judge as rule_judge};

/// Pluggable audit engine (`RuleAuditor` is the built-in rules engine).
pub trait CacheAuditor: Send + Sync {
    fn judge(&self, input: &JudgmentInput) -> Verdict;
}

/// Built-in rules engine (RFC-0015 §4.2). Stateless — the strict/shared mode
/// comes from `JudgmentInput.strict`, set by [`TraceMiddleware`].
pub struct RuleAuditor;

impl CacheAuditor for RuleAuditor {
    fn judge(&self, input: &JudgmentInput) -> Verdict {
        rule_judge(input)
    }
}

/// Paired default session id and 32-byte fingerprint scope salt.
#[derive(Debug, Clone)]
pub struct DefaultSession {
    pub session_id: String,
    pub key: [u8; 32],
}

/// Configuration for [`TraceMiddleware`].
pub struct TraceOptions {
    pub store: Arc<dyn TraceSink>,
    pub scope_name: Option<String>,
    pub audit_mode: TraceAuditMode,
    pub default_session: Option<DefaultSession>,
    pub audit_family: Option<ProviderFamily>,
}

impl TraceOptions {
    /// Creates options with a sink, default audit mode (`Off`), and no scope or
    /// family overrides.
    #[must_use]
    pub fn new(store: Arc<dyn TraceSink>) -> Self {
        Self {
            store,
            scope_name: None,
            audit_mode: TraceAuditMode::Off,
            default_session: None,
            audit_family: None,
        }
    }
}

/// Standard [`LanguageModelMiddleware`] implementing RFC-0015 cache-hit tracing.
pub struct TraceMiddleware {
    sink: Arc<dyn TraceSink>,
    auditor: Option<Arc<dyn CacheAuditor>>,
    strict: bool,
    default_session: Option<String>,
    scope_salt: u64,
    scope_name: Option<String>,
    audit_family: Option<ProviderFamily>,
    active_sessions: Option<ActiveSessions>,
    session_tracker: Arc<Mutex<BoundedSessionTracker>>,
}

fn salt_from_key(key: [u8; 32]) -> u64 {
    let mut acc = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in key.chunks(8) {
        let mut word = 0u64;
        for (idx, byte) in chunk.iter().enumerate() {
            word ^= (*byte as u64) << (8 * idx);
        }
        acc = hash::mix(acc ^ word);
    }
    acc
}

impl TraceMiddleware {
    /// Builds a new [`TraceMiddleware`] from [`TraceOptions`].
    #[must_use]
    pub fn new(options: TraceOptions) -> Self {
        let (auditor, strict) = match options.audit_mode {
            TraceAuditMode::Off => (None, false),
            TraceAuditMode::Shared => (Some(Arc::new(RuleAuditor) as Arc<dyn CacheAuditor>), false),
            TraceAuditMode::Strict => (Some(Arc::new(RuleAuditor) as Arc<dyn CacheAuditor>), true),
        };
        let (default_session, scope_salt) = match options.default_session {
            Some(default) => (Some(default.session_id), salt_from_key(default.key)),
            None => (None, hash::mix(0x5eed_5eed ^ u64::from(std::process::id()))),
        };
        Self {
            sink: options.store,
            auditor,
            strict,
            default_session,
            scope_salt,
            scope_name: options.scope_name,
            audit_family: options.audit_family,
            active_sessions: None,
            session_tracker: Arc::new(Mutex::new(BoundedSessionTracker::default())),
        }
    }

    /// Links this middleware to a shared [`ActiveSessions`] lookup table so
    /// inferred `auto-*` sessions from `Devtools` or `OwnerDevtools` are
    /// recorded in [`super::TraceRecord::session_id`].
    #[must_use]
    pub fn with_active_sessions(mut self, active_sessions: ActiveSessions) -> Self {
        self.active_sessions = Some(active_sessions);
        self
    }

    /// Replaces the active [`CacheAuditor`] implementation.
    #[must_use]
    pub fn with_auditor(mut self, auditor: Arc<dyn CacheAuditor>) -> Self {
        self.auditor = Some(auditor);
        self
    }

    /// Captures `call_id` and `session_id` synchronously at middleware entry,
    /// before `do_generate` / `do_stream` executes and before `on_transport_closed`
    /// can evict `call_id` from `active_sessions`.
    fn make_record_ctx(&self, model: &dyn LanguageModel, ttft_ms: Arc<AtomicU64>) -> RecordCtx {
        let call_id = aimux_provider_utils::DiagnosticScope::current()
            .map(|scope| scope.call_id().to_owned());
        let session_id = aimux_core::operation::OperationSettings::current()
            .and_then(|settings| settings.session_id)
            .or_else(|| {
                self.active_sessions
                    .as_ref()
                    .and_then(|active| call_id.as_deref().and_then(|id| active.get(id)))
            })
            .or_else(|| self.default_session.clone());

        let provider = model.provider();
        let model_id = model.model_id();
        let scope_name = self.scope_name.as_deref().unwrap_or(provider);
        let mut scope_bytes = Vec::with_capacity(scope_name.len() + model_id.len());
        scope_bytes.extend_from_slice(scope_name.as_bytes());
        scope_bytes.extend_from_slice(model_id.as_bytes());
        let scope_key = hash::hash64(self.scope_salt, &scope_bytes);

        let sent_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let monotonic_ms = monotonic_origin().elapsed().as_millis() as u64;

        RecordCtx {
            provider: provider.to_owned(),
            model: model_id.to_owned(),
            sink: Arc::clone(&self.sink),
            auditor: self.auditor.clone(),
            strict: self.strict,
            scope_salt: self.scope_salt,
            audit_family: self.audit_family,
            session_tracker: Arc::clone(&self.session_tracker),
            call_id,
            ctx: RequestCtx {
                session_id,
                scope_key,
                sent_at_unix_ms,
                monotonic_ms,
            },
            precomputed_fp: None,
            response_headers: None,
            ttft_ms,
        }
    }
}

#[async_trait]
impl LanguageModelMiddleware for TraceMiddleware {
    async fn wrap_generate<'a, 'b>(
        &self,
        _params: &CallOptions,
        model: &dyn LanguageModel,
        do_generate: &(dyn Fn() -> BoxFuture<'a, Result<GenerateResult, AiMuxError>> + Send + Sync),
        _do_stream: &(dyn Fn() -> BoxFuture<'b, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<GenerateResult, AiMuxError> {
        let mut rec_ctx = self.make_record_ctx(model, Arc::new(AtomicU64::new(u64::MAX)));
        match do_generate().await {
            Ok(result) => {
                let request_id = result
                    .response
                    .as_ref()
                    .and_then(|response| response.id.clone());
                rec_ctx.precomputed_fp = RecordCtx::compute_fp(
                    rec_ctx.scope_salt,
                    result.request.as_ref().and_then(|req| req.body.as_ref()),
                );
                rec_ctx.response_headers = result
                    .response
                    .as_ref()
                    .and_then(|response| response.headers.clone());
                rec_ctx.record(&result.usage, None, request_id);
                Ok(result)
            }
            Err(err) => {
                rec_ctx.record(&Usage::default(), Some(err.to_string()), None);
                Err(err)
            }
        }
    }

    async fn wrap_stream<'a, 'b>(
        &self,
        _params: &CallOptions,
        model: &dyn LanguageModel,
        _do_generate: &(
             dyn Fn() -> BoxFuture<'a, Result<GenerateResult, AiMuxError>> + Send + Sync
         ),
        do_stream: &(dyn Fn() -> BoxFuture<'b, Result<StreamResult, AiMuxError>> + Send + Sync),
    ) -> Result<StreamResult, AiMuxError> {
        let ttft = Arc::new(AtomicU64::new(u64::MAX));
        let mut rec_ctx = self.make_record_ctx(model, Arc::clone(&ttft));
        let result = match do_stream().await {
            Ok(result) => result,
            Err(err) => {
                rec_ctx.record(&Usage::default(), Some(err.to_string()), None);
                return Err(err);
            }
        };

        rec_ctx.precomputed_fp = RecordCtx::compute_fp(
            rec_ctx.scope_salt,
            result.request.as_ref().and_then(|req| req.body.as_ref()),
        );
        rec_ctx.response_headers = result
            .response
            .as_ref()
            .and_then(|response| response.headers.clone());

        let started = Instant::now();
        let observed = result.stream.map(move |item| {
            if ttft.load(Ordering::Relaxed) == u64::MAX {
                let is_model_output = matches!(
                    &item,
                    Ok(StreamPart::TextDelta { .. })
                        | Ok(StreamPart::ReasoningDelta { .. })
                        | Ok(StreamPart::ToolCall(_))
                        | Ok(StreamPart::File(_))
                        | Ok(StreamPart::ReasoningFile(_))
                );
                if is_model_output {
                    ttft.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
            }
            item
        });

        let guarded = TraceRecordingStream {
            inner: observed,
            rec_ctx: Some(rec_ctx),
            error: None,
            recorded: false,
        };

        Ok(StreamResult {
            stream: Box::pin(guarded),
            request: result.request,
            response: result.response,
        })
    }
}
