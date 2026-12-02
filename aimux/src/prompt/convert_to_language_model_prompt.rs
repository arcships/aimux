use std::collections::HashMap;

use aimux_provider::content::{
    AssistantContentPart, FilePartData, ReasoningFilePartData, ToolContentPart, UserContentPart,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model_message::{
    AssistantPart, CustomPart, LanguageModelMessage, LanguageModelPrompt, ReasoningFilePart,
    ReasoningPart, TextPart, ToolApprovalResponsePart, ToolCallPart, ToolPart, UserPart,
};
use aimux_provider::shared::{FileData, GeneratedFileData};
use aimux_provider::types::Warning;
use aimux_provider_utils::message::{AssistantContent, ModelMessage, UserContent};

use super::convert_tool_result::{
    approved_tool_call_ids, check_tool_results, push_combining_tool_messages, tool_result_part,
};
use super::download_assets::DownloadedAssets;
use super::file_part_data::{
    bytes, convert_file_part_data, downloaded_file_part, file_part, text_part,
};

/// A user part as the provider sees it: text, or one `file` part.
///
/// An `image` part is deprecated upstream (`provider-utils`
/// `types/content-part.ts:29`); it becomes a `file` part with a deprecation
/// warning (`ai` `prompt/convert-to-language-model-prompt.ts:229-238`).
fn user_part(
    part: &UserContentPart,
    assets: &DownloadedAssets,
    warnings: &mut Vec<Warning>,
) -> Result<UserPart, AiMuxError> {
    Ok(match part {
        UserContentPart::Text {
            text,
            provider_options,
        } => UserPart::Text(text_part(text, provider_options.as_ref())),
        UserContentPart::Image {
            image,
            media_type,
            provider_options,
        } => {
            warnings.push(Warning::Deprecated {
                setting: r#""image" content part"#.into(),
                message: r#"The "image" content part type is deprecated. Use a "file" part with mediaType: 'image' (or a more specific image/* subtype) instead."#.into(),
            });
            UserPart::File(file_part(
                bytes(image),
                media_type,
                None,
                provider_options.as_ref(),
            ))
        }
        UserContentPart::File {
            data,
            media_type,
            filename,
            provider_options,
        } => {
            let (data, data_url_media_type) = convert_file_part_data(data)?;
            let media_type = data_url_media_type.as_deref().unwrap_or(media_type);
            UserPart::File(match &data {
                FileData::Url { url, .. } if assets.contains_key(url) => downloaded_file_part(
                    &assets[url],
                    media_type,
                    filename.clone(),
                    provider_options.clone(),
                ),
                _ => file_part(
                    data,
                    media_type,
                    filename.as_ref(),
                    provider_options.as_ref(),
                ),
            })
        }
    })
}

/// An assistant part as the provider sees it. `ToolApprovalRequest` is
/// filtered out before this is called.
fn assistant_part(
    part: &AssistantContentPart,
    context: &mut Context<'_>,
) -> Result<AssistantPart, AiMuxError> {
    Ok(match part {
        AssistantContentPart::Text {
            text,
            provider_options,
        } => AssistantPart::Text(text_part(text, provider_options.as_ref())),
        AssistantContentPart::Custom {
            kind,
            provider_options,
        } => AssistantPart::Custom(CustomPart {
            kind: kind.clone(),
            provider_options: provider_options.clone(),
        }),
        AssistantContentPart::File {
            data,
            media_type,
            filename,
            provider_options,
        } => {
            let (data, data_url_media_type) = convert_file_part_data(data)?;
            AssistantPart::File(file_part(
                data,
                data_url_media_type.as_deref().unwrap_or(media_type),
                filename.as_ref(),
                provider_options.as_ref(),
            ))
        }
        AssistantContentPart::Reasoning {
            text,
            provider_options,
        } => AssistantPart::Reasoning(ReasoningPart {
            text: text.clone(),
            provider_options: provider_options.clone(),
        }),
        AssistantContentPart::ReasoningFile {
            data,
            media_type,
            provider_options,
        } => {
            let data = match data {
                ReasoningFilePartData::Tagged(GeneratedFileData::Data { data }) => {
                    FilePartData::Tagged(FileData::Data { data: data.clone() })
                }
                ReasoningFilePartData::Tagged(GeneratedFileData::Url { url, original_url }) => {
                    FilePartData::Tagged(FileData::Url {
                        url: url.clone(),
                        original_url: original_url.clone(),
                    })
                }
                ReasoningFilePartData::String(text) => FilePartData::String(text.clone()),
            };
            // `convert-to-language-model-prompt.ts:313-327`.
            let (data, data_url_media_type) = convert_file_part_data(&data)?;
            let data = match data {
                FileData::Data { data } => GeneratedFileData::Data { data },
                FileData::Url { url, original_url } => GeneratedFileData::Url { url, original_url },
                FileData::Reference { .. } | FileData::Text { .. } => {
                    return Err(AiMuxError::invalid_prompt(
                        "Unsupported reasoning-file data type",
                    ));
                }
            };
            AssistantPart::ReasoningFile(ReasoningFilePart {
                data,
                media_type: data_url_media_type.unwrap_or_else(|| media_type.clone()),
                provider_options: provider_options.clone(),
            })
        }
        AssistantContentPart::ToolCall {
            tool_call_id,
            tool_name,
            input,
            provider_executed,
            provider_options,
        } => AssistantPart::ToolCall(ToolCallPart {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            input: input.clone(),
            provider_executed: *provider_executed,
            provider_options: provider_options.clone(),
        }),
        AssistantContentPart::ToolResult(result) => {
            AssistantPart::ToolResult(tool_result_part(result, context)?)
        }
        AssistantContentPart::ToolApprovalRequest { .. } => {
            unreachable!("tool approval requests are filtered out before conversion")
        }
    })
}

/// State shared by the conversion of all messages of one prompt.
pub(super) struct Context<'a> {
    /// Tool names by tool call id, from the assistant tool calls seen so far.
    pub(super) tool_names: HashMap<String, String>,
    /// The provider id (`'openai'` for `'openai.chat'`), used only to turn a
    /// deprecated string `fileId` into a provider reference.
    pub(super) provider: Option<&'a str>,
    /// Deprecation warnings of the message being converted.
    pub(super) warnings: Vec<Warning>,
    /// The files downloaded for the prompt's URLs.
    pub(super) assets: &'a DownloadedAssets,
}

/// Convert one message (upstream `convertToLanguageModelMessage`,
/// `ai` `prompt/convert-to-language-model-prompt.ts:193`).
fn convert_message(
    message: &ModelMessage,
    context: &mut Context<'_>,
) -> Result<LanguageModelMessage, AiMuxError> {
    Ok(match message {
        ModelMessage::System {
            content,
            provider_options,
        } => LanguageModelMessage::System {
            content: content.clone(),
            provider_options: provider_options.clone(),
        },
        ModelMessage::User {
            content,
            provider_options,
        } => LanguageModelMessage::User {
            content: match content {
                UserContent::Text(text) => vec![UserPart::Text(text_part(text, None))],
                UserContent::Parts(parts) => parts
                    .iter()
                    .map(|part| user_part(part, context.assets, &mut context.warnings))
                    .filter(|part| {
                        // remove empty text parts (`:242-243`)
                        !matches!(part, Ok(UserPart::Text(TextPart { text, .. })) if text.is_empty())
                    })
                    .collect::<Result<_, _>>()?,
            },
            provider_options: provider_options.clone(),
        },
        ModelMessage::Assistant {
            content,
            provider_options,
        } => LanguageModelMessage::Assistant {
            content: match content {
                AssistantContent::Text(text) => vec![AssistantPart::Text(text_part(text, None))],
                AssistantContent::Parts(parts) => parts
                    .iter()
                    // remove empty text parts without provider options (`:263-269`)
                    .filter(|part| {
                        !matches!(part, AssistantContentPart::Text { text, provider_options: None }
                            if text.is_empty())
                    })
                    // approval requests are not sent to the provider (`:270-281`)
                    .filter(|part| !matches!(part, AssistantContentPart::ToolApprovalRequest { .. }))
                    .map(|part| assistant_part(part, context))
                    .collect::<Result<_, _>>()?,
            },
            provider_options: provider_options.clone(),
        },
        ModelMessage::Tool {
            content,
            provider_options,
        } => LanguageModelMessage::Tool {
            content: content
                .iter()
                .filter_map(|part| match part {
                    ToolContentPart::ToolResult(result) => {
                        Some(tool_result_part(result, context).map(ToolPart::ToolResult))
                    }
                    // only a provider-executed tool's approval reaches the
                    // provider (`:374-378`, `:395-402`)
                    ToolContentPart::ToolApprovalResponse {
                        approval_id,
                        approved,
                        reason,
                        provider_executed,
                    } => (*provider_executed == Some(true)).then(|| {
                        Ok(ToolPart::ToolApprovalResponse(ToolApprovalResponsePart {
                            approval_id: approval_id.clone(),
                            approved: *approved,
                            reason: reason.clone(),
                            provider_options: None,
                        }))
                    }),
                })
                .collect::<Result<_, _>>()?,
            provider_options: provider_options.clone(),
        },
    })
}

/// Convert user-facing `ModelMessage`s into a `LanguageModelPrompt`
/// (upstream `convertToLanguageModelPrompt`,
/// `ai` `prompt/convert-to-language-model-prompt.ts:36`).
///
/// - `instructions`, when given, becomes the leading system message.
/// - `provider` is the called provider's id, the part of
///   `LanguageModel::provider()` before the first `.` (as upstream passes
///   `stepModel.provider.split('.')[0]`, `generate-text.ts:970`). It is only
///   used to turn a deprecated string `fileId` into a provider reference.
/// - Each message keeps its role and its message-level `provider_options`.
/// - String content becomes a single text part.
/// - The user-facing file variants become one `FilePart`; deprecated
///   `image` parts and deprecated tool output items (`file-data`,
///   `file-url`, `file-id`, `file-reference`, `image-*`) become `file`
///   parts and log a deprecation warning.
/// - Empty text parts are dropped (on an assistant message only when they
///   have no provider options), as are assistant tool approval requests and
///   tool approval responses for tools the provider does not execute.
/// - Consecutive tool messages become one; the earlier message's
///   `provider_options` are merged into its last part (`:104-130`).
/// - A tool message left empty is dropped.
/// - File URLs are sent as they are. `generate_text` and `stream_text` first
///   download the ones the model does not fetch itself
///   ([`aimux_provider::download::DownloadFunction`]).
///
/// # Errors
///
/// `InvalidPrompt` when a tool result has no tool name and no preceding tool
/// call, a file reference is not a `{ provider: id }` map, a deprecated
/// tool output URL does not parse, or a string `fileId` has no `provider`.
/// `MissingToolResults` when a tool call the provider did not execute has
/// no tool result and no approval response before the next user or system
/// message, or by the end of the prompt (`:132-175`).
pub fn convert_to_language_model_prompt(
    messages: &[ModelMessage],
    instructions: Option<&str>,
    provider: Option<&str>,
) -> Result<LanguageModelPrompt, AiMuxError> {
    convert_with_warnings(messages, instructions, provider, &DownloadedAssets::new())
        .map(|(prompt, _)| prompt)
}

/// [`convert_to_language_model_prompt`] with the files [`download_assets`]
/// downloaded for the prompt's URLs: a downloaded URL becomes inline data.
pub(crate) fn convert_with_downloaded_assets(
    messages: &[ModelMessage],
    instructions: Option<&str>,
    provider: Option<&str>,
    assets: &DownloadedAssets,
) -> Result<LanguageModelPrompt, AiMuxError> {
    convert_with_warnings(messages, instructions, provider, assets).map(|(prompt, _)| prompt)
}

/// [`convert_to_language_model_prompt`], also returning the deprecation
/// warnings it logged.
pub(super) fn convert_with_warnings(
    messages: &[ModelMessage],
    instructions: Option<&str>,
    provider: Option<&str>,
    assets: &DownloadedAssets,
) -> Result<(LanguageModelPrompt, Vec<Warning>), AiMuxError> {
    let mut result = Vec::new();
    if let Some(instructions) = instructions {
        result.push(LanguageModelMessage::System {
            content: instructions.to_string(),
            provider_options: None,
        });
    }

    let mut context = Context {
        tool_names: HashMap::new(),
        provider,
        warnings: Vec::new(),
        assets,
    };
    let mut warnings = Vec::new();
    for message in messages {
        if let ModelMessage::Assistant {
            content: AssistantContent::Parts(parts),
            ..
        } = message
        {
            for part in parts {
                if let AssistantContentPart::ToolCall {
                    tool_call_id,
                    tool_name,
                    ..
                } = part
                {
                    context
                        .tool_names
                        .insert(tool_call_id.clone(), tool_name.clone());
                }
            }
        }
        let converted = convert_message(message, &mut context)?;
        // upstream logs each message's warnings once it is converted
        // (`:246-248`, `:364-366`, `:407-409`)
        for warning in context.warnings.drain(..) {
            log_warning(&warning);
            warnings.push(warning);
        }
        push_combining_tool_messages(&mut result, converted);
    }

    check_tool_results(&result, &approved_tool_call_ids(messages))?;

    // Filter out empty tool messages, e.g. one that held only tool approval
    // responses that were removed (`:177-183`).
    result.retain(|message| {
        !matches!(message, LanguageModelMessage::Tool { content, .. } if content.is_empty())
    });
    Ok((result, warnings))
}

/// Log a conversion warning in upstream `logWarnings`' wording
/// (`ai` `logger/log-warnings.ts:71-73`).
fn log_warning(warning: &Warning) {
    if let Warning::Deprecated { setting, message } = warning {
        tracing::warn!("Deprecated: \"{setting}\". {message}");
    }
}
