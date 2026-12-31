//! Ports of the `@ai-sdk/fal` tests (RFC-0045), one module per upstream
//! test file. The speech model has no aimux counterpart (layout.toml).

mod error;
#[cfg(feature = "fal-image")]
mod image_model;
#[cfg(all(feature = "fal-image", feature = "fal-video"))]
mod provider;
#[cfg(feature = "fal-transcription")]
mod transcription_model;
#[cfg(feature = "fal-video")]
mod video_model;
