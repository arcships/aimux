use aimux_provider::content as user;
use aimux_provider::content::FilePartData;
use aimux_provider::download::DownloadedFile;
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::language_model_message::{FilePart, TextPart};
use aimux_provider::shared::{FileBytes, FileData, SharedProviderOptions, SharedProviderReference};

pub(super) fn file_part(
    data: FileData,
    media_type: &str,
    filename: Option<&String>,
    provider_options: Option<&SharedProviderOptions>,
) -> FilePart {
    FilePart {
        data,
        media_type: media_type.to_owned(),
        filename: filename.cloned(),
        provider_options: provider_options.cloned(),
    }
}

pub(super) fn bytes(data: &[u8]) -> FileData {
    FileData::Data {
        data: FileBytes::Binary(data.to_vec()),
    }
}

pub(super) fn base64(data: &str) -> FileData {
    FileData::Data {
        data: FileBytes::Base64(data.to_owned()),
    }
}

pub(super) fn text_part(text: &str, provider_options: Option<&SharedProviderOptions>) -> TextPart {
    TextPart {
        text: text.to_owned(),
        provider_options: provider_options.cloned(),
    }
}

/// `convertToLanguageModelV4FilePart` (`ai` `prompt/file-part-data.ts:89-141`):
/// the tagged provider `FileData` for a file part's `data`, and the media type
/// of a `data:` URL, which takes precedence over the part's `mediaType`.
///
/// A string is a URL when it parses as one and base64 otherwise; a `data:`
/// URL becomes inline base64 data; a URL string that parsing changes keeps
/// the given text as `originalUrl`.
///
/// # Errors
///
/// `InvalidPrompt` (upstream `InvalidDataContentError`) for a `data:` URL
/// passed as inline data or a `data:` URL without a comma.
pub fn convert_file_part_data(
    data: &FilePartData,
) -> Result<(FileData, Option<String>), AiMuxError> {
    match data {
        FilePartData::Tagged(FileData::Data {
            data: FileBytes::Base64(text),
        }) if text.starts_with("data:") => Err(AiMuxError::invalid_prompt(
            "Data URLs are not valid inline data. Pass them as { type: \"url\", url } instead.",
        )),
        FilePartData::Tagged(FileData::Url { url, original_url }) => {
            convert_url_to_file_part_data(url, original_url.clone())
        }
        FilePartData::Tagged(data) => Ok((data.clone(), None)),
        FilePartData::String(text) => match url::Url::parse(text) {
            Ok(parsed) => {
                let (mut data, media_type) = convert_url_to_file_part_data(parsed.as_str(), None)?;
                if let FileData::Url { url, original_url } = &mut data
                    && url != text
                {
                    *original_url = Some(text.clone());
                }
                Ok((data, media_type))
            }
            Err(_) => Ok((
                FileData::Data {
                    data: FileBytes::Base64(text.clone()),
                },
                None,
            )),
        },
        FilePartData::Reference(reference) => Ok((
            FileData::Reference {
                reference: reference.clone(),
            },
            None,
        )),
    }
}

/// `convertUrlToFilePartData` (`file-part-data.ts:27-48`) with `splitDataUrl`
/// (`split-data-url.ts`): a `data:` URL is split into its media type and
/// base64 content; any other URL stays a URL.
fn convert_url_to_file_part_data(
    url: &str,
    original_url: Option<String>,
) -> Result<(FileData, Option<String>), AiMuxError> {
    let data_url = match url::Url::parse(url) {
        Ok(parsed) if parsed.scheme() == "data" => parsed,
        _ => {
            return Ok((
                FileData::Url {
                    url: url.to_owned(),
                    original_url,
                },
                None,
            ));
        }
    };
    let url = data_url.as_str();
    let mut pieces = url.split(',');
    let header = pieces.next().unwrap_or_default();
    let media_type = header
        .split(';')
        .next()
        .and_then(|scheme_and_type| scheme_and_type.split(':').nth(1));
    match (media_type, pieces.next()) {
        (Some(media_type), Some(base64_content)) => Ok((
            FileData::Data {
                data: FileBytes::Base64(base64_content.to_owned()),
            },
            Some(media_type.to_owned()),
        )),
        _ => Err(AiMuxError::invalid_prompt(format!(
            "Invalid data URL format in content {url}"
        ))),
    }
}

/// A file part holding a file downloaded for its URL (upstream
/// `convertPartToLanguageModelPart`, `:567-578`): the downloaded media type
/// replaces the part's when the part's is not a full `type/subtype`.
pub(super) fn downloaded_file_part(
    file: &DownloadedFile,
    media_type: &str,
    filename: Option<String>,
    provider_options: Option<SharedProviderOptions>,
) -> FilePart {
    let media_type = match &file.media_type {
        Some(downloaded) if !is_full_media_type(media_type) => downloaded,
        _ => media_type,
    };
    FilePart {
        data: bytes(&file.data),
        media_type: media_type.to_owned(),
        filename,
        provider_options,
    }
}

/// Upstream `isFullMediaType` (provider-utils@5.0.55
/// `detect-media-type.ts:381-388`): `type/subtype` with a subtype that is not
/// empty and not `*`.
fn is_full_media_type(media_type: &str) -> bool {
    media_type
        .split_once('/')
        .is_some_and(|(_, subtype)| !subtype.is_empty() && subtype != "*")
}

/// A URL as upstream's `new URL(url)` gives it to the provider: normalized,
/// with the given spelling kept as `original_url` when normalizing changed
/// it (`:666-676`, `:741-747`).
pub(super) fn normalized_url(given: &str) -> Result<FileData, AiMuxError> {
    let parsed = url::Url::parse(given).map_err(|e| AiMuxError::InvalidPrompt {
        message: format!("Invalid URL: {given}: {e}"),
        cause: Some(ErrorCause::source(&e)),
    })?;
    let normalized = parsed.to_string();
    Ok(FileData::Url {
        original_url: (normalized != given).then(|| given.to_owned()),
        url: normalized,
    })
}

pub(super) fn file_reference(reference: SharedProviderReference) -> FileData {
    FileData::Reference { reference }
}

/// Upstream `convertFileIdToProviderReference` (`:799-818`): a string id
/// belongs to the provider being called.
pub(super) fn file_id_reference(
    file_id: user::ToolResultFileId,
    provider: Option<&str>,
) -> Result<SharedProviderReference, AiMuxError> {
    match file_id {
        user::ToolResultFileId::ByProvider(reference) => Ok(reference),
        user::ToolResultFileId::Id(id) => {
            let provider = provider.ok_or_else(|| {
                AiMuxError::invalid_prompt(
                    "Cannot convert string fileId to provider reference without a provider ID. \
                     Use a Record<string, string> fileId or switch to the file-reference type.",
                )
            })?;
            Ok(SharedProviderReference::from([(provider.to_owned(), id)]))
        }
    }
}

pub(super) const OCTET_STREAM: &str = "application/octet-stream";

/// Upstream `getMediaTypeFromUrl` (`:821-865`): the media type for the URL
/// path's extension, or `application/octet-stream`.
pub(super) fn media_type_from_url(given: &str) -> &'static str {
    let Ok(parsed) = url::Url::parse(given) else {
        return OCTET_STREAM;
    };
    let extension = parsed
        .path()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "bmp" => "image/bmp",
        "tiff" | "tif" => "image/tiff",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        _ => OCTET_STREAM,
    }
}
