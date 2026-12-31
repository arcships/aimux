//! Keenable provider — search modality only.
//!
//! Implements the `SearchModel` trait against the Keenable Search API
//! (`POST https://api.keenable.ai/v1/search`). The key is sent in the
//! `X-API-Key` header and read from `KEENABLE_API_KEY`.
//!
//! [`create_keenable`] takes [`KeenableProviderSettings`], validates the base URL,
//! fixes the provider name and returns a [`KeenableProvider`]. The credential is
//! not read there: it is loaded for every request, from the setting or from
//! `KEENABLE_API_KEY`. [`keenable()`] is the default instance; it reads nothing
//! and cannot fail.

mod provider;
mod search_model;

pub(crate) use provider::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};
pub use provider::{KeenableProvider, KeenableProviderSettings, create_keenable, keenable};
pub use search_model::KeenableSearchModel;
