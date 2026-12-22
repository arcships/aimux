//! Call-level and per-file provider options for Parallel Decisions
//! (`parallel-decision-model-options.ts`).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use aimux_provider::AiMuxError;
use aimux_provider::shared::SharedProviderOptions;
use aimux_provider_utils::{optional_field, parse_provider_options};

use super::decision_api::ParallelCitation;

/// The providerOptions namespace of the Parallel package (upstream reads
/// `providerOptions.parallel`, independent of the provider instance name).
pub(crate) const NAMESPACE: &str = "parallel";

/// A Parallel Decisions model id (`ParallelDecisionModelId`): a known catalog
/// id such as `"fast"`, or any string forwarded to Parallel as `mode`.
pub type ParallelDecisionModelId = String;

/// Options of one Parallel Decisions call (`parallelDecisionModelOptions`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelDecisionModelOptions {
    /// Include evidence excerpts in citations. Defaults to true.
    #[serde(default, deserialize_with = "optional_field")]
    pub include_excerpts: Option<bool>,
}

/// Parse the `parallel` namespace of `providerOptions`
/// (`parseProviderOptions({ provider: 'parallel', schema: parallelDecisionModelOptions })`).
pub(crate) fn parse_parallel_decision_options(
    provider_options: Option<&SharedProviderOptions>,
) -> Result<Option<ParallelDecisionModelOptions>, AiMuxError> {
    parse_provider_options(NAMESPACE, provider_options)
}

/// Provider metadata written under `providerMetadata.parallel`
/// (`ParallelDecisionProviderMetadata`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelDecisionProviderMetadata {
    /// Shared evidence for the whole request, without a per-answer mapping.
    pub citations: Vec<ParallelCitation>,
    /// Native confidence, keyed by question id when supplied.
    pub confidence: IndexMap<String, f64>,
    /// The provider's decision identifier.
    pub decision_id: String,
    /// Score level descriptions, keyed by question id.
    pub legend: IndexMap<String, IndexMap<String, String>>,
    /// The execution mode.
    pub mode: String,
}
