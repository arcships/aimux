//! User-facing `ToolChoice` and `prepare_tool_choice`
//! (`ai/src/prompt/prepare-tool-choice.ts`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use aimux_provider::tool::LanguageModelV4ToolChoice;

/// How the model should choose tools, as the caller gives it
/// (`GenerateTextOptions.tool_choice`).
///
/// The AI SDK's user-level `ToolChoice`
/// (`ai@7.0.127 src/types/language-model.ts:102-106`):
/// `"auto" | "none" | "required" | { "type": "tool", "toolName": "..." }`.
/// This is a mixed tagged/untagged shape (unit variants as bare strings,
/// `Tool` variant as a tagged object), so serde is implemented by hand.
/// [`prepare_tool_choice`] turns it into the [`LanguageModelV4ToolChoice`]
/// a model call carries.
#[derive(Debug, Clone, Default, PartialEq, JsonSchema)]
#[schemars(schema_with = "tool_choice_schema")]
pub enum ToolChoice {
    /// Model decides whether to call a tool (default).
    #[default]
    Auto,
    /// Model must not call any tools.
    None,
    /// Model must call at least one tool.
    Required,
    /// Model must call the specified tool.
    Tool { tool_name: String },
}

/// The string form of a user's tool choice.
#[derive(JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[allow(
    dead_code,
    reason = "schemars uses these variants to describe the string form of ToolChoice"
)]
pub enum ToolChoiceMode {
    Auto,
    None,
    Required,
}

/// The named-tool form of a user's tool choice.
#[derive(JsonSchema)]
#[schemars(schema_with = "tool_choice_tool_schema")]
pub struct ToolChoiceTool;

fn tool_choice_tool_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "object", "properties": {
        "type": { "const": "tool" }, "toolName": { "type": "string" }
    }, "required": ["type", "toolName"] })
}

fn tool_choice_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mode = generator.subschema_for::<ToolChoiceMode>();
    let tool = generator.subschema_for::<ToolChoiceTool>();
    schemars::json_schema!({ "x-aimux-codec": "ordered-untagged", "anyOf": [mode, tool] })
}

impl Serialize for ToolChoice {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;

        match self {
            ToolChoice::Auto => serializer.serialize_str("auto"),
            ToolChoice::None => serializer.serialize_str("none"),
            ToolChoice::Required => serializer.serialize_str("required"),
            ToolChoice::Tool { tool_name } => {
                let mut s = serializer.serialize_struct("ToolChoice", 2)?;
                s.serialize_field("type", "tool")?;
                s.serialize_field("toolName", tool_name)?;
                s.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ToolChoice {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Str(String),
            Tool {
                #[serde(rename = "type")]
                typ: String,
                #[serde(rename = "toolName")]
                tool_name: Option<String>,
            },
        }

        match Repr::deserialize(deserializer)? {
            Repr::Str(s) => match s.as_str() {
                "auto" => Ok(ToolChoice::Auto),
                "none" => Ok(ToolChoice::None),
                "required" => Ok(ToolChoice::Required),
                other => Err(D::Error::custom(format!(
                    "unknown toolChoice '{other}' (expected auto/none/required or {{type:\"tool\",toolName}})"
                ))),
            },
            Repr::Tool { typ, tool_name } => {
                if typ != "tool" {
                    return Err(D::Error::custom(format!(
                        "unknown toolChoice type '{typ}' (expected \"tool\")"
                    )));
                }
                let tool_name = tool_name.ok_or_else(|| {
                    D::Error::custom("toolChoice {type:\"tool\"} requires a toolName field")
                })?;
                Ok(ToolChoice::Tool { tool_name })
            }
        }
    }
}

/// The AI SDK's `prepareToolChoice`
/// (`ai@7.0.127 src/prompt/prepare-tool-choice.ts:4-15`): no choice is
/// `{type:"auto"}`, a string becomes `{type:<string>}`, and a tool choice
/// keeps its `toolName`.
#[must_use]
pub fn prepare_tool_choice(tool_choice: Option<ToolChoice>) -> LanguageModelV4ToolChoice {
    match tool_choice {
        None | Some(ToolChoice::Auto) => LanguageModelV4ToolChoice::Auto,
        Some(ToolChoice::None) => LanguageModelV4ToolChoice::None,
        Some(ToolChoice::Required) => LanguageModelV4ToolChoice::Required,
        Some(ToolChoice::Tool { tool_name }) => LanguageModelV4ToolChoice::Tool { tool_name },
    }
}
