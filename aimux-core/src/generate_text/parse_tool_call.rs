//! Parse and validate provider tool calls at the Core boundary.
//!
//! Rust port of the AI SDK's `parse-tool-call.ts`
//! (`packages/ai/src/generate-text/parse-tool-call.ts`). Providers deliver the
//! model's raw argument text; Core owns JSON parsing, prototype-pollution
//! rejection, schema validation, and the one-shot repair callback.

#[cfg(feature = "generate-text")]
use std::future::Future;
#[cfg(feature = "generate-text")]
use std::sync::Arc;

#[cfg(feature = "generate-text")]
use async_trait::async_trait;
use serde_json::Value;

#[cfg(feature = "generate-text")]
use crate::generate_text::ToolCall;
#[cfg(feature = "generate-text")]
use crate::output::{type_validation_error, validator_error};
#[cfg(feature = "generate-text")]
use aimux_provider::error::SourceError;
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::tool::RawToolCall;
#[cfg(feature = "generate-text")]
use aimux_provider::tool::Tool;

/// The AI SDK's `JSONParseError` (`@ai-sdk/provider` `errors/json-parse-error.ts`):
/// its message, with the parser's error as its cause.
pub(crate) fn json_parse_error(
    text: &str,
    message: &str,
    source: Option<&(dyn std::error::Error + 'static)>,
) -> AiMuxError {
    AiMuxError::JsonParse {
        message: format!("JSON parsing failed: Text: {text}.\nError message: {message}"),
        cause: source.map(ErrorCause::source),
    }
}

/// Context supplied to a one-shot tool-call repair callback.
#[cfg(feature = "generate-text")]
#[derive(Debug, Clone)]
pub struct ToolCallRepairContext {
    pub instructions: Option<String>,
    /// Deprecated AI SDK-compatible alias for `instructions`.
    pub system: Option<String>,
    pub messages: Vec<aimux_provider_utils::message::ModelMessage>,
    pub tool_call: RawToolCall,
    pub tools: Vec<Tool>,
    pub error: AiMuxError,
}

#[cfg(feature = "generate-text")]
impl ToolCallRepairContext {
    /// Return the JSON Schema for a named function tool in this repair step.
    ///
    /// Never fails, matching the AI SDK's `inputSchema` repair argument: a
    /// name that does not resolve to a function tool (unknown — the NoSuchTool
    /// repair scenario — or a provider tool, which carries no schema at this
    /// layer) yields the AI SDK's default empty-object schema.
    #[must_use]
    pub fn input_schema(&self, tool_name: &str) -> Value {
        self.tools
            .iter()
            .find_map(|tool| match tool {
                Tool::Function(tool) if tool.name == tool_name => Some(tool.input_schema.clone()),
                _ => None,
            })
            .unwrap_or_else(|| {
                serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                })
            })
    }
}

/// A one-shot repair hook for invalid tool calls.
///
/// The Rust form of the AI SDK's `experimental_repairToolCall`. Core calls
/// [`repair`](Self::repair) at most once per invalid call, and parses and
/// validates the returned call from scratch. Returning `Ok(None)` keeps the
/// original validation error; an `Err` becomes a `ToolCallRepair` error that
/// keeps both the original failure and the cause.
///
/// Any `Fn(ToolCallRepairContext) -> impl Future<Output = Result<Option<RawToolCall>, AiMuxError>>`
/// implements this trait, so a closure works wherever a hook does.
///
/// ```
/// use aimux_core::parse_tool_call::{RepairToolCall, ToolCallRepair, ToolCallRepairContext};
/// use aimux_provider::error::AiMuxError;
/// use aimux_provider::tool::RawToolCall;
///
/// struct RenameTool(&'static str);
///
/// #[async_trait::async_trait]
/// impl RepairToolCall for RenameTool {
///     async fn repair(
///         &self,
///         context: ToolCallRepairContext,
///     ) -> Result<Option<RawToolCall>, AiMuxError> {
///         Ok(Some(RawToolCall {
///             tool_name: self.0.into(),
///             ..context.tool_call
///         }))
///     }
/// }
///
/// let repair = ToolCallRepair::from(RenameTool("weather"));
/// ```
#[cfg(feature = "generate-text")]
#[async_trait]
pub trait RepairToolCall: Send + Sync {
    /// Return a replacement call, `None` to keep the original error, or an
    /// error to report the repair as failed.
    async fn repair(
        &self,
        context: ToolCallRepairContext,
    ) -> Result<Option<RawToolCall>, AiMuxError>;
}

#[cfg(feature = "generate-text")]
#[async_trait]
impl<F, Fut> RepairToolCall for F
where
    F: Fn(ToolCallRepairContext) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Option<RawToolCall>, AiMuxError>> + Send,
{
    async fn repair(
        &self,
        context: ToolCallRepairContext,
    ) -> Result<Option<RawToolCall>, AiMuxError> {
        self(context).await
    }
}

/// A shared [`RepairToolCall`] hook, as carried by `GenerateTextOptions`.
///
/// Build one from a closure with [`ToolCallRepair::new`], or from any
/// [`RepairToolCall`] implementation with `From`.
#[cfg(feature = "generate-text")]
#[derive(Clone)]
pub struct ToolCallRepair(Arc<dyn RepairToolCall>);

#[cfg(feature = "generate-text")]
impl ToolCallRepair {
    /// Wrap a repair closure.
    #[must_use]
    pub fn new<F, Fut>(repair: F) -> Self
    where
        F: Fn(ToolCallRepairContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<RawToolCall>, AiMuxError>> + Send + 'static,
    {
        Self(Arc::new(repair))
    }

    async fn repair(
        &self,
        context: ToolCallRepairContext,
    ) -> Result<Option<RawToolCall>, AiMuxError> {
        self.0.repair(context).await
    }
}

#[cfg(feature = "generate-text")]
impl<T: RepairToolCall + 'static> From<T> for ToolCallRepair {
    fn from(repair: T) -> Self {
        Self(Arc::new(repair))
    }
}

#[cfg(feature = "generate-text")]
impl std::fmt::Debug for ToolCallRepair {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ToolCallRepair(<callback>)")
    }
}

/// Parse and validate a provider tool call using the AI SDK operation contract.
///
/// JSON is parsed exactly; partial-JSON repair is deliberately not automatic.
/// When a tool set was supplied, lookup, parsing, or schema validation failure
/// gives the optional repair callback one attempt. As in AI SDK, calls made
/// without a tool set bypass repair. A remaining failure is represented on the
/// returned call so callers retain both the model output and its typed error.
#[cfg(feature = "generate-text")]
pub async fn parse_tool_call(
    tool_call: RawToolCall,
    tools: Option<&[Tool]>,
    repair_tool_call: Option<&ToolCallRepair>,
    messages: &[aimux_provider_utils::message::ModelMessage],
    instructions: Option<&str>,
) -> ToolCall {
    let Some(tools) = tools else {
        let parsed = if tool_call.provider_executed == Some(true) && tool_call.dynamic == Some(true)
        {
            parse_json_input(&tool_call)
        } else {
            Err(AiMuxError::NoSuchTool {
                tool_name: tool_call.tool_name.clone(),
                available_tools: None,
                tool_input: Some(tool_call.input.clone()),
            })
        };
        return match parsed {
            Ok(input) => parsed_tool_call(tool_call, input, Some(true)),
            Err(error) => invalid_tool_call(tool_call, error),
        };
    };

    match parse_and_validate_tool_call(&tool_call, tools) {
        Ok((input, dynamic)) => parsed_tool_call(tool_call, input, dynamic),
        Err(original_error) => {
            let Some(repair_tool_call) = repair_tool_call else {
                return invalid_tool_call(tool_call, original_error);
            };
            let context = ToolCallRepairContext {
                instructions: instructions.map(str::to_owned),
                system: instructions.map(str::to_owned),
                messages: messages.to_vec(),
                tool_call: tool_call.clone(),
                tools: tools.to_vec(),
                error: original_error.clone(),
            };
            let outcome = match repair_tool_call.repair(context).await {
                Ok(Some(repaired)) => RepairOutcome::Repaired(repaired),
                Ok(None) => RepairOutcome::Unchanged,
                Err(repair_error) => RepairOutcome::Failed(repair_error),
            };
            apply_repair_outcome(tool_call, original_error, tools, outcome)
        }
    }
}

/// What a repair attempt produced, independent of how it was obtained (the
/// in-process [`ToolCallRepair`] closure, or a host reply that crossed the
/// bindings as JSON).
#[cfg(feature = "generate-text")]
pub(super) enum RepairOutcome {
    Repaired(RawToolCall),
    Unchanged,
    Failed(AiMuxError),
}

/// The AI SDK `parseToolCall` post-repair contract, shared by both paths.
///
/// Only a failing repair is wrapped in [`AiMuxError::ToolCallRepair`]
/// (`ai@7.0.127 parse-tool-call.ts:90-96`). A repaired call that fails to
/// parse or validate yields an invalid call built from the original call,
/// carrying the repaired call's own error unwrapped (`:103-110`, `:112-133`).
#[cfg(feature = "generate-text")]
pub(super) fn apply_repair_outcome(
    tool_call: RawToolCall,
    original_error: AiMuxError,
    tools: &[Tool],
    outcome: RepairOutcome,
) -> ToolCall {
    let cause = match outcome {
        RepairOutcome::Repaired(repaired) => match parse_and_validate_tool_call(&repaired, tools) {
            Ok((input, dynamic)) => return parsed_tool_call(repaired, input, dynamic),
            Err(repaired_error) => return invalid_tool_call(tool_call, repaired_error),
        },
        RepairOutcome::Unchanged => return invalid_tool_call(tool_call, original_error),
        RepairOutcome::Failed(repair_error) => repair_error,
    };
    invalid_tool_call(
        tool_call,
        AiMuxError::ToolCallRepair {
            original_error: Box::new(original_error),
            cause: Box::new(cause),
        },
    )
}

#[cfg(feature = "generate-text")]
pub(super) fn parse_and_validate_tool_call(
    tool_call: &RawToolCall,
    tools: &[Tool],
) -> Result<(Value, Option<bool>), AiMuxError> {
    let tool = tools.iter().find(|tool| match tool {
        Tool::Function(tool) => tool.name == tool_call.tool_name,
        Tool::Provider(tool) => tool.name == tool_call.tool_name,
    });

    let provider_dynamic =
        tool_call.provider_executed == Some(true) && tool_call.dynamic == Some(true);
    let Some(tool) = tool else {
        if provider_dynamic {
            return parse_json_input(tool_call).map(|input| (input, Some(true)));
        }
        return Err(AiMuxError::NoSuchTool {
            tool_name: tool_call.tool_name.clone(),
            tool_input: Some(tool_call.input.clone()),
            available_tools: Some(
                tools
                    .iter()
                    .map(|tool| match tool {
                        Tool::Function(tool) => tool.name.clone(),
                        Tool::Provider(tool) => tool.name.clone(),
                    })
                    .collect(),
            ),
        });
    };

    let input = parse_json_input(tool_call)?;
    let Tool::Function(function_tool) = tool else {
        return Ok((input, None));
    };
    let invalid = |cause: ErrorCause| AiMuxError::InvalidToolInput {
        tool_name: tool_call.tool_name.clone(),
        tool_input: tool_call.input.clone(),
        cause,
    };
    let validator =
        crate::schema_validator::validator_for(&function_tool.input_schema).map_err(|error| {
            invalid(
                SourceError {
                    message: format!("input schema is invalid: {error}"),
                    cause: Some(Box::new(validator_error(&error))),
                }
                .into(),
            )
        })?;
    // The cause is the AI SDK's `TypeValidationError`.
    validator.validate(&input).map_err(|error| {
        invalid(
            type_validation_error(&input, &error.to_string(), Some(validator_error(&error))).into(),
        )
    })?;
    Ok((input, None))
}

/// Parse a raw tool call's argument text into JSON, as `stream_text` does.
///
/// For hosts that drive `do_stream` and execute tools themselves (#463).
/// Empty or whitespace-only input is a zero-argument call and parses to `{}`.
/// No schema validation or repair runs here.
///
/// # Errors
///
/// [`AiMuxError::InvalidToolInput`], whose cause is the JSON parse error, when
/// the text is not valid JSON or holds a `__proto__` key or a `constructor`
/// object with a `prototype` key at any depth.
///
/// ```
/// use aimux_core::parse_tool_call::parse_json_input;
/// use aimux_provider::error::AiMuxError;
/// use aimux_provider::tool::RawToolCall;
/// use serde_json::json;
///
/// let call = |input: &str| RawToolCall {
///     tool_call_id: "call_1".into(),
///     tool_name: "weather".into(),
///     input: input.into(),
///     provider_executed: None,
///     dynamic: None,
///     provider_metadata: None,
/// };
/// assert_eq!(parse_json_input(&call(r#"{"city":"Paris"}"#)).unwrap(), json!({"city": "Paris"}));
/// assert_eq!(parse_json_input(&call("  ")).unwrap(), json!({}));
/// assert!(matches!(
///     parse_json_input(&call("{")),
///     Err(AiMuxError::InvalidToolInput { .. })
/// ));
/// assert!(matches!(
///     parse_json_input(&call(r#"{"__proto__":{}}"#)),
///     Err(AiMuxError::InvalidToolInput { .. })
/// ));
/// ```
pub fn parse_json_input(tool_call: &RawToolCall) -> Result<Value, AiMuxError> {
    if tool_call.input.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    // The cause is the AI SDK's `JSONParseError`.
    let invalid = |parse_error: AiMuxError| AiMuxError::InvalidToolInput {
        tool_name: tool_call.tool_name.clone(),
        tool_input: tool_call.input.clone(),
        cause: parse_error.into(),
    };
    let value: Value = parse_input_text(&tool_call.input).map_err(|error| {
        invalid(json_parse_error(
            &tool_call.input,
            &error.to_string(),
            Some(&error),
        ))
    })?;
    if contains_forbidden_prototype(&value) {
        return Err(invalid(json_parse_error(
            &tool_call.input,
            "Object contains forbidden prototype property",
            None,
        )));
    }
    Ok(value)
}

/// Parse tool-call argument text into the value `JSON.parse` gives, as far
/// as its JSON goes.
///
/// JavaScript has one number type, so `JSON.stringify(JSON.parse("1e2"))` is
/// `100`. serde_json keeps a number written with a fraction or an exponent
/// (`1e2`, `100.0`) as an `f64`, which it writes back as `100.0`. Each such
/// number that is integral is stored as the integer JavaScript prints (see
/// [`js_integer`]); every other number keeps serde_json's form.
fn parse_input_text(text: &str) -> serde_json::Result<Value> {
    let mut value: Value = serde_json::from_str(text)?;
    integral_floats_as_integers(&mut value);
    Ok(value)
}

fn integral_floats_as_integers(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if let Some(integer) = js_integer(number) {
                *number = integer;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(integral_floats_as_integers),
        Value::Object(map) => map.values_mut().for_each(integral_floats_as_integers),
        _ => {}
    }
}

/// The integer `JSON.stringify` writes for an integral, finite `f64`.
///
/// Below 1e21 JavaScript writes such a number without an exponent: its
/// shortest round-trip digits, then zeros (ECMA-262 `Number::toString`, step
/// 7). Rust's `Display` for `f64` writes the same digits, so `2 ** 60` is
/// `1152921504606847000` in both. `-0` is written `0`. `None` when the
/// number is not such a float, or when its digits do not fit an `i64` or a
/// `u64` (from about 1.8e19 up to 1e21), since serde_json has no larger
/// integer.
pub(super) fn js_integer(number: &serde_json::Number) -> Option<serde_json::Number> {
    if !number.is_f64() {
        return None;
    }
    let float = number.as_f64()?;
    if !float.is_finite() || float.fract() != 0.0 || float.abs() >= 1e21 {
        return None;
    }
    if float == 0.0 {
        return Some(0.into());
    }
    let digits = float.to_string();
    digits
        .parse::<i64>()
        .map(Into::into)
        .or_else(|_| digits.parse::<u64>().map(Into::into))
        .ok()
}

// Port of the AI SDK's secure JSON parse (fastify/secure-json-parse): a
// `__proto__` key, or a `constructor` object carrying a `prototype` key,
// anywhere in the tree marks the input invalid. Rust has no prototype
// pollution, but the parsed value crosses the FFI into JS and Python, and
// the valid/invalid classification must match upstream.
pub(crate) fn contains_forbidden_prototype(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let constructor_prototype = map
                .get("constructor")
                .and_then(Value::as_object)
                .is_some_and(|constructor| constructor.contains_key("prototype"));
            if map.contains_key("__proto__") || constructor_prototype {
                return true;
            }
            map.values().any(contains_forbidden_prototype)
        }
        Value::Array(items) => items.iter().any(contains_forbidden_prototype),
        _ => false,
    }
}

#[cfg(feature = "generate-text")]
fn parsed_tool_call(tool_call: RawToolCall, input: Value, dynamic: Option<bool>) -> ToolCall {
    ToolCall {
        tool_call_id: tool_call.tool_call_id,
        tool_name: tool_call.tool_name,
        input,
        provider_executed: tool_call.provider_executed,
        dynamic,
        provider_metadata: tool_call.provider_metadata,
        invalid: None,
        error: None,
    }
}

#[cfg(feature = "generate-text")]
fn invalid_tool_call(tool_call: RawToolCall, error: AiMuxError) -> ToolCall {
    // Best effort, for every failure including `NoSuchTool`, exactly as the
    // AI SDK's `parseToolCall` catch-all does (`parse-tool-call.ts:115-117`,
    // `safeParseJSON`): the parsed value when the text is valid JSON without
    // forbidden prototype keys, the verbatim text otherwise. Callers
    // replaying an invalid call rely on this — `response_messages` only
    // carries a structured input into the next turn's transcript, so an
    // unknown tool called with perfectly good arguments must still parse
    // here.
    let input = back_filled_input(&tool_call.input);
    ToolCall {
        invalid: Some(true),
        error: Some(error),
        ..parsed_tool_call(tool_call, input, Some(true))
    }
}

/// The `input` an invalid call carries for its argument text.
#[cfg(feature = "generate-text")]
pub(super) fn back_filled_input(text: &str) -> Value {
    parse_input_text(text)
        .ok()
        .filter(|value| !contains_forbidden_prototype(value))
        .unwrap_or_else(|| Value::String(text.to_owned()))
}

#[cfg(feature = "generate-text")]
pub(crate) use super::repair_tool_call::original_tool_call_text;
#[cfg(feature = "generate-text")]
pub use super::repair_tool_call::{
    ToolCallRepairReply, apply_tool_call_repair, apply_tool_call_repair_to_result,
    tool_call_repair_context, tool_call_repair_inputs,
};
