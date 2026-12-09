//! The `TranscriptionModel` trait — the provider-facing interface for
//! speech-to-text.
//!
//! Aligned with Vercel AI SDK `TranscriptionModelV4`
//! (`reference/ai/packages/provider/src/transcription-model/v4/`).
//!
//! This is the only non-chat model type with an optional streaming method,
//! [`TranscriptionModel::do_stream`]. As the optional `doStream?` of
//! `TranscriptionModelV4`, a model without it returns `None` (the default);
//! users enter through `stream_transcribe`, which reports such a model as
//! [`AiMuxError::UnsupportedFunctionality`] before any I/O.

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::AbortSignal;
use crate::download::Download;
use crate::error::AiMuxError;
use crate::shared::{SharedHeaders, SharedProviderMetadata, SharedProviderOptions, Warning};

/// Audio input: raw bytes, a base64-encoded string, or a URL.
///
/// The JSON is a string, as in the AI SDK's JSON: base64 for bytes, the URL
/// text for a URL. Reading takes a string that parses as a URL as a URL and
/// any other string as base64 (base64 has no `:`), as a file part's string
/// data is read (ai@7.0.127 `prompt/file-part-data.ts:89-141`).
#[derive(Debug, Clone, JsonSchema)]
#[schemars(with = "String")]
pub enum AudioInput {
    /// Raw binary bytes.
    Binary(Vec<u8>),
    /// A base64-encoded string.
    Base64(String),
    /// A URL that `transcribe` downloads before calling the model, the AI
    /// SDK's `audio: URL` (ai@7.0.127 `transcribe/transcribe.ts:192-196`).
    /// A model takes audio data and never receives a URL.
    Url(String),
}

impl AudioInput {
    /// The error a transcription model returns for an [`AudioInput::Url`]:
    /// only `transcribe` downloads a URL.
    #[must_use]
    pub fn url_error() -> AiMuxError {
        AiMuxError::invalid_argument(
            "a transcription model takes audio data; `transcribe` downloads an audio URL",
        )
    }
}

/// A chunk of audio in a streaming transcription request.
///
/// The JSON is a base64 string either way, as in the AI SDK's JSON.
#[derive(Debug, Clone, JsonSchema)]
#[schemars(with = "String")]
#[schemars(extend("x-aimux-codec" = "base64"))]
pub enum AudioChunk {
    /// Raw binary bytes.
    Binary(Vec<u8>),
    /// A base64-encoded string.
    Base64(String),
}

crate::wire::base64_wire_enum!(AudioChunk);

impl Serialize for AudioInput {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Base64(text) | Self::Url(text) => serializer.serialize_str(text),
            Self::Binary(bytes) => serializer.serialize_str(&crate::wire::encode_base64(bytes)),
        }
    }
}

impl<'de> Deserialize<'de> for AudioInput {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(if url::Url::parse(&text).is_ok() {
            Self::Url(text)
        } else {
            Self::Base64(text)
        })
    }
}

/// A transcript segment with timing information.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionSegment {
    /// The text content of this segment.
    pub text: String,
    /// The start time of this segment in seconds.
    pub start_second: f64,
    /// The end time of this segment in seconds.
    pub end_second: f64,
}

/// Timing detail to request from a transcription model (`word` for word
/// highlighting, `segment` for caption-sized phrases).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionTimestampGranularity {
    Word,
    Segment,
}

/// Options passed to [`TranscriptionModel::do_generate`].
///
/// Aligned with V4 `TranscriptionModelV4CallOptions`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranscriptionCallOptions {
    /// Audio to transcribe: raw bytes, a base64-encoded string, or a URL
    /// that `transcribe` downloads.
    pub audio: AudioInput,

    /// The IANA media type of the audio data, e.g. `"audio/mp3"`. For a URL,
    /// a downloaded `audio/<subtype>` media type replaces it, as the AI SDK
    /// uses the downloaded media type (`transcribe.ts:227-233`).
    pub media_type: String,

    /// Word and segment timings to request. An empty array requests no
    /// additional timing detail; it does not suppress timings returned by
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_granularities: Option<Vec<TranscriptionTimestampGranularity>>,

    /// Additional provider-specific options, keyed by provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<SharedProviderOptions>,

    /// Abort signal for cancelling the operation.
    #[serde(skip)]
    pub abort_signal: Option<AbortSignal>,

    /// Maximum number of retries, the AI SDK's `maxRetries`; `Some(0)` disables
    /// retrying. `None` uses 2, the AI SDK default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Per-call operation timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<crate::options::TimeoutConfiguration>,

    /// Additional HTTP headers to send with the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,

    /// The download of an [`AudioInput::Url`], the AI SDK's `transcribe`
    /// `download` option (`transcribe.ts:56`, `:109-117`). `None` uses the
    /// guarded download (`create_download(None)`, 2 GiB limit).
    ///
    /// Runtime handle; never crosses the JSON boundary.
    #[serde(skip)]
    pub download: Option<Download>,
}

impl TranscriptionCallOptions {
    /// Create options with the given audio and media type.
    pub fn new(audio: AudioInput, media_type: impl Into<String>) -> Self {
        Self {
            audio,
            media_type: media_type.into(),
            timestamp_granularities: None,
            provider_options: None,
            abort_signal: None,
            max_retries: None,
            timeout: None,
            headers: None,
            download: None,
        }
    }
}

/// The result of [`TranscriptionModel::do_generate`].
///
/// Aligned with V4 `TranscriptionModelV4Result`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionResult {
    /// The complete transcribed text from the audio.
    pub text: String,

    /// Transcript segments with timing information.
    pub segments: Vec<TranscriptionSegment>,

    /// Word-level timings reported by the provider, whether requested or
    /// returned by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TranscriptionSegment>>,

    /// The detected language (ISO 639-1 code, e.g. `"en"`), if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,

    /// The total duration of the audio in seconds, if determined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_in_seconds: Option<f64>,

    /// Warnings for the call, e.g. unsupported settings.
    pub warnings: Vec<Warning>,

    /// Optional request information for telemetry and debugging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<TranscriptionRequest>,

    /// Response information for telemetry and debugging.
    pub response: TranscriptionResponse,

    /// Additional provider-specific metadata, keyed by provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<SharedProviderMetadata>,
}

/// Optional request information for a transcription call.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionRequest {
    /// Raw request HTTP body that was sent (JSON stringified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Response information for a transcription call.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionResponse {
    /// Timestamp for the start of the generated response (`toISOString()` in the JSON).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<crate::timestamp::Timestamp>,
    /// The ID of the model that was used to generate the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Response headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,
    /// Response body (opaque JSON).
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(extend("x-aimux-codec" = "presence"))]
    pub body: Option<serde_json::Value>,
}

/// The input audio format for a streaming transcription request.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(deny_unknown_fields)]
pub struct InputAudioFormat {
    /// Audio format type, e.g. `"audio/pcm"`, `"audio/pcmu"`, `"audio/pcma"`.
    pub format_type: String,
    /// Sample rate in Hz. Only applicable for formats that require a rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<u32>,
}

/// Options passed to [`TranscriptionModel::do_stream`].
///
/// Aligned with V4 `TranscriptionModelV4StreamOptions`.
pub struct TranscriptionStreamOptions {
    /// Audio chunks to transcribe (raw bytes or base64-encoded strings).
    pub audio: Pin<Box<dyn Stream<Item = AudioChunk> + Send>>,

    /// The input audio format for the raw audio chunks.
    pub input_audio_format: InputAudioFormat,

    /// Additional provider-specific options, keyed by provider name.
    pub provider_options: Option<SharedProviderOptions>,

    /// Abort signal for cancelling the operation.
    pub abort_signal: Option<AbortSignal>,

    /// Additional HTTP headers for HTTP/WebSocket-based providers.
    pub headers: Option<SharedHeaders>,

    /// When `true`, providers should include raw provider chunks in the
    /// stream.
    pub include_raw_chunks: bool,

    /// Timeout configuration (RFC-0028): `first_chunk_ms` bounds connect +
    /// session establishment, `chunk_ms` the gap between events, `total_ms`
    /// the whole stream. `None` = no timeouts (waits are unbounded apart from
    /// abort).
    pub timeout: Option<crate::options::TimeoutConfiguration>,
}

impl std::fmt::Debug for TranscriptionStreamOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptionStreamOptions")
            .field("input_audio_format", &self.input_audio_format)
            .field("provider_options", &self.provider_options)
            .field("abort_signal", &self.abort_signal)
            .field("headers", &self.headers)
            .field("include_raw_chunks", &self.include_raw_chunks)
            .field("timeout", &self.timeout)
            .field("audio", &"<stream>")
            .finish()
    }
}

/// A single chunk in the stream returned by `do_stream`.
///
/// Aligned with V4 `TranscriptionModelV4StreamPart`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum TranscriptionStreamPart {
    /// Stream start event, carrying warnings.
    StreamStart { warnings: Vec<Warning> },
    /// Append-only transcript delta.
    TranscriptDelta {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<SharedProviderMetadata>,
    },
    /// Non-final transcript text (may be revised by later parts).
    TranscriptPartial {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_second: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_in_seconds: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_index: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<SharedProviderMetadata>,
    },
    /// Final transcript text for a provider-defined segment or utterance.
    TranscriptFinal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_second: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_second: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_index: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<SharedProviderMetadata>,
    },
    /// Response metadata, emitted once available.
    ResponseMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<crate::timestamp::Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        headers: Option<SharedHeaders>,
        #[serde(
            default,
            deserialize_with = "crate::wire::present",
            skip_serializing_if = "Option::is_none"
        )]
        #[schemars(extend("x-aimux-codec" = "presence"))]
        body: Option<serde_json::Value>,
    },
    /// Metadata available after the stream finishes.
    Finish {
        text: String,
        segments: Vec<TranscriptionSegment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_in_seconds: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<SharedProviderMetadata>,
    },
    /// Raw provider chunk (only when `include_raw_chunks` is `true`).
    Raw { raw_value: serde_json::Value },
    /// An error occurred mid-stream.
    Error { error: serde_json::Value },
}

/// The result of [`TranscriptionModel::do_stream`].
///
/// Aligned with V4 `TranscriptionModelV4StreamResult`.
pub struct TranscriptionStreamResult {
    /// The stream of [`TranscriptionStreamPart`] items.
    pub stream: Pin<Box<dyn Stream<Item = Result<TranscriptionStreamPart, AiMuxError>> + Send>>,
    /// Optional request information for debugging.
    pub request: Option<TranscriptionRequest>,
    /// Optional response information.
    pub response: Option<TranscriptionResponse>,
}

impl std::fmt::Debug for TranscriptionStreamResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptionStreamResult")
            .field("request", &self.request)
            .field("response", &self.response)
            .field("stream", &"<stream>")
            .finish()
    }
}

/// The unified transcription (STT) model trait (provider-facing).
///
/// Aligned with V4 `TranscriptionModelV4`.
#[async_trait]
pub trait TranscriptionModel: Send + Sync {
    /// Specification version (always `"v4"`).
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    /// Provider name, e.g. `"openai"`.
    fn provider(&self) -> &str;

    /// Provider-specific model ID, e.g. `"whisper-1"`.
    fn model_id(&self) -> &str;

    /// Generate a transcript.
    ///
    /// Naming: the `do_` prefix prevents accidental direct usage by users.
    async fn do_generate(
        &self,
        options: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError>;

    /// Stream a transcript for live audio: the optional `doStream?` of
    /// `TranscriptionModelV4` (`@ai-sdk/provider@4.0.22
    /// src/transcription-model/v4/transcription-model-v4.ts:44-46`).
    ///
    /// `None` (the default) means the model has no streaming method; a model
    /// that has one returns `Some`, and the future reports its own failures,
    /// such as a model ID that cannot stream.
    fn do_stream(
        &self,
        options: TranscriptionStreamOptions,
    ) -> Option<BoxFuture<'_, Result<TranscriptionStreamResult, AiMuxError>>> {
        let _ = options;
        None
    }
}
