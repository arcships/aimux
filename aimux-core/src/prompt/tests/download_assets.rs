//! Prompt downloads, against `ai@7.0.127`
//! `prompt/convert-to-language-model-prompt.ts` (`downloadAssets`,
//! `convertPartToLanguageModelPart`).

use std::collections::HashMap;

use super::super::convert_to_language_model_prompt::convert_with_downloaded_assets;
use super::super::download_assets::{download_assets, may_need_downloads};
use super::super::file_part_data::{base64, bytes};
use aimux_provider::download::{DownloadFunction, DownloadedFile, PlannedDownload};
use aimux_provider::language_model::SupportedUrls;
use aimux_provider::language_model_message::{
    AssistantPart, LanguageModelMessage, ToolPart, ToolResultContent, ToolResultOutput, UserPart,
};
use aimux_provider::shared::FileData;
use aimux_provider_utils::message::ModelMessage;
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde_json::json;

fn url(url: &str) -> FileData {
    FileData::Url {
        url: url.to_owned(),
        original_url: None,
    }
}

fn messages() -> Vec<ModelMessage> {
    serde_json::from_value(json!([
        { "role": "user", "content": [
            { "type": "file", "data": "https://model.test/a.png", "mediaType": "image/png" },
            { "type": "file", "data": { "type": "url", "url": "https://cdn.test/b" }, "mediaType": "image" },
            { "type": "file", "data": "data:image/png;base64,AAAA", "mediaType": "image/png" }
        ] },
        { "role": "assistant", "content": [
            { "type": "file", "data": "https://cdn.test/assistant.png", "mediaType": "image/png" },
            { "type": "tool-call", "toolCallId": "c1", "toolName": "t", "input": {} }
        ] },
        { "role": "tool", "content": [
            { "type": "tool-result", "toolCallId": "c1", "toolName": "t",
              "output": { "type": "content", "value": [
                  { "type": "file", "data": { "type": "url", "url": "https://cdn.test/c.pdf" },
                    "mediaType": "application/pdf" },
                  { "type": "file-url", "url": "https://cdn.test/c.pdf", "mediaType": "application/pdf" }
              ] } }
        ] }
    ]))
    .expect("valid messages")
}

fn supported_urls() -> SupportedUrls {
    SupportedUrls(HashMap::from([(
        "image/*".to_owned(),
        vec![Regex::new(r"^https://model\.test/").unwrap()],
    )]))
}

/// A download function that records what it is asked for and downloads
/// every URL the model does not fetch itself.
fn recording(planned: Arc<Mutex<Vec<PlannedDownload>>>) -> DownloadFunction {
    DownloadFunction::new(move |downloads: Vec<PlannedDownload>| {
        planned.lock().unwrap().extend(downloads.clone());
        async move {
            Ok(downloads
                .into_iter()
                .map(|download| {
                    (!download.is_url_supported_by_model).then(|| DownloadedFile {
                        data: download.url.into_bytes(),
                        media_type: Some("image/jpeg".into()),
                    })
                })
                .collect())
        }
    })
}

#[tokio::test]
async fn user_file_urls_and_tool_output_files_are_planned_in_prompt_order() {
    let planned = Arc::new(Mutex::new(Vec::new()));
    download_assets(&messages(), &recording(planned.clone()), &supported_urls())
        .await
        .unwrap();
    let planned = planned.lock().unwrap().clone();
    assert_eq!(
        planned,
        [
            PlannedDownload {
                url: "https://model.test/a.png".into(),
                is_url_supported_by_model: true,
            },
            PlannedDownload {
                url: "https://cdn.test/b".into(),
                is_url_supported_by_model: false,
            },
            PlannedDownload {
                url: "https://cdn.test/c.pdf".into(),
                is_url_supported_by_model: false,
            },
            PlannedDownload {
                url: "https://cdn.test/c.pdf".into(),
                is_url_supported_by_model: false,
            },
        ],
        "no data: URL, no assistant file part; the deprecated file-url item is planned"
    );
}

/// `may_need_downloads` gates the download planning in `generate_text`: it
/// may answer `true` for a prompt that plans nothing, never `false` for
/// one that does.
#[tokio::test]
async fn prompts_without_file_parts_plan_no_download() {
    let cases: Vec<(serde_json::Value, bool)> = vec![
        (json!([{ "role": "user", "content": "hi" }]), false),
        (
            json!([{ "role": "user", "content": [{ "type": "text", "text": "hi" }] }]),
            false,
        ),
        (
            json!([
                { "role": "user", "content": "hi" },
                { "role": "assistant", "content": [
                    { "type": "file", "data": "https://cdn.test/assistant.png", "mediaType": "image/png" },
                    { "type": "tool-call", "toolCallId": "c1", "toolName": "t", "input": {} }
                ] },
                { "role": "tool", "content": [
                    { "type": "tool-result", "toolCallId": "c1", "toolName": "t",
                      "output": { "type": "content", "value": [
                          { "type": "text", "text": "done" },
                          { "type": "file-url", "url": "https://cdn.test/c.pdf", "mediaType": "application/pdf" }
                      ] } }
                ] }
            ]),
            true,
        ),
        (
            json!([{ "role": "user", "content": [
                { "type": "file", "data": "data:image/png;base64,AAAA", "mediaType": "image/png" }
            ] }]),
            // Conservative: a `data:` file part plans nothing, but every
            // user file part takes the planning path.
            true,
        ),
        (
            json!([
                { "role": "assistant", "content": [
                    { "type": "tool-call", "toolCallId": "c1", "toolName": "t", "input": {} }
                ] },
                { "role": "tool", "content": [
                    { "type": "tool-result", "toolCallId": "c1", "toolName": "t",
                      "output": { "type": "content", "value": [
                          { "type": "file", "data": { "type": "url", "url": "https://cdn.test/c.pdf" },
                            "mediaType": "application/pdf" }
                      ] } }
                ] }
            ]),
            true,
        ),
    ];
    for (value, expected) in cases {
        let messages: Vec<ModelMessage> = serde_json::from_value(value).expect("valid messages");
        assert_eq!(may_need_downloads(&messages), expected, "{messages:?}");
        let planned = Arc::new(Mutex::new(Vec::new()));
        download_assets(&messages, &recording(planned.clone()), &supported_urls())
            .await
            .unwrap();
        let planned = planned.lock().unwrap();
        assert!(
            may_need_downloads(&messages) || planned.is_empty(),
            "a planned download was not announced: {planned:?}"
        );
    }
    assert!(may_need_downloads(&messages()));
}

#[tokio::test]
async fn downloaded_urls_become_inline_data_and_the_others_stay_urls() {
    let assets = download_assets(
        &messages(),
        &recording(Arc::new(Mutex::new(Vec::new()))),
        &supported_urls(),
    )
    .await
    .unwrap();
    let prompt = convert_with_downloaded_assets(&messages(), None, None, &assets).unwrap();

    let LanguageModelMessage::User { content, .. } = &prompt[0] else {
        panic!("user message: {:?}", prompt[0])
    };
    let files: Vec<_> = content
        .iter()
        .map(|part| match part {
            UserPart::File(file) => (file.data.clone(), file.media_type.as_str()),
            UserPart::Text(_) => panic!("file parts only"),
        })
        .collect();
    assert_eq!(
        files,
        [
            // The model fetches it: the URL is sent.
            (url("https://model.test/a.png"), "image/png"),
            // Downloaded: a top-level media type takes the downloaded one.
            (bytes(b"https://cdn.test/b"), "image/jpeg"),
            // A `data:` URL is inline data (`file-part-data.ts:31-41`).
            (base64("AAAA"), "image/png"),
        ]
    );

    let LanguageModelMessage::Assistant { content, .. } = &prompt[1] else {
        panic!("assistant message: {:?}", prompt[1])
    };
    assert!(
        matches!(&content[0], AssistantPart::File(file)
            if file.data == url("https://cdn.test/assistant.png")),
        "{content:?}"
    );

    let LanguageModelMessage::Tool { content, .. } = &prompt[2] else {
        panic!("tool message: {:?}", prompt[2])
    };
    let [ToolPart::ToolResult(result)] = &content[..] else {
        panic!("one tool result: {content:?}")
    };
    let ToolResultOutput::Content { value, .. } = &result.output else {
        panic!("content output: {:?}", result.output)
    };
    let [
        ToolResultContent::File(file),
        ToolResultContent::File(deprecated),
    ] = &value[..]
    else {
        panic!("two files: {value:?}")
    };
    // A full media type is kept.
    assert_eq!(file.data, bytes(b"https://cdn.test/c.pdf"));
    assert_eq!(file.media_type, "application/pdf");
    // The deprecated file-url item is downloaded like the file item.
    assert_eq!(deprecated.data, bytes(b"https://cdn.test/c.pdf"));
    assert_eq!(deprecated.media_type, "application/pdf");
}
