//! Default guarded download implementations for user operations
//! (`ai/src/util/download/`).
//!
//! Delegates URL validation, DNS pinning, hop-by-hop redirects, leaf
//! observation, and bounded body reads to `aimux-provider-utils`, binding only
//! the three operation-layer policies required by RFC-0044 §4.3:
//! 1. Direct connection (`DownloadConnectionPolicy::Direct`, `no_proxy()`).
//! 2. Fixed `aimux/<version>` User-Agent (`DownloadUserAgentPolicy::Fixed`).
//! 3. Operation error mapping (`Other` / `InvalidArgument` / `Aborted` with
//!    `cause` and no URL leakage).

use aimux_provider::abort_signal::AbortSignal;
use aimux_provider::download::{
    Download, DownloadFunction, DownloadRequest, DownloadedFile, PlannedDownload,
};
use aimux_provider::error::{AiMuxError, ErrorCause};
#[cfg(feature = "generate-text")]
use aimux_provider::shared::{FileBytes, GeneratedFileData};
use aimux_provider_utils::{
    DownloadConnectionPolicy, DownloadUserAgentPolicy, FetchError, UntrustedDownloadError,
    UntrustedDownloadRequest, download_untrusted_url,
};

const OPERATION_USER_AGENT: &str = concat!("aimux/", env!("CARGO_PKG_VERSION"));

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

#[cfg(feature = "generate-text")]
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
    let response = download_untrusted_url(UntrustedDownloadRequest {
        url: url.to_owned(),
        abort_signal: abort_signal.cloned(),
        max_bytes,
        connection: DownloadConnectionPolicy::Direct,
        user_agent: DownloadUserAgentPolicy::Fixed(OPERATION_USER_AGENT.to_owned()),
    })
    .await
    .map_err(map_operation_download_error)?;
    Ok((response.data, response.media_type))
}

pub(super) fn map_operation_download_error(error: UntrustedDownloadError) -> AiMuxError {
    match error {
        UntrustedDownloadError::InvalidTarget(error) | UntrustedDownloadError::Aborted(error) => {
            error
        }
        UntrustedDownloadError::Transport(FetchError::Aborted) => {
            AiMuxError::Aborted("request aborted".into())
        }
        UntrustedDownloadError::Transport(error) => download_error(error),
        UntrustedDownloadError::InvalidRedirectLocation { source, .. } => download_error(source),
        UntrustedDownloadError::InvalidRedirectUrl { source, .. } => download_error(source),
        UntrustedDownloadError::NonHttpRedirectScheme {
            sanitized_target, ..
        } => AiMuxError::invalid_argument(format!(
            "download URL must use HTTP or HTTPS: {sanitized_target}"
        )),
        UntrustedDownloadError::HttpsDowngrade {
            sanitized_target, ..
        } => AiMuxError::invalid_argument(format!(
            "download redirect from HTTPS to HTTP was blocked: {sanitized_target}"
        )),
        UntrustedDownloadError::TooManyRedirects { max_redirects, .. } => {
            AiMuxError::other(format!("download exceeded {max_redirects} redirects"))
        }
        UntrustedDownloadError::HttpStatus { status } => {
            AiMuxError::other(format!("download failed with HTTP status {status}"))
        }
        UntrustedDownloadError::SizeLimitExceeded { max_bytes } => AiMuxError::other(format!(
            "download exceeded maximum size of {max_bytes} bytes"
        )),
    }
}

fn download_error(error: impl std::error::Error + 'static) -> AiMuxError {
    AiMuxError::Other {
        message: format!("download failed: {error}"),
        cause: Some(ErrorCause::source(&error)),
    }
}
