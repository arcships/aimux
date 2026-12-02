use std::sync::{Arc, Mutex};

use super::super::download::{create_default_download_function, create_download, transport_error};
use aimux_provider::download::{
    Download, DownloadFunction, DownloadRequest, DownloadedFile, PlannedDownload,
};
use aimux_provider::error::AiMuxError;

#[tokio::test]
async fn a_transport_failure_keeps_the_signed_query_out_of_message_and_cause() {
    let error = reqwest::Client::new()
        .get("http://127.0.0.1:1/file.png?X-Amz-Signature=SECRET")
        .send()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SECRET"), "{error}");

    let error = transport_error(error);
    let AiMuxError::Other { message, cause } = &error else {
        panic!("{error:?}");
    };
    assert!(message.starts_with("download failed: "), "{message}");
    assert!(cause.is_some());
    let json = serde_json::to_string(&error).unwrap();
    assert!(
        !json.contains("SECRET") && !json.contains("127.0.0.1"),
        "{json}"
    );
}

fn recording_download(requests: Arc<Mutex<Vec<String>>>) -> Download {
    Download::new(move |request: DownloadRequest| {
        requests.lock().unwrap().push(request.url.clone());
        async move {
            Ok(DownloadedFile {
                data: request.url.into_bytes(),
                media_type: Some("image/png".into()),
            })
        }
    })
}

fn planned(url: &str, is_url_supported_by_model: bool) -> PlannedDownload {
    PlannedDownload {
        url: url.into(),
        is_url_supported_by_model,
    }
}

#[tokio::test]
async fn the_default_function_downloads_only_the_urls_the_model_does_not_fetch() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let function =
        create_default_download_function(Some(recording_download(requests.clone())), None);
    let files = function
        .download(vec![
            planned("https://a.test/1.png", false),
            planned("https://a.test/2.png", true),
            planned("https://a.test/3.png", false),
        ])
        .await
        .unwrap();
    assert_eq!(
        files,
        [
            Some(DownloadedFile {
                data: b"https://a.test/1.png".to_vec(),
                media_type: Some("image/png".into()),
            }),
            None,
            Some(DownloadedFile {
                data: b"https://a.test/3.png".to_vec(),
                media_type: Some("image/png".into()),
            }),
        ]
    );
    assert_eq!(
        *requests.lock().unwrap(),
        ["https://a.test/1.png", "https://a.test/3.png"]
    );
}

#[tokio::test]
async fn a_function_must_return_one_entry_per_url() {
    let function = DownloadFunction::new(|_| async { Ok(vec![None]) });
    let error = function
        .download(vec![
            planned("https://a.test/1", false),
            planned("https://a.test/2", false),
        ])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "the download function returned 1 results for 2 URLs"),
        "{error:?}"
    );
}

/// The default transport is the guarded download: a loopback URL is
/// refused before any connection is made.
#[tokio::test]
async fn the_default_download_is_guarded() {
    let error = create_download(None)
        .download("http://127.0.0.1:9/file", None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "download URL targets a non-public address: 127.0.0.1"),
        "{error:?}"
    );
}
