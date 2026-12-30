use std::collections::HashMap;

use aimux_provider::content as user;
use aimux_provider::content::{AssistantContentPart, ToolContentPart, UserContentPart};
use aimux_provider::download::{DownloadFunction, DownloadedFile, PlannedDownload};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::SupportedUrls;
use aimux_provider::shared::FileData;
use aimux_provider_utils::message::{AssistantContent, ModelMessage, UserContent};

use super::file_part_data::{convert_file_part_data, media_type_from_url, normalized_url};

/// The files downloaded for a prompt's URLs, by URL.
pub(crate) type DownloadedAssets = HashMap<String, DownloadedFile>;

/// Whether [`download_assets`] could plan a download for these messages: a
/// user file part, or a file URL in a tool result. A prompt without one has
/// nothing to download, whatever URLs the model supports. Every user file
/// part counts, so this never answers `false` where `download_assets` would
/// plan a download.
#[cfg(any(test, feature = "generate-text"))]
pub(crate) fn may_need_downloads(messages: &[ModelMessage]) -> bool {
    fn output_has_file_url(output: &user::ToolResultOutput) -> bool {
        matches!(output, user::ToolResultOutput::Content { value } if value.iter().any(|item| {
            matches!(
                item,
                user::ToolResultContentPart::File {
                    data: FileData::Url { .. },
                    ..
                } | user::ToolResultContentPart::FileUrl { .. }
                    | user::ToolResultContentPart::ImageUrl { .. }
            )
        }))
    }
    messages.iter().any(|message| match message {
        ModelMessage::User {
            content: UserContent::Parts(parts),
            ..
        } => parts
            .iter()
            .any(|part| matches!(part, UserContentPart::File { .. })),
        ModelMessage::Tool { content, .. } => content.iter().any(|part| {
            matches!(part, ToolContentPart::ToolResult(result) if output_has_file_url(&result.output))
        }),
        ModelMessage::Assistant {
            content: AssistantContent::Parts(parts),
            ..
        } => parts.iter().any(|part| {
            matches!(part, AssistantContentPart::ToolResult(result) if output_has_file_url(&result.output))
        }),
        _ => false,
    })
}

/// Download the prompt's file URLs, the AI SDK's `downloadAssets`
/// (`ai` `prompt/convert-to-language-model-prompt.ts:444-540`).
///
/// It plans the URL of every user `file` part and of every `file`,
/// `file-url` or `image-url` item of a `content` tool output (in tool and
/// assistant messages), in prompt order, marks the URLs the model fetches
/// itself (`supported_urls`), and calls `download` once with all of them.
/// Assistant file parts are not downloaded. Nor is a `data:` URL, which
/// upstream turns into inline data before planning and aimux sends as it is.
///
/// # Errors
///
/// The download function's error.
pub(crate) async fn download_assets(
    messages: &[ModelMessage],
    download: &DownloadFunction,
    supported_urls: &SupportedUrls,
) -> Result<DownloadedAssets, AiMuxError> {
    fn plan_output(output: &user::ToolResultOutput, plan: &mut impl FnMut(&str, &str)) {
        let user::ToolResultOutput::Content { value } = output else {
            return;
        };
        for item in value {
            match item {
                user::ToolResultContentPart::File {
                    data: FileData::Url { url, .. },
                    media_type,
                    ..
                } => plan(url, media_type),
                user::ToolResultContentPart::FileUrl {
                    url, media_type, ..
                } => {
                    let media_type = media_type
                        .as_deref()
                        .unwrap_or_else(|| media_type_from_url(url));
                    if let Ok(FileData::Url { url, .. }) = normalized_url(url) {
                        plan(&url, media_type);
                    }
                }
                user::ToolResultContentPart::ImageUrl { url, .. } => {
                    if let Ok(FileData::Url { url, .. }) = normalized_url(url) {
                        plan(&url, "image");
                    }
                }
                _ => {}
            }
        }
    }

    let mut planned = Vec::new();
    let mut plan = |url: &str, media_type: &str| {
        if url
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        {
            return;
        }
        planned.push(PlannedDownload {
            url: url.to_owned(),
            is_url_supported_by_model: supported_urls.is_supported(url, media_type),
        });
    };
    for message in messages {
        match message {
            ModelMessage::User {
                content: UserContent::Parts(parts),
                ..
            } => {
                for part in parts {
                    if let UserContentPart::File {
                        data, media_type, ..
                    } = part
                        && let Ok((FileData::Url { url, .. }, data_url_media_type)) =
                            convert_file_part_data(data)
                    {
                        plan(&url, data_url_media_type.as_deref().unwrap_or(media_type));
                    }
                }
            }
            ModelMessage::Tool { content, .. } => {
                for part in content {
                    if let ToolContentPart::ToolResult(result) = part {
                        plan_output(&result.output, &mut plan);
                    }
                }
            }
            ModelMessage::Assistant {
                content: AssistantContent::Parts(parts),
                ..
            } => {
                for part in parts {
                    if let AssistantContentPart::ToolResult(result) = part {
                        plan_output(&result.output, &mut plan);
                    }
                }
            }
            _ => {}
        }
    }
    let files = download.download(planned.clone()).await?;
    Ok(planned
        .into_iter()
        .zip(files)
        .filter_map(|(planned, file)| file.map(|file| (planned.url, file)))
        .collect())
}
