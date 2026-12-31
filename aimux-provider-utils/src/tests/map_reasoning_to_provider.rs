//! Rust translation of `packages/provider-utils/src/map-reasoning-to-provider.test.ts`
//! (@ai-sdk/provider-utils).
//!
//! `isCustomReasoning` is `ReasoningEffort::is_custom` in `aimux-core`, over
//! an optional level.

use aimux_provider::types::{ReasoningEffort, Warning};

use crate::{
    DEFAULT_MIN_REASONING_BUDGET, DEFAULT_REASONING_BUDGET_PERCENTAGES,
    map_reasoning_to_provider_budget, map_reasoning_to_provider_effort,
};

const EFFORT_MAP: &[(ReasoningEffort, &str)] = &[
    (ReasoningEffort::Minimal, "low"),
    (ReasoningEffort::Low, "low"),
    (ReasoningEffort::Medium, "medium"),
    (ReasoningEffort::High, "high"),
    (ReasoningEffort::Xhigh, "max"),
    (ReasoningEffort::Max, "max"),
];

fn is_custom_reasoning(reasoning: Option<ReasoningEffort>) -> bool {
    reasoning.is_some_and(ReasoningEffort::is_custom)
}

fn effort<'a>(
    reasoning: ReasoningEffort,
    effort_map: &[(ReasoningEffort, &'a str)],
    provider_options_effort: Option<&'a str>,
    warnings: &mut Vec<Warning>,
) -> Option<&'a str> {
    map_reasoning_to_provider_effort(reasoning, effort_map, provider_options_effort, warnings)
}

fn compatibility(reasoning: &str, mapped: &str) -> Warning {
    Warning::Compatibility {
        feature: "reasoning".into(),
        details: Some(format!(
            "reasoning \"{reasoning}\" is not directly supported by this model. mapped to effort \"{mapped}\"."
        )),
    }
}

mod map_reasoning_to_provider_effort {
    use super::*;

    #[test]
    fn returns_mapped_value_with_no_warning_for_direct_match() {
        let mut warnings = Vec::new();
        let result = effort(ReasoningEffort::Medium, EFFORT_MAP, None, &mut warnings);
        assert_eq!(result, Some("medium"));
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn returns_mapped_value_with_compatibility_warning_for_renamed_match() {
        let mut warnings = Vec::new();
        let result = effort(ReasoningEffort::Minimal, EFFORT_MAP, None, &mut warnings);
        assert_eq!(result, Some("low"));
        assert_eq!(warnings, vec![compatibility("minimal", "low")]);
    }

    #[test]
    fn returns_mapped_value_with_compatibility_warning_for_xhigh() {
        let mut warnings = Vec::new();
        let result = effort(ReasoningEffort::Xhigh, EFFORT_MAP, None, &mut warnings);
        assert_eq!(result, Some("max"));
        assert_eq!(warnings, vec![compatibility("xhigh", "max")]);
    }

    #[test]
    fn maps_an_unsupported_level_to_the_next_lower_supported_level() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::Medium, "medium"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ];
        let result = effort(ReasoningEffort::Xhigh, &map, None, &mut warnings);
        assert_eq!(result, Some("high"));
        assert_eq!(warnings, vec![compatibility("xhigh", "high")]);
    }

    #[test]
    fn maps_to_the_next_higher_supported_level_when_no_lower_level_is_supported() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
        ];
        let result = effort(ReasoningEffort::Minimal, &map, None, &mut warnings);
        assert_eq!(result, Some("low"));
        assert_eq!(warnings, vec![compatibility("minimal", "low")]);
    }

    #[test]
    fn does_not_round_a_reasoning_level_down_to_none() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::None, "none"),
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
        ];
        let result = effort(ReasoningEffort::Minimal, &map, None, &mut warnings);
        assert_eq!(result, Some("low"));
    }

    #[test]
    fn maps_none_directly_when_supported() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::None, "none"),
            (ReasoningEffort::Low, "low"),
        ];
        let result = effort(ReasoningEffort::None, &map, None, &mut warnings);
        assert_eq!(result, Some("none"));
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn maps_an_unsupported_none_to_the_lowest_supported_level() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::Medium, "medium"),
            (ReasoningEffort::High, "high"),
        ];
        let result = effort(ReasoningEffort::None, &map, None, &mut warnings);
        assert_eq!(result, Some("low"));
        assert_eq!(warnings, vec![compatibility("none", "low")]);
    }

    #[test]
    fn returns_undefined_with_unsupported_warning_for_an_empty_effort_map() {
        let mut warnings = Vec::new();
        let result = effort(ReasoningEffort::High, &[], None, &mut warnings);
        assert_eq!(result, None);
        assert_eq!(
            warnings,
            vec![Warning::Unsupported {
                feature: "reasoning".into(),
                details: Some("reasoning \"high\" is not supported by this model.".into()),
            }]
        );
    }

    #[test]
    fn returns_the_provider_options_effort_unchanged() {
        let mut warnings = Vec::new();
        let map = [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
        ];
        let result = effort(ReasoningEffort::Xhigh, &map, Some("turbo"), &mut warnings);
        assert_eq!(result, Some("turbo"));
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn maps_the_reasoning_value_when_the_provider_options_effort_is_absent() {
        let mut warnings = Vec::new();
        let result = effort(ReasoningEffort::High, EFFORT_MAP, None, &mut warnings);
        assert_eq!(result, Some("high"));
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn returns_undefined_with_no_warning_for_provider_default() {
        let mut warnings = Vec::new();
        let result = effort(
            ReasoningEffort::ProviderDefault,
            EFFORT_MAP,
            None,
            &mut warnings,
        );
        assert_eq!(result, None);
        assert_eq!(warnings, Vec::<Warning>::new());
    }
}

mod is_custom_reasoning {
    use super::*;

    #[test]
    fn returns_false_for_undefined() {
        assert!(!is_custom_reasoning(None));
    }

    #[test]
    fn returns_false_for_provider_default() {
        assert!(!is_custom_reasoning(Some(ReasoningEffort::ProviderDefault)));
    }

    #[test]
    fn returns_true_for_none() {
        assert!(is_custom_reasoning(Some(ReasoningEffort::None)));
    }

    #[test]
    fn returns_true_for_all_reasoning_levels() {
        for value in [
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Xhigh,
            ReasoningEffort::Max,
        ] {
            assert!(is_custom_reasoning(Some(value)));
        }
    }
}

mod map_reasoning_to_provider_budget {
    use super::*;

    fn budget(
        reasoning: ReasoningEffort,
        max_output_tokens: u32,
        max_reasoning_budget: u32,
        warnings: &mut Vec<Warning>,
    ) -> u32 {
        map_reasoning_to_provider_budget(
            reasoning,
            max_output_tokens,
            max_reasoning_budget,
            DEFAULT_MIN_REASONING_BUDGET,
            DEFAULT_REASONING_BUDGET_PERCENTAGES,
            warnings,
        )
    }

    #[test]
    fn returns_correct_budget_for_known_key() {
        let mut warnings = Vec::new();
        let result = budget(ReasoningEffort::Medium, 64000, 64000, &mut warnings);
        assert_eq!(result, 19200);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn caps_result_at_max_reasoning_budget() {
        let mut warnings = Vec::new();
        let result = budget(ReasoningEffort::Xhigh, 64000, 50000, &mut warnings);
        assert_eq!(result, 50000);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn maps_max_to_95_percent_of_max_output_tokens() {
        let mut warnings = Vec::new();
        let result = budget(ReasoningEffort::Max, 64000, 64000, &mut warnings);
        assert_eq!(result, 60800);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn floors_result_at_default_min_reasoning_budget_of_1024() {
        let mut warnings = Vec::new();
        let result = budget(ReasoningEffort::Minimal, 10000, 10000, &mut warnings);
        assert_eq!(result, 1024);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn respects_custom_min_reasoning_budget() {
        let mut warnings = Vec::new();
        let result = map_reasoning_to_provider_budget(
            ReasoningEffort::Minimal,
            10000,
            10000,
            512,
            DEFAULT_REASONING_BUDGET_PERCENTAGES,
            &mut warnings,
        );
        assert_eq!(result, 512);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn respects_custom_budget_percentages() {
        let mut warnings = Vec::new();
        let result = map_reasoning_to_provider_budget(
            ReasoningEffort::Medium,
            10000,
            10000,
            DEFAULT_MIN_REASONING_BUDGET,
            &[(ReasoningEffort::Medium, 0.5)],
            &mut warnings,
        );
        assert_eq!(result, 5000);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn uses_the_default_percentage_for_a_level_missing_from_custom_budget_percentages() {
        let mut warnings = Vec::new();
        let result = map_reasoning_to_provider_budget(
            ReasoningEffort::High,
            64000,
            64000,
            DEFAULT_MIN_REASONING_BUDGET,
            &[(ReasoningEffort::Medium, 0.5)],
            &mut warnings,
        );
        assert_eq!(result, 38400);
        assert_eq!(warnings, Vec::<Warning>::new());
    }

    #[test]
    fn maps_none_to_the_minimum_reasoning_budget() {
        let mut warnings = Vec::new();
        let result = map_reasoning_to_provider_budget(
            ReasoningEffort::None,
            64000,
            64000,
            128,
            DEFAULT_REASONING_BUDGET_PERCENTAGES,
            &mut warnings,
        );
        assert_eq!(result, 128);
        assert_eq!(
            warnings,
            vec![Warning::Compatibility {
                feature: "reasoning".into(),
                details: Some(
                    "reasoning \"none\" is not supported by this model. mapped to the minimum reasoning budget of 128 tokens.".into()
                ),
            }]
        );
    }
}
