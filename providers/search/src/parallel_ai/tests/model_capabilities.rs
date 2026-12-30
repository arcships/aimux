//! Tests of `parallel_model_capabilities` (`parallel-model-capabilities.ts`).

use serde_json::json;

use crate::parallel_ai::parallel_model_capabilities;

#[test]
fn fast_model_reports_its_decision_capabilities_and_provider_options() {
    assert_eq!(
        parallel_model_capabilities("fast"),
        Some(json!({
            "provider": "parallel",
            "modelId": "fast",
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
                            "description": "Include evidence excerpts in citations. Defaults to true.",
                            "support": true
                        }
                    }
                }
            }
        }))
    );
}

#[test]
fn unknown_model_ids_have_no_catalog_entry() {
    assert_eq!(parallel_model_capabilities("other"), None);
}
