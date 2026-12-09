//! `mapReasoningToProviderEffort` and `mapReasoningToProviderBudget` from
//! `@ai-sdk/provider-utils` (`map-reasoning-to-provider.ts`).
//!
//! `isCustomReasoning` is `ReasoningEffort::is_custom` in `aimux-provider`.

use aimux_provider::types::{ReasoningEffort, Warning};

/// Reasoning levels in ascending order.
const REASONING_LEVELS: [ReasoningEffort; 6] = [
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Xhigh,
    ReasoningEffort::Max,
];

/// The AI SDK's `DEFAULT_REASONING_BUDGET_PERCENTAGES`: the share of the max
/// output tokens each reasoning level gets as a budget.
pub const DEFAULT_REASONING_BUDGET_PERCENTAGES: &[(ReasoningEffort, f64)] = &[
    (ReasoningEffort::Minimal, 0.02),
    (ReasoningEffort::Low, 0.1),
    (ReasoningEffort::Medium, 0.3),
    (ReasoningEffort::High, 0.6),
    (ReasoningEffort::Xhigh, 0.9),
    (ReasoningEffort::Max, 0.95),
];

/// The AI SDK's default `minReasoningBudget`.
pub const DEFAULT_MIN_REASONING_BUDGET: u32 = 1024;

fn lookup<T: Copy>(map: &[(ReasoningEffort, T)], reasoning: ReasoningEffort) -> Option<T> {
    map.iter()
        .find(|(level, _)| *level == reasoning)
        .map(|(_, value)| *value)
}

fn compatibility(reasoning: ReasoningEffort, mapped: &str) -> Warning {
    Warning::Compatibility {
        feature: "reasoning".to_owned(),
        details: Some(format!(
            "reasoning \"{reasoning}\" is not directly supported by this model. mapped to effort \"{mapped}\"."
        )),
    }
}

/// The levels to try, in order: the requested level, the lower levels from
/// nearest to lowest, then the higher levels from nearest upward.
///
/// `none` is not a level, so every level is a higher fallback.
fn fallback_levels(reasoning: ReasoningEffort) -> Vec<ReasoningEffort> {
    let index = REASONING_LEVELS
        .iter()
        .position(|level| *level == reasoning);
    let mut candidates = Vec::with_capacity(REASONING_LEVELS.len());
    candidates.push(reasoning);
    match index {
        Some(index) => {
            candidates.extend(REASONING_LEVELS[..index].iter().rev().copied());
            candidates.extend(REASONING_LEVELS[index + 1..].iter().copied());
        }
        None => candidates.extend(REASONING_LEVELS),
    }
    candidates
}

/// Maps a top-level reasoning value to a provider-specific effort string.
///
/// `provider_options_effort` (the effort set in provider options) is returned
/// unchanged. Otherwise `ProviderDefault` returns `None`, and other reasoning
/// values are mapped with `effort_map`.
///
/// An unsupported value maps to the next lower supported level, or the next
/// higher one when there is no lower level. `none` is never used as a
/// fallback, so an unsupported `none` maps to the lowest supported level.
///
/// Pushes a compatibility warning when the effort sent differs from the
/// requested value, or an unsupported warning when the effort map is empty.
pub fn map_reasoning_to_provider_effort<'a>(
    reasoning: ReasoningEffort,
    effort_map: &[(ReasoningEffort, &'a str)],
    provider_options_effort: Option<&'a str>,
    warnings: &mut Vec<Warning>,
) -> Option<&'a str> {
    if let Some(effort) = provider_options_effort {
        return Some(effort);
    }
    if !reasoning.is_custom() {
        return None;
    }

    let Some(level) = fallback_levels(reasoning)
        .into_iter()
        .find(|level| lookup(effort_map, *level).is_some())
    else {
        warnings.push(Warning::Unsupported {
            feature: "reasoning".to_owned(),
            details: Some(format!(
                "reasoning \"{reasoning}\" is not supported by this model."
            )),
        });
        return None;
    };
    let mapped = lookup(effort_map, level)?;
    if mapped != reasoning.to_string() {
        warnings.push(compatibility(reasoning, mapped));
    }
    Some(mapped)
}

/// Maps a top-level reasoning value to an absolute token budget: the model's
/// max output tokens times the level's share in `budget_percentages`, falling
/// back to the default share for a level the map omits. The result is clamped
/// between `min_reasoning_budget` and `max_reasoning_budget`.
///
/// `none` maps to `min_reasoning_budget` with a compatibility warning; models
/// that can disable reasoning should handle `none` before calling this.
pub fn map_reasoning_to_provider_budget(
    reasoning: ReasoningEffort,
    max_output_tokens: u32,
    max_reasoning_budget: u32,
    min_reasoning_budget: u32,
    budget_percentages: &[(ReasoningEffort, f64)],
    warnings: &mut Vec<Warning>,
) -> u32 {
    if reasoning == ReasoningEffort::None {
        warnings.push(Warning::Compatibility {
            feature: "reasoning".to_owned(),
            details: Some(format!(
                "reasoning \"none\" is not supported by this model. mapped to the minimum reasoning budget of {min_reasoning_budget} tokens."
            )),
        });
        return min_reasoning_budget;
    }

    let Some(percentage) = lookup(budget_percentages, reasoning)
        .or_else(|| lookup(DEFAULT_REASONING_BUDGET_PERCENTAGES, reasoning))
    else {
        warnings.push(compatibility(reasoning, "the minimum reasoning budget"));
        return min_reasoning_budget;
    };
    let budget = (f64::from(max_output_tokens) * percentage).round() as u32;
    max_reasoning_budget.min(min_reasoning_budget.max(budget))
}
