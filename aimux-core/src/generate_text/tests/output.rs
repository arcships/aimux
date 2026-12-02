use serde_json::json;

use super::super::output::*;
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::options::ResponseFormat;

fn object_output() -> Output {
    Output::Object {
        schema: json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"],
        }),
        name: Some("person".into()),
        description: None,
    }
}

/// output.ts `text()`: response format `{type: 'text'}`, output is the text.
#[test]
fn text_output_is_the_text() {
    let output = Output::Text {};
    assert!(matches!(output.response_format(), ResponseFormat::Text));
    assert_eq!(output.parse_complete_output("hi").unwrap(), json!("hi"));
}

/// output.ts `object()`: the schema, name and description go into the
/// response format; the text must parse and match the schema.
#[test]
fn object_output_parses_and_validates() {
    let output = object_output();
    let ResponseFormat::Json { schema, name, .. } = output.response_format() else {
        panic!("object output asks for JSON");
    };
    assert_eq!(schema.unwrap()["required"], json!(["name"]));
    assert_eq!(name.as_deref(), Some("person"));

    assert_eq!(
        output.parse_complete_output(r#"{"name":"Ada"}"#).unwrap(),
        json!({"name": "Ada"})
    );
    let error = output.parse_complete_output("{not json").unwrap_err();
    assert!(
        matches!(&error, AiMuxError::JsonParse { message, .. }
            if message.starts_with("No object generated: could not parse the response.")),
        "{error:?}"
    );
    let error = output.parse_complete_output(r#"{"age":3}"#).unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidResponseData { message, .. }
            if message.starts_with("No object generated: response did not match schema.")),
        "{error:?}"
    );
    // `NoObjectGeneratedError.cause` is the `TypeValidationError`.
    assert!(
        matches!(&error, AiMuxError::InvalidResponseData {
            cause: Some(ErrorCause::AiMux(cause)), ..
        } if matches!(cause.as_ref(), AiMuxError::TypeValidation { value, .. }
            if **value == json!({"age": 3}))),
        "{error:?}"
    );
}

/// An invalid schema is the caller's error: the cause is a plain
/// `SourceError` with the validator's error, not a `TypeValidation` of
/// the model's value.
#[test]
fn an_invalid_schema_is_not_a_type_validation_cause() {
    let output = Output::Object {
        schema: json!({ "type": 12 }),
        name: None,
        description: None,
    };
    let error = output
        .parse_complete_output(r#"{"name":"Ada"}"#)
        .unwrap_err();
    let AiMuxError::InvalidResponseData {
        message,
        cause: Some(ErrorCause::Source(cause)),
    } = &error
    else {
        panic!("{error:?}")
    };
    assert!(message.contains("schema is invalid"), "{message}");
    assert!(cause.cause.is_some(), "{cause:?}");
}

/// output.ts `array()`: the element schema is wrapped in
/// `{elements: {type: array, items, minItems?, maxItems?}}`; `$schema` is
/// dropped from the items and `$defs` move to the wrapper.
#[test]
fn array_output_wraps_the_element_schema() {
    let output = Output::Array {
        element: json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$defs": { "n": { "type": "number" } },
            "type": "number",
        }),
        min_items: Some(1),
        max_items: Some(2),
        name: None,
        description: None,
    };
    let ResponseFormat::Json { schema, .. } = output.response_format() else {
        panic!("array output asks for JSON");
    };
    assert_eq!(
        schema.unwrap(),
        json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$defs": { "n": { "type": "number" } },
            "type": "object",
            "properties": {
                "elements": {
                    "type": "array",
                    "items": { "type": "number" },
                    "minItems": 1,
                    "maxItems": 2,
                }
            },
            "required": ["elements"],
            "additionalProperties": false,
        })
    );
    assert_eq!(
        output
            .parse_complete_output(r#"{"elements":[1,2]}"#)
            .unwrap(),
        json!([1, 2])
    );
    for text in [
        r#"{"elements":[]}"#,
        r#"{"elements":[1,2,3]}"#,
        r#"[1]"#,
        r#"{"elements":["x"]}"#,
    ] {
        assert!(
            matches!(
                output.parse_complete_output(text),
                Err(AiMuxError::InvalidResponseData { .. })
            ),
            "{text}"
        );
    }
}

/// output.ts `array()` rejects `minItems > maxItems` before the call.
#[test]
fn array_bounds_are_checked_up_front() {
    let output = Output::Array {
        element: json!({}),
        min_items: Some(3),
        max_items: Some(2),
        name: None,
        description: None,
    };
    assert!(matches!(
        output.validate(),
        Err(AiMuxError::InvalidArgument { message, .. })
            if message == "minItems must be less than or equal to maxItems"
    ));
}

/// output.ts `choice()`: `{result: enum}`; the result must be one of the
/// options.
#[test]
fn choice_output_returns_the_chosen_option() {
    let output = Output::Choice {
        options: vec!["yes".into(), "no".into()],
        name: None,
        description: None,
    };
    let ResponseFormat::Json { schema, .. } = output.response_format() else {
        panic!("choice output asks for JSON");
    };
    assert_eq!(
        schema.unwrap()["properties"]["result"],
        json!({"type": "string", "enum": ["yes", "no"]})
    );
    assert_eq!(
        output.parse_complete_output(r#"{"result":"no"}"#).unwrap(),
        json!("no")
    );
    assert!(matches!(
        output.parse_complete_output(r#"{"result":"maybe"}"#),
        Err(AiMuxError::InvalidResponseData { .. })
    ));
}

/// output.ts `json()`: no schema in the response format; any JSON parses.
#[test]
fn json_output_accepts_any_json() {
    let output = Output::Json {
        name: None,
        description: None,
    };
    assert!(matches!(
        output.response_format(),
        ResponseFormat::Json { schema: None, .. }
    ));
    assert_eq!(
        output.parse_complete_output("[1,null]").unwrap(),
        json!([1, null])
    );
    assert!(matches!(
        output.parse_complete_output(r#"{"__proto__":{}}"#),
        Err(AiMuxError::JsonParse { .. })
    ));
}
