//! C37: the deprecated tool output items and the deprecated `image` user
//! part, against `ai@7.0.127` `prompt/convert-to-language-model-prompt.ts`.

use serde_json::Value;

use super::super::convert_to_language_model_prompt::convert_with_warnings;
use super::super::download_assets::DownloadedAssets;
use super::super::file_part_data::base64;
use aimux_provider::download::DownloadedFile;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model_message::{
    FilePart, LanguageModelMessage, ToolPart, ToolResultContent, ToolResultOutput, UserPart,
};
use aimux_provider::shared::{FileBytes, FileData, SharedProviderReference};
use aimux_provider::types::Warning;
use aimux_provider_utils::message::ModelMessage;
use serde_json::json;

fn tool_output(items: Value) -> Vec<ModelMessage> {
    serde_json::from_value(json!([
        { "role": "tool", "content": [
            { "type": "tool-result", "toolCallId": "c1", "toolName": "t",
              "output": { "type": "content", "value": items } }
        ] }
    ]))
    .expect("valid messages")
}

fn convert_output(
    items: Value,
    provider: Option<&str>,
) -> Result<(Vec<ToolResultContent>, Vec<Warning>), AiMuxError> {
    let (prompt, warnings) = convert_with_warnings(
        &tool_output(items),
        None,
        provider,
        &DownloadedAssets::new(),
    )?;
    let [LanguageModelMessage::Tool { content, .. }] = &prompt[..] else {
        panic!("one tool message: {prompt:?}")
    };
    let [ToolPart::ToolResult(result)] = &content[..] else {
        panic!("one tool result: {content:?}")
    };
    let ToolResultOutput::Content { value, .. } = &result.output else {
        panic!("content output: {:?}", result.output)
    };
    Ok((value.clone(), warnings))
}

fn file(data: FileData, media_type: &str, filename: Option<&str>) -> ToolResultContent {
    ToolResultContent::File(FilePart {
        data,
        media_type: media_type.into(),
        filename: filename.map(Into::into),
        provider_options: None,
    })
}

fn deprecated(setting: &str, message: &str) -> Warning {
    Warning::Deprecated {
        setting: setting.into(),
        message: message.into(),
    }
}

fn reference(provider: &str, id: &str) -> FileData {
    FileData::Reference {
        reference: SharedProviderReference::from([(provider.into(), id.into())]),
    }
}

// `:642-794`: each deprecated item becomes a `file` part, with
// upstream's warning setting and message.
#[test]
fn deprecated_tool_output_items_become_file_parts() {
    let (parts, warnings) = convert_output(
        json!([
            { "type": "file-data", "data": "AAEC", "mediaType": "application/pdf",
              "filename": "a.pdf" },
            { "type": "file-url", "url": "https://example.com/a.pdf",
              "mediaType": "application/pdf" },
            { "type": "file-id", "fileId": "file-1" },
            { "type": "file-id", "fileId": { "anthropic": "file-2" } },
            { "type": "file-reference", "providerReference": { "openai": "file-3" } },
            { "type": "image-data", "data": "iVBO", "mediaType": "image/png" },
            { "type": "image-url", "url": "https://example.com/cat.png" },
            { "type": "image-file-id", "fileId": "file-4" },
            { "type": "image-file-reference", "providerReference": { "openai": "file-5" } },
        ]),
        Some("openai"),
    )
    .unwrap();

    let url = |url: &str| FileData::Url {
        url: url.into(),
        original_url: None,
    };
    assert_eq!(
        parts,
        vec![
            file(base64("AAEC"), "application/pdf", Some("a.pdf")),
            file(url("https://example.com/a.pdf"), "application/pdf", None),
            file(reference("openai", "file-1"), "application", None),
            file(reference("anthropic", "file-2"), "application", None),
            file(reference("openai", "file-3"), "application", None),
            file(base64("iVBO"), "image/png", None),
            file(url("https://example.com/cat.png"), "image", None),
            file(reference("openai", "file-4"), "image", None),
            file(reference("openai", "file-5"), "image", None),
        ]
    );

    let reference_message = |kind: &str| {
        format!(
            "The \"{kind}\" type for tool result content is deprecated. Use the \"file\" type with mediaType and {{ type: 'reference', reference }} instead."
        )
    };
    let setting = |kind: &str| format!("\"tool-result\" content of type \"{kind}\"");
    assert_eq!(
        warnings,
        vec![
            deprecated(
                &setting("file-data"),
                "The \"file-data\" type for tool result content is deprecated. Use the \"file\" type with mediaType and { type: 'data', data } instead.",
            ),
            deprecated(
                &setting("file-url"),
                "The \"file-url\" type for tool result content is deprecated. Use the \"file\" type with mediaType and { type: 'url', url } instead.",
            ),
            deprecated(&setting("file-id"), &reference_message("file-id")),
            deprecated(&setting("file-id"), &reference_message("file-id")),
            deprecated(
                &setting("file-reference"),
                &reference_message("file-reference")
            ),
            deprecated(
                &setting("image-data"),
                "The \"image-data\" type for tool result content is deprecated. Use the \"file\" type with mediaType and { type: 'data', data } instead.",
            ),
            deprecated(
                &setting("image-url"),
                "The \"image-url\" type for tool result content is deprecated. Use the \"file\" type with mediaType 'image' (or a specific image/* subtype) and { type: 'url', url } instead.",
            ),
            deprecated(
                &setting("image-file-id"),
                &reference_message("image-file-id")
            ),
            deprecated(
                &setting("image-file-reference"),
                &reference_message("image-file-reference")
            ),
        ]
    );
}

// `:658-690` and `getMediaTypeFromUrl` (`:821-865`): a `file-url` with no
// media type gets one from the URL path's extension, or
// `application/octet-stream`, and the warning says so; a URL that
// normalizes differently keeps its given spelling as `original_url`.
#[test]
fn file_url_without_media_type_infers_it_from_the_url() {
    let (parts, warnings) = convert_output(
        json!([
            { "type": "file-url", "url": "HTTPS://example.com/photo.JPG" },
            { "type": "file-url", "url": "https://example.com/download" },
        ]),
        None,
    )
    .unwrap();
    assert_eq!(
        parts,
        vec![
            file(
                FileData::Url {
                    url: "https://example.com/photo.JPG".into(),
                    original_url: Some("HTTPS://example.com/photo.JPG".into()),
                },
                "image/jpeg",
                None,
            ),
            file(
                FileData::Url {
                    url: "https://example.com/download".into(),
                    original_url: None,
                },
                "application/octet-stream",
                None,
            ),
        ]
    );
    let tail = "The \"file-url\" type for tool result content is deprecated. Use the \"file\" type with mediaType and { type: 'url', url } instead.";
    assert_eq!(
        warnings,
        vec![
            deprecated(
                "\"tool-result\" content of type \"file-url\"",
                &format!(
                    "A \"file-url\" tool result content part is missing a \"mediaType\". Inferred media type 'image/jpeg' from URL. {tail}"
                ),
            ),
            deprecated(
                "\"tool-result\" content of type \"file-url\"",
                &format!(
                    "A \"file-url\" tool result content part is missing a \"mediaType\". Unable to infer media type from URL. Defaulting to 'application/octet-stream'. {tail}"
                ),
            ),
        ]
    );
}

// `convertFileIdToProviderReference` (`:799-818`): a string id needs the
// provider being called.
#[test]
fn string_file_id_needs_a_provider() {
    let error =
        convert_output(json!([{ "type": "file-id", "fileId": "file-1" }]), None).unwrap_err();
    assert_eq!(
        error.to_string(),
        AiMuxError::invalid_prompt(
            "Cannot convert string fileId to provider reference without a provider ID. Use a Record<string, string> fileId or switch to the file-reference type."
        )
        .to_string()
    );
}

// Non-deprecated items pass through with no warning (`:632-645`, `:792`).
#[test]
fn current_tool_output_items_log_no_warning() {
    let (parts, warnings) = convert_output(
        json!([
            { "type": "text", "text": "done" },
            { "type": "custom" },
        ]),
        None,
    )
    .unwrap();
    assert_eq!(parts.len(), 2);
    assert!(warnings.is_empty());
}

// `933dae31f6`: the deprecated `file-url` / `image-url` items use the
// downloaded bytes and media type exactly like a `file` item.
#[test]
fn deprecated_tool_urls_use_downloaded_assets_like_file_parts() {
    let assets = DownloadedAssets::from([
        (
            "https://example.com/a.pdf".to_owned(),
            DownloadedFile {
                data: vec![1, 2, 3],
                media_type: Some("application/pdf".to_owned()),
            },
        ),
        (
            "https://example.com/cat.png".to_owned(),
            DownloadedFile {
                data: vec![4, 5],
                media_type: Some("image/png".to_owned()),
            },
        ),
    ]);
    let messages = tool_output(json!([
        { "type": "file-url", "url": "https://example.com/a.pdf",
          "mediaType": "application/pdf" },
        { "type": "image-url", "url": "https://example.com/cat.png" },
    ]));
    let (prompt, _) = convert_with_warnings(&messages, None, None, &assets).unwrap();
    let [LanguageModelMessage::Tool { content, .. }] = &prompt[..] else {
        panic!()
    };
    let [ToolPart::ToolResult(result)] = &content[..] else {
        panic!()
    };
    let ToolResultOutput::Content { value, .. } = &result.output else {
        panic!()
    };
    let [
        ToolResultContent::File(file_part),
        ToolResultContent::File(image_part),
    ] = &value[..]
    else {
        panic!("{value:?}")
    };
    assert_eq!(file_part.media_type, "application/pdf");
    assert!(
        matches!(&file_part.data, FileData::Data { data: FileBytes::Binary(bytes) } if bytes == &[1, 2, 3])
    );
    // The downloaded media type replaces the incomplete `image` type.
    assert_eq!(image_part.media_type, "image/png");
    assert!(
        matches!(&image_part.data, FileData::Data { data: FileBytes::Binary(bytes) } if bytes == &[4, 5])
    );
}

// `:229-238`: a user `image` part becomes a `file` part and logs a
// deprecation warning.
#[test]
fn user_image_part_logs_a_deprecation_warning() {
    let messages: Vec<ModelMessage> = serde_json::from_value(json!([
        { "role": "user", "content": [
            { "type": "image", "image": "AQI=", "mediaType": "image/png" }
        ] }
    ]))
    .unwrap();
    let (prompt, warnings) =
        convert_with_warnings(&messages, None, None, &DownloadedAssets::new()).unwrap();
    let [LanguageModelMessage::User { content, .. }] = &prompt[..] else {
        panic!()
    };
    assert!(
        matches!(&content[..], [UserPart::File(FilePart { media_type, .. })] if media_type == "image/png")
    );
    assert_eq!(
        warnings,
        vec![deprecated(
            "\"image\" content part",
            "The \"image\" content part type is deprecated. Use a \"file\" part with mediaType: 'image' (or a more specific image/* subtype) instead.",
        )]
    );
}
