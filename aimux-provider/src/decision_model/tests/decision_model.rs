use super::super::DecisionBooleanCriteria;

#[test]
fn boolean_criteria_keep_null_apart_from_absent() {
    let criteria: DecisionBooleanCriteria =
        serde_json::from_value(serde_json::json!({"true": null})).unwrap();
    assert_eq!(criteria.true_, Some(None));
    assert_eq!(criteria.false_, None);
    assert_eq!(
        serde_json::to_value(&criteria).unwrap(),
        serde_json::json!({"true": null})
    );
}

/// `ai@7.0.128 src/decide/validate-decision.ts:96-105`: Boolean criteria
/// may only describe true and false.
#[test]
fn boolean_criteria_reject_other_keys() {
    assert!(
        serde_json::from_value::<DecisionBooleanCriteria>(
            serde_json::json!({"true": "yes", "maybe": "no"})
        )
        .is_err()
    );
}
