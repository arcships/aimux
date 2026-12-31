//! Replicate image and video provider.
//!
//! Aligned with Vercel AI SDK `ReplicateImageModel`
//! (`reference/ai/packages/replicate/src/replicate-image-model.ts`) and
//! `ReplicateVideoModel`
//! (`reference/ai/packages/replicate/src/replicate-video-model.ts`).
//!
//! [`create_replicate`] takes [`ReplicateProviderSettings`], validates the base URL, fixes
//! the provider name and returns a [`ReplicateProvider`]. The credential is not read
//! there: it is loaded for every request, from the setting or from `REPLICATE_API_TOKEN`.
//! [`replicate()`] is the default instance; it reads nothing and cannot fail.

#[cfg(feature = "replicate-image")]
mod image_model;
mod provider;
#[cfg(feature = "replicate-video")]
mod video_model;

#[cfg(feature = "replicate-image")]
pub use image_model::ReplicateImageModel;
pub use provider::{ReplicateProvider, ReplicateProviderSettings, create_replicate, replicate};
#[cfg(feature = "replicate-video")]
pub use video_model::ReplicateVideoModel;
