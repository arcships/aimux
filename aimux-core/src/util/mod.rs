//! Utility modules for call-layer operations (`ai/src/util/`).
//!
//! - `download` — default guarded download builders (`create_download`, `create_default_download_function`)
//! - `retry` — retry policies and backoff loop (`prepare_retries`)
//! - `timeout` — operation, step, first-chunk, and chunk deadlines
//! - `json_repair` / `math` — re-exported below to keep existing `aimux_core::util::*` paths working.

pub use crate::json_repair::{PartialJson, fix_json};
pub use crate::math::{UtilError, cosine_similarity};

pub mod download;
pub(crate) mod merge_objects;
pub mod retry;
pub(crate) mod timeout;

#[cfg(test)]
mod tests;
