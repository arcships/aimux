//! Schema 3 replay set loading, error taxonomy, transport replay session, and
//! live request execution (RFC-0048 §4.2 / §4.3 / §5).

mod canonical_json;
mod error;
mod execute;
mod matcher;
mod multipart;
mod session;
mod set;

pub use error::ReplayError;
pub use execute::{
    ReplayOverrides, replay_decision_with_model, replay_decision_with_model_with_input,
    replay_with_model, replay_with_model_with_input,
};
pub use matcher::EXACT_NORMALIZER_VERSION;
pub use session::{ReplaySession, ReplaySummary, input_has_url_media};
pub use set::{ExchangeMatcher, ReplayLimits, ReplaySet, Similarity};
