//! Tool preparation for the Anthropic provider.
//!
//! Faithful Rust port of the function-tool and tool-choice handling of the
//! TypeScript `prepareTools` in `packages/anthropic/src/anthropic-prepare-tools.ts`,
//! plus provider-defined tools (computer use, web search, code execution, ...)
//! via [`prepare_tools_with_provider`].
//!

use aimux_provider_utils::provider_support::anthropic_tools::{
    prepare_provider_tool, prepare_tool_choice, selected_tool_name,
};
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
    let mut validator = CacheControlValidator::for_options_name(CANONICAL);
    let mut result = prepare_tools_with_validator(
        tools,
        tool_choice,
        disable_parallel_tool_use,
        supports_structured_output,
        supports_strict_tools,
        default_eager_input_streaming,
        rejects_forced_tool_use,
        CANONICAL,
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
    let mut tool_warnings = Vec::new();
    let mut betas = IndexSet::new();
    let Some(tools) = tools.filter(|tools| !tools.is_empty()) else {
        return Ok(PreparedTools {
            tools: None,
            tool_choice: None,
            tool_warnings,
            betas,
        });
    };
    let mut definitions = Vec::with_capacity(tools.len());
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
                definitions.push(def);
            }
            AnthropicTool::Provider { id, args, .. } => {
                if let Some(def) = prepare_provider_tool(id, args, &mut betas, &mut tool_warnings)?
                {
                    definitions.push(def);
                }
            }
        }
    }
    if let Some(name) = selected_tool_name(tool_choice, rejects_forced_tool_use) {
        definitions.retain(|tool| tool.get("name").and_then(Value::as_str) == Some(name));
    }
    let tool_choice = prepare_tool_choice(
        tool_choice,
        disable_parallel_tool_use,
        rejects_forced_tool_use,
        &mut tool_warnings,
    );

    Ok(PreparedTools {
        tools: Some(definitions),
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

    if !supports_strict_tools && tool.strict == Some(true) {
        tool_warnings.push(Warning::Unsupported {
                feature: "strict".to_string(),
                details: Some(format!(
                    "Tool '{}' has strict: true, but strict mode is not supported by this provider. The strict property will be ignored.",
                    tool.name
                )),
            });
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
    if supports_strict_tools && let Some(strict) = tool.strict {
        def["strict"] = json!(strict);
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
