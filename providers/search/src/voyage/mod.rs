//! Voyage AI provider.
//!
//! [`create_voyage`] takes [`VoyageProviderSettings`], validates the base URL,
//! fixes the provider name and returns a [`VoyageProvider`]. The API key is not
//! read there; it is loaded in the request headers of every call, from the
//! setting or from `VOYAGE_API_KEY`. [`voyage()`] is the default instance. The
//! AI SDK has no Voyage package; the factory follows the shape of its
//! embedding and reranking vendors.
//!
//! Implements the `EmbeddingModel` trait against the Voyage AI API
//! (`api.voyageai.com/v1/embeddings`).

#[cfg(feature = "voyage-embedding")]
mod embedding;
mod provider;
#[cfg(feature = "voyage-reranking")]
mod reranking;

pub use aimux_provider_utils::provider_support::shared::TransformRequestBody;
#[cfg(feature = "voyage-embedding")]
pub use embedding::VoyageEmbeddingModel;
pub use provider::{VoyageProvider, VoyageProviderSettings, create_voyage, voyage};
#[cfg(feature = "voyage-reranking")]
pub use reranking::VoyageRerankingModel;
