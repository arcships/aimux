//! Fal provider (`@ai-sdk/fal`, `src/index.ts`).
//!
//! Aligned with Vercel AI SDK `createFal`, `FalImageModel`,
//! `FalTranscriptionModel`, and `FalVideoModel`
//! (`reference/ai/packages/fal/src/index.ts`).
//!
//! [`create_fal`] takes [`FalProviderSettings`], validates the base URL, fixes
//! the provider name and returns a [`FalProvider`]. The credential is not read
//! there: it is loaded for every request, from the setting or from `FAL_KEY`.
//! [`fal()`] is the default instance; it reads nothing and cannot fail.

mod error;
#[cfg(feature = "fal-image")]
mod image_model;
pub(crate) mod options;
mod provider;
#[cfg(feature = "fal-transcription")]
mod transcription_model;
#[cfg(feature = "fal-video")]
mod video_model;

#[cfg(feature = "fal-image")]
pub use image_model::FalImageModel;
pub use provider::{FalProvider, FalProviderSettings, create_fal, fal};
#[cfg(feature = "fal-transcription")]
pub use transcription_model::FalTranscriptionModel;
#[cfg(feature = "fal-video")]
pub use video_model::FalVideoModel;

#[cfg(test)]
mod tests;
