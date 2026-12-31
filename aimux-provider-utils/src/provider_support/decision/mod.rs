//! Shared decision-model support, codecs, runtime endpoints, and candidate scoring.

mod openai_decisions;
mod runtime;
mod scoring;
mod support;
pub mod systemone;

pub use openai_decisions::OpenAIDecisionsModel;
pub use runtime::RuntimeDecisionModel;
pub use support::{
    DecisionConfig, DecisionEndpoint, DecisionProbabilitySource, invalid, response_info,
};
