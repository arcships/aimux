use serde_json::json;

use super::super::{
    DecisionBooleanCriteria, DecisionModelV4StatePart, DecisionQuestions, DecisionState,
    DecisionStatePart, decision_refusal_error, validate_decision_input,
};

#[test]
fn boolean_criteria_keep_null_apart_from_absent() {
    let criteria: DecisionBooleanCriteria = serde_json::from_value(json!({"true": null})).unwrap();
    assert_eq!(criteria.true_, Some(None));
    assert_eq!(criteria.false_, None);
    assert_eq!(
        serde_json::to_value(&criteria).unwrap(),
        json!({"true": null})
    );
}

/// `ai@7.1.1 src/decide/validate-decision.ts:121-130`: Boolean criteria
/// may only describe true and false.
#[test]
fn boolean_criteria_reject_other_keys() {
    assert!(
        serde_json::from_value::<DecisionBooleanCriteria>(json!({"true": "yes", "maybe": "no"}))
            .is_err()
    );
}

/// `ai@7.1.1 src/decide/validate-decision.ts:107-119`: Boolean questions
/// require instructions or at least one non-null criterion.
#[test]
fn boolean_questions_require_instructions_or_non_null_criterion() {
    for invalid in [
        json!({"flag": {"type": "boolean"}}),
        json!({"flag": {"type": "boolean", "instructions": null}}),
        json!({"flag": {"type": "boolean", "criteria": null}}),
        json!({"flag": {"type": "boolean", "criteria": {}}}),
        json!({"flag": {"type": "boolean", "criteria": {"true": null}}}),
        json!({"flag": {"type": "boolean", "criteria": {"false": null}}}),
        json!({"flag": {"type": "boolean", "criteria": {"true": null, "false": null}}}),
    ] {
        let questions: DecisionQuestions = serde_json::from_value(invalid).unwrap();
        let error = validate_decision_input(&questions).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid argument: Invalid argument for parameter questions.flag: boolean questions require instructions or at least one non-null criterion"
        );
    }
    for valid in [
        json!({"flag": {"type": "boolean", "instructions": "Yes?"}}),
        json!({"flag": {"type": "boolean", "criteria": {"true": "Refund"}}}),
        json!({"flag": {"type": "boolean", "criteria": {"false": ["Status inquiry"]}}}),
    ] {
        let questions: DecisionQuestions = serde_json::from_value(valid).unwrap();
        validate_decision_input(&questions).unwrap();
    }
}

/// `ai@7.1.1 src/decide/decision-state.ts`: text, JSON object, and multimodal
/// parts round-trip and preserve inner tag errors.
#[test]
fn decision_state_round_trips_and_preserves_unknown_part_errors() {
    let parts = json!([
        {"type": "text", "text": "Inspect"},
        {"type": "json", "value": [1, null]},
        {"type": "file", "data": "https://example.com/a.png", "mediaType": "image/png"}
    ]);
    let state: DecisionState = serde_json::from_value(parts.clone()).unwrap();
    assert_eq!(serde_json::to_value(&state).unwrap(), parts);
    assert!(matches!(state, DecisionState::Parts(ref items) if items.len() == 3));

    let empty: DecisionState = serde_json::from_value(json!([])).unwrap();
    assert_eq!(empty, DecisionState::Parts(Vec::new()));

    let err = serde_json::from_value::<DecisionState>(json!([{"type": "bogus"}])).unwrap_err();
    assert!(err.to_string().contains("unknown variant `bogus`"), "{err}");

    let v4 = DecisionModelV4StatePart::json(json!({"k": 1}));
    assert_eq!(
        serde_json::to_value(&v4).unwrap(),
        json!({"type": "json", "value": {"k": 1}})
    );
    let _ = DecisionStatePart::text("hello");
}

/// `@ai-sdk/provider@4.0.40 src/errors/decision-refusal-error.ts:17-29`.
#[test]
fn decision_refusal_error_matches_upstream_singular_and_plural_messages() {
    assert_eq!(
        decision_refusal_error(&["refund"], "openai", "gpt-6-luna").to_string(),
        r#"Decision model "gpt-6-luna" from provider "openai" refused question "refund"."#
    );
    assert_eq!(
        decision_refusal_error(&["topic", "refund"], "openai", "gpt-6-luna").to_string(),
        r#"Decision model "gpt-6-luna" from provider "openai" refused questions "topic", "refund"."#
    );
}
