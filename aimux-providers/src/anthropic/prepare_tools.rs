//! Tool preparation for the Anthropic provider.
//!
//! Faithful Rust port of the function-tool and tool-choice handling of the
//! TypeScript `prepareTools` in `packages/anthropic/src/anthropic-prepare-tools.ts`,
//! plus provider-defined tools (computer use, web search, code execution, ...)
//! via [`prepare_tools_with_provider`].
//!

use indexmap::IndexSet;

use aimux_provider::AiMuxError;
use aimux_provider::tool::FunctionTool;
use aimux_provider::tool::LanguageModelV4ToolChoice;
use aimux_provider::types::Warning;
use serde_json::{Map, Value, json};

use super::get_cache_control::CacheControlValidator;
use super::language_model_options::{CANONICAL, anthropic_options_in};

/// Result of [`prepare_tools`] / [`prepare_tools_with_provider`].
#[derive(Debug, Clone)]
pub struct PreparedTools {
    /// Anthropic tool definitions, or `None` when there are no tools.
    pub tools: Option<Vec<Value>>,
    /// Anthropic `tool_choice` value, or `None` when not applicable.
    pub tool_choice: Option<Value>,
    /// Warnings emitted while preparing tools.
    pub tool_warnings: Vec<Warning>,
    /// Beta headers required by the prepared tools.
    pub betas: IndexSet<String>,
}

const BETA_STRUCTURED_OUTPUTS: &str = "structured-outputs-2025-11-13";
const BETA_ADVANCED_TOOL_USE: &str = "advanced-tool-use-2025-11-20";

/// Prepare `FunctionTool`s into the Anthropic `tools` / `tool_choice` shape.
///
/// `disable_parallel_tool_use` mirrors the TS `disableParallelToolUse` flag and
/// is attached to the chosen `tool_choice` when set. `default_eager_input_streaming`
/// is the model-level default for `eager_input_streaming` on function tools.
///
/// # Errors
///
/// Never for function tools; the `Result` is the one of
/// [`prepare_tools_with_provider`].
pub fn prepare_tools(
    tools: Option<&[FunctionTool]>,
    tool_choice: Option<&LanguageModelV4ToolChoice>,
    disable_parallel_tool_use: bool,
    supports_structured_output: bool,
    supports_strict_tools: bool,
    default_eager_input_streaming: bool,
    rejects_forced_tool_use: bool,
) -> Result<PreparedTools, AiMuxError> {
    let tools = tools.map(|tools| {
        tools
            .iter()
            .cloned()
            .map(AnthropicTool::Function)
            .collect::<Vec<_>>()
    });
    prepare_tools_with_provider(
        tools.as_deref(),
        tool_choice,
        disable_parallel_tool_use,
        supports_structured_output,
        supports_strict_tools,
        default_eager_input_streaming,
        rejects_forced_tool_use,
    )
}

// =============================================================================
// Provider-defined tools (computer use, web search, code execution, ...)
// =============================================================================

/// A tool definition that may be either a function tool or a provider-defined
/// tool (e.g. `anthropic.computer_20241022`). Mirrors the Vercel AI SDK
/// `LanguageModelV4CallOptions['tools']` discriminated union.
#[derive(Debug, Clone)]
pub enum AnthropicTool {
    /// A user-defined function tool.
    Function(FunctionTool),
    /// A provider-defined tool, identified by its `id` (e.g.
    /// `anthropic.computer_20241022`), with a display `name` and tool-specific
    /// `args` (a JSON object with camelCase keys).
    Provider {
        id: String,
        name: String,
        args: Map<String, Value>,
    },
}

/// Read a camelCase arg from the `args` object, returning `Value::Null` when
/// absent (mirroring the TS `undefined`-when-absent field behaviour).
fn arg(args: &Map<String, Value>, key: &str) -> Value {
    args.get(key).cloned().unwrap_or(Value::Null)
}

/// Prepare a mix of function and provider-defined tools into the Anthropic
/// `tools` / `tool_choice` shape. This is the provider-tool-aware counterpart of
/// [`prepare_tools`]; it mirrors the TS `prepareTools` `case 'provider'` branch.
///
/// # Errors
///
/// [`AiMuxError::invalid_argument`] when a provider-defined tool's `args` do
/// not match the schema upstream validates them against.
pub fn prepare_tools_with_provider(
    tools: Option<&[AnthropicTool]>,
    tool_choice: Option<&LanguageModelV4ToolChoice>,
    disable_parallel_tool_use: bool,
    supports_structured_output: bool,
    supports_strict_tools: bool,
    default_eager_input_streaming: bool,
    rejects_forced_tool_use: bool,
) -> Result<PreparedTools, AiMuxError> {
    prepare_tools_for(
        tools,
        tool_choice,
        disable_parallel_tool_use,
        supports_structured_output,
        supports_strict_tools,
        default_eager_input_streaming,
        rejects_forced_tool_use,
        CANONICAL,
    )
}

/// [`prepare_tools_with_provider`] for a provider whose providerOptions key is
/// `options_name`: a tool's options are read from `anthropic` merged with that
/// key, the custom one winning.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_tools_for(
    tools: Option<&[AnthropicTool]>,
    tool_choice: Option<&LanguageModelV4ToolChoice>,
    disable_parallel_tool_use: bool,
    supports_structured_output: bool,
    supports_strict_tools: bool,
    default_eager_input_streaming: bool,
    rejects_forced_tool_use: bool,
    options_name: &str,
) -> Result<PreparedTools, AiMuxError> {
    let mut validator = CacheControlValidator::for_options_name(options_name);
    let mut result = prepare_tools_with_validator(
        tools,
        tool_choice,
        disable_parallel_tool_use,
        supports_structured_output,
        supports_strict_tools,
        default_eager_input_streaming,
        rejects_forced_tool_use,
        options_name,
        &mut validator,
    )?;
    result.tool_warnings.extend(validator.take_warnings());
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_tools_with_validator(
    tools: Option<&[AnthropicTool]>,
    tool_choice: Option<&LanguageModelV4ToolChoice>,
    disable_parallel_tool_use: bool,
    supports_structured_output: bool,
    supports_strict_tools: bool,
    default_eager_input_streaming: bool,
    rejects_forced_tool_use: bool,
    options_name: &str,
    validator: &mut CacheControlValidator,
) -> Result<PreparedTools, AiMuxError> {
    // Empty arrays are coerced to "no tools" to match the TS behaviour.
    let non_empty = tools.filter(|&t| !t.is_empty());

    let mut tool_warnings: Vec<Warning> = Vec::new();
    let mut betas: IndexSet<String> = IndexSet::new();

    let tools_opt = match non_empty {
        None => None,
        Some(tools) => {
            let mut anthropic_tools: Vec<Value> = Vec::new();
            for tool in tools {
                match tool {
                    AnthropicTool::Function(ft) => {
                        let mut def = prepare_function_tool(
                            ft,
                            supports_structured_output,
                            supports_strict_tools,
                            default_eager_input_streaming,
                            options_name,
                            &mut betas,
                            &mut tool_warnings,
                        );
                        if let Some(cache_control) = validator.get_cache_control(
                            ft.provider_options.as_ref(),
                            "tool definition",
                            true,
                        ) {
                            def["cache_control"] = cache_control;
                        }
                        anthropic_tools.push(def);
                    }
                    AnthropicTool::Provider { id, name: _, args } => {
                        validate_provider_tool_args(id, args)?;
                        if let Some(def) = prepare_provider_tool(id, args, &mut betas) {
                            anthropic_tools.push(def);
                        } else {
                            tool_warnings.push(Warning::Unsupported {
                                feature: format!("provider-defined tool {id}"),
                                details: None,
                            });
                        }
                    }
                }
            }
            Some(anthropic_tools)
        }
    };

    let Some(tools) = tools_opt else {
        return Ok(PreparedTools {
            tools: None,
            tool_choice: None,
            tool_warnings,
            betas,
        });
    };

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
    let (tools, tool_choice) = match tool_choice {
        None => {
            let choice = disable_parallel_tool_use
                .then(|| json!({ "type": "auto", "disable_parallel_tool_use": true }));
            (tools, choice)
        }
        Some(LanguageModelV4ToolChoice::Auto) => (tools, Some(auto_choice())),
        Some(LanguageModelV4ToolChoice::Required) => {
            if rejects_forced_tool_use {
                tool_warnings.push(Warning::Unsupported {
                    feature: "toolChoice".to_string(),
                    details: Some(
                        "toolChoice 'required' is not supported with this model or thinking configuration. Using 'auto' instead. Instruct the model to use a tool in the prompt and verify that a tool call was made.".to_string(),
                    ),
                });
                (tools, Some(auto_choice()))
            } else {
                (tools, Some(with_disable(json!({ "type": "any" }))))
            }
        }
        Some(LanguageModelV4ToolChoice::None) => (tools, Some(json!({ "type": "none" }))),
        Some(LanguageModelV4ToolChoice::Tool { tool_name }) => {
            if rejects_forced_tool_use {
                tool_warnings.push(Warning::Unsupported {
                    feature: "toolChoice".to_string(),
                    details: Some(format!(
                        "toolChoice 'tool' is not supported with this model or thinking configuration. Only the '{tool_name}' tool is sent with 'auto' tool choice. Instruct the model to use the tool in the prompt and verify that a tool call was made."
                    )),
                });
                let selected = tools
                    .into_iter()
                    .filter(|tool| {
                        tool.get("name").and_then(Value::as_str) == Some(tool_name.as_str())
                    })
                    .collect();
                (selected, Some(auto_choice()))
            } else {
                (
                    tools,
                    Some(with_disable(json!({ "type": "tool", "name": tool_name }))),
                )
            }
        }
    };

    Ok(PreparedTools {
        tools: Some(tools),
        tool_choice,
        tool_warnings,
        betas,
    })
}

/// Prepare a single function tool into an Anthropic tool definition. Shared
/// between [`prepare_tools`] and [`prepare_tools_with_provider`].
fn prepare_function_tool(
    tool: &FunctionTool,
    supports_structured_output: bool,
    supports_strict_tools: bool,
    default_eager_input_streaming: bool,
    options_name: &str,
    betas: &mut IndexSet<String>,
    tool_warnings: &mut Vec<Warning>,
) -> Value {
    let tool_options = anthropic_options_in(tool.provider_options.as_ref(), options_name);
    let anthropic_options = tool_options.as_ref();

    let eager_input_streaming = anthropic_options
        .and_then(|o| o.get("eagerInputStreaming"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(default_eager_input_streaming);
    let defer_loading = anthropic_options
        .and_then(|o| o.get("deferLoading"))
        .and_then(serde_json::Value::as_bool);
    let allowed_callers = anthropic_options.and_then(|o| o.get("allowedCallers"));

    #[allow(clippy::collapsible_if, reason = "let-chain not stable on 1.97")]
    if !supports_strict_tools {
        if tool.strict == Some(true) {
            tool_warnings.push(Warning::Unsupported {
                feature: "strict".to_string(),
                details: Some(format!(
                    "Tool '{}' has strict: true, but strict mode is not supported by this provider. The strict property will be ignored.",
                    tool.name
                )),
            });
        }
    }

    let mut def = json!({
        "name": tool.name,
        "input_schema": tool.input_schema,
    });
    if let Some(ref desc) = tool.description {
        def["description"] = json!(desc);
    }
    if eager_input_streaming {
        def["eager_input_streaming"] = json!(true);
    }
    #[allow(clippy::collapsible_if, reason = "let-chain not stable on 1.97")]
    if supports_strict_tools {
        if let Some(strict) = tool.strict {
            def["strict"] = json!(strict);
        }
    }
    if let Some(dl) = defer_loading {
        def["defer_loading"] = json!(dl);
    }
    if let Some(ac) = allowed_callers {
        def["allowed_callers"] = ac.clone();
    }
    if let Some(ref examples) = tool.input_examples {
        let inputs: Vec<&Map<String, Value>> = examples.iter().map(|e| &e.input).collect();
        def["input_examples"] = json!(inputs);
    }

    if supports_structured_output && supports_strict_tools {
        betas.insert(BETA_STRUCTURED_OUTPUTS.to_string());
    }
    if tool.input_examples.is_some() || allowed_callers.is_some() {
        betas.insert(BETA_ADVANCED_TOOL_USE.to_string());
    }

    def
}

/// Map a provider-defined tool `id` to its Anthropic tool definition, returning
/// `None` (so the caller emits an "unsupported" warning) when the id is unknown.
pub(crate) fn prepare_provider_tool(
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
pub(crate) fn validate_provider_tool_args(
    id: &str,
    args: &Map<String, Value>,
) -> Result<(), AiMuxError> {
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
