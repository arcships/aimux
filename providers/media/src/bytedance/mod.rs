//! ByteDance Ark Seedance video and Seedream image generation.
//!
//! [`create_bytedance`] creates media models directly. The built-in
//! `create_provider("bytedance", settings)` also preserves the existing text
//! preset's chat, embeddings, and model discovery.

#[cfg(feature = "bytedance-image")]
mod image_model;
mod options;
mod provider;
#[cfg(feature = "bytedance-video")]
mod video_model;

#[cfg(feature = "bytedance-image")]
pub use image_model::ByteDanceImageModel;
pub use provider::{ByteDanceProvider, ByteDanceProviderSettings, bytedance, create_bytedance};
#[cfg(feature = "bytedance-video")]
pub use video_model::ByteDanceVideoModel;
