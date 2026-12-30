//! Endpoint-specific model capabilities for Parallel
//! (`parallel-model-capabilities.ts`).

use serde_json::{Value, json};

use super::model_catalog::{
    PARALLEL_INCLUDE_EXCERPTS_DESCRIPTION, is_known_parallel_decision_model,
};

/// Looks up endpoint-specific metadata for a catalog model
/// (`parallelModelCapabilities`). Unknown model ids have no catalog entry and
/// return `None`, as `getModelCapabilities` does when the catalog has no
/// matching entry (and no `*` wildcard).
#[must_use]
pub fn parallel_model_capabilities(model_id: &str) -> Option<Value> {
    if !is_known_parallel_decision_model(model_id) {
        return None;
    }
    Some(json!({
        "provider": "parallel",
        "modelId": model_id,
        "endpoints": {
            "decision": {
                "operation": "decision",
                "capabilities": {
                    "questionTypes": {
                        "boolean": true,
                        "choice": true,
                        "score": true,
                        "box": false
                    },
                    "inputs": { "image": false },
                    "reasoning": false,
                    "maxOutputTokens": false
                },
                "providerOptions": {
                    "includeExcerpts": {
                        "description": PARALLEL_INCLUDE_EXCERPTS_DESCRIPTION,
                        "support": true
                    }
                }
            }
        }
    }))
}
