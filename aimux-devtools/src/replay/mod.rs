//! Schema 3 replay set loading, error taxonomy, and live request execution
//! (RFC-0048 §4.3 / §5.1).

mod error;
mod execute;
mod set;

pub use error::ReplayError;
pub use execute::{ReplayOverrides, replay_decision_with_model, replay_with_model};
pub use set::{ExchangeMatcher, ReplayLimits, ReplaySet, Similarity};
