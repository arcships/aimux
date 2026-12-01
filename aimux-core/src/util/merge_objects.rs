//! Deep-merge helper for provider option maps (`ai/src/util/merge-objects.ts`).

use aimux_provider::shared::{JsonObject, SharedProviderOptions};
use serde_json::Value;

/// Deep-merge two provider option maps as the AI SDK's `mergeObjects` does
/// (`ai` `util/merge-objects.ts:14-81`): a key of `overrides` replaces the
/// one in `base` unless both are objects, which merge recursively; arrays and
/// other values are replaced; a missing side yields the other. Keys keep the
/// order of `base`, then new keys in the order of `overrides`, like the JS
/// object spread. `__proto__`, `constructor` and `prototype` keys of
/// `overrides` are skipped, as upstream skips them.
pub(crate) fn merge_objects(
    base: Option<&SharedProviderOptions>,
    overrides: Option<&SharedProviderOptions>,
) -> Option<SharedProviderOptions> {
    fn merge(base: &mut JsonObject, overrides: &JsonObject) {
        for (key, value) in overrides {
            if matches!(key.as_str(), "__proto__" | "constructor" | "prototype") {
                continue;
            }
            match (base.get_mut(key), value) {
                (Some(Value::Object(base)), Value::Object(overrides)) => merge(base, overrides),
                _ => {
                    base.insert(key.clone(), value.clone());
                }
            }
        }
    }
    match (base, overrides) {
        (None, None) => None,
        (Some(base), None) => Some(base.clone()),
        (None, Some(overrides)) => Some(overrides.clone()),
        (Some(base), Some(overrides)) => {
            let mut result = base.clone();
            for (namespace, value) in overrides {
                if matches!(
                    namespace.as_str(),
                    "__proto__" | "constructor" | "prototype"
                ) {
                    continue;
                }
                match result.get_mut(namespace) {
                    Some(base) => merge(base, value),
                    None => {
                        result.insert(namespace.clone(), value.clone());
                    }
                }
            }
            Some(result)
        }
    }
}
