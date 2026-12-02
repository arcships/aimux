//! `TraceLayer` — the probe decorator (RFC-0015 §2/§5.3).
//!
//! Wrap `Arc<dyn LanguageModel>`; generation and streaming are automatically
//! probed: fingerprint (denoised request body) → LCP lookup → judge → sink.
//! No trait changes, no provider changes. The auditor is pluggable and off by
//! default (verdict = `None`, plain passthrough).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Maximum number of active sessions tracked in `TraceLayer::session_tracker`
/// before FIFO eviction of the oldest session state.
const MAX_TRACKED_SESSIONS: usize = 256;

/// Process-unique trace id sequence (trace ids are `trace-{pid}-{mono}-{seq}`).
static TRACE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Process-wide monotonic clock origin — every `TraceLayer` shares it, so
/// TTL comparisons stay in one clock domain even when multiple layers write
/// to the same `RingTraceStore`.
fn monotonic_origin() -> &'static Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now)
}

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use std::pin::Pin;
use std::task::{Context, Poll};

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::Usage;

use super::fingerprint::{BlockChainFingerprint, Chain, Fingerprint, denoised_to_vec};
use super::hash;
use super::record::{TraceRecord, UsageSnapshot};
use super::store::{LcpResult, RingTraceStore, TraceSink};
use super::verdict::{
    JudgmentInput, LcpInput, SessionStats, Verdict, judge as rule_judge, matrix as verdict_matrix,
};

/// The audit engine (pluggable; `RuleAuditor` is the built-in rules engine).
pub trait CacheAuditor: Send + Sync {
    fn judge(&self, input: &JudgmentInput) -> Verdict;
}

/// Built-in rules engine (RFC-0015 §4.2). Stateless — the strict/shared mode
/// comes from `JudgmentInput.strict`, set by the layer.
pub struct RuleAuditor;

impl CacheAuditor for RuleAuditor {
    fn judge(&self, input: &JudgmentInput) -> Verdict {
        rule_judge(input)
    }
}

/// Per-session chain bookkeeping (R-2.2 low-hit warning).
#[derive(Default)]
struct SessionTracker {
    rounds: u32,
    prev_body_len: u64,
}

/// Bounded FIFO tracker for per-session diagnostic stats (`same_session_rounds`
/// and `prefix_stable` fed to rule `R-2.2`). Capped at [`MAX_TRACKED_SESSIONS`]
/// (256): when full, the oldest tracked session is evicted so high-cardinality
/// session IDs cannot grow heap memory without bound. Eviction only resets
/// diagnostic round/stability counters for an evicted session if it later
/// reappears; stored `TraceRecord` entries in `RingTraceStore` are unaffected.
#[derive(Default)]
struct BoundedSessionTracker {
    map: HashMap<String, SessionTracker>,
    order: VecDeque<String>,
    evicted_sessions: u64,
}

impl BoundedSessionTracker {
    fn update(&mut self, sid: &str, lcp_bytes: u64, body_len: u64) -> SessionStats {
        if let Some(t) = self.map.get_mut(sid) {
            let rounds = t.rounds + 1;
            let stable = t.prev_body_len > 0 && lcp_bytes * 100 >= t.prev_body_len * 95;
            t.rounds = rounds;
            t.prev_body_len = body_len;
            return SessionStats {
                same_session_rounds: rounds,
                prefix_stable: stable,
                lcp_gt_1024: lcp_bytes / 4 > 1024,
            };
        }
        while self.map.len() >= MAX_TRACKED_SESSIONS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if self.map.remove(&oldest).is_some() {
                self.evicted_sessions += 1;
            }
        }
        let owned = sid.to_string();
        self.order.push_back(owned.clone());
        self.map.insert(
            owned,
            SessionTracker {
                rounds: 1,
                prev_body_len: body_len,
            },
        );
        SessionStats {
            same_session_rounds: 1,
            prefix_stable: false,
            lcp_gt_1024: lcp_bytes / 4 > 1024,
        }
    }
}

/// The probe decorator. Wrap a model; every call is fingerprinted and
/// recorded to the sink.
pub struct TraceLayer {
    inner: Arc<dyn LanguageModel>,
    sink: Arc<dyn TraceSink>,
    auditor: Option<Arc<dyn CacheAuditor>>,
    /// strict mode (RFC-0015 §4.3); default shared (safe for multi-process
    /// / shared API keys).
    strict: bool,
    /// Default session id when the operation sets no session id.
    default_session: Option<String>,
    /// Scope salt (HMAC-style key for fingerprint scoping).
    scope_salt: u64,
    /// Name the scope key isolates by; `None` uses the model's `provider()`.
    scope_name: Option<String>,
    session_tracker: Arc<Mutex<BoundedSessionTracker>>,
}

/// Request identity computed before dispatch.
struct RequestCtx {
    session_id: Option<String>,
    scope_key: u64,
    sent_at_unix_ms: i64,
    /// Monotonic clock ms — same clock domain as the store's TTL lookups.
    monotonic_ms: u64,
}

/// Clone of the layer's recording state — lives inside the stream closure
/// (the layer itself is borrowed only for the call duration).
struct RecordCtx {
    provider: String,
    model: String,
    sink: Arc<dyn TraceSink>,
    auditor: Option<Arc<dyn CacheAuditor>>,
    strict: bool,
    scope_salt: u64,
    session_tracker: Arc<Mutex<BoundedSessionTracker>>,
    ctx: RequestCtx,
    /// RFC-0023 关联 ID:取自当前的诊断作用域(`DiagnosticScope::current`;缺失时由构造处生成)。
    call_id: Option<String>,
    precomputed_fp: Option<(Fingerprint, Chain)>,
    response_headers: Option<HashMap<String, String>>,
    ttft_ms: Arc<AtomicU64>,
}

impl TraceLayer {
    /// Wrap a model with a sink (records every call).
    pub fn new(inner: Arc<dyn LanguageModel>, sink: Arc<dyn TraceSink>) -> Self {
        Self {
            inner,
            sink,
            auditor: None,
            strict: false,
            default_session: None,
            scope_salt: hash::mix(0x5eed_5eed ^ std::process::id() as u64),
            scope_name: None,
            session_tracker: Arc::new(Mutex::new(BoundedSessionTracker::default())),
        }
    }

    /// Name this layer's trace scope instead of the model's `provider()`.
    ///
    /// The scope key isolates LCP history by (scope name, model id), and the
    /// model carries no endpoint, so two endpoints reached under one provider
    /// name share a scope. A host that calls one provider at several base
    /// URLs gives each endpoint its own name here. Records still report the
    /// model's `provider()`.
    #[must_use]
    pub fn with_scope_name(mut self, name: impl Into<String>) -> Self {
        self.scope_name = Some(name.into());
        self
    }

    /// Default session id (used when the operation sets no session id) +
    /// session key (32-byte HMAC-style salt for fingerprint scoping).
    #[must_use]
    pub fn with_default_session(mut self, session_id: String, key: [u8; 32]) -> Self {
        self.default_session = Some(session_id);
        let mut acc = 0x9e37_79b9_7f4a_7c15u64;
        for chunk in key.chunks(8) {
            let mut w = 0u64;
            for (i, b) in chunk.iter().enumerate() {
                w ^= (*b as u64) << (8 * i);
            }
            acc = hash::mix(acc ^ w);
        }
        self.scope_salt = acc;
        self
    }

    /// Attach an auditor (default: none — verdict stays `None`).
    #[must_use]
    pub fn with_auditor(mut self, auditor: Arc<dyn CacheAuditor>) -> Self {
        self.auditor = Some(auditor);
        self
    }

    /// Convenience: attach the built-in rules auditor in strict/shared mode.
    #[must_use]
    pub fn with_rules_auditor(mut self, strict: bool) -> Self {
        self.strict = strict;
        self.auditor = Some(Arc::new(RuleAuditor));
        self
    }

    fn make_record_ctx(
        &self,
        request_body: Option<&serde_json::Value>,
        response_headers: Option<HashMap<String, String>>,
        ttft_ms: Arc<AtomicU64>,
    ) -> RecordCtx {
        // The explicit session id of the operation the call runs in
        // (`OperationSettings`); the model call options carry none.
        let session_id = crate::operation::OperationSettings::current()
            .and_then(|settings| settings.session_id)
            .or_else(|| self.default_session.clone());
        // B1: scope_key isolates by (scope name, model_id), so two TraceLayers
        // over the same model_id but different providers sharing one
        // RingTraceStore never cross-match their LCP history. The scope name
        // is the model's `provider()` string, which carries the settings-level
        // name, unless the host set one (`with_scope_name`). Two endpoints of
        // one vendor under the same name are NOT isolated: the model reports
        // no base URL, so the host names each endpoint. The default
        // `scope_salt` stays process-level (set in `new` /
        // `with_default_session`).
        let provider = self.inner.provider();
        let model_id = self.inner.model_id();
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
        let precomputed_fp = RecordCtx::compute_fp(self.scope_salt, request_body);
        RecordCtx {
            provider: provider.to_string(),
            model: model_id.to_string(),
            sink: self.sink.clone(),
            auditor: self.auditor.clone(),
            strict: self.strict,
            scope_salt: self.scope_salt,
            session_tracker: self.session_tracker.clone(),
            call_id: aimux_provider_utils::DiagnosticScope::current()
                .map(|scope| scope.call_id().to_owned()),
            ctx: RequestCtx {
                session_id,
                scope_key,
                sent_at_unix_ms,
                monotonic_ms,
            },
            precomputed_fp,
            response_headers,
            ttft_ms,
        }
    }
}

impl RecordCtx {
    /// Compute the denoised block-chain fingerprint from a borrowed request body
    /// without cloning the `serde_json::Value` tree or retaining the body.
    fn compute_fp(
        scope_salt: u64,
        request_body: Option<&serde_json::Value>,
    ) -> Option<(Fingerprint, Chain)> {
        let body = request_body?;
        let bytes = denoised_to_vec(body).ok()?;
        let fp = BlockChainFingerprint::new(super::fingerprint::DEFAULT_BLOCK_SIZE, scope_salt);
        let c = fp.compute(&bytes);
        Some((Fingerprint::from(&c), c))
    }

    fn usage_snapshot(usage: &Usage) -> UsageSnapshot {
        UsageSnapshot {
            input_total: usage.input_tokens.total.map(u64::from),
            input_no_cache: usage.input_tokens.no_cache.map(u64::from),
            cache_read: usage.input_tokens.cache_read.map(u64::from),
            cache_write: usage.input_tokens.cache_write.map(u64::from),
            output_total: usage.output_tokens.total.map(u64::from),
            output_text: usage.output_tokens.text.map(u64::from),
            output_reasoning: usage.output_tokens.reasoning.map(u64::from),
            raw: usage.raw.clone().map(serde_json::Value::Object),
        }
    }

    /// Per-session chain stats for R-2.2 (rounds + prefix stability).
    fn session_stats_for(&self, sid: &str, lcp_bytes: u64, body_len: u64) -> SessionStats {
        let mut tracker = self.session_tracker.lock().unwrap();
        tracker.update(sid, lcp_bytes, body_len)
    }

    fn ring_store(&self) -> Option<&RingTraceStore> {
        self.sink.as_any().downcast_ref::<RingTraceStore>()
    }

    /// LCP lookup against the sink's history (no-op for non-ring sinks).
    fn lookup_lcp(&self, chain: &Chain, ttl_ms: u64) -> (Option<LcpInput>, u64, u64, bool) {
        let Some(store) = self.ring_store() else {
            return (None, 0, 0, false);
        };
        let now_mono = monotonic_origin().elapsed().as_millis() as u64;
        let lcp: LcpResult = store.lookup(self.ctx.scope_key, chain, now_mono, ttl_ms);
        let same_session = lcp
            .matched
            .as_ref()
            .map(|m| m.session.as_deref() == self.ctx.session_id.as_deref())
            .unwrap_or(false);
        let upper = if lcp.matched.is_some() {
            // RFC F3: audit ceiling is the block UPPER bound (j+1)·B.
            (lcp.matched_blocks as u64 + 1) * chain.block_size as u64
        } else {
            0
        };
        let input = lcp.matched.map(|_| LcpInput {
            lcp_bytes: lcp.lcp_bytes,
            lcp_upper_bytes: upper,
            same_session,
            matched_exists: true,
        });
        (input, lcp.lcp_bytes, upper, lcp.candidate_expired)
    }

    /// Build and record the trace for a completed call, moving `precomputed_fp`
    /// rather than cloning `Fingerprint` and `Chain`.
    fn record(mut self, usage: &Usage, error: Option<String>, request_id: Option<String>) {
        let spec = verdict_matrix::for_provider(&self.provider, &self.model);
        let (fingerprint, chain) = match self.precomputed_fp.take() {
            Some((fp, c)) => (fp, c),
            None => (
                Fingerprint {
                    body_hash: String::new(),
                    len_bytes: 0,
                    block_size: 0,
                    block_hashes: Vec::new(),
                    token_estimate: 0,
                },
                Chain {
                    body_hash: 0,
                    len_bytes: 0,
                    block_size: super::fingerprint::DEFAULT_BLOCK_SIZE,
                    block_hashes: Vec::new(),
                },
            ),
        };

        let (lcp_input, lcp_bytes, lcp_upper_bytes, candidate_expired) =
            if error.is_none() && !chain.block_hashes.is_empty() {
                let (li, lb, lu, ce) = self.lookup_lcp(&chain, spec.ttl_ms);
                (li, lb, lu, ce)
            } else {
                (None, 0, 0, false)
            };

        let fallback_sid;
        let sid = match &self.ctx.session_id {
            Some(s) => s.as_str(),
            None => {
                fallback_sid = format!("<scope:{}>", self.ctx.scope_key);
                fallback_sid.as_str()
            }
        };
        let session_stats = self.session_stats_for(sid, lcp_bytes, fingerprint.len_bytes);

        let verdict = if let Some(auditor) = &self.auditor {
            let usage_present = usage.input_tokens.total.is_some();
            let prompt_tokens = usage.input_tokens.total.unwrap_or(0) as u64;
            let claimed = usage.input_tokens.cache_read.unwrap_or(0) as u64;
            let inp = JudgmentInput {
                spec,
                strict: self.strict,
                input_no_cache: usage.input_tokens.no_cache.map(u64::from),
                input_cache_read: usage.input_tokens.cache_read.map(u64::from),
                input_cache_write: usage.input_tokens.cache_write.map(u64::from),
                first: self
                    .ring_store()
                    .map(|s| s.records_in_scope(self.ctx.scope_key) == 0)
                    .unwrap_or(true),
                prompt_tokens,
                prompt_bytes: fingerprint.len_bytes,
                claimed,
                write: usage.input_tokens.cache_write.map(u64::from),
                no_cache: usage.input_tokens.no_cache.map(u64::from),
                hit: usage
                    .raw
                    .as_ref()
                    .and_then(|r| r.get("prompt_cache_hit_tokens"))
                    .and_then(serde_json::Value::as_u64),
                miss: usage
                    .raw
                    .as_ref()
                    .and_then(|r| r.get("prompt_cache_miss_tokens"))
                    .and_then(serde_json::Value::as_u64),
                usage_present,
                response_cache_header_hit: self
                    .response_headers
                    .as_ref()
                    .map(|h| {
                        h.iter().any(|(k, v)| {
                            k.to_ascii_lowercase().contains("cache-status")
                                && v.to_ascii_uppercase().contains("HIT")
                        })
                    })
                    .unwrap_or(false),
                candidate_expired,
                byte_proxy: true, // no tokenizer attached — byte proxy len/4
                // The layer cannot know the deployment topology; route
                // affinity is only guaranteed when the consumer opts in
                // (single node / sticky / global cache).
                route_affinity_known: false,
                lcp: lcp_input,
                system_tokens: 0, // semantic segments are not visible here
                session_stats: Some(session_stats),
            };
            Some(auditor.judge(&inp))
        } else {
            None
        };

        let ttft_ms = self.ttft_ms.load(Ordering::Relaxed);
        let ttft_ms = if ttft_ms == u64::MAX {
            None
        } else {
            Some(ttft_ms)
        };

        // Client-side LCP token upper bound (for aggregation; None when no
        // history matched). Derived from the block upper bound.
        let lcp_token_upper = if lcp_upper_bytes > 0 {
            Some(
                (lcp_upper_bytes.min(fingerprint.len_bytes) / 4)
                    .min(usage.input_tokens.total.unwrap_or(0) as u64),
            )
        } else {
            None
        };

        let call_id = self.call_id.unwrap_or_else(|| {
            format!(
                "trace-{}-{}-{}",
                std::process::id(),
                self.ctx.monotonic_ms,
                TRACE_SEQ.fetch_add(1, Ordering::Relaxed)
            )
        });
        let rec = TraceRecord {
            provider: self.provider,
            model: self.model,
            request_id,
            session_id: self.ctx.session_id,
            call_id,
            sent_at_unix_ms: self.ctx.sent_at_unix_ms,
            monotonic_sent_ms: self.ctx.monotonic_ms,
            lcp_token_upper,
            ttft_ms,
            fingerprint,
            usage: Self::usage_snapshot(usage),
            response_cache_headers: self.response_headers,
            request_cache_hints: None,
            verdict,
            error,
            scope_key: self.ctx.scope_key,
        };
        self.sink.record(rec);
    }
}

/// Drop-guard stream wrapper (F1): ensures the trace is recorded even when the
/// caller drops the stream before completion (`take(N)` / abort / timeout).
/// Mirrors `RecordingOutcomeStream`'s Drop pattern (recording.rs): the previous
/// generator-based record only fired when the stream ran to completion, so
/// early drops silently lost the call. This wrapper records when `Finish`
/// passes (the terminal part: `stream_text` stops polling right after it, so
/// waiting for EOF would trace every completed call as dropped), on a natural
/// EOF without `Finish`, or — via `Drop` — when the caller abandons the stream
/// mid-flight.
struct TraceRecordingStream<S> {
    inner: S,
    rec_ctx: Option<RecordCtx>,
    /// The first error (`Error` part / transport `Err`) observed so far.
    error: Option<String>,
    /// Whether the terminal record has been emitted (idempotent guard).
    recorded: bool,
}

impl<S> TraceRecordingStream<S> {
    /// Emit the trace record exactly once (idempotent across EOF / terminal /
    /// Drop). `rec_ctx` is consumed so a later `Drop` is a no-op.
    fn record_now(&mut self, usage: Usage, error: Option<String>) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        if let Some(ctx) = self.rec_ctx.take() {
            ctx.record(&usage, error, None);
        }
    }
}

impl<S> Stream for TraceRecordingStream<S>
where
    S: Stream<Item = Result<StreamPart, AiMuxError>> + Unpin,
{
    type Item = Result<StreamPart, AiMuxError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(part))) => {
                match &part {
                    StreamPart::Finish { usage, .. } => {
                        let error = this.error.take();
                        this.record_now(usage.clone(), error);
                    }
                    StreamPart::Error { error: e } => {
                        this.error.get_or_insert_with(|| e.to_string());
                    }
                    _ => {}
                }
                Poll::Ready(Some(Ok(part)))
            }
            Poll::Ready(Some(Err(e))) => {
                this.error.get_or_insert_with(|| e.to_string());
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                // A natural end without `Finish`: no usage was reported.
                let error = this.error.take();
                this.record_now(Usage::default(), error);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S> Drop for TraceRecordingStream<S> {
    fn drop(&mut self) {
        if !self.recorded {
            // Caller dropped before completion — record what was observed with
            // a non-success marker so the call is not silently lost (F1).
            let error = self
                .error
                .take()
                .or_else(|| Some("stream dropped before completion".into()));
            self.record_now(Usage::default(), error);
        }
    }
}

#[async_trait]
impl LanguageModel for TraceLayer {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    async fn supported_urls(&self) -> aimux_provider::language_model::SupportedUrls {
        self.inner.supported_urls().await
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let ctx = self.make_record_ctx(None, None, Arc::new(AtomicU64::new(u64::MAX)));
        match self.inner.do_generate(options).await {
            Ok(result) => {
                let request_id = result
                    .response
                    .as_ref()
                    .and_then(|response| response.id.clone());
                let mut rec_ctx = ctx;
                rec_ctx.precomputed_fp = RecordCtx::compute_fp(
                    rec_ctx.scope_salt,
                    result
                        .request
                        .as_ref()
                        .and_then(|request| request.body.as_ref()),
                );
                rec_ctx.response_headers = result
                    .response
                    .as_ref()
                    .and_then(|response| response.headers.clone());
                rec_ctx.record(&result.usage, None, request_id);
                Ok(result)
            }
            Err(e) => {
                // Failures are part of the session too.
                ctx.record(&Usage::default(), Some(e.to_string()), None);
                Err(e)
            }
        }
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let ttft = Arc::new(AtomicU64::new(u64::MAX));
        let ctx = self.make_record_ctx(None, None, ttft.clone());
        let result = match self.inner.do_stream(options).await {
            Ok(r) => r,
            Err(e) => {
                ctx.record(&Usage::default(), Some(e.to_string()), None);
                return Err(e);
            }
        };

        let precomputed_fp = RecordCtx::compute_fp(
            ctx.scope_salt,
            result
                .request
                .as_ref()
                .and_then(|request| request.body.as_ref()),
        );
        let rec_ctx = RecordCtx {
            precomputed_fp,
            response_headers: result
                .response
                .as_ref()
                .and_then(|response| response.headers.clone()),
            ..ctx
        };
        let ttft_obs = ttft.clone();
        let started = Instant::now();

        // Wrap the stream: observe TTFT on the first MODEL-OUTPUT part
        // (TextDelta / Reasoning / ToolCall — not StreamStart or meta).
        let observed = result.stream.map(move |item| {
            if ttft_obs.load(Ordering::Relaxed) == u64::MAX {
                let is_model_output = matches!(
                    &item,
                    Ok(StreamPart::TextDelta { .. })
                        | Ok(StreamPart::ReasoningDelta { .. })
                        | Ok(StreamPart::ToolCall(_))
                        | Ok(StreamPart::File(_))
                        | Ok(StreamPart::ReasoningFile(_))
                );
                if is_model_output {
                    ttft_obs.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
            }
            item
        });

        // F1: wrap with a Drop-guard stream so the trace is recorded even when
        // the caller drops the stream before completion (take(N) / abort /
        // timeout). The generator-only record previously lost such calls.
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Model(&'static str);

    #[async_trait]
    impl LanguageModel for Model {
        fn provider(&self) -> &str {
            self.0
        }

        fn model_id(&self) -> &str {
            "m"
        }

        async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            unreachable!("not called")
        }

        async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
            unreachable!("not called")
        }
    }

    fn scope_key(layer: &TraceLayer) -> u64 {
        let ctx = layer.make_record_ctx(None, None, Arc::new(AtomicU64::new(0)));
        ctx.ctx.scope_key
    }

    /// B18 (#232): the scope key isolates by provider name and model, so two
    /// endpoints under one provider name share a scope unless the host names
    /// each one. Records keep the model's provider.
    #[test]
    fn a_scope_name_separates_endpoints_of_one_provider() {
        let sink: Arc<dyn TraceSink> = Arc::new(RingTraceStore::new());
        let layer = |provider| TraceLayer::new(Arc::new(Model(provider)), sink.clone());

        let first = scope_key(&layer("openai.chat"));
        assert_eq!(first, scope_key(&layer("openai.chat")));
        assert_ne!(first, scope_key(&layer("deepseek.chat")));

        let named = layer("openai.chat").with_scope_name("openai.chat @ http://a/v1");
        assert_ne!(first, scope_key(&named));
        let other = layer("openai.chat").with_scope_name("openai.chat @ http://b/v1");
        assert_ne!(scope_key(&named), scope_key(&other));
        assert_eq!(
            scope_key(&named),
            scope_key(&layer("openai.chat").with_scope_name("openai.chat @ http://a/v1"))
        );

        let ctx = named.make_record_ctx(None, None, Arc::new(AtomicU64::new(0)));
        assert_eq!(ctx.provider, "openai.chat");
    }

    #[test]
    fn bounded_session_tracker_evicts_oldest_at_257_sessions() {
        let mut tracker = BoundedSessionTracker::default();
        for i in 0..MAX_TRACKED_SESSIONS {
            let sid = format!("session-{i}");
            let stats = tracker.update(&sid, 0, 1_000);
            assert_eq!(stats.same_session_rounds, 1);
            assert!(!stats.prefix_stable);
        }
        assert_eq!(tracker.map.len(), MAX_TRACKED_SESSIONS);
        assert_eq!(tracker.evicted_sessions, 0);

        // Inserting the 257th distinct session evicts session-0 (FIFO).
        let stats_256 = tracker.update("session-256", 0, 1_000);
        assert_eq!(stats_256.same_session_rounds, 1);
        assert_eq!(tracker.map.len(), MAX_TRACKED_SESSIONS);
        assert_eq!(tracker.evicted_sessions, 1);
        assert!(!tracker.map.contains_key("session-0"));
        assert!(tracker.map.contains_key("session-1"));

        // session-1 is still tracked and advances to round 2 with prefix_stable=true.
        let stats_1 = tracker.update("session-1", 960, 1_200);
        assert_eq!(stats_1.same_session_rounds, 2);
        assert!(stats_1.prefix_stable);

        // Re-visiting evicted session-0 starts fresh at round 1 (diagnostic reset only).
        let stats_0 = tracker.update("session-0", 960, 1_200);
        assert_eq!(stats_0.same_session_rounds, 1);
        assert!(!stats_0.prefix_stable);
        assert_eq!(tracker.map.len(), MAX_TRACKED_SESSIONS);
        assert_eq!(tracker.evicted_sessions, 2);
    }
}
