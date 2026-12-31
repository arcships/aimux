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
    /// Whether prompt cache breakpoints are accepted (the declarative catalog's
    /// `promptCache.breakpoints`). Known models before GPT-5.6 reject them;
    /// unlisted models keep them, since custom deployments and models of other
    /// providers can support them.
    pub supports_prompt_cache_breakpoints: bool,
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
        supports_prompt_cache_breakpoints: !is_listed_model_without_prompt_cache_breakpoints(
            model_id,
        ),
        // GPT-5.4 and later reject function tools combined with reasoning in
        // the Chat Completions API; earlier models accept it.
        supports_chat_function_tools_with_reasoning: !gpt_version
            .as_ref()
            .is_some_and(|v| v.major > 5 || (v.major == 5 && v.minor.unwrap_or(0) >= 4)),
    }
}

/// The listed OpenAI language models whose catalog entry has
/// `promptCacheBreakpoints: false` (all known models before GPT-5.6). Copied
/// from `openai-model-catalog.ts`; unlisted models are not rejected.
const MODELS_WITHOUT_PROMPT_CACHE_BREAKPOINTS: &[&str] = &[
    "gpt-5.5",
    "gpt-5.4-pro",
    "gpt-5.4",
    "gpt-5.4-mini",
    "gpt-5.4-nano",
    "gpt-5.3-chat-latest",
    "gpt-5.2-pro",
    "gpt-5.2-chat-latest",
    "gpt-5.2",
    "gpt-5.1-codex-mini",
    "gpt-5.1-codex",
    "gpt-5.1-chat-latest",
    "gpt-5.1",
    "gpt-5-pro",
    "gpt-5",
    "gpt-5-mini",
    "gpt-5-nano",
    "gpt-5-codex",
    "gpt-5-chat-latest",
    "gpt-4.1",
    "gpt-4.1-mini",
    "gpt-4.1-nano",
    "gpt-4o",
    "gpt-4o-mini",
    "gpt-3.5-turbo",
    "gpt-3.5-turbo-0125",
    "gpt-3.5-turbo-1106",
    "gpt-3.5-turbo-16k",
    "gpt-4.1-2025-04-14",
    "gpt-4.1-mini-2025-04-14",
    "gpt-4.1-nano-2025-04-14",
    "gpt-4o-2024-05-13",
    "gpt-4o-2024-08-06",
    "gpt-4o-2024-11-20",
    "gpt-4o-audio-preview",
    "gpt-4o-audio-preview-2024-12-17",
    "gpt-4o-audio-preview-2025-06-03",
    "gpt-4o-mini-2024-07-18",
    "gpt-4o-mini-audio-preview",
    "gpt-4o-mini-audio-preview-2024-12-17",
    "gpt-4o-mini-search-preview",
    "gpt-4o-mini-search-preview-2025-03-11",
    "gpt-4o-search-preview",
    "gpt-4o-search-preview-2025-03-11",
    "gpt-5-2025-08-07",
    "gpt-5-mini-2025-08-07",
    "gpt-5-nano-2025-08-07",
    "gpt-5.1-2025-11-13",
    "gpt-5.2-2025-12-11",
    "gpt-5.2-pro-2025-12-11",
    "gpt-5.4-2026-03-05",
    "gpt-5.4-mini-2026-03-17",
    "gpt-5.4-nano-2026-03-17",
    "gpt-5.4-pro-2026-03-05",
    "gpt-5.5-2026-04-23",
    "o1",
    "o1-2024-12-17",
    "o3",
    "o3-2025-04-16",
    "o3-mini",
    "o3-mini-2025-01-31",
    "o4-mini",
    "o4-mini-2025-04-16",
    "gpt-5-pro-2025-10-06",
    "gpt-5.1-codex-max",
    "gpt-5.2-codex",
    "gpt-5.3-codex",
    "gpt-3.5-turbo-instruct",
    "gpt-3.5-turbo-instruct-0914",
];

/// `getOpenAILanguageModelEntry` strips a Bedrock provider/region prefix
/// before looking up the catalog.
fn strip_provider_prefix(model_id: &str) -> &str {
    if let Some(rest) = model_id.strip_prefix("openai.") {
        return rest;
    }
    for region in ["global", "us", "eu", "apac", "us-gov", "jp", "au", "ca"] {
        if let Some(rest) = model_id
            .strip_prefix(region)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_prefix("openai."))
        {
            return rest;
        }
    }
    model_id
}

/// Strip a `-YYYY-MM-DD` snapshot suffix as `getOpenAILanguageModelEntry`
/// does for dated snapshots of a listed model.
fn strip_date_snapshot_suffix(model_id: &str) -> Option<&str> {
    let bytes = model_id.as_bytes();
    if bytes.len() < 11 {
        return None;
    }
    let start = bytes.len() - 11;
    if !model_id.is_char_boundary(start) {
        return None;
    }
    let suffix = &bytes[start..];
    let is_digits = |range: std::ops::Range<usize>| suffix[range].iter().all(u8::is_ascii_digit);
    if suffix[0] == b'-'
        && is_digits(1..5)
        && suffix[5] == b'-'
        && is_digits(6..8)
        && suffix[8] == b'-'
        && is_digits(9..11)
    {
        Some(&model_id[..start])
    } else {
        None
    }
}

fn is_listed_model_without_prompt_cache_breakpoints(model_id: &str) -> bool {
    let model_id = strip_provider_prefix(model_id);
    if MODELS_WITHOUT_PROMPT_CACHE_BREAKPOINTS.contains(&model_id) {
        return true;
    }
    strip_date_snapshot_suffix(model_id)
        .is_some_and(|base| MODELS_WITHOUT_PROMPT_CACHE_BREAKPOINTS.contains(&base))
}
