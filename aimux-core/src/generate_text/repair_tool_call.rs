//! Host-side tool-call repair (RFC-0035).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::content_part::ContentPart;
use super::parse_tool_call::{
    RepairOutcome, ToolCallRepairContext, apply_repair_outcome, back_filled_input,
};
#[cfg(doc)]
use super::parse_tool_call::{ToolCallRepair, parse_tool_call};
use super::tool_call::ToolCall;
use aimux_provider::content::{AssistantContentPart, ToolContentPart};
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::tool::{RawToolCall, Tool};

// ─────────────────────────────────────────────────────────────────────────────
// Host-side tool-call repair (RFC-0035)
// ─────────────────────────────────────────────────────────────────────────────

/// A host's answer to one tool-call repair request.
///
/// The bindings cannot carry a [`ToolCallRepair`] closure, so a host instead
/// reads the invalid call off the result, repairs it in its own language, and
/// hands the answer back as this value. Wire shape:
/// `{"type":"repaired","toolCall":{…}}`, `{"type":"unchanged"}`, or
/// `{"type":"failed","message":"…"}`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToolCallRepairReply {
    /// Re-validate this replacement call, exactly as the closure path does
    /// for a returned `Some(call)`.
    ///
    /// The call may carry its `type` tag, as the AI SDK repair function's
    /// `LanguageModelV4ToolCall` does.
    Repaired {
        #[serde(deserialize_with = "aimux_provider::wire::typed::deserialize")]
        #[schemars(with = "aimux_provider::tool::RepairedToolCall", extend("x-aimux-codec" = "tagged"))]
        tool_call: RawToolCall,
    },
    /// Keep the original failure — the closure path's `None`.
    Unchanged,
    /// The host's repair attempt itself failed. Reported as
    /// `ToolCallRepair { cause: Other(message) }`, since a host error has no
    /// typed counterpart on this side.
    Failed { message: String },
}

impl From<ToolCallRepairReply> for RepairOutcome {
    fn from(reply: ToolCallRepairReply) -> Self {
        match reply {
            ToolCallRepairReply::Repaired { tool_call } => RepairOutcome::Repaired(tool_call),
            ToolCallRepairReply::Unchanged => RepairOutcome::Unchanged,
            ToolCallRepairReply::Failed { message } => {
                RepairOutcome::Failed(AiMuxError::other(message))
            }
        }
    }
}

/// The provider's verbatim argument text of an invalid call, when its error
/// kept it.
///
/// The error of a call whose repair was rejected by validation holds the
/// replacement's text, not the original's (it is reported unwrapped, as
/// upstream), so the error's text counts only when it back-fills to the
/// call's own `input`.
pub(crate) fn original_tool_call_text(input: &Value, error: &AiMuxError) -> Option<String> {
    fn error_text(error: &AiMuxError) -> Option<&str> {
        match error {
            AiMuxError::InvalidToolInput { tool_input, .. } => Some(tool_input),
            AiMuxError::NoSuchTool { tool_input, .. } => tool_input.as_deref(),
            AiMuxError::ToolCallRepair { original_error, .. } => error_text(original_error),
            _ => None,
        }
    }
    error_text(error)
        .filter(|text| back_filled_input(text) == *input)
        .map(str::to_owned)
}

/// Reconstruct the provider-facing call an invalid [`ToolCall`] was built
/// from.
///
/// The argument text comes from the error, which keeps it verbatim.
/// [`invalid_tool_call`] parses the text into `input` when it is valid JSON,
/// and that loses the JSON string quoting of a bare literal (`"Tokyo"` would
/// come back as `Tokyo`), duplicate keys, number spelling and whitespace, all
/// of which matter when a host re-submits the text unchanged under a new tool
/// name. Errors without the original text (from before the text was
/// recorded, or the error of a rejected repair) fall back to `input`.
///
/// `dynamic` is not recovered: an invalid call always reports `Some(true)`.
/// That only matters for re-deriving the original error, which is read off the
/// call instead.
pub(super) fn raw_from_invalid(
    tool_call: &ToolCall,
) -> Result<(RawToolCall, AiMuxError), AiMuxError> {
    if tool_call.invalid != Some(true) {
        return Err(AiMuxError::invalid_argument(format!(
            "tool call '{}' is not invalid; nothing to repair",
            tool_call.tool_call_id
        )));
    }
    let error = tool_call.error.clone().ok_or_else(|| {
        AiMuxError::invalid_argument(format!(
            "invalid tool call '{}' carries no error",
            tool_call.tool_call_id
        ))
    })?;
    Ok((
        RawToolCall {
            tool_call_id: tool_call.tool_call_id.clone(),
            tool_name: tool_call.tool_name.clone(),
            // An invalid call keeps unparsable argument text as a JSON string
            // (see `invalid_tool_call`); that text is the raw input.
            input: original_tool_call_text(&tool_call.input, &error).unwrap_or_else(|| {
                match &tool_call.input {
                    Value::String(text) => text.clone(),
                    input => input.to_string(),
                }
            }),
            provider_executed: tool_call.provider_executed,
            dynamic: tool_call.dynamic,
            provider_metadata: tool_call.provider_metadata.clone(),
        },
        error,
    ))
}

/// The AI SDK's "no tool set, no repair" rule, shared by every entry point
/// that resolves a reply: a call made without tools was never a candidate for
/// repair, so reaching this point with `None` is a caller mistake.
fn required_tools(tools: Option<&[Tool]>) -> Result<&[Tool], AiMuxError> {
    tools.ok_or_else(|| {
        AiMuxError::invalid_argument(
            "tool calls made without a tool set are not repairable".to_string(),
        )
    })
}

/// Recover the three repair inputs from the same `prompt` and `options` a
/// caller already passed to `generate_text` / `stream_text`.
///
/// Exists so no binding has to re-derive the transcript the model saw: the
/// prompt-to-messages rule and the "instructions travel beside the messages"
/// rule are `generate_text`'s, and stay in one place.
#[must_use]
pub fn tool_call_repair_inputs(
    prompt: impl Into<aimux_provider_utils::message::ModelPrompt>,
    options: &crate::generate::GenerateTextOptions,
) -> (
    Vec<aimux_provider_utils::message::ModelMessage>,
    Option<&str>,
    Option<&[Tool]>,
) {
    let (messages, instructions) =
        crate::generate::split_prompt(prompt.into(), options.instructions.as_deref());
    (messages, instructions, options.tools.as_deref())
}

/// Build the repair argument a host needs, as JSON, or `None` when the call
/// was made without a tool set.
///
/// Mirrors the AI SDK `repairToolCall` argument: `{toolCall, error,
/// inputSchema, tools, messages, instructions}`. `toolCall` is the
/// provider-facing call (raw argument *text*), `inputSchema` the schema of
/// the named tool (an empty-object schema when the name does not resolve),
/// and `error` the serialized failure the call already carries.
///
/// `tools` is `Option` for the same reason [`parse_tool_call`]'s is: the AI
/// SDK never repairs a call made without a tool set. That is not a failure —
/// it is the answer "this call is not repairable", and the caller skips it.
///
/// # Errors
///
/// [`AiMuxError::invalid_argument`] when `tool_call` is not an invalid call, or
/// carries no error.
pub fn tool_call_repair_context(
    tool_call: &ToolCall,
    tools: Option<&[Tool]>,
    messages: &[aimux_provider_utils::message::ModelMessage],
    instructions: Option<&str>,
) -> Result<Option<Value>, AiMuxError> {
    let Some(tools) = tools else {
        return Ok(None);
    };
    let (raw, error) = raw_from_invalid(tool_call)?;
    let context = ToolCallRepairContext {
        instructions: instructions.map(str::to_owned),
        system: instructions.map(str::to_owned),
        messages: messages.to_vec(),
        tool_call: raw,
        tools: tools.to_vec(),
        error,
    };
    Ok(Some(serde_json::json!({
        "toolCall": aimux_provider::wire::Tagged(&context.tool_call),
        "error": context.error,
        "inputSchema": context.input_schema(&context.tool_call.tool_name),
        "tools": context.tools,
        "messages": context.messages,
        "instructions": context.instructions,
    })))
}

/// Resolve one invalid tool call against a host's repair reply.
///
/// Produces the same [`ToolCall`] the in-process [`ToolCallRepair`] closure
/// would have produced for the equivalent return value; both paths share
/// the same post-repair logic.
///
/// # Errors
///
/// [`AiMuxError::invalid_argument`] when `tools` is `None` (the call was never
/// repairable — [`tool_call_repair_context`] already answered `None` for it),
/// or when `tool_call` is not an invalid call, or carries no error.
pub fn apply_tool_call_repair(
    tool_call: &ToolCall,
    tools: Option<&[Tool]>,
    reply: ToolCallRepairReply,
) -> Result<ToolCall, AiMuxError> {
    let tools = required_tools(tools)?;
    let (raw, error) = raw_from_invalid(tool_call)?;
    Ok(apply_repair_outcome(raw, error, tools, reply.into()))
}

/// Apply a repair reply to a serialized `GenerateTextResult` (from
/// `generate_text` or a consumed `stream_text`), returning the patched result.
///
/// The steps are the result's facts, so the repair is applied there: the
/// matching tool-call content part, the call embedded in a matching approval
/// request, and the tool-call part of the step's response messages, the
/// latter under the same rule `to_response_messages` uses (malformed
/// primitive input is not replayed as a prompt input). A renamed call also
/// renames the response messages' approval request. The tool error text
/// generation adds for a call that could not be parsed follows the repaired
/// call: rewritten while the call is still invalid, removed (with its result
/// in the tool message) once it is valid. The derived values of
/// the returned document (`toolCalls`, `content`, `responseMessages`, ...)
/// are written from the patched steps.
///
/// The OpenAI-shaped `ChatCompletion` is deliberately not supported: it drops
/// `invalid` and `error`, so a host cannot tell from it that a call needs
/// repairing in the first place. Repair the native result and convert.
///
/// # Errors
///
/// [`AiMuxError::invalid_argument`] when `tools` is `None`, when the document
/// is not a text result, when `tool_call_id` is missing or ambiguous, when
/// the matched call is not invalid, or when a replacement id conflicts with
/// another call.
pub fn apply_tool_call_repair_to_result(
    result: &Value,
    tools: Option<&[Tool]>,
    tool_call_id: &str,
    reply: ToolCallRepairReply,
) -> Result<Value, AiMuxError> {
    let mut result: crate::generate::GenerateTextResult = serde_json::from_value(result.clone())
        .map_err(|error| AiMuxError::InvalidArgument {
            message: format!("result: {error}"),
            cause: Some(ErrorCause::source(&error)),
        })?;

    // Calls and the transcript are keyed by id here, so a duplicated id
    // cannot be patched unambiguously; refuse rather than rewrite the first
    // entry twice.
    let calls = result.tool_calls();
    let mut matching = calls
        .iter()
        .filter(|call| call.tool_call_id == tool_call_id);
    let original = (*matching.next().ok_or_else(|| {
        AiMuxError::invalid_argument(format!("result: no tool call '{tool_call_id}'"))
    })?)
    .clone();
    if matching.next().is_some() {
        return Err(AiMuxError::invalid_argument(format!(
            "result: tool call id '{tool_call_id}' is not unique"
        )));
    }

    let repaired = apply_tool_call_repair(&original, tools, reply)?;
    if repaired.tool_call_id != tool_call_id
        && calls
            .iter()
            .any(|call| call.tool_call_id == repaired.tool_call_id)
    {
        return Err(AiMuxError::invalid_argument(format!(
            "result: repaired tool call id '{}' already exists",
            repaired.tool_call_id
        )));
    }

    // The replayed transcript must agree with the content, or the next turn
    // sends the model the unrepaired arguments.
    let replay_input =
        crate::response_messages::response_tool_call_input(&repaired.input, repaired.invalid);
    // Text generation answers a call that could not be parsed with a tool
    // error (`generate-text.ts:1303-1323`). After the repair the error
    // follows the repaired call: it is rewritten when the call is still
    // invalid and dropped when it is valid.
    let tool_error = crate::generate::invalid_tool_call_error(&repaired)
        .filter(|_| repaired.dynamic == Some(true));
    for step in result.steps_mut() {
        let mut had_tool_error = false;
        step.content.retain_mut(|content| {
            let call = match content {
                ContentPart::ToolCall(call) => call,
                ContentPart::ToolApprovalRequest(approval) => &mut approval.tool_call,
                ContentPart::ToolError(error)
                    if error.tool_call_id == tool_call_id
                        && error.provider_executed != Some(true) =>
                {
                    had_tool_error = true;
                    return match &tool_error {
                        Some(tool_error) => {
                            error.clone_from(tool_error);
                            true
                        }
                        None => false,
                    };
                }
                _ => return true,
            };
            if call.tool_call_id == tool_call_id {
                *call = repaired.clone();
            }
            true
        });
        for message in &mut step.response.messages {
            match message {
                aimux_provider_utils::message::ModelMessage::Assistant {
                    content: aimux_provider_utils::message::AssistantContent::Parts(parts),
                    ..
                } => {
                    for part in parts {
                        match part {
                            AssistantContentPart::ToolCall {
                                tool_call_id: id,
                                tool_name,
                                input,
                                ..
                            } if id == tool_call_id => {
                                id.clone_from(&repaired.tool_call_id);
                                tool_name.clone_from(&repaired.tool_name);
                                input.clone_from(&replay_input);
                            }
                            AssistantContentPart::ToolApprovalRequest {
                                tool_call_id: id, ..
                            } if id == tool_call_id => id.clone_from(&repaired.tool_call_id),
                            _ => {}
                        }
                    }
                }
                aimux_provider_utils::message::ModelMessage::Tool { content, .. }
                    if had_tool_error =>
                {
                    content.retain_mut(|part| match part {
                        ToolContentPart::ToolResult(result)
                            if result.tool_call_id == tool_call_id =>
                        {
                            match &tool_error {
                                Some(tool_error) => {
                                    result.tool_call_id.clone_from(&tool_error.tool_call_id);
                                    result.tool_name = Some(tool_error.tool_name.clone());
                                    result.output =
                                        aimux_provider::content::ToolResultOutput::from_result(
                                            tool_error.error.clone(),
                                            true,
                                        );
                                    true
                                }
                                None => false,
                            }
                        }
                        _ => true,
                    });
                }
                _ => {}
            }
        }
        step.response.messages.retain(|message| {
            !matches!(message, aimux_provider_utils::message::ModelMessage::Tool { content, .. } if content.is_empty())
        });
    }

    serde_json::to_value(&result).map_err(|error| AiMuxError::InvalidArgument {
        message: format!("result: {error}"),
        cause: Some(ErrorCause::source(&error)),
    })
}
