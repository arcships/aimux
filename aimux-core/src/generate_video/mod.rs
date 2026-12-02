use std::time::{Duration, Instant};

use crate::util::download::create_download;
use crate::util::{retry, timeout};
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::shared::{SharedHeaders, SharedProviderMetadata};
use aimux_provider::video_model::{
    VideoCallOptions, VideoData, VideoModel, VideoOperationStatus, VideoPollOptions, VideoResult,
};

/// Default polling pacing matching the AI SDK (`generate-video/generate-video.ts:543-544`).
const DEFAULT_POLL_INTERVAL_MS: u64 = 5_000;
const DEFAULT_POLL_TIMEOUT_MS: u64 = 600_000;

/// Pacing for the Core-owned status poll loop, resolved from
/// [`VideoCallOptions::poll`].
#[derive(Debug, Clone, Copy)]
pub(super) struct PollPacing {
    pub(super) interval: Duration,
    pub(super) timeout: Duration,
    timeout_ms: u64,
}

impl PollPacing {
    pub(super) fn resolve(poll: Option<VideoPollOptions>) -> Self {
        let poll = poll.unwrap_or_default();
        let interval_ms = poll.interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS);
        let timeout_ms = poll.timeout_ms.unwrap_or(DEFAULT_POLL_TIMEOUT_MS);
        Self {
            interval: Duration::from_millis(interval_ms),
            timeout: Duration::from_millis(timeout_ms),
            timeout_ms,
        }
    }

    /// The AI SDK's `pollingTimeoutError` text
    /// (`generate-video/generate-video.ts:547-549`).
    fn timeout_error(&self) -> AiMuxError {
        AiMuxError::Timeout(format!(
            "Video generation timed out after {}ms.",
            self.timeout_ms
        ))
    }
}

/// User-facing video generation with Core-owned retry, polling, batching, and
/// timeout.
///
/// Orchestration (AI SDK `generateVideo`, mirroring `generateImage`'s
/// batching): `options.n` is split into `VideoModel::max_videos_per_call`
/// sized batches, and every batch runs a full, independent `do_start`/poll
/// cycle **concurrently** (the AI SDK batches images/videos via
/// `Promise.all`, not sequentially) — each with its own idempotency key, so a
/// retried batch never collides with another batch's replay. Within a batch,
/// `do_start` is retried as one unit, then `do_status` is polled — each poll
/// retried independently — against that batch's operation reference, so a
/// transient poll failure never re-creates the billed task. Batch results are
/// flattened back in batch order; provider metadata across batches is
/// deep-merged the same way start/completion metadata is within a batch (see
/// `merge_provider_metadata`).
///
/// Every video returned as a URL is then downloaded, in order, with
/// [`VideoCallOptions::download`] and returned as [`VideoData::Binary`], as
/// the AI SDK returns generated files (`generate-video.ts:383-410`). Its
/// media type is the video's own unless that is empty or
/// `application/octet-stream`, else the downloaded one under the same rule,
/// else `video/mp4`; aimux has no byte sniffing in Core, so upstream's
/// `detectMediaType` step is skipped.
///
/// # Errors
///
/// Returns `InvalidArgument` when `options.n == 0` (checked before any
/// network call), or the first batch's provider failure, retry exhaustion,
/// poll or operation timeout, a video download failure, or caller abort —
/// Rust drops the other
/// in-flight batches' futures on the first error, unlike `Promise.all`,
/// which lets sibling settles run to completion; their partial network
/// effects (e.g. an already-started but abandoned batch) are the same
/// either way, since nothing here reconnects to or cancels a provider job.
pub async fn generate_video(
    model: &dyn VideoModel,
    options: VideoCallOptions,
) -> Result<VideoResult, AiMuxError> {
    let timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
    let abort_signal = options.abort_signal.clone();
    let scope = crate::recording::unrecorded_operation_scope(
        "video-model",
        model.provider(),
        model.model_id(),
    );
    timeout::run(
        aimux_provider_utils::DiagnosticScope::scope(Some(scope), start_and_poll(model, options)),
        abort_signal.as_ref(),
        timeout,
    )
    .await
}

async fn start_and_poll(
    model: &dyn VideoModel,
    options: VideoCallOptions,
) -> Result<VideoResult, AiMuxError> {
    if options.n == 0 {
        return Err(AiMuxError::invalid_argument(
            "video generation `n` must be at least 1".to_string(),
        ));
    }

    let abort_signal = options.abort_signal.clone();
    let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());

    let poll = PollPacing::resolve(options.poll);

    // Split `n` into `max_per_call`-sized batches (AI SDK `generateVideo` /
    // `generateImage`): every batch but the last is full-sized, the last one
    // takes the remainder (or a full batch when `n` divides evenly).
    let max_per_call = model.max_videos_per_call().unwrap_or(options.n).max(1);
    let last = options.n.div_ceil(max_per_call) - 1;
    let batches = (0..=last).map(|i| {
        let mut batch_options = options.clone();
        if last > 0
            && let Some(headers) = batch_options.headers.as_mut()
        {
            // Distinct batches must not deduplicate each other. Deriving the
            // suffix from the batch index also keeps caller-key replays stable.
            for (name, key) in headers.iter_mut() {
                if name.eq_ignore_ascii_case("idempotency-key") {
                    *key = format!("{key}:batch:{i}");
                }
            }
        }
        batch_options.n = if i < last {
            max_per_call
        } else {
            match options.n % max_per_call {
                0 => max_per_call,
                remainder => remainder,
            }
        };
        start_and_poll_one_batch(model, batch_options, &retries, poll, abort_signal.clone())
    });

    // `n >= 1` was checked above, so at least one batch ran; the first
    // batch's `response` represents the call for telemetry purposes.
    let mut results = futures::future::try_join_all(batches).await?.into_iter();
    let mut merged = results.next().expect("at least one batch");
    for result in results {
        merged.videos.extend(result.videos);
        merged.warnings.extend(result.warnings);
        merged.provider_metadata =
            merge_provider_metadata(merged.provider_metadata, result.provider_metadata);
    }

    let download = options
        .download
        .clone()
        .unwrap_or_else(|| create_download(None));
    for video in &mut merged.videos {
        if let VideoData::Url { url, media_type } = video {
            let file = download.download(url, abort_signal.as_ref()).await?;
            let media_type = downloaded_video_media_type(media_type, file.media_type.as_deref());
            *video = VideoData::Binary {
                data: file.data,
                media_type,
            };
        }
    }
    Ok(merged)
}

/// The media type of a downloaded video (generate-video.ts:395-406): the
/// video's own, else the downloaded one, else `video/mp4`, skipping empty
/// and `application/octet-stream` values (`isUsableMediaType`).
pub(super) fn downloaded_video_media_type(own: &str, downloaded: Option<&str>) -> String {
    let usable =
        |media_type: &&str| !media_type.is_empty() && *media_type != "application/octet-stream";
    Some(own)
        .filter(usable)
        .or_else(|| downloaded.filter(usable))
        .unwrap_or("video/mp4")
        .to_owned()
}

/// Run one `do_start` + poll cycle for a single provider-sized batch.
///
/// Each batch mints its own idempotency key (AI SDK batching semantics): a
/// batch, not the whole `n`-video request, is the unit of idempotent replay.
///
/// The key aimux mints goes on `do_start` only; `do_status` gets the
/// caller's headers as given. So a caller-supplied `idempotency-key`
/// reaches the status calls too (as `<key>:batch:<i>` when there are
/// several batches), while a minted key never does. This follows the AI
/// SDK, which adds its key to `startCallOptions` alone and passes
/// `callOptions.headers` to `doStatus` (ai@7.0.127
/// `generate-video/generate-video.ts:520-536`, `:582`, `:613`). Tests:
/// `start_retry_reuses_one_idempotency_key`,
/// `caller_idempotency_key_is_preserved_for_start_and_status`.
async fn start_and_poll_one_batch(
    model: &dyn VideoModel,
    options: VideoCallOptions,
    retries: &retry::PreparedRetries,
    poll: PollPacing,
    abort_signal: Option<AbortSignal>,
) -> Result<VideoResult, AiMuxError> {
    // `do_start` is billable: mint one idempotency key per logical start,
    // OUTSIDE the retry closure, so providers that honor this header can
    // deduplicate a replay where the first attempt succeeded but its response
    // was lost. A caller-supplied key wins (AI SDK generate-video parity).
    let mut start_options = options.clone();
    let headers = start_options.headers.get_or_insert_with(SharedHeaders::new);
    if !headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("idempotency-key"))
    {
        headers.insert(
            "idempotency-key".to_string(),
            format!("aimux_vid_{:016x}", rand::random::<u64>()),
        );
    }

    let start = retries.retry(|| model.do_start(&start_options)).await?;

    let poll_started = Instant::now();
    loop {
        let elapsed = poll_started.elapsed();
        if elapsed >= poll.timeout {
            return Err(poll.timeout_error());
        }
        retry::delay(
            poll.interval.min(poll.timeout - elapsed),
            abort_signal.as_ref(),
        )
        .await?;

        let elapsed = poll_started.elapsed();
        if elapsed >= poll.timeout {
            return Err(poll.timeout_error());
        }

        // As the AI SDK does, each status check, retries included, races the
        // time left in the poll budget; when the budget runs out the pending
        // request is dropped (cancelled) and the poll fails with the polling
        // timeout (ai@7.0.127 generate-video/generate-video.ts:586-625).
        let status = tokio::time::timeout(
            poll.timeout - elapsed,
            retries.retry(|| model.do_status(&start.operation, &options)),
        )
        .await
        .map_err(|_| poll.timeout_error())??;
        match status {
            VideoOperationStatus::Pending => {}
            VideoOperationStatus::Completed(mut result) => {
                // Start-call warnings/metadata precede the completion's own.
                let mut warnings = start.warnings;
                warnings.append(&mut result.warnings);
                result.warnings = warnings;
                result.provider_metadata =
                    merge_provider_metadata(start.provider_metadata, result.provider_metadata);
                return Ok(result);
            }
        }
    }
}

/// Merge two phases' provider metadata one level deep.
///
/// A plain `entry().or_insert()` at the provider-key level drops every field
/// the other phase set once both phases report the *same* provider key — e.g.
/// a start call's `job_id` disappearing once the completion call also reports
/// metadata under `x_provider`. Objects under a shared key are unioned
/// instead, with `b` (the later phase) winning a field collision.
fn merge_provider_metadata(
    a: Option<SharedProviderMetadata>,
    b: Option<SharedProviderMetadata>,
) -> Option<SharedProviderMetadata> {
    let Some(mut merged) = a else { return b };
    for (provider, b_obj) in b.into_iter().flatten() {
        merged.entry(provider).or_default().extend(b_obj);
    }
    Some(merged)
}

#[cfg(test)]
mod tests;
