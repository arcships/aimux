//! Per-call trace recording state, bounded session tracker, and Drop-guard stream
//! for [`super::TraceMiddleware`].

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use futures::Stream;

use aimux_provider::error::AiMuxError;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::Usage;

use super::fingerprint::{BlockChainFingerprint, Chain, Fingerprint, denoised_to_vec};
use super::middleware::CacheAuditor;
use super::record::{TraceRecord, UsageSnapshot};
use super::store::{LcpResult, RingTraceStore, TraceSink};
use super::verdict::{
    JudgmentInput, LcpInput, ProviderFamily, SessionStats, matrix as verdict_matrix,
};

/// Maximum number of active `(scope_key, session_id)` pairs tracked in
/// [`BoundedSessionTracker`] before FIFO eviction.
pub(super) const MAX_TRACKED_SESSIONS: usize = 256;

/// Process-unique fallback trace id sequence (`trace-{pid}-{mono}-{seq}`).
static TRACE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Process-wide monotonic clock origin shared by all `TraceMiddleware`
/// instances so TTL comparisons stay in one clock domain across a shared
/// [`RingTraceStore`].
pub(super) fn monotonic_origin() -> &'static Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now)
}

#[derive(Default)]
struct SessionChainState {
    rounds: u32,
    prev_body_len: u64,
}

/// Bounded FIFO tracker for per-`(scope_key, session_id)` diagnostic stats
/// (`same_session_rounds` and `prefix_stable` fed to rule `R-2.2`).
///
/// Keying by `(scope_key, sid)` prevents one `Arc<TraceMiddleware>` shared
/// across multiple models via `wrap_provider` from mixing rounds or body
/// lengths between distinct models under the same `session_id`.
#[derive(Default)]
pub(super) struct BoundedSessionTracker {
    map: HashMap<(u64, String), SessionChainState>,
    order: VecDeque<(u64, String)>,
    evicted_sessions: u64,
}

impl BoundedSessionTracker {
    pub(super) fn update(
        &mut self,
        scope_key: u64,
        sid: &str,
        lcp_bytes: u64,
        body_len: u64,
    ) -> SessionStats {
        let key = (scope_key, sid.to_owned());
        if let Some(state) = self.map.get_mut(&key) {
            let rounds = state.rounds + 1;
            let stable = state.prev_body_len > 0 && lcp_bytes * 100 >= state.prev_body_len * 95;
            state.rounds = rounds;
            state.prev_body_len = body_len;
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
        self.order.push_back(key.clone());
        self.map.insert(
            key,
            SessionChainState {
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

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(super) fn evicted_sessions(&self) -> u64 {
        self.evicted_sessions
    }

    #[cfg(test)]
    pub(super) fn contains_key(&self, scope_key: u64, sid: &str) -> bool {
        self.map.contains_key(&(scope_key, sid.to_owned()))
    }
}

pub(super) struct RequestCtx {
    pub(super) session_id: Option<String>,
    pub(super) scope_key: u64,
    pub(super) sent_at_unix_ms: i64,
    pub(super) monotonic_ms: u64,
}

pub(super) struct RecordCtx {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) sink: Arc<dyn TraceSink>,
    pub(super) auditor: Option<Arc<dyn CacheAuditor>>,
    pub(super) strict: bool,
    pub(super) scope_salt: u64,
    pub(super) audit_family: Option<ProviderFamily>,
    pub(super) session_tracker: Arc<Mutex<BoundedSessionTracker>>,
    pub(super) ctx: RequestCtx,
    pub(super) call_id: Option<String>,
    pub(super) precomputed_fp: Option<(Fingerprint, Chain)>,
    pub(super) response_headers: Option<HashMap<String, String>>,
    pub(super) ttft_ms: Arc<AtomicU64>,
}

impl RecordCtx {
    pub(super) fn compute_fp(
        scope_salt: u64,
        request_body: Option<&serde_json::Value>,
    ) -> Option<(Fingerprint, Chain)> {
        let body = request_body?;
        let bytes = denoised_to_vec(body).ok()?;
        let fp = BlockChainFingerprint::new(super::fingerprint::DEFAULT_BLOCK_SIZE, scope_salt);
        let chain = fp.compute(&bytes);
        Some((Fingerprint::from(&chain), chain))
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

    fn session_stats_for(&self, sid: &str, lcp_bytes: u64, body_len: u64) -> SessionStats {
        let mut tracker = self
            .session_tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        tracker.update(self.ctx.scope_key, sid, lcp_bytes, body_len)
    }

    fn ring_store(&self) -> Option<&RingTraceStore> {
        self.sink.as_any().downcast_ref::<RingTraceStore>()
    }

    fn lookup_lcp(&self, chain: &Chain, ttl_ms: u64) -> (Option<LcpInput>, u64, u64, bool) {
        let Some(store) = self.ring_store() else {
            return (None, 0, 0, false);
        };
        let now_mono = monotonic_origin().elapsed().as_millis() as u64;
        let lcp: LcpResult = store.lookup(self.ctx.scope_key, chain, now_mono, ttl_ms);
        let same_session = lcp
            .matched
            .as_ref()
            .is_some_and(|matched| matched.session.as_deref() == self.ctx.session_id.as_deref());
        let upper = if lcp.matched.is_some() {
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

    pub(super) fn record(
        mut self,
        usage: &Usage,
        error: Option<String>,
        request_id: Option<String>,
    ) {
        let spec = match self.audit_family {
            Some(family) => verdict_matrix::for_family(family, &self.model),
            None => verdict_matrix::for_provider(&self.provider, &self.model),
        };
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
                self.lookup_lcp(&chain, spec.ttl_ms)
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

        let verdict = self.auditor.as_ref().map(|auditor| {
            let usage_present = usage.input_tokens.total.is_some();
            let prompt_tokens = u64::from(usage.input_tokens.total.unwrap_or(0));
            let claimed = u64::from(usage.input_tokens.cache_read.unwrap_or(0));
            let input = JudgmentInput {
                spec,
                strict: self.strict,
                input_no_cache: usage.input_tokens.no_cache.map(u64::from),
                input_cache_read: usage.input_tokens.cache_read.map(u64::from),
                input_cache_write: usage.input_tokens.cache_write.map(u64::from),
                first: self
                    .ring_store()
                    .is_none_or(|store| store.records_in_scope(self.ctx.scope_key) == 0),
                prompt_tokens,
                prompt_bytes: fingerprint.len_bytes,
                claimed,
                write: usage.input_tokens.cache_write.map(u64::from),
                no_cache: usage.input_tokens.no_cache.map(u64::from),
                hit: usage
                    .raw
                    .as_ref()
                    .and_then(|raw| raw.get("prompt_cache_hit_tokens"))
                    .and_then(serde_json::Value::as_u64),
                miss: usage
                    .raw
                    .as_ref()
                    .and_then(|raw| raw.get("prompt_cache_miss_tokens"))
                    .and_then(serde_json::Value::as_u64),
                usage_present,
                response_cache_header_hit: self.response_headers.as_ref().is_some_and(|headers| {
                    headers.iter().any(|(k, v)| {
                        k.to_ascii_lowercase().contains("cache-status")
                            && v.to_ascii_uppercase().contains("HIT")
                    })
                }),
                candidate_expired,
                byte_proxy: true,
                route_affinity_known: false,
                lcp: lcp_input,
                system_tokens: 0,
                session_stats: Some(session_stats),
            };
            auditor.judge(&input)
        });

        let ttft_raw = self.ttft_ms.load(Ordering::Relaxed);
        let ttft_ms = (ttft_raw != u64::MAX).then_some(ttft_raw);

        let lcp_token_upper = if lcp_upper_bytes > 0 {
            Some(
                (lcp_upper_bytes.min(fingerprint.len_bytes) / 4)
                    .min(u64::from(usage.input_tokens.total.unwrap_or(0))),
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

        self.sink.record(TraceRecord {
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
        });
    }
}

pub(super) struct TraceRecordingStream<S> {
    pub(super) inner: S,
    pub(super) rec_ctx: Option<RecordCtx>,
    pub(super) error: Option<String>,
    pub(super) recorded: bool,
}

impl<S> TraceRecordingStream<S> {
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
                    StreamPart::Error { error } => {
                        this.error.get_or_insert_with(|| error.to_string());
                    }
                    _ => {}
                }
                Poll::Ready(Some(Ok(part)))
            }
            Poll::Ready(Some(Err(err))) => {
                this.error.get_or_insert_with(|| err.to_string());
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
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
            let error = self
                .error
                .take()
                .or_else(|| Some("stream dropped before completion".to_owned()));
            self.record_now(Usage::default(), error);
        }
    }
}
