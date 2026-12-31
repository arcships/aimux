//! Prodia image and video provider.
//!
//! Aligned with Vercel AI SDK `ProdiaImageModel`
//! (`reference/ai/packages/prodia/src/prodia-image-model.ts`) and
//! `ProdiaVideoModel`
//! (`reference/ai/packages/prodia/src/prodia-video-model.ts`).
//!
//! POST to `/job?price=true`, returns a multipart response with a JSON "job"
//! part and a binary "output" image part.
//!
//! [`create_prodia`] takes [`ProdiaProviderSettings`], validates the base URL, fixes
//! the provider name and returns a [`ProdiaProvider`]. The credential is not read
//! there: it is loaded for every request, from the setting or from `PRODIA_API_KEY`.
//! [`prodia()`] is the default instance; it reads nothing and cannot fail.

#[cfg(feature = "prodia-image")]
mod image_model;
mod provider;
#[cfg(feature = "prodia-video")]
mod video_model;

#[cfg(feature = "prodia-image")]
pub use image_model::ProdiaImageModel;
pub use provider::{ProdiaProvider, ProdiaProviderSettings, create_prodia, prodia};
#[cfg(feature = "prodia-video")]
pub use video_model::ProdiaVideoModel;
