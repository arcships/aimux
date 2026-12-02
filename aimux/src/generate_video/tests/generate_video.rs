use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::super::{PollPacing, downloaded_video_media_type, generate_video};
use aimux_provider::download::Download;
use aimux_provider::error::{AiMuxError, ApiCallError};
use aimux_provider::shared::{SharedHeaders, Warning};
use aimux_provider::video_model::{
    VideoCallOptions, VideoData, VideoModel, VideoOperationStart, VideoOperationStatus,
    VideoPollOptions, VideoResponse, VideoResult,
};

/// `do_status` behavior per call index, cycled through in order.
enum StatusStep {
    RetryableFailure,
    Pending,
    Complete,
}

struct ScriptedVideoModel {
    starts: AtomicU32,
    /// High-water mark of `do_start` calls in flight at once, so a test
    /// can assert batch concurrency without a wall-clock threshold.
    peak_concurrent_starts: AtomicU32,
    in_flight_starts: AtomicU32,
    statuses: AtomicU32,
    script: Vec<StatusStep>,
    start_failures: u32,
    start_idempotency_keys: Mutex<Vec<Option<String>>>,
    status_idempotency_keys: Mutex<Vec<Option<String>>>,
}

impl ScriptedVideoModel {
    fn new(script: Vec<StatusStep>) -> Self {
        Self {
            starts: AtomicU32::new(0),
            peak_concurrent_starts: AtomicU32::new(0),
            in_flight_starts: AtomicU32::new(0),
            statuses: AtomicU32::new(0),
            script,
            start_failures: 0,
            start_idempotency_keys: Mutex::new(Vec::new()),
            status_idempotency_keys: Mutex::new(Vec::new()),
        }
    }

    fn with_start_failures(mut self, failures: u32) -> Self {
        self.start_failures = failures;
        self
    }
}

fn idempotency_key(options: &VideoCallOptions) -> Option<String> {
    options.headers.as_ref().and_then(|headers| {
        headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("idempotency-key"))
            .map(|(_, value)| value.clone())
    })
}

#[async_trait]
impl VideoModel for ScriptedVideoModel {
    fn provider(&self) -> &str {
        "test"
    }

    fn model_id(&self) -> &str {
        "scripted"
    }

    fn max_videos_per_call(&self) -> Option<u32> {
        Some(1)
    }

    async fn do_start(
        &self,
        options: &VideoCallOptions,
    ) -> Result<VideoOperationStart, AiMuxError> {
        let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
        let in_flight = self.in_flight_starts.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_concurrent_starts
            .fetch_max(in_flight, Ordering::SeqCst);
        // Yield so concurrent batches actually overlap here rather than
        // each running to completion on its first poll.
        tokio::task::yield_now().await;
        self.in_flight_starts.fetch_sub(1, Ordering::SeqCst);
        let key = idempotency_key(options);
        self.start_idempotency_keys
            .lock()
            .expect("start key capture lock should not be poisoned")
            .push(key.clone());
        // The Core-minted idempotency key must reach the start request.
        assert!(
            key.is_some(),
            "do_start should receive an idempotency-key header"
        );
        if attempt < self.start_failures {
            return Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                status_code: Some(503),
                is_retryable: true,
                ..ApiCallError::new(
                    "start unavailable",
                    "https://test/start",
                    serde_json::json!({}),
                )
            })));
        }
        Ok(VideoOperationStart {
            operation: serde_json::json!({ "task_id": "t-1" }),
            warnings: vec![Warning::Other {
                message: "from start".to_string(),
            }],
            provider_metadata: None,
            response: VideoResponse::default(),
        })
    }

    async fn do_status(
        &self,
        operation: &serde_json::Value,
        options: &VideoCallOptions,
    ) -> Result<VideoOperationStatus, AiMuxError> {
        assert_eq!(operation["task_id"], "t-1");
        self.status_idempotency_keys
            .lock()
            .expect("status key capture lock should not be poisoned")
            .push(idempotency_key(options));
        let i = self.statuses.fetch_add(1, Ordering::SeqCst) as usize;
        match self.script.get(i).unwrap_or(&StatusStep::Complete) {
            StatusStep::RetryableFailure => Err(AiMuxError::ApiCall(Box::new(ApiCallError {
                status_code: Some(429),
                is_retryable: true,
                ..ApiCallError::new("rate limited", "https://test", serde_json::json!({}))
            }))),
            StatusStep::Pending => Ok(VideoOperationStatus::Pending),
            StatusStep::Complete => Ok(VideoOperationStatus::Completed(VideoResult {
                // A loopback URL: an injected download fetches it, the
                // guarded default download refuses it.
                videos: vec![VideoData::Url {
                    url: "http://127.0.0.1:9/video.mp4".to_string(),
                    media_type: "video/mp4".to_string(),
                }],
                warnings: vec![Warning::Other {
                    message: "from status".to_string(),
                }],
                provider_metadata: None,
                response: VideoResponse::default(),
            })),
        }
    }
}

fn fast_poll_options() -> VideoCallOptions {
    let mut options = VideoCallOptions::new("a cat");
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(2_000),
    });
    options.download = Some(Download::new(|_| async {
        Ok(aimux_provider::download::DownloadedFile {
            data: b"video".to_vec(),
            media_type: None,
        })
    }));
    options
}

/// The core guarantee of the do_start/do_status split: a transient poll
/// failure retries the status check against the same operation and never
/// re-creates the billed task.
///
/// The status retry waits the jittered exponential backoff, anywhere in
/// 0..=2 s, and that wait is bounded by the poll timeout. With the 2 s
/// timeout of `fast_poll_options` on the wall clock, a draw near 2 s
/// timed the generation out on a slow runner. Paused time keeps the test
/// from waiting, and a poll budget above the largest backoff keeps the
/// retry from racing the timeout (that race has its own test,
/// `status_retries_race_the_remaining_poll_timeout`).
#[tokio::test(start_paused = true)]
async fn transient_status_failure_never_restarts_the_task() {
    let model = ScriptedVideoModel::new(vec![
        StatusStep::Pending,
        StatusStep::RetryableFailure,
        StatusStep::Complete,
    ]);
    let mut options = fast_poll_options();
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(60_000),
    });
    let result = generate_video(&model, options).await.unwrap();
    assert_eq!(model.starts.load(Ordering::SeqCst), 1);
    assert_eq!(model.statuses.load(Ordering::SeqCst), 3);
    assert!(
        model
            .status_idempotency_keys
            .lock()
            .unwrap()
            .iter()
            .all(Option::is_none),
        "the Core-minted start key must not be forwarded to status calls"
    );
    assert_eq!(result.videos.len(), 1);
}

// Paused time: the fixed 2s retry delay must not make the test wait.
#[tokio::test(start_paused = true)]
async fn start_retry_reuses_one_idempotency_key() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]).with_start_failures(1);
    let mut options = fast_poll_options();
    options.max_retries = Some(1);

    let result = generate_video(&model, options).await.unwrap();

    assert_eq!(model.starts.load(Ordering::SeqCst), 2);
    assert_eq!(result.videos.len(), 1);
    let keys = model
        .start_idempotency_keys
        .lock()
        .expect("start key capture lock should not be poisoned");
    assert_eq!(keys.len(), 2);
    assert!(keys[0].is_some());
    assert_eq!(keys[0], keys[1]);
    assert_eq!(
        model
            .status_idempotency_keys
            .lock()
            .expect("status key capture lock should not be poisoned")
            .as_slice(),
        &[None]
    );
}

#[tokio::test]
async fn caller_idempotency_key_is_preserved_for_start_and_status() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let mut options = fast_poll_options();
    options
        .headers
        .get_or_insert_with(SharedHeaders::new)
        .insert("Idempotency-Key".to_string(), "caller-key".to_string());

    generate_video(&model, options).await.unwrap();

    assert_eq!(
        model
            .start_idempotency_keys
            .lock()
            .expect("start key capture lock should not be poisoned")
            .as_slice(),
        &[Some("caller-key".to_string())]
    );
    assert_eq!(
        model
            .status_idempotency_keys
            .lock()
            .expect("status key capture lock should not be poisoned")
            .as_slice(),
        &[Some("caller-key".to_string())]
    );
}

#[tokio::test]
async fn start_warnings_precede_completion_warnings() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let result = generate_video(&model, fast_poll_options()).await.unwrap();
    let messages: Vec<String> = result.warnings.iter().map(|w| format!("{w:?}")).collect();
    assert!(messages[0].contains("from start"), "{messages:?}");
    assert!(messages[1].contains("from status"), "{messages:?}");
}

#[tokio::test]
async fn poll_timeout_fails_a_generation_that_never_completes() {
    let model = ScriptedVideoModel::new(vec![]);
    // Script that always reports Pending.
    struct AlwaysPending(ScriptedVideoModel);
    #[async_trait]
    impl VideoModel for AlwaysPending {
        fn provider(&self) -> &str {
            "test"
        }
        fn model_id(&self) -> &str {
            "pending"
        }
        fn max_videos_per_call(&self) -> Option<u32> {
            Some(1)
        }
        async fn do_start(
            &self,
            options: &VideoCallOptions,
        ) -> Result<VideoOperationStart, AiMuxError> {
            self.0.do_start(options).await
        }
        async fn do_status(
            &self,
            _operation: &serde_json::Value,
            _options: &VideoCallOptions,
        ) -> Result<VideoOperationStatus, AiMuxError> {
            Ok(VideoOperationStatus::Pending)
        }
    }
    let model = AlwaysPending(model);
    let mut options = VideoCallOptions::new("a cat");
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(20),
    });
    let error = generate_video(&model, options).await.unwrap_err();
    assert!(
        matches!(error, AiMuxError::Timeout(_)),
        "expected Timeout, got {error:?}"
    );
}

#[tokio::test]
async fn poll_timeout_reached_during_delay_skips_status_call() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let mut options = VideoCallOptions::new("a cat");
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(100),
        timeout_ms: Some(10),
    });

    let error = generate_video(&model, options).await.unwrap_err();

    assert!(matches!(error, AiMuxError::Timeout(_)));
    assert_eq!(model.starts.load(Ordering::SeqCst), 1);
    assert_eq!(model.statuses.load(Ordering::SeqCst), 0);
    assert!(
        model
            .status_idempotency_keys
            .lock()
            .expect("status key capture lock should not be poisoned")
            .is_empty()
    );
}

/// A video model whose status check never answers.
struct HangingStatus(ScriptedVideoModel);

#[async_trait]
impl VideoModel for HangingStatus {
    fn provider(&self) -> &str {
        "test"
    }
    fn model_id(&self) -> &str {
        "hanging"
    }
    fn max_videos_per_call(&self) -> Option<u32> {
        Some(1)
    }
    async fn do_start(
        &self,
        options: &VideoCallOptions,
    ) -> Result<VideoOperationStart, AiMuxError> {
        self.0.do_start(options).await
    }
    async fn do_status(
        &self,
        _operation: &serde_json::Value,
        _options: &VideoCallOptions,
    ) -> Result<VideoOperationStatus, AiMuxError> {
        self.0.statuses.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

/// ai@7.0.127 generate-video/generate-video.ts:586-625: each status
/// check races the time left in the poll budget, and losing the race
/// fails with the polling timeout error (`:547-549`).
#[tokio::test]
async fn a_hanging_status_check_is_bounded_by_the_poll_timeout() {
    let model = HangingStatus(ScriptedVideoModel::new(vec![]));
    let mut options = VideoCallOptions::new("a cat");
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(50),
    });

    let error = tokio::time::timeout(Duration::from_secs(5), generate_video(&model, options))
        .await
        .expect("the poll timeout must end a hanging status check")
        .unwrap_err();

    assert!(
        matches!(&error, AiMuxError::Timeout(message)
            if message == "Video generation timed out after 50ms."),
        "{error:?}"
    );
    assert_eq!(model.0.statuses.load(Ordering::SeqCst), 1);
}

/// The race covers the status retries too (upstream passes the status
/// timeout signal to `prepareRetries`, generate-video.ts:602-605): a
/// retry delay longer than the remaining budget ends with the polling
/// timeout, not after the delay. The failed check asks for a 30 s delay
/// (`retry-after-ms`, honoured exactly below 60 s), so the delay does not
/// depend on the jittered exponential backoff.
#[tokio::test]
async fn status_retries_race_the_remaining_poll_timeout() {
    struct SlowRetries(ScriptedVideoModel);
    #[async_trait]
    impl VideoModel for SlowRetries {
        fn provider(&self) -> &str {
            "test"
        }
        fn model_id(&self) -> &str {
            "slow-retries"
        }
        fn max_videos_per_call(&self) -> Option<u32> {
            Some(1)
        }
        async fn do_start(
            &self,
            options: &VideoCallOptions,
        ) -> Result<VideoOperationStart, AiMuxError> {
            self.0.do_start(options).await
        }
        async fn do_status(
            &self,
            operation: &serde_json::Value,
            options: &VideoCallOptions,
        ) -> Result<VideoOperationStatus, AiMuxError> {
            self.0
                .do_status(operation, options)
                .await
                .map_err(|error| match error {
                    AiMuxError::ApiCall(mut detail) => {
                        detail.response_headers =
                            Some([("retry-after-ms".to_string(), "30000".to_string())].into());
                        AiMuxError::ApiCall(detail)
                    }
                    other => other,
                })
        }
    }
    let model = SlowRetries(ScriptedVideoModel::new(vec![
        StatusStep::RetryableFailure,
        StatusStep::Complete,
    ]));
    let mut options = VideoCallOptions::new("a cat");
    options.poll = Some(VideoPollOptions {
        interval_ms: Some(1),
        timeout_ms: Some(50),
    });

    let error = tokio::time::timeout(Duration::from_secs(5), generate_video(&model, options))
        .await
        .expect("the poll timeout must cut the retry delay short")
        .unwrap_err();

    assert!(matches!(error, AiMuxError::Timeout(_)), "{error:?}");
    assert_eq!(model.0.statuses.load(Ordering::SeqCst), 1);
}

/// Without a `poll` option the AI SDK defaults apply
/// (generate-video.ts:543-544); the model has no poll settings.
#[tokio::test]
async fn url_videos_are_downloaded_with_the_injected_download() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut options = fast_poll_options();
    let recorded = requests.clone();
    options.download = Some(Download::new(
        move |request: aimux_provider::download::DownloadRequest| {
            recorded.lock().unwrap().push(request.url);
            async {
                Ok(aimux_provider::download::DownloadedFile {
                    data: vec![7, 7],
                    media_type: Some("video/webm".into()),
                })
            }
        },
    ));
    let result = generate_video(&model, options).await.unwrap();
    assert_eq!(*requests.lock().unwrap(), ["http://127.0.0.1:9/video.mp4"]);
    // The video's own media type comes first.
    assert!(
        matches!(&result.videos[..], [VideoData::Binary { data, media_type }]
            if *data == [7, 7] && media_type == "video/mp4"),
        "{:?}",
        result.videos
    );
}

/// Without an injected download, the guarded download refuses a
/// loopback URL.
#[tokio::test]
async fn the_default_video_download_is_guarded() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let mut options = fast_poll_options();
    options.download = None;
    let error = generate_video(&model, options).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "download URL targets a non-public address: 127.0.0.1"),
        "{error:?}"
    );
}

#[test]
fn a_downloaded_video_takes_the_first_usable_media_type() {
    assert_eq!(
        downloaded_video_media_type("video/mp4", Some("video/webm")),
        "video/mp4"
    );
    assert_eq!(
        downloaded_video_media_type("application/octet-stream", Some("video/webm")),
        "video/webm"
    );
    assert_eq!(
        downloaded_video_media_type("", Some("video/webm")),
        "video/webm"
    );
    assert_eq!(
        downloaded_video_media_type("", Some("application/octet-stream")),
        "video/mp4"
    );
    assert_eq!(downloaded_video_media_type("", None), "video/mp4");
}

#[test]
fn poll_pacing_defaults_to_the_ai_sdk_values() {
    let pacing = PollPacing::resolve(None);
    assert_eq!(pacing.interval, Duration::from_millis(5_000));
    assert_eq!(pacing.timeout, Duration::from_millis(600_000));

    let pacing = PollPacing::resolve(Some(VideoPollOptions {
        interval_ms: Some(10),
        timeout_ms: None,
    }));
    assert_eq!(pacing.interval, Duration::from_millis(10));
    assert_eq!(pacing.timeout, Duration::from_millis(600_000));
}

#[tokio::test]
async fn n_zero_is_rejected_before_any_network_call() {
    let model = ScriptedVideoModel::new(vec![StatusStep::Complete]);
    let mut options = fast_poll_options();
    options.n = 0;

    let error = generate_video(&model, options).await.unwrap_err();

    assert!(
        matches!(error, AiMuxError::InvalidArgument { .. }),
        "expected InvalidArgument, got {error:?}"
    );
    assert_eq!(
        model.starts.load(Ordering::SeqCst),
        0,
        "n=0 must not start a billed request"
    );
}

#[tokio::test]
async fn n_above_max_per_call_splits_into_concurrent_batches() {
    // `ScriptedVideoModel::max_videos_per_call()` is 1, so n=3 must run
    // three independent start/poll cycles, concurrently, each with its
    // own idempotency key (a batch, not the whole request, is the unit of
    // idempotent replay).
    let model = ScriptedVideoModel::new(vec![]);
    let mut options = fast_poll_options();
    options.n = 3;

    let result = generate_video(&model, options).await.unwrap();

    assert_eq!(model.starts.load(Ordering::SeqCst), 3);
    assert_eq!(result.videos.len(), 3);
    assert_eq!(
        result.warnings.len(),
        6,
        "start + status warnings per batch"
    );
    assert!(
        model.peak_concurrent_starts.load(Ordering::SeqCst) > 1,
        "batches must overlap, not run one after another"
    );
    let keys = model
        .start_idempotency_keys
        .lock()
        .expect("start key capture lock should not be poisoned");
    let unique: std::collections::HashSet<_> = keys.iter().collect();
    assert_eq!(unique.len(), 3, "one key per batch: {keys:?}");
}

#[tokio::test(start_paused = true)]
async fn caller_key_is_distinct_per_batch_and_stable_across_retries_and_replays() {
    let model = ScriptedVideoModel::new(vec![]).with_start_failures(1);
    let mut options = fast_poll_options();
    options.n = 3;
    options
        .headers
        .get_or_insert_with(SharedHeaders::new)
        .insert("Idempotency-Key".into(), "caller-request-1".into());
    generate_video(&model, options.clone()).await.unwrap();
    let unique = {
        let keys = model.start_idempotency_keys.lock().unwrap();
        let unique: std::collections::HashSet<_> = keys.iter().cloned().collect();
        assert_eq!(unique.len(), 3, "distinct batches share keys: {keys:?}");
        assert_eq!(
            keys.len(),
            4,
            "the failed batch must reuse its key on retry"
        );
        unique
    };

    let replay = ScriptedVideoModel::new(vec![]);
    generate_video(&replay, options).await.unwrap();
    let replay_keys = replay.start_idempotency_keys.lock().unwrap();
    assert_eq!(
        replay_keys
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>(),
        unique
    );
}
