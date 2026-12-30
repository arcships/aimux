//! Official TypeSafe System One API (`@ai-sdk/typesafe-ai`) and backwards-compatible Jev alias.

mod decision_api;
mod decision_model;
mod options;
mod provider;

pub use decision_model::{JevDecisionModel, TypeSafeAiDecisionModel};
pub use provider::{
    JevConfig, JevProvider, TypeSafeAiProvider, TypeSafeAiProviderSettings, create_typesafe_ai,
    typesafe_ai,
};
