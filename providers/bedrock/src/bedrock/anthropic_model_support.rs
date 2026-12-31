//! Which Claude models on Bedrock support strict tools, native structured
//! output, and the `thinking` field, and their reasoning capabilities
//! (amazon-bedrock-anthropic-model-support.ts, amazon-bedrock-model-catalog.ts).

use std::sync::LazyLock;

use regex::Regex;

// ── Tools and structured output ─────────────────────────────────────────────

/// Whether a Bedrock model id supports the `strict` tool schema field.
///
/// Mirrors the TS `supportsStrictTools`: Bedrock validates its own Messages
/// schema, and new Claude generations reject `strict`, so only known
/// supported generations receive it. Unknown Claude ids omit the field;
/// non-Claude ids inherit it.
#[must_use]
pub fn supports_strict_tools(model_id: &str) -> bool {
    structured_output_capability(model_id).0
}

/// Whether a Bedrock model id supports native structured output
/// (`output_config.format`).
pub(super) fn supports_native_structured_output(model_id: &str) -> bool {
    structured_output_capability(model_id).1
}

/// `(strict tools, native structured output)` for a Claude model id.
fn structured_output_capability(model_id: &str) -> (bool, bool) {
    // Bedrock does not restrict non-Claude models, opaque inference profiles,
    // and legacy Claude ids.
    if !model_id.contains("claude-") || defines_legacy_structured_model(model_id) {
        return (true, true);
    }

    // Normalize regional/provider prefixes, release dates, and Bedrock
    // revisions. Claude 4 minor-version ids historically accept additional
    // suffixes; other aliases must end at a version, release date, or Bedrock
    // revision.
    let canonical = claude_4_minor(model_id)
        .or_else(|| claude_version(model_id))
        .unwrap_or_default();
    match canonical {
        "claude-opus-4" | "claude-sonnet-4" | "claude-opus-4-1" | "claude-opus-4-5"
        | "claude-sonnet-4-5" | "claude-opus-4-6" | "claude-opus-5" | "claude-sonnet-5"
        | "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5" => (true, true),
        "claude-haiku-4-5" | "claude-sonnet-4-6" => (true, false),
        _ => (false, false),
    }
}

/// `/claude-(?:instant|v?2|3)(?=[-.:]|$)/` without lookahead.
fn defines_legacy_structured_model(model_id: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"claude-(?:instant|v?2|3)").expect("valid regex"));
    RE.find_iter(model_id).any(|m| {
        model_id[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| matches!(c, '-' | '.' | ':'))
    })
}

/// `/claude-[a-z]+-4-\d{1,2}(?=[-.:]|$)/` without lookahead.
fn claude_4_minor(model_id: &str) -> Option<&str> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"claude-[a-z]+-4-\d{1,2}").expect("valid regex"));
    RE.find_iter(model_id)
        .find(|m| {
            model_id[m.end()..]
                .chars()
                .next()
                .is_none_or(|c| matches!(c, '-' | '.' | ':'))
        })
        .map(|m| m.as_str())
}

/// `/(claude-[a-z]+-\d+(?:-\d{1,2})?)(?:-\d{8})?(?:-v\d+)?(?=[:.]|$)/`
/// without lookahead.
fn claude_version(model_id: &str) -> Option<&str> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(claude-[a-z]+-\d+(?:-\d{1,2})?)(?:-\d{8})?(?:-v\d+)?").expect("valid regex")
    });
    RE.captures_iter(model_id)
        .find(|captures| {
            let end = captures.get(0).expect("whole match").end();
            model_id[end..]
                .chars()
                .next()
                .is_none_or(|c| matches!(c, ':' | '.'))
        })
        .and_then(|captures| captures.get(1))
        .map(|m| m.as_str())
}

// ── Thinking ────────────────────────────────────────────────────────────────

/// The request-relevant capabilities of an Anthropic model on Bedrock. The
/// reasoning flags mirror the Anthropic provider's `getModelCapabilities`,
/// which Bedrock resolves with the same Bedrock model id.
#[derive(Debug, Clone, Copy)]
pub(super) struct ModelCapabilities {
    pub(super) max_output_tokens: u32,
    pub(super) supports_adaptive_thinking: bool,
    pub(super) rejects_sampling_parameters: bool,
    pub(super) supports_structured_output: bool,
    /// Accepts the `thinking` field at all. Claude 3.5 and earlier reject it,
    /// even `{ "type": "disabled" }`.
    pub(super) thinking_field: bool,
    /// Rejects `{ "type": "disabled" }`; the caller falls back to
    /// `between_tools` or `adaptive` thinking.
    pub(super) rejects_thinking_disabled: bool,
    /// Rejects a disabled thinking request above `high` effort.
    pub(super) rejects_thinking_disabled_above_high_effort: bool,
    pub(super) rejects_forced_tool_use: bool,
    pub(super) supports_between_tools_thinking: bool,
}

impl ModelCapabilities {
    const fn none() -> Self {
        Self {
            max_output_tokens: 4096,
            supports_adaptive_thinking: false,
            rejects_sampling_parameters: false,
            supports_structured_output: false,
            thinking_field: true,
            rejects_thinking_disabled: false,
            rejects_thinking_disabled_above_high_effort: false,
            rejects_forced_tool_use: false,
            supports_between_tools_thinking: false,
        }
    }

    const fn new(
        max_output_tokens: u32,
        supports_adaptive_thinking: bool,
        rejects_sampling_parameters: bool,
        supports_structured_output: bool,
    ) -> Self {
        Self {
            max_output_tokens,
            supports_adaptive_thinking,
            rejects_sampling_parameters,
            supports_structured_output,
            ..Self::none()
        }
    }
}

/// The capabilities of `model_id`, mirroring the Anthropic provider's
/// `getModelCapabilities` for the same Bedrock id.
pub(super) fn model_capabilities(model_id: &str) -> ModelCapabilities {
    let Some((_, model)) = model_id.split_once("claude-") else {
        return ModelCapabilities::none();
    };
    let mut caps = if ["opus-5", "fable-5", "sonnet-5", "opus-4-8", "opus-4-7"]
        .iter()
        .any(|id| model.starts_with(id))
    {
        ModelCapabilities::new(128000, true, true, true)
    } else if ["sonnet-4-6", "opus-4-6"]
        .iter()
        .any(|id| model.starts_with(id))
    {
        ModelCapabilities::new(128000, true, false, true)
    } else if ["sonnet-4-5", "opus-4-5", "haiku-4-5"]
        .iter()
        .any(|id| model.starts_with(id))
    {
        ModelCapabilities::new(64000, false, false, true)
    } else if model.starts_with("opus-4-1") {
        ModelCapabilities::new(32000, false, false, true)
    } else if model.starts_with("sonnet-4-") || model.starts_with("sonnet-4@") {
        ModelCapabilities::new(64000, false, false, false)
    } else if model.starts_with("opus-4-") || model.starts_with("opus-4@") {
        ModelCapabilities::new(32000, false, false, false)
    } else if is_legacy_claude(model) {
        ModelCapabilities::none()
    } else {
        // An unknown Claude id: current generations assume adaptive thinking,
        // reject sampling, and reject disabled thinking above high effort.
        let mut caps = ModelCapabilities::new(128000, true, true, true);
        caps.rejects_thinking_disabled_above_high_effort = true;
        caps
    };

    caps.thinking_field = !defines_legacy_thinking_field(model_id);
    if let Some(suffix) = model.strip_prefix("opus-5") {
        caps.rejects_thinking_disabled_above_high_effort = true;
        caps.rejects_thinking_disabled = suffix.starts_with("-5");
        caps.rejects_forced_tool_use = caps.rejects_thinking_disabled;
    } else if let Some(suffix) = model.strip_prefix("fable-5") {
        caps.rejects_thinking_disabled_above_high_effort = true;
        caps.rejects_thinking_disabled = true;
        caps.rejects_forced_tool_use = suffix.starts_with("-1");
    } else if let Some(suffix) = model.strip_prefix("sonnet-5") {
        caps.supports_between_tools_thinking = suffix.starts_with("-5");
        caps.rejects_thinking_disabled_above_high_effort = caps.supports_between_tools_thinking;
        caps.rejects_thinking_disabled = caps.supports_between_tools_thinking;
        caps.rejects_forced_tool_use = caps.supports_between_tools_thinking;
    }
    caps
}

/// `/claude-(?:instant|v?2|3-(?:5-)?(?:haiku|sonnet|opus))(?=[-.:]|$)/`
/// without lookahead.
fn defines_legacy_thinking_field(model_id: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"claude-(?:instant|v?2|3-(?:5-)?(?:haiku|sonnet|opus))").expect("valid regex")
    });
    RE.find_iter(model_id).any(|m| {
        model_id[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| matches!(c, '-' | '.' | ':'))
    })
}

/// Detect whether a model id names a legacy Claude model (claude-instant,
/// claude-2, claude-3 — including `claude-3-haiku`), mirroring the TS
/// `/claude-(?:instant(?:-|$)|v?2(?=$|[-.:])|3(?=$|[-.]))/`.
fn is_legacy_claude(model: &str) -> bool {
    if model == "instant" || model.starts_with("instant-") {
        return true;
    }
    let two_part = model.strip_prefix('v').unwrap_or(model);
    if two_part == "2"
        || two_part.starts_with("2-")
        || two_part.starts_with("2.")
        || two_part.starts_with("2:")
    {
        return true;
    }
    model == "3" || model.starts_with("3-") || model.starts_with("3.")
}
