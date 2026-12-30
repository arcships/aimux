//! `mistral-prepare-tools.ts`.

use serde_json::{Value, json};

use aimux_provider::options::LanguageModelV4ToolChoice;
use aimux_provider::tool::FunctionTool;

// ── Prepared tools ──────────────────────────────────────────────────────────

/// The result of preparing tools for a Mistral request body.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedTools {
    pub tools: Option<Vec<Value>>,
    pub tool_choice: Option<Value>,
    pub tool_warnings: Vec<String>,
}

/// Prepare `FunctionTool`s into the Mistral `tools` / `tool_choice` JSON shape.
///
/// Key difference from OpenAI: `LanguageModelV4ToolChoice::Required` maps to `"any"` (not
/// `"required"`), and `LanguageModelV4ToolChoice::Tool` names the function in
/// a native `{ type: "function", function: { name } }` choice.
#[must_use]
pub fn prepare_tools(
    tools: &Option<Vec<FunctionTool>>,
    tool_choice: Option<&LanguageModelV4ToolChoice>,
) -> PreparedTools {
    let non_empty = tools.as_ref().filter(|t| !t.is_empty());

    let tool_warnings: Vec<String> = Vec::new();

    let tools_opt = match non_empty {
        None => None,
        Some(tools) => {
            let mistral_tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    let mut func = json!({
                        "name": t.name,
                        "parameters": t.input_schema,
                    });
                    if let Some(ref desc) = t.description {
                        func["description"] = json!(desc);
                    }
                    if let Some(strict) = t.strict {
                        func["strict"] = json!(strict);
                    }
                    json!({ "type": "function", "function": func })
                })
                .collect();
            Some(mistral_tools)
        }
    };

    let tool_choice_opt = match (&tools_opt, tool_choice) {
        (None, _) => None,
        (Some(_), None) => None,
        (Some(_), Some(tc)) => match tc {
            LanguageModelV4ToolChoice::Auto => Some(json!("auto")),
            LanguageModelV4ToolChoice::None => Some(json!("none")),
            LanguageModelV4ToolChoice::Required => Some(json!("any")),
            LanguageModelV4ToolChoice::Tool { tool_name } => Some(json!({
                "type": "function",
                "function": { "name": tool_name },
            })),
        },
    };

    PreparedTools {
        tools: tools_opt,
        tool_choice: tool_choice_opt,
        tool_warnings,
    }
}
