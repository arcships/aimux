//! Removing prompt cache breakpoints from a prompt when the model does not
//! support them (remove-unsupported-prompt-cache-breakpoints.ts).

use std::borrow::Cow;

use aimux_provider::language_model_message::{
    AssistantPart, LanguageModelMessage, LanguageModelPrompt, ToolPart, ToolResultContent,
    ToolResultOutput, ToolResultPart, UserPart,
};
use aimux_provider::shared::{SharedProviderOptions, Warning};

/// Return the prompt without prompt cache breakpoints when the model does not
/// support them, adding a warning when one was removed. A model without
/// support rejects a request that contains a breakpoint.
///
/// The prompt is returned as is when support is `true`.
pub(crate) fn remove_unsupported_prompt_cache_breakpoints<'a>(
    prompt: &'a LanguageModelPrompt,
    provider_options_names: &[&str],
    support: bool,
    warnings: &mut Vec<Warning>,
) -> Cow<'a, LanguageModelPrompt> {
    if support {
        return Cow::Borrowed(prompt);
    }

    let mut prompt_without_breakpoints = prompt.clone();
    let mut removed = false;
    for message in &mut prompt_without_breakpoints {
        removed |= without_message_breakpoints(message, provider_options_names);
    }

    if !removed {
        return Cow::Borrowed(prompt);
    }

    warnings.push(Warning::Unsupported {
        feature: "promptCacheBreakpoint".to_string(),
        details: Some(
            "This model does not support prompt cache breakpoints, so they were not sent."
                .to_string(),
        ),
    });

    Cow::Owned(prompt_without_breakpoints)
}

/// Remove `promptCacheBreakpoint` from the listed namespaces of one options
/// map. An explicit `null` counts as absent, like the upstream `== null`.
fn without_breakpoint(
    provider_options: &mut Option<SharedProviderOptions>,
    provider_options_names: &[&str],
) -> bool {
    let Some(provider_options) = provider_options else {
        return false;
    };
    let mut removed = false;
    for name in provider_options_names {
        if let Some(options) = provider_options.get_mut(*name)
            && options
                .get("promptCacheBreakpoint")
                .is_some_and(|value| !value.is_null())
        {
            options.remove("promptCacheBreakpoint");
            removed = true;
        }
    }
    removed
}

fn without_message_breakpoints(
    message: &mut LanguageModelMessage,
    provider_options_names: &[&str],
) -> bool {
    match message {
        LanguageModelMessage::System {
            provider_options, ..
        } => without_breakpoint(provider_options, provider_options_names),
        LanguageModelMessage::User {
            content,
            provider_options,
        } => {
            let mut removed = without_breakpoint(provider_options, provider_options_names);
            for part in content {
                match part {
                    UserPart::Text(part) => {
                        removed |=
                            without_breakpoint(&mut part.provider_options, provider_options_names);
                    }
                    UserPart::File(part) => {
                        removed |=
                            without_breakpoint(&mut part.provider_options, provider_options_names);
                    }
                }
            }
            removed
        }
        LanguageModelMessage::Assistant {
            content,
            provider_options,
        } => {
            let mut removed = without_breakpoint(provider_options, provider_options_names);
            for part in content {
                removed |= match part {
                    AssistantPart::ToolResult(part) => {
                        without_tool_result_breakpoints(part, provider_options_names)
                    }
                    AssistantPart::Text(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    AssistantPart::File(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    AssistantPart::Reasoning(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    AssistantPart::ReasoningFile(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    AssistantPart::Custom(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    AssistantPart::ToolCall(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                };
            }
            removed
        }
        LanguageModelMessage::Tool {
            content,
            provider_options,
        } => {
            let mut removed = without_breakpoint(provider_options, provider_options_names);
            for part in content {
                removed |= match part {
                    ToolPart::ToolResult(part) => {
                        without_tool_result_breakpoints(part, provider_options_names)
                    }
                    ToolPart::ToolApprovalResponse(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                };
            }
            removed
        }
    }
}

fn without_tool_result_breakpoints(
    part: &mut ToolResultPart,
    provider_options_names: &[&str],
) -> bool {
    let mut removed = without_breakpoint(&mut part.provider_options, provider_options_names);
    removed |= match &mut part.output {
        ToolResultOutput::Text {
            provider_options, ..
        }
        | ToolResultOutput::Json {
            provider_options, ..
        }
        | ToolResultOutput::ExecutionDenied {
            provider_options, ..
        }
        | ToolResultOutput::ErrorText {
            provider_options, ..
        }
        | ToolResultOutput::ErrorJson {
            provider_options, ..
        } => without_breakpoint(provider_options, provider_options_names),
        ToolResultOutput::Content { value, .. } => {
            let mut content_removed = false;
            for item in value {
                content_removed |= match item {
                    ToolResultContent::Text(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    ToolResultContent::File(part) => {
                        without_breakpoint(&mut part.provider_options, provider_options_names)
                    }
                    ToolResultContent::Custom { provider_options } => {
                        without_breakpoint(provider_options, provider_options_names)
                    }
                };
            }
            content_removed
        }
    };
    removed
}
