use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;

use aimux_provider::content as user;
use aimux_provider::content::{AssistantContentPart, ToolContentPart};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model_message::{
    AssistantPart, FilePart, LanguageModelMessage, TextPart, ToolPart, ToolResultContent,
    ToolResultOutput, ToolResultPart,
};
use aimux_provider::shared::FileData;
use aimux_provider::types::Warning;
use aimux_provider_utils::message::{AssistantContent, ModelMessage};

use super::convert_to_language_model_prompt::Context;
use super::download_assets::DownloadedAssets;
use super::file_part_data::{
    OCTET_STREAM, base64, downloaded_file_part, file_id_reference, file_reference,
    media_type_from_url, normalized_url,
};

pub(super) fn tool_result_part(
    part: &user::ToolResultPart,
    context: &mut Context<'_>,
) -> Result<ToolResultPart, AiMuxError> {
    let tool_call_id = &part.tool_call_id;
    Ok(ToolResultPart {
        tool_call_id: tool_call_id.clone(),
        tool_name: part
            .tool_name
            .as_ref()
            .or_else(|| context.tool_names.get(tool_call_id))
            .cloned()
            .ok_or_else(|| {
                AiMuxError::invalid_prompt(format!(
                    "tool result {tool_call_id} has no tool name or preceding tool call"
                ))
            })?,
        output: tool_result_output(
            &part.output,
            context.provider,
            context.assets,
            &mut context.warnings,
        )?,
        provider_options: part.provider_options.clone(),
    })
}

/// Upstream `mapToolResultOutput` (`ai` `prompt/convert-to-language-model-prompt.ts:610-797`).
///
/// Only a `content` output changes: each deprecated item becomes a `file`
/// part, with upstream's deprecation warning.
pub(super) fn tool_result_output(
    output: &user::ToolResultOutput,
    provider: Option<&str>,
    assets: &DownloadedAssets,
    warnings: &mut Vec<Warning>,
) -> Result<ToolResultOutput, AiMuxError> {
    Ok(match output.clone() {
        user::ToolResultOutput::Text {
            value,
            provider_options,
        } => ToolResultOutput::Text {
            value,
            provider_options,
        },
        user::ToolResultOutput::Json {
            value,
            provider_options,
        } => ToolResultOutput::Json {
            value,
            provider_options,
        },
        user::ToolResultOutput::ExecutionDenied {
            reason,
            provider_options,
        } => ToolResultOutput::ExecutionDenied {
            reason,
            provider_options,
        },
        user::ToolResultOutput::ErrorText {
            value,
            provider_options,
        } => ToolResultOutput::ErrorText {
            value,
            provider_options,
        },
        user::ToolResultOutput::ErrorJson {
            value,
            provider_options,
        } => ToolResultOutput::ErrorJson {
            value,
            provider_options,
        },
        user::ToolResultOutput::Content { value } => ToolResultOutput::Content {
            value: value
                .into_iter()
                .map(|item| tool_result_content(item, provider, assets, warnings))
                .collect::<Result<_, _>>()?,
            is_error: None,
        },
    })
}

fn deprecated(warnings: &mut Vec<Warning>, kind: &str, message: String) {
    warnings.push(Warning::Deprecated {
        setting: format!(r#""tool-result" content of type "{kind}""#),
        message,
    });
}

fn deprecated_reference(warnings: &mut Vec<Warning>, kind: &str) {
    deprecated(
        warnings,
        kind,
        format!(
            r#"The "{kind}" type for tool result content is deprecated. Use the "file" type with mediaType and {{ type: 'reference', reference }} instead."#
        ),
    );
}

/// One item of a `content` tool output; the arms follow upstream's `switch`
/// (`:631-795`).
fn tool_result_content(
    item: user::ToolResultContentPart,
    provider: Option<&str>,
    assets: &DownloadedAssets,
    warnings: &mut Vec<Warning>,
) -> Result<ToolResultContent, AiMuxError> {
    use user::ToolResultContentPart as Item;
    let file = |data, media_type: &str, filename, provider_options| {
        ToolResultContent::File(FilePart {
            data,
            media_type: media_type.to_owned(),
            filename,
            provider_options,
        })
    };
    Ok(match item {
        Item::Text {
            text,
            provider_options,
        } => ToolResultContent::Text(TextPart {
            text,
            provider_options,
        }),
        Item::File {
            data,
            media_type,
            filename,
            provider_options,
        } => match &data {
            FileData::Url { url, .. } if assets.contains_key(url) => ToolResultContent::File(
                downloaded_file_part(&assets[url], &media_type, filename, provider_options),
            ),
            _ => file(data, &media_type, filename, provider_options),
        },
        Item::FileData {
            data,
            media_type,
            filename,
            provider_options,
        } => {
            deprecated(
                warnings,
                "file-data",
                r#"The "file-data" type for tool result content is deprecated. Use the "file" type with mediaType and { type: 'data', data } instead."#.into(),
            );
            file(base64(&data), &media_type, filename, provider_options)
        }
        Item::FileUrl {
            url: given,
            media_type,
            provider_options,
        } => {
            let data = normalized_url(&given)?;
            let deprecation = r#"The "file-url" type for tool result content is deprecated. Use the "file" type with mediaType and { type: 'url', url } instead."#;
            let (media_type, message) = match media_type {
                Some(media_type) => (media_type, deprecation.to_owned()),
                None => {
                    let inferred = media_type_from_url(&given);
                    let inference = if inferred == OCTET_STREAM {
                        "Unable to infer media type from URL. Defaulting to 'application/octet-stream'."
                            .to_owned()
                    } else {
                        format!("Inferred media type '{inferred}' from URL.")
                    };
                    (
                        inferred.to_owned(),
                        format!(
                            r#"A "file-url" tool result content part is missing a "mediaType". {inference} {deprecation}"#
                        ),
                    )
                }
            };
            deprecated(warnings, "file-url", message);
            if let FileData::Url { url, .. } = &data
                && let Some(downloaded) = assets.get(url)
            {
                return Ok(ToolResultContent::File(downloaded_file_part(
                    downloaded,
                    &media_type,
                    None,
                    provider_options,
                )));
            }
            file(data, &media_type, None, provider_options)
        }
        Item::FileId {
            file_id,
            provider_options,
        } => {
            deprecated_reference(warnings, "file-id");
            let reference = file_id_reference(file_id, provider)?;
            file(
                file_reference(reference),
                "application",
                None,
                provider_options,
            )
        }
        Item::FileReference {
            provider_reference,
            provider_options,
        } => {
            deprecated_reference(warnings, "file-reference");
            file(
                file_reference(provider_reference),
                "application",
                None,
                provider_options,
            )
        }
        Item::ImageData {
            data,
            media_type,
            provider_options,
        } => {
            deprecated(
                warnings,
                "image-data",
                r#"The "image-data" type for tool result content is deprecated. Use the "file" type with mediaType and { type: 'data', data } instead."#.into(),
            );
            file(base64(&data), &media_type, None, provider_options)
        }
        Item::ImageUrl {
            url: given,
            provider_options,
        } => {
            let data = normalized_url(&given)?;
            deprecated(
                warnings,
                "image-url",
                r#"The "image-url" type for tool result content is deprecated. Use the "file" type with mediaType 'image' (or a specific image/* subtype) and { type: 'url', url } instead."#.into(),
            );
            if let FileData::Url { url, .. } = &data
                && let Some(downloaded) = assets.get(url)
            {
                return Ok(ToolResultContent::File(downloaded_file_part(
                    downloaded,
                    "image",
                    None,
                    provider_options,
                )));
            }
            file(data, "image", None, provider_options)
        }
        Item::ImageFileId {
            file_id,
            provider_options,
        } => {
            deprecated_reference(warnings, "image-file-id");
            let reference = file_id_reference(file_id, provider)?;
            file(file_reference(reference), "image", None, provider_options)
        }
        Item::ImageFileReference {
            provider_reference,
            provider_options,
        } => {
            deprecated_reference(warnings, "image-file-reference");
            file(
                file_reference(provider_reference),
                "image",
                None,
                provider_options,
            )
        }
        Item::Custom { provider_options } => ToolResultContent::Custom { provider_options },
    })
}

/// Append a converted message, combining consecutive tool messages into one
/// (`:104-130`): the earlier message's `provider_options` are merged into its
/// last part (the part's own options win), and the combined message takes
/// the later message's `provider_options`.
pub(super) fn push_combining_tool_messages(
    messages: &mut Vec<LanguageModelMessage>,
    message: LanguageModelMessage,
) {
    let (
        Some(LanguageModelMessage::Tool {
            content: last_content,
            provider_options: last_options,
        }),
        LanguageModelMessage::Tool {
            content,
            provider_options,
        },
    ) = (messages.last_mut(), &message)
    else {
        messages.push(message);
        return;
    };
    if let (Some(last_part), Some(_)) = (last_content.last_mut(), last_options.as_ref()) {
        let part_options = match last_part {
            ToolPart::ToolResult(part) => &mut part.provider_options,
            ToolPart::ToolApprovalResponse(part) => &mut part.provider_options,
        };
        *part_options =
            crate::util::merge_objects::merge_objects(last_options.as_ref(), part_options.as_ref());
    }
    last_content.extend(content.iter().cloned());
    last_options.clone_from(provider_options);
}

/// The tool calls that have a tool approval response, approved or not
/// (`:57-87`).
pub(super) fn approved_tool_call_ids(messages: &[ModelMessage]) -> HashSet<&str> {
    let mut tool_call_ids = HashMap::new();
    for message in messages {
        if let ModelMessage::Assistant {
            content: AssistantContent::Parts(parts),
            ..
        } = message
        {
            for part in parts {
                if let AssistantContentPart::ToolApprovalRequest {
                    approval_id,
                    tool_call_id,
                    ..
                } = part
                {
                    tool_call_ids.insert(approval_id.as_str(), tool_call_id.as_str());
                }
            }
        }
    }
    let mut approved = HashSet::new();
    for message in messages {
        if let ModelMessage::Tool { content, .. } = message {
            for part in content {
                if let ToolContentPart::ToolApprovalResponse { approval_id, .. } = part
                    && let Some(tool_call_id) = tool_call_ids.get(approval_id.as_str())
                {
                    approved.insert(*tool_call_id);
                }
            }
        }
    }
    approved
}

/// Every tool call the provider did not execute needs a tool result (or an
/// approval response) before the next user or system message and by the end
/// of the prompt (`:132-175`). The ids are reported in call order.
pub(super) fn check_tool_results(
    messages: &[LanguageModelMessage],
    approved: &HashSet<&str>,
) -> Result<(), AiMuxError> {
    let mut open: IndexSet<&str> = IndexSet::new();
    let check = |open: &mut IndexSet<&str>| {
        open.retain(|id| !approved.contains(id));
        if open.is_empty() {
            Ok(())
        } else {
            Err(AiMuxError::MissingToolResults {
                tool_call_ids: open.iter().map(|id| (*id).to_owned()).collect(),
            })
        }
    };
    for message in messages {
        match message {
            LanguageModelMessage::Assistant { content, .. } => {
                for part in content {
                    if let AssistantPart::ToolCall(call) = part
                        && call.provider_executed != Some(true)
                    {
                        open.insert(&call.tool_call_id);
                    }
                }
            }
            LanguageModelMessage::Tool { content, .. } => {
                for part in content {
                    if let ToolPart::ToolResult(result) = part {
                        open.shift_remove(result.tool_call_id.as_str());
                    }
                }
            }
            LanguageModelMessage::User { .. } | LanguageModelMessage::System { .. } => {
                check(&mut open)?;
            }
        }
    }
    check(&mut open)
}
