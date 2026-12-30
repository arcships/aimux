//! Parallel model catalog (`parallel-model-catalog.ts`).

use aimux_provider::decision_model::DecisionQuestionType;

/// Documented Parallel decision modes (`parallelDecisionModelIds`).
pub const PARALLEL_DECISION_MODEL_IDS: &[&str] = &["fast"];

/// Question types Parallel Decisions can answer
/// (`parallelSupportedQuestionTypes`): box questions are unsupported.
pub const PARALLEL_SUPPORTED_QUESTION_TYPES: &[DecisionQuestionType] = &[
    DecisionQuestionType::Boolean,
    DecisionQuestionType::Choice,
    DecisionQuestionType::Score,
];

/// Description of the `includeExcerpts` decision provider option
/// (`parallelProviderOptions.decision.includeExcerpts`).
pub const PARALLEL_INCLUDE_EXCERPTS_DESCRIPTION: &str =
    "Include evidence excerpts in citations. Defaults to true.";

/// Whether `model_id` is a model listed in the catalog (an unknown id is
/// forwarded to Parallel but has no catalog capability entry).
#[must_use]
pub(crate) fn is_known_parallel_decision_model(model_id: &str) -> bool {
    PARALLEL_DECISION_MODEL_IDS.contains(&model_id)
}
