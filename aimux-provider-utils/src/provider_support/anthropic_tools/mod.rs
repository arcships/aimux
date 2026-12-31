//! Provider-defined tools and tool choice for Anthropic Messages and Bedrock Converse.

pub mod sanitize_json_schema;
pub use sanitize_json_schema::sanitize_json_schema;

use aimux_provider::AiMuxError;
use aimux_provider::tool::LanguageModelV4ToolChoice;
use aimux_provider::types::Warning;
use indexmap::IndexSet;
use serde_json::{Map, Value, json};

/// Limit the declarations to one tool when the host cannot force a specific tool.
#[must_use]
pub fn selected_tool_name(
    choice: Option<&LanguageModelV4ToolChoice>,
    rejects_forced_tool_use: bool,
) -> Option<&str> {
    match choice {
        Some(LanguageModelV4ToolChoice::Tool { tool_name }) if rejects_forced_tool_use => {
            Some(tool_name)
        }
        _ => None,
    }
}

/// Convert the requested choice and report any unsupported forced choice.
pub fn prepare_tool_choice(
    tool_choice: Option<&LanguageModelV4ToolChoice>,
    disable_parallel_tool_use: bool,
    rejects_forced_tool_use: bool,
    tool_warnings: &mut Vec<Warning>,
) -> Option<Value> {
    let with_disable = |mut choice: Value| {
        if disable_parallel_tool_use {
            choice["disable_parallel_tool_use"] = json!(true);
        }
        choice
    };
    let auto_choice = || with_disable(json!({ "type": "auto" }));

    // `none` is a native Anthropic tool choice: the declared tools stay in
    // the request (server-tool and tool-search history needs them), and
    // `disable_parallel_tool_use` is not attached to it.
    match tool_choice {
        None => disable_parallel_tool_use.then(auto_choice),
        Some(LanguageModelV4ToolChoice::Auto) => Some(auto_choice()),
        Some(LanguageModelV4ToolChoice::Required) => {
            if rejects_forced_tool_use {
                tool_warnings.push(Warning::Unsupported {
                    feature: "toolChoice".to_string(),
                    details: Some(
                        "toolChoice 'required' is not supported with this model or thinking configuration. Using 'auto' instead. Instruct the model to use a tool in the prompt and verify that a tool call was made.".to_string(),
                    ),
                });
                Some(auto_choice())
            } else {
                Some(with_disable(json!({ "type": "any" })))
            }
        }
        Some(LanguageModelV4ToolChoice::None) => Some(json!({ "type": "none" })),
        Some(LanguageModelV4ToolChoice::Tool { tool_name }) => {
            if rejects_forced_tool_use {
                tool_warnings.push(Warning::Unsupported {
                    feature: "toolChoice".to_string(),
                    details: Some(format!(
                        "toolChoice 'tool' is not supported with this model or thinking configuration. Only the '{tool_name}' tool is sent with 'auto' tool choice. Instruct the model to use the tool in the prompt and verify that a tool call was made."
                    )),
                });
                Some(auto_choice())
            } else {
                Some(with_disable(json!({ "type": "tool", "name": tool_name })))
            }
        }
    }
}

/// Prepare a provider-defined tool and collect its beta headers and warnings.
///
/// # Errors
/// Returns `InvalidArgument` for a malformed tool configuration.
pub fn prepare_provider_tool(
    id: &str,
    args: &Map<String, Value>,
    betas: &mut IndexSet<String>,
    warnings: &mut Vec<Warning>,
) -> Result<Option<Value>, AiMuxError> {
    validate_provider_tool_args(id, args)?;
    let definition = provider_tool_definition(id, args, betas);
    if definition.is_none() {
        warnings.push(Warning::Unsupported {
            feature: format!("provider-defined tool {id}"),
            details: None,
        });
    }
    Ok(definition)
}

/// Read a camelCase arg from the `args` object, returning `Value::Null` when
/// absent (mirroring the TS `undefined`-when-absent field behaviour).
fn arg(args: &Map<String, Value>, key: &str) -> Value {
    args.get(key).cloned().unwrap_or(Value::Null)
}

/// Map a provider-defined tool `id` to its Anthropic tool definition, returning
/// `None` (so the caller emits an "unsupported" warning) when the id is unknown.
fn provider_tool_definition(
    id: &str,
    args: &Map<String, Value>,
    betas: &mut IndexSet<String>,
) -> Option<Value> {
    let mut def = match id {
        "anthropic.computer_20241022" => {
            betas.insert("computer-use-2024-10-22".to_string());
            json!({
                "name": "computer",
                "type": "computer_20241022",
                "display_width_px": arg(args, "displayWidthPx"),
                "display_height_px": arg(args, "displayHeightPx"),
                "display_number": arg(args, "displayNumber"),
            })
        }
        "anthropic.computer_20250124" => {
            betas.insert("computer-use-2025-01-24".to_string());
            json!({
                "name": "computer",
                "type": "computer_20250124",
                "display_width_px": arg(args, "displayWidthPx"),
                "display_height_px": arg(args, "displayHeightPx"),
                "display_number": arg(args, "displayNumber"),
            })
        }
        "anthropic.computer_20251124" => {
            betas.insert("computer-use-2025-11-24".to_string());
            json!({
                "name": "computer",
                "type": "computer_20251124",
                "display_width_px": arg(args, "displayWidthPx"),
                "display_height_px": arg(args, "displayHeightPx"),
                "display_number": arg(args, "displayNumber"),
                "enable_zoom": arg(args, "enableZoom"),
            })
        }
        "anthropic.computer_toolset_20260801" => {
            let mut def = json!({ "type": "computer_toolset_20260801" });
            if let Some(configs) = args.get("configs").and_then(Value::as_object) {
                let mapped: serde_json::Map<String, Value> = configs
                    .iter()
                    .map(|(member, config)| {
                        let mut value = json!({});
                        for (source, target) in
                            [("enabled", "enabled"), ("deferLoading", "defer_loading")]
                        {
                            if let Some(option) =
                                config.get(source).filter(|value| !value.is_null())
                            {
                                value[target] = option.clone();
                            }
                        }
                        (member.clone(), value)
                    })
                    .collect();
                def["configs"] = Value::Object(mapped);
            }
            def
        }
        "anthropic.text_editor_20241022" => {
            betas.insert("computer-use-2024-10-22".to_string());
            json!({ "name": "str_replace_editor", "type": "text_editor_20241022" })
        }
        "anthropic.text_editor_20250124" => {
            betas.insert("computer-use-2025-01-24".to_string());
            json!({ "name": "str_replace_editor", "type": "text_editor_20250124" })
        }
        "anthropic.text_editor_20250429" => {
            betas.insert("computer-use-2025-01-24".to_string());
            json!({ "name": "str_replace_based_edit_tool", "type": "text_editor_20250429" })
        }
        "anthropic.text_editor_20250728" => {
            json!({
                "name": "str_replace_based_edit_tool",
                "type": "text_editor_20250728",
                "max_characters": arg(args, "maxCharacters"),
            })
        }
        "anthropic.bash_20241022" => {
            betas.insert("computer-use-2024-10-22".to_string());
            json!({ "name": "bash", "type": "bash_20241022" })
        }
        "anthropic.bash_20250124" => {
            betas.insert("computer-use-2025-01-24".to_string());
            json!({ "name": "bash", "type": "bash_20250124" })
        }
        "anthropic.memory_20250818" => {
            betas.insert("context-management-2025-06-27".to_string());
            json!({ "name": "memory", "type": "memory_20250818" })
        }
        "anthropic.code_execution_20250522" => {
            betas.insert("code-execution-2025-05-22".to_string());
            json!({ "type": "code_execution_20250522", "name": "code_execution" })
        }
        "anthropic.code_execution_20250825" => {
            betas.insert("code-execution-2025-08-25".to_string());
            json!({ "type": "code_execution_20250825", "name": "code_execution" })
        }
        "anthropic.code_execution_20260120" => {
            json!({ "type": "code_execution_20260120", "name": "code_execution" })
        }
        "anthropic.web_search_20250305" => {
            json!({
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": arg(args, "maxUses"),
                "allowed_domains": arg(args, "allowedDomains"),
                "blocked_domains": arg(args, "blockedDomains"),
                "user_location": arg(args, "userLocation"),
            })
        }
        "anthropic.web_search_20260209" => {
            betas.insert("code-execution-web-tools-2026-02-09".to_string());
            json!({
                "type": "web_search_20260209",
                "name": "web_search",
                "max_uses": arg(args, "maxUses"),
                "allowed_domains": arg(args, "allowedDomains"),
                "blocked_domains": arg(args, "blockedDomains"),
                "user_location": arg(args, "userLocation"),
            })
        }
        "anthropic.web_fetch_20250910" => {
            betas.insert("web-fetch-2025-09-10".to_string());
            json!({
                "type": "web_fetch_20250910",
                "name": "web_fetch",
                "max_uses": arg(args, "maxUses"),
                "allowed_domains": arg(args, "allowedDomains"),
                "blocked_domains": arg(args, "blockedDomains"),
                "citations": arg(args, "citations"),
                "max_content_tokens": arg(args, "maxContentTokens"),
            })
        }
        "anthropic.web_fetch_20260209" => {
            betas.insert("code-execution-web-tools-2026-02-09".to_string());
            json!({
                "type": "web_fetch_20260209",
                "name": "web_fetch",
                "max_uses": arg(args, "maxUses"),
                "allowed_domains": arg(args, "allowedDomains"),
                "blocked_domains": arg(args, "blockedDomains"),
                "citations": arg(args, "citations"),
                "max_content_tokens": arg(args, "maxContentTokens"),
            })
        }
        "anthropic.web_search_20260318" => json!({
            "type": "web_search_20260318", "name": "web_search",
            "max_uses": arg(args, "maxUses"),
            "allowed_domains": arg(args, "allowedDomains"),
            "blocked_domains": arg(args, "blockedDomains"),
            "user_location": arg(args, "userLocation"),
            "response_inclusion": arg(args, "responseInclusion"),
        }),
        "anthropic.web_fetch_20260318" => json!({
            "type": "web_fetch_20260318", "name": "web_fetch",
            "max_uses": arg(args, "maxUses"),
            "allowed_domains": arg(args, "allowedDomains"),
            "blocked_domains": arg(args, "blockedDomains"),
            "citations": arg(args, "citations"),
            "max_content_tokens": arg(args, "maxContentTokens"),
            "use_cache": arg(args, "useCache"),
            "response_inclusion": arg(args, "responseInclusion"),
        }),
        "anthropic.tool_search_regex_20251119" => {
            json!({ "name": "tool_search_tool_regex", "type": "tool_search_tool_regex_20251119" })
        }
        "anthropic.tool_search_bm25_20251119" => {
            json!({ "name": "tool_search_tool_bm25", "type": "tool_search_tool_bm25_20251119" })
        }
        "anthropic.advisor_20260301" => {
            betas.insert("advisor-tool-2026-03-01".to_string());
            let mut def = json!({
                "type": "advisor_20260301",
                "name": "advisor",
                "model": arg(args, "model"),
            });
            if args.get("maxUses").is_some() {
                def["max_uses"] = arg(args, "maxUses");
            }
            if args.get("maxTokens").is_some() {
                def["max_tokens"] = arg(args, "maxTokens");
            }
            if args.get("caching").is_some() {
                def["caching"] = arg(args, "caching");
            }
            def
        }
        _ => return None,
    };
    if let Some(fields) = def.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    Some(def)
}

/// Check a provider-defined tool's `args` against the schema `prepareTools`
/// validates them with (`validateTypes` in `anthropic-prepare-tools.ts`).
/// Upstream validates only these tools; the others pass their args through
/// unchecked.
fn validate_provider_tool_args(id: &str, args: &Map<String, Value>) -> Result<(), AiMuxError> {
    let optional = |name: &str, valid: fn(&Value) -> bool| args.get(name).is_none_or(valid);
    let web_tool = || {
        optional("maxUses", Value::is_number)
            && optional("allowedDomains", strings)
            && optional("blockedDomains", strings)
    };
    let valid = match id {
        "anthropic.web_fetch_20250910"
        | "anthropic.web_fetch_20260209"
        | "anthropic.web_fetch_20260318" => {
            web_tool()
                && optional("citations", |v| {
                    v.is_object() && v.get("enabled").is_some_and(Value::is_boolean)
                })
                && optional("maxContentTokens", Value::is_number)
                && (id != "anthropic.web_fetch_20260318"
                    || (optional("useCache", Value::is_boolean)
                        && optional("responseInclusion", response_inclusion)))
        }
        "anthropic.web_search_20250305"
        | "anthropic.web_search_20260209"
        | "anthropic.web_search_20260318" => {
            web_tool()
                && optional("userLocation", |v| {
                    v.is_object()
                        && v.get("type").and_then(Value::as_str) == Some("approximate")
                        && ["city", "region", "country", "timezone"]
                            .iter()
                            .all(|key| v.get(*key).is_none_or(Value::is_string))
                })
                && (id != "anthropic.web_search_20260318"
                    || optional("responseInclusion", response_inclusion))
        }
        "anthropic.advisor_20260301" => {
            args.get("model").is_some_and(Value::is_string)
                && optional("maxUses", Value::is_number)
                && optional("maxTokens", |v| {
                    v.as_f64().is_some_and(|n| {
                        (1024.0..=9_007_199_254_740_991.0).contains(&n) && n.fract() == 0.0
                    })
                })
                && optional("caching", |v| {
                    v.is_object()
                        && v.get("type").and_then(Value::as_str) == Some("ephemeral")
                        && matches!(v.get("ttl").and_then(Value::as_str), Some("5m" | "1h"))
                })
        }
        "anthropic.text_editor_20250728" => optional("maxCharacters", Value::is_number),
        "anthropic.computer_toolset_20260801" => optional("configs", |v| {
            v.as_object().is_some_and(|configs| {
                configs.iter().all(|(member, config)| {
                    COMPUTER_TOOLSET_MEMBERS.contains(&member.as_str())
                        && config.is_object()
                        && ["enabled", "deferLoading"]
                            .iter()
                            .all(|key| config.get(*key).is_none_or(Value::is_boolean))
                })
            })
        }),
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(AiMuxError::invalid_argument(format!(
            "Invalid configuration for provider-defined tool {id}"
        )))
    }
}

/// `computerToolset_20260801Members` in `tool/computer-toolset_20260801.ts`.
const COMPUTER_TOOLSET_MEMBERS: [&str; 17] = [
    "screenshot",
    "zoom",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "left_click_drag",
    "mouse_move",
    "left_mouse_down",
    "left_mouse_up",
    "cursor_position",
    "scroll",
    "type",
    "key",
    "hold_key",
    "wait",
];

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|values| values.iter().all(Value::is_string))
}

fn response_inclusion(value: &Value) -> bool {
    matches!(value.as_str(), Some("full" | "excluded"))
}
