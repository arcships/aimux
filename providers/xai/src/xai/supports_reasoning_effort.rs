//! `supports-reasoning-effort.ts`: which Grok models accept `reasoning_effort`.

/// Models that reject the `reasoning_effort` parameter.
/// Matches `^grok-4\.20(-\d{4})?-(non-)?reasoning$`.
fn is_model_without_reasoning_effort(model_id: &str) -> bool {
    let rest = match model_id.strip_prefix("grok-4.20") {
        Some(r) => r,
        None => return false,
    };
    let rest = if rest.len() >= 5
        && rest.starts_with('-')
        && rest[1..5].chars().all(|c| c.is_ascii_digit())
    {
        &rest[5..]
    } else {
        rest
    };
    rest == "-reasoning" || rest == "-non-reasoning"
}

/// Whether the model accepts the `reasoning_effort` parameter.
#[must_use]
pub fn supports_reasoning_effort(model_id: &str) -> bool {
    !is_model_without_reasoning_effort(model_id)
}

/// Grok 4.5 and later reject the reasoning effort `none` because their
/// reasoning cannot be disabled. Grok 4.20 is an earlier release than 4.5
/// despite its version number, and accepts `none`.
fn is_model_without_none_reasoning_effort(model_id: &str) -> bool {
    let Some(version) = model_id.strip_prefix("grok-") else {
        return false;
    };
    let mut parts = version.split(['.', '-']);
    let Some(major) = parts.next().and_then(|major| major.parse::<u32>().ok()) else {
        return false;
    };
    let minor = parts.next().and_then(|minor| minor.parse::<u32>().ok());
    if major > 5 {
        return true;
    }
    if major == 5 {
        return true;
    }
    major == 4 && minor.is_some_and(|minor| (5..=9).contains(&minor))
}

/// Whether the model accepts the reasoning effort `none`.
#[must_use]
pub fn supports_none_reasoning_effort(model_id: &str) -> bool {
    !is_model_without_none_reasoning_effort(model_id)
}
