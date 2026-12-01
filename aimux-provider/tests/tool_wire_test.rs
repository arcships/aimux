//! V4 tool types that constrain their JSON beyond its shape.

use aimux_provider::tool::{ProviderTool, Tool, ToolResult};
use aimux_provider::types::NamespacedKind;
use serde_json::json;

/// `LanguageModelV4ProviderTool.id` is `${string}.${string}`
/// (`@ai-sdk/provider@4.0.21
/// src/language-model/v4/language-model-v4-provider-tool.ts:17`).
#[test]
fn a_provider_tool_id_needs_a_namespace() {
    let tool: Tool = serde_json::from_value(json!({
        "type": "provider",
        "id": "anthropic.web_search_20250305",
        "name": "web_search",
        "args": {},
    }))
    .unwrap();
    let Tool::Provider(ProviderTool { id, .. }) = &tool else {
        panic!("expected a provider tool");
    };
    assert_eq!(id, "anthropic.web_search_20250305");
    assert_eq!(
        serde_json::to_value(&tool).unwrap()["id"],
        "anthropic.web_search_20250305"
    );

    let err = serde_json::from_value::<Tool>(json!({
        "type": "provider",
        "id": "web_search",
        "name": "web_search",
        "args": {},
    }))
    .unwrap_err();
    assert!(err.to_string().contains("<provider-id>.<name>"), "{err}");
}

/// The template literal type admits any string containing a `.`, empty
/// segments included.
#[test]
fn a_namespaced_kind_is_any_text_with_a_dot() {
    for kind in ["openai.web_search", "a.b.c", ".", "x.", ".y"] {
        assert_eq!(NamespacedKind::new(kind).unwrap().as_str(), kind);
    }
    for kind in ["", "web_search"] {
        assert!(NamespacedKind::new(kind).is_err(), "{kind:?}");
        assert!(serde_json::from_value::<NamespacedKind>(json!(kind)).is_err());
    }
}

/// `LanguageModelV4ToolResult.result` is `NonNullable<JSONValue>`
/// (`@ai-sdk/provider@4.0.21
/// src/language-model/v4/language-model-v4-tool-result.ts:23`).
#[test]
fn a_tool_result_is_never_null() {
    let result = |value| {
        serde_json::from_value::<ToolResult>(json!({
            "toolCallId": "call-1",
            "toolName": "web_search",
            "result": value,
        }))
    };
    for value in [json!(false), json!(0), json!(""), json!([]), json!({})] {
        assert_eq!(result(value.clone()).unwrap().result, value);
    }
    let err = result(json!(null)).unwrap_err();
    assert!(err.to_string().contains("must not be null"), "{err}");
}
