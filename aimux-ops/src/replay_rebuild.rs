//! Rebuild a recorded `LanguageModel` or `DecisionModel` from a caller-supplied
//! [`aimux_core::provider_registry::ProviderRegistry`] (RFC-0023 P4, RFC-0036 §3.3).

use std::sync::Arc;

use aimux_core::provider_registry::ProviderRegistry;
use aimux_devtools::recording::ProviderRecord;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;

/// Rebuild a decision model using the caller's registered provider configuration.
///
/// # Errors
///
/// Rejects missing identities, missing providers, a provider without
/// decision models (`NoSuchModel`), and a different model provider.
pub fn rebuild_decision_provider(
    p: &ProviderRecord,
    registry: &ProviderRegistry,
) -> Result<Arc<dyn aimux_provider::DecisionModel>, AiMuxError> {
    let provider_id = p.registry_id()?;
    if p.model_id.is_empty() {
        return Err(AiMuxError::invalid_argument(
            "decision replay: empty provider/model identity",
        ));
    }
    let model = registry
        .provider(provider_id)?
        .decision_model(&p.model_id)
        .unwrap_or_else(|| Err(AiMuxError::no_such_model(&p.model_id, "decisionModel")))?;
    if model.provider() != p.provider {
        return Err(AiMuxError::invalid_argument(
            "decision replay: registered model provider differs from recording",
        ));
    }
    Ok(model)
}

/// Rebuild a language model from `ProviderRecord`'s `provider_id` + `model_id`
/// using the caller's registered provider configuration.
///
/// # Errors
///
/// Returns `InvalidArgument` for an empty `provider_id` (a recording written by
/// aimux 0.5 or earlier, see [`ProviderRecord::registry_id`]) or `model_id`, or
/// when the registered provider's language model has a different `provider()`
/// than recorded; returns [`AiMuxError::NoSuchProvider`] when `provider_id` is
/// not registered.
pub fn rebuild_provider(
    p: &ProviderRecord,
    registry: &ProviderRegistry,
) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
    p.registry_id()?;
    if p.model_id.is_empty() {
        return Err(AiMuxError::invalid_argument(
            "mock replay: provider record has empty model_id",
        ));
    }
    let model = registry
        .provider(&p.provider_id)?
        .language_model(&p.model_id)?;
    if model.provider() != p.provider {
        return Err(AiMuxError::invalid_argument(format!(
            "mock replay: the recording was made with `{}` but provider '{}' rebuilds `{}`; \
             pass the model to replay_with_model",
            p.provider,
            p.provider_id,
            model.provider()
        )));
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aimux_core::custom_provider::{CustomProviderOptions, custom_provider};
    use aimux_core::provider_registry::create_provider_registry;
    use aimux_devtools::recording::Recording;
    use aimux_provider::Provider;

    use super::*;

    fn empty_registry() -> ProviderRegistry {
        let provider: Arc<dyn Provider> =
            Arc::new(custom_provider(CustomProviderOptions::default()));
        create_provider_registry(
            BTreeMap::from([("groq".to_owned(), provider)]),
            Default::default(),
        )
    }

    #[test]
    fn empty_model_id_errors() {
        let registry = empty_registry();
        let err = rebuild_provider(&ProviderRecord::new("groq", "groq.chat", ""), &registry)
            .err()
            .unwrap();
        assert!(matches!(err, AiMuxError::InvalidArgument { .. }), "{err}");
    }

    #[test]
    fn a_recording_written_by_aimux_0_5_is_refused_at_rebuild() {
        let line =
            include_str!("../../aimux-devtools/tests/fixtures/master_language_recordings.jsonl")
                .lines()
                .next()
                .unwrap();
        let recording: Recording = serde_json::from_str(line).unwrap();
        let registry = empty_registry();

        let err = rebuild_provider(&recording.provider, &registry)
            .err()
            .unwrap();
        assert!(matches!(err, AiMuxError::InvalidArgument { .. }), "{err}");
        assert!(err.to_string().contains("no provider_id"), "{err}");
        assert!(err.to_string().contains("aimux 0.5"), "{err}");
        let err = rebuild_decision_provider(&recording.provider, &registry)
            .err()
            .unwrap();
        assert!(err.to_string().contains("no provider_id"), "{err}");
    }
}
