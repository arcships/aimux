//! The `VideoModel` trait — the provider-facing interface for video generation.
//!
//! Aligned with Vercel AI SDK `VideoModelV4`
//! (`reference/ai/packages/provider/src/video-model/v4/`).

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::AbortSignal;
use crate::download::Download;
use crate::error::AiMuxError;
use crate::shared::{
    AspectRatio, SharedHeaders, SharedProviderMetadata, SharedProviderOptions, Size, Warning,
};

/// A video or image file used for video editing or image-to-video generation.
///
/// Aligned with V4 `VideoModelV4File`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum VideoFile {
    /// Inline file data (base64 or binary) with an explicit media type.
    File {
        /// IANA media type, e.g. `"video/mp4"` or `"image/png"`.
        media_type: String,
        /// File data as a base64 string or binary bytes.
        data: VideoFileData,
    },
    /// A URL pointing to the file.
    Url {
        /// The URL of the video or image file.
        url: String,
        /// The media type of the referenced file, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
}

/// File payload for a [`VideoFile::File`]: base64 string or raw bytes.
///
/// The JSON is a base64 string either way, as in the AI SDK's JSON.
#[derive(Debug, Clone, JsonSchema)]
#[schemars(with = "String")]
#[schemars(extend("x-aimux-codec" = "base64"))]
pub enum VideoFileData {
    /// Base64-encoded string.
    Base64(String),
    /// Raw binary bytes.
    Binary(Vec<u8>),
}

crate::wire::base64_wire_enum!(VideoFileData);

/// The role a frame image plays in video generation.
///
/// `VideoModelV4FrameType` (`@ai-sdk/provider@4.0.22`
/// `src/video-model/v4/video-model-v4-frame-image.ts:9`): the values are
/// upstream's literals `'first_frame' | 'last_frame'`, snake_case as there,
/// which `ai@7.0.127` compares against (`generate-video.ts:814`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoFrameType {
    /// The starting frame the model animates from.
    FirstFrame,
    /// The ending frame the model animates towards.
    LastFrame,
}

/// A role-tagged image input for image-to-video and first-last-frame generation.
///
/// Aligned with V4 `VideoModelV4FrameImage`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VideoFrameImage {
    /// The image file used for this frame.
    pub image: VideoFile,
    /// Which frame this image represents.
    pub frame_type: VideoFrameType,
}

/// Generated video data: a URL, base64-encoded string, or binary data.
///
/// Aligned with V4 `VideoModelV4VideoData`. Most providers return URLs due to
/// large file sizes.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum VideoData {
    /// The provider completed delivery to caller-managed storage; no URL or
    /// bytes are available to the SDK.
    Uploaded { media_type: String },
    /// Video available as a URL (most common).
    Url { url: String, media_type: String },
    /// Video as a base64-encoded string.
    Base64 { data: String, media_type: String },
    /// Video as binary data (a base64 string in the JSON).
    Binary {
        #[schemars(with = "String", extend("x-aimux-codec" = "base64"))]
        #[serde(with = "crate::wire::base64_bytes")]
        data: Vec<u8>,
        media_type: String,
    },
}

/// Options passed to [`VideoModel::do_start`] and [`VideoModel::do_status`].
///
/// Aligned with V4 `VideoModelV4CallOptions`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoCallOptions {
    /// Text prompt for the video generation. `None` when not required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,

    /// Number of videos to generate. Default `1`; most models only support
    /// `n = 1` due to computational cost.
    // serde default: typed binding structs omit unset fields, and a missing
    // `n` must mean 1, not a hard deserialization failure at the FFI boundary.
    #[serde(default = "default_video_n")]
    pub n: u32,

    /// Aspect ratio, in `{width}:{height}` format (e.g. `"16:9"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatio>,

    /// Resolution, in `{width}x{height}` format (e.g. `"1280x720"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Size>,

    /// Duration of the video in seconds. Typically 3–10 seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<u32>,

    /// Frames per second. Common values: 24, 30, 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,

    /// Seed for deterministic generation. `None` uses a random seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,

    /// Input image for image-to-video generation (the starting frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<VideoFile>,

    /// Role-tagged image inputs for first-last-frame generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_images: Option<Vec<VideoFrameImage>>,

    /// Reference inputs for reference-to-video generation (images or videos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_references: Option<Vec<VideoFile>>,

    /// Whether the model should generate audio alongside the video.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate_audio: Option<bool>,

    /// Additional provider-specific options, keyed by provider name.
    #[serde(default)]
    pub provider_options: SharedProviderOptions,

    /// Abort signal for cancelling the operation.
    #[serde(skip)]
    pub abort_signal: Option<AbortSignal>,

    /// Maximum number of retries, the AI SDK's `maxRetries`; `Some(0)` disables
    /// retrying. `None` uses 2, the AI SDK default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Poll pacing for the start/status flow, the AI SDK's `generateVideo`
    /// `poll` option. Unset fields use the AI SDK defaults (5000 ms between
    /// status checks, 600000 ms in total).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<VideoPollOptions>,

    /// Per-call operation timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<crate::options::TimeoutConfiguration>,

    /// Additional HTTP headers to send with the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,

    /// The download of the videos a model returns as URLs, the AI SDK's
    /// `generateVideo` `download` option (`generate-video.ts:136`,
    /// `:253-261`). `None` uses the guarded download
    /// (`create_download(None)`, 2 GiB limit).
    ///
    /// Runtime handle; never crosses the JSON boundary.
    #[serde(skip)]
    pub download: Option<Download>,
}

fn default_video_n() -> u32 {
    1
}

impl VideoCallOptions {
    /// Create options with a prompt and `n = 1`, all other fields defaulted.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: Some(prompt.into()),
            n: 1,
            aspect_ratio: None,
            resolution: None,
            duration: None,
            fps: None,
            seed: None,
            image: None,
            frame_images: None,
            input_references: None,
            generate_audio: None,
            provider_options: SharedProviderOptions::new(),
            abort_signal: None,
            max_retries: None,
            poll: None,
            timeout: None,
            headers: None,
            download: None,
        }
    }
}

/// Per-call poll pacing for video generation (AI SDK `generateVideo` `poll`,
/// ai@7.0.127 `generate-video/generate-video.ts:55-80`). The poll settings
/// belong to the operation, as upstream: a video model has none of its own.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoPollOptions {
    /// Delay between consecutive status checks, in milliseconds.
    // `number` on the TypeScript side: the JS bindings pass options through
    // `JSON.stringify`, which throws on BigInt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    /// Maximum total time to wait for completion, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// The final result of a video generation operation.
///
/// Aligned with V4 `VideoModelV4Result`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VideoResult {
    /// Generated videos as URLs, base64 strings, or binary data.
    pub videos: Vec<VideoData>,

    /// Warnings for the call, e.g. unsupported features.
    pub warnings: Vec<Warning>,

    /// Additional provider-specific metadata, keyed by provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<SharedProviderMetadata>,

    /// Response information for telemetry and debugging.
    pub response: VideoResponse,
}

/// Response information for a video generation call.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VideoResponse {
    /// Timestamp for the start of the generated response (`toISOString()` in the JSON).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<crate::timestamp::Timestamp>,
    /// The ID of the model that was used to generate the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Response headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,
}

/// Result of starting an asynchronous video generation via
/// [`VideoModel::do_start`].
///
/// Aligned with V4 `VideoModelV4OperationStartResult`.
#[derive(Debug, Clone)]
pub struct VideoOperationStart {
    /// JSON-serializable opaque reference passed to [`VideoModel::do_status`]
    /// to check the status of the generation (e.g. a task ID or poll URL).
    pub operation: serde_json::Value,

    /// Warnings for the start call, e.g. unsupported features.
    pub warnings: Vec<Warning>,

    /// Additional provider-specific metadata from the start call.
    pub provider_metadata: Option<SharedProviderMetadata>,

    /// Response information for telemetry and debugging.
    pub response: VideoResponse,
}

/// Status of an asynchronous video generation, from [`VideoModel::do_status`].
///
/// Aligned with V4 `VideoModelV4OperationStatusResult`; its `error` arm maps
/// to `Err(AiMuxError)` (a terminally failed task should be non-retryable).
// One value per status poll, matched at once by the poll loop: boxing the
// completed arm would only add an allocation. Insertion-ordered metadata maps
// (`IndexMap`) put `VideoResult` just over clippy's size threshold.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum VideoOperationStatus {
    /// The generation is still in progress; poll again later.
    Pending,
    /// The generation is complete.
    Completed(VideoResult),
}

/// The unified video generation model trait (provider-facing).
///
/// Aligned with V4 `VideoModelV4`'s asynchronous `doStart`/`doStatus` flow.
/// Every current provider API is task-based (create, then poll), so the
/// synchronous `doGenerate` arm is not offered: the polling loop lives in
/// `generate_video`, and each phase is retried independently against the
/// same operation reference.
#[async_trait]
pub trait VideoModel: Send + Sync {
    /// Specification version (always `"v4"`).
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    /// Provider name, e.g. `"fal"`.
    fn provider(&self) -> &str;

    /// Provider-specific model ID, e.g. `"kling-video"`.
    fn model_id(&self) -> &str;

    /// Limit of how many videos can be generated in a single API call.
    ///
    /// `None` means no fixed limit. Most video models only support `1`.
    fn max_videos_per_call(&self) -> Option<u32>;

    /// Start an asynchronous video generation and return an opaque operation
    /// reference for [`Self::do_status`].
    ///
    /// Naming: the `do_` prefix prevents accidental direct usage by users.
    async fn do_start(&self, options: &VideoCallOptions)
    -> Result<VideoOperationStart, AiMuxError>;

    /// Check the status of a generation started with [`Self::do_start`].
    ///
    /// A task that failed server-side should be reported as a non-retryable
    /// `Err`, not `Pending`, so the poll loop stops immediately.
    async fn do_status(
        &self,
        operation: &serde_json::Value,
        options: &VideoCallOptions,
    ) -> Result<VideoOperationStatus, AiMuxError>;
}
