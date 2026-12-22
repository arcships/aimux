//! Shared decision-model support, codecs, runtime endpoints, and candidate scoring.

pub(crate) mod openai_decisions;
pub(crate) mod runtime;
mod scoring;
pub(crate) mod support;
pub(crate) mod systemone;

pub use support::DecisionProbabilitySource;
