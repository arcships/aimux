use aimux_provider::shared::SharedProviderOptions;
use serde_json::{Value, json};

use super::super::merge_objects::merge_objects;

// `mergeObjects` (`ai@7.0.127` `util/merge-objects.ts:14-81`): nested
// objects merge, other values and arrays are replaced, base keys keep
// their place and new keys follow in override order.
#[test]
fn merge_objects_deep_merges_like_upstream() {
    let options =
        |value: Value| -> SharedProviderOptions { serde_json::from_value(value).unwrap() };
    let base = options(json!({
        "anthropic": { "cacheControl": { "type": "ephemeral", "ttl": "5m" }, "tags": [1, 2] },
        "openai": { "store": true }
    }));
    let overrides = options(json!({
        "zeta": { "x": 1 },
        "anthropic": { "cacheControl": { "ttl": "1h" }, "tags": [3], "__proto__": { "p": 1 } },
        "constructor": { "c": 1 }
    }));
    let merged = merge_objects(Some(&base), Some(&overrides)).unwrap();
    assert_eq!(
        serde_json::to_string(&merged).unwrap(),
        serde_json::to_string(&json!({
            "anthropic": { "cacheControl": { "type": "ephemeral", "ttl": "1h" }, "tags": [3] },
            "openai": { "store": true },
            "zeta": { "x": 1 }
        }))
        .unwrap()
    );
    assert_eq!(merge_objects(None, Some(&base)), Some(base.clone()));
    assert_eq!(merge_objects(Some(&base), None), Some(base));
    assert_eq!(merge_objects(None, None), None);
}
