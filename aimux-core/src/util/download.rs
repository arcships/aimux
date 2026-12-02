//! Default guarded download implementations for user operations
//! (`ai/src/util/download/`).

use std::net::SocketAddr;

use futures::StreamExt;

use aimux_provider::abort_signal::AbortSignal;
use aimux_provider::download::{
    Download, DownloadFunction, DownloadRequest, DownloadedFile, PlannedDownload,
};
use aimux_provider::error::{AiMuxError, ErrorCause};
use aimux_provider::shared::{FileBytes, GeneratedFileData};
use aimux_provider_utils::download_guard::{validate_download_target, validate_download_url};

const DEFAULT_MAX_DOWNLOAD_SIZE: usize = 2 * 1024 * 1024 * 1024;
const MAX_DOWNLOAD_REDIRECTS: usize = 10;

/// The guarded download, the AI SDK's `createDownload({ maxBytes })`
/// (`util/download/create-download.ts`): it fails for a file larger than
/// `max_bytes` (default 2 GiB) and for a URL the download guard rejects.
#[must_use]
pub fn create_download(max_bytes: Option<usize>) -> Download {
    Download::new(move |request: DownloadRequest| async move {
        let (data, media_type) =
            download(&request.url, max_bytes, request.abort_signal.as_ref()).await?;
        Ok(DownloadedFile { data, media_type })
    })
}

/// The default prompt download, the AI SDK's
/// `createDefaultDownloadFunction(download, abortSignal)`
/// (`util/download/download-function.ts`): it leaves the URLs the model
/// fetches itself to the model and downloads the others concurrently with
/// `download` (default [`create_download`]`(None)`).
#[must_use]
pub fn create_default_download_function(
    download: Option<Download>,
    abort_signal: Option<AbortSignal>,
) -> DownloadFunction {
    let download = download.unwrap_or_else(|| create_download(None));
    DownloadFunction::new(move |downloads: Vec<PlannedDownload>| {
        let files = downloads.into_iter().map(|planned| {
            let download = download.clone();
            let abort_signal = abort_signal.clone();
            async move {
                if planned.is_url_supported_by_model {
                    Ok(None)
                } else {
                    download
                        .download(&planned.url, abort_signal.as_ref())
                        .await
                        .map(Some)
                }
            }
        });
        futures::future::try_join_all(files)
    })
}

pub(crate) async fn resolve_generated_file_data(
    data: &GeneratedFileData,
    abort_signal: Option<&AbortSignal>,
) -> Result<FileBytes, AiMuxError> {
    match data {
        GeneratedFileData::Data { data } => Ok(data.clone()),
        GeneratedFileData::Url { url, .. } => {
            let (data, _) = download(url, None, abort_signal).await?;
            Ok(FileBytes::Binary(data))
        }
    }
}

async fn download(
    url: &str,
    max_bytes: Option<usize>,
    abort_signal: Option<&AbortSignal>,
) -> Result<(Vec<u8>, Option<String>), AiMuxError> {
    let operation = download_inner(url, max_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD_SIZE));
    if let Some(signal) = abort_signal {
        tokio::select! {
            biased;
            () = signal.cancelled() => Err(AiMuxError::from_abort_signal(signal)),
            result = operation => result,
        }
    } else {
        operation.await
    }
}

async fn download_inner(
    url: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<String>), AiMuxError> {
    let mut current = url.to_owned();
    for redirects in 0..=MAX_DOWNLOAD_REDIRECTS {
        let parsed = validate_download_url(&current)?;
        let addresses = validate_download_target(&current, None).await?;
        let host = parsed
            .host_str()
            .ok_or_else(|| AiMuxError::invalid_argument("download URL has no host"))?;
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| AiMuxError::invalid_argument("download URL has no known port"))?;
        let addresses: Vec<_> = addresses
            .into_iter()
            .map(|address| SocketAddr::new(address, port))
            .collect();
        // Direct connections use only the addresses validated above. An
        // automatic proxy or redirect must not bypass the address policy.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(transport_error)?;
        let response = client
            .get(parsed.clone())
            .header(
                reqwest::header::USER_AGENT,
                concat!("aimux/", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.headers().get(reqwest::header::LOCATION)
        {
            if redirects == MAX_DOWNLOAD_REDIRECTS {
                return Err(AiMuxError::other("download exceeded 10 redirects"));
            }
            let location = location.to_str().map_err(download_error)?;
            current = parsed.join(location).map_err(download_error)?.to_string();
            drop(response);
            continue;
        }
        if !status.is_success() {
            return Err(AiMuxError::other(format!(
                "download failed with HTTP status {status}"
            )));
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(size_error(max_bytes));
        }
        let media_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mut stream = response.bytes_stream();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(transport_error)?;
            if chunk.len() > max_bytes.saturating_sub(data.len()) {
                return Err(size_error(max_bytes));
            }
            data.extend_from_slice(&chunk);
        }
        return Ok((data, media_type));
    }
    unreachable!("download loop returns a response or redirect error")
}

/// A reqwest failure without its URL: a signed download URL carries its
/// credentials in the query.
pub(super) fn transport_error(error: reqwest::Error) -> AiMuxError {
    download_error(error.without_url())
}

fn download_error(error: impl std::error::Error + 'static) -> AiMuxError {
    AiMuxError::Other {
        message: format!("download failed: {error}"),
        cause: Some(ErrorCause::source(&error)),
    }
}

fn size_error(max_bytes: usize) -> AiMuxError {
    AiMuxError::other(format!(
        "download exceeded maximum size of {max_bytes} bytes"
    ))
}
