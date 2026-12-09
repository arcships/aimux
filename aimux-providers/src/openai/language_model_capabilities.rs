//! Model capabilities and version helpers (openai-language-model-capabilities.ts),
//! used by both the Chat Completions model (`chat/`) and the Responses model
//! (`responses/`).
//!
//! These were previously copy-pasted (~140 lines) between the two modules;
//! any change had to be applied twice (issue M10).

/// Parsed GPT version info (mirrors TS `getGptVersion`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptVersion {
    pub major: u32,
    pub minor: Option<u32>,
    pub variant: Option<String>,
}

/// Extract GPT version from a model ID (e.g. `gpt-5.1-codex` → major=5, minor=1).
#[must_use]
pub fn get_gpt_version(model_id: &str) -> Option<GptVersion> {
    let rest = model_id.strip_prefix("gpt-")?;
    let (major_str, remainder) = rest
        .find(|c: char| !c.is_ascii_digit())
        .map(|i| (&rest[..i], &rest[i..]))
        .unwrap_or((rest, ""));
    if major_str.is_empty() {
        return None;
    }
    let major: u32 = major_str.parse().ok()?;

    let (minor, remainder) = if let Some(stripped) = remainder.strip_prefix('.') {
        let (minor_str, after) = stripped
            .find(|c: char| !c.is_ascii_digit())
            .map(|i| (&stripped[..i], &stripped[i..]))
            .unwrap_or((stripped, ""));
        if minor_str.is_empty() {
            return None;
        }
        if !after.is_empty() && (!after.starts_with('-') || after.len() == 1) {
            return None;
        }
        (
            minor_str.parse::<u32>().ok(),
            if after.is_empty() {
                None
            } else {
                Some(after.trim_start_matches('-').to_string())
            },
        )
    } else {
        if !remainder.is_empty() && (!remainder.starts_with('-') || remainder.len() == 1) {
            return None;
        }
        (
            None,
            if remainder.is_empty() {
                None
            } else {
                Some(remainder.trim_start_matches('-').to_string())
            },
        )
    };

    Some(GptVersion {
        major,
        minor,
        variant: remainder,
    })
}

/// Extract o-series version (e.g. `o3-mini` → 3). Mirrors TS `getOSeriesVersion`.
#[must_use]
pub fn get_o_series_version(model_id: &str) -> Option<u32> {
    let rest = model_id.strip_prefix('o')?;
    let (digits, remainder) = rest
        .find(|c: char| !c.is_ascii_digit())
        .map(|i| (&rest[..i], &rest[i..]))
        .unwrap_or((rest, ""));
    if !remainder.is_empty() && !remainder.starts_with('-') {
        return None;
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

/// Model capabilities relevant to request body construction.
pub struct ModelCapabilities {
    pub is_reasoning_model: bool,
    pub system_message_mode: SystemMessageMode,
    pub supports_flex_processing: bool,
    pub supports_priority_processing: bool,
    pub supports_non_reasoning_parameters: bool,
    pub supports_configuration_update: bool,
    /// Whether `prompt_cache_retention` is accepted (the declarative catalog's
    /// `promptCache.retention`). GPT-6 and later reject it.
    pub supports_prompt_cache_retention: bool,
    /// Whether function tools can be combined with a reasoning effort other
    /// than `none` in the Chat Completions API (`endpoints.chat.
    /// functionToolsWithReasoning`). GPT-5.4 and later reject the combination.
    pub supports_chat_function_tools_with_reasoning: bool,
    pub supported_reasoning_efforts: Option<&'static [&'static str]>,
}

/// How system messages are mapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemMessageMode {
    System,
    Developer,
    Remove,
}

#[must_use]
pub fn get_model_capabilities(model_id: &str) -> ModelCapabilities {
    let o_version = get_o_series_version(model_id);
    let gpt_version = get_gpt_version(model_id);
    let is_gpt_chat_model = gpt_version.as_ref().is_some_and(|v| {
        v.minor.is_none() && v.variant.as_deref().is_some_and(|s| s.starts_with("chat"))
    });
    let is_gpt_nano_model = gpt_version
        .as_ref()
        .is_some_and(|v| v.variant.as_deref().is_some_and(|s| s.starts_with("nano")));

    let supports_flex_processing = o_version.is_some_and(|v| v >= 3)
        || gpt_version
            .as_ref()
            .is_some_and(|v| v.major >= 5 && !is_gpt_chat_model);

    let supports_priority_processing = model_id.starts_with("gpt-4")
        || gpt_version
            .as_ref()
            .is_some_and(|v| v.major >= 5 && !is_gpt_nano_model && !is_gpt_chat_model)
        || o_version.is_some_and(|v| v >= 3);

    let is_reasoning_model = o_version.is_some()
        || gpt_version
            .as_ref()
            .is_some_and(|v| v.major >= 5 && !is_gpt_chat_model);

    let supports_non_reasoning_parameters = gpt_version
        .as_ref()
        .is_some_and(|v| v.major == 5 && v.minor.unwrap_or(0) >= 1);

    let supported_reasoning_efforts = gpt_version.as_ref().filter(|v| v.major >= 6).map(|v| {
        if v.major == 6 && v.minor.is_none() && matches!(v.variant.as_deref(), Some("sol" | "luna"))
        {
            &["none", "low", "medium", "high", "xhigh", "max"][..]
        } else {
            &["low", "medium", "high", "xhigh", "max"][..]
        }
    });

    let system_message_mode = if is_reasoning_model {
        SystemMessageMode::Developer
    } else {
        SystemMessageMode::System
    };

    let is_gpt_6_or_later = gpt_version.as_ref().is_some_and(|v| v.major >= 6);

    ModelCapabilities {
        is_reasoning_model,
        system_message_mode,
        supports_flex_processing,
        supports_priority_processing,
        supports_non_reasoning_parameters,
        supported_reasoning_efforts,
        supports_configuration_update: is_gpt_6_or_later,
        // GPT-6 and later replaced the legacy `prompt_cache_retention` with
        // `prompt_cache_options`.
        supports_prompt_cache_retention: !is_gpt_6_or_later,
        // GPT-5.4 and later reject function tools combined with reasoning in
        // the Chat Completions API; earlier models accept it.
        supports_chat_function_tools_with_reasoning: !gpt_version
            .as_ref()
            .is_some_and(|v| v.major > 5 || (v.major == 5 && v.minor.unwrap_or(0) >= 4)),
    }
}
