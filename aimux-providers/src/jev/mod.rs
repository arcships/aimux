//! Official TypeSafe System One API (`@ai-sdk/typesafe-ai`) and backwards-compatible Jev alias.

mod decision_model;
mod options;
mod provider;

pub use decision_model::{JevDecisionModel, TypeSafeAiDecisionModel};
pub(crate) use provider::{
    API_KEY_ENV_VAR, BASE_URL_ENV_VAR, DEFAULT_BASE_URL, DEFAULT_ENDPOINT, LEGACY_API_KEY_ENV_VAR,
    create_jev_from_preset,
};
pub use provider::{
    JevConfig, JevProvider, TypeSafeAiProvider, TypeSafeAiProviderSettings, create_typesafe_ai,
    typesafe_ai,
};
