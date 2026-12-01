use aimux_provider::provider::ModelLimits;

use crate::model_catalogue::{CatalogueSource, ModelCapabilities, ModelSpec, ModelType};

#[test]
fn model_spec_with_limits_and_caps() {
    let spec = ModelSpec {
        limits: ModelLimits {
            context: Some(128000),
            output: Some(16384),
            ..Default::default()
        },
        capabilities: ModelCapabilities {
            tool_call: true,
            structured_output: true,
            ..Default::default()
        },
        source: CatalogueSource::Anya2a,
        ..Default::default()
    };
    assert_eq!(spec.limits.context, Some(128000));
    assert!(spec.capabilities.tool_call);
}

#[test]
fn model_type_aliases_loose_deserialize() {
    let json = r#"{"type":"image-generation"}"#;
    let m: ModelSpec = serde_json::from_str(json).unwrap();
    assert_eq!(m.r#type, ModelType::ImageGen);

    let json = r#"{"type":"weird"}"#;
    let m: ModelSpec = serde_json::from_str(json).unwrap();
    assert_eq!(m.r#type, ModelType::Other);
}

#[test]
fn empty_json_yields_defaults() {
    let m: ModelSpec = serde_json::from_str("{}").unwrap();
    assert_eq!(m.r#type, ModelType::Chat);
    assert!(!m.capabilities.tool_call);
    assert!(m.reasoning.is_none());
}
