//! Downloads made by the user operations, as the AI SDK's `download`
//! options (ai@7.0.127 `util/download/`).
//!
//! - `transcribe` and `generate_video` take a [`Download`], which fetches
//!   one URL (`transcribe/transcribe.ts:56`, `:109-117`;
//!   `generate-video/generate-video.ts:136`, `:253-261`).
//! - `generate_text` and `stream_text` take a [`DownloadFunction`] for the
//!   file URLs of the prompt (`util/download/download-function.ts`;
//!   `prompt/convert-to-language-model-prompt.ts:36-55`).
//!
//! An operation given neither uses the guarded download ([`create_download`]):
//! every hop is validated and its connection pinned to the validated
//! addresses ([`crate::download_guard`]), and the provider's fetch and
//! credentials are never used for these URLs. A caller that needs another
//! transport (offline replay, a proxy, an authenticated store) passes its
//! own.
//!
//! The URLs of generated files in a text result are always fetched with the
//! guarded download: upstream's `resolveGeneratedFileData` takes no download
//! option either (`generate-text/resolve-generated-file-data.ts:14-41`).

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;

use crate::abort_signal::AbortSignal;
use crate::error::AiMuxError;

/// A downloaded file: its bytes and the media type the response reported
/// (`{ data, mediaType }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedFile {
    /// The file's bytes.
    pub data: Vec<u8>,
    /// The response's `Content-Type`, when it had one.
    pub media_type: Option<String>,
}

/// What a [`Download`] is asked to fetch (`{ url, abortSignal }`).
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    /// The URL to fetch.
    pub url: String,
    /// The operation's abort signal.
    pub abort_signal: Option<AbortSignal>,
}

type DownloadCallback =
    dyn Fn(DownloadRequest) -> BoxFuture<'static, Result<DownloadedFile, AiMuxError>> + Send + Sync;

/// Fetches one URL: the `download` option of `transcribe` and
/// `generate_video` (ai@7.0.127 `transcribe/transcribe.ts:109-117`,
/// `generate-video/generate-video.ts:253-261`). [`create_download`] builds
/// the default one.
#[derive(Clone)]
pub struct Download(Arc<DownloadCallback>);

impl Download {
    /// Wrap a download callback.
    #[must_use]
    pub fn new<F, Fut>(download: F) -> Self
    where
        F: Fn(DownloadRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<DownloadedFile, AiMuxError>> + Send + 'static,
    {
        Self(Arc::new(move |request| Box::pin(download(request))))
    }

    /// Fetch `url`.
    ///
    /// # Errors
    ///
    /// The callback's error.
    pub async fn download(
        &self,
        url: &str,
        abort_signal: Option<&AbortSignal>,
    ) -> Result<DownloadedFile, AiMuxError> {
        (self.0)(DownloadRequest {
            url: url.to_owned(),
            abort_signal: abort_signal.cloned(),
        })
        .await
    }
}

impl fmt::Debug for Download {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Download(<callback>)")
    }
}

/// A file URL of a prompt, as a [`DownloadFunction`] receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDownload {
    /// The file's URL.
    pub url: String,
    /// Whether the model fetches this URL itself: the part's media type and
    /// URL match the model's
    /// [`supported_urls`](crate::language_model::LanguageModel::supported_urls).
    pub is_url_supported_by_model: bool,
}

type DownloadFunctionCallback = dyn Fn(Vec<PlannedDownload>) -> BoxFuture<'static, Result<Vec<Option<DownloadedFile>>, AiMuxError>>
    + Send
    + Sync;

/// The prompt download of `generate_text` and `stream_text`: the AI SDK's
/// experimental `DownloadFunction` (`util/download/download-function.ts`),
/// given as `experimental_download`.
///
/// It is called once per model call with every file URL of the prompt, in
/// prompt order, and returns one entry per URL in the same order: the
/// downloaded file, or `None` to send the URL to the model as it is.
/// [`create_default_download_function`] builds the default one.
#[derive(Clone)]
pub struct DownloadFunction(Arc<DownloadFunctionCallback>);

impl DownloadFunction {
    /// Wrap a prompt download callback.
    #[must_use]
    pub fn new<F, Fut>(download: F) -> Self
    where
        F: Fn(Vec<PlannedDownload>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<Option<DownloadedFile>>, AiMuxError>> + Send + 'static,
    {
        Self(Arc::new(move |downloads| Box::pin(download(downloads))))
    }

    /// Download the planned URLs.
    ///
    /// # Errors
    ///
    /// The callback's error, or `InvalidArgument` when it does not return
    /// one entry per URL.
    pub async fn download(
        &self,
        downloads: Vec<PlannedDownload>,
    ) -> Result<Vec<Option<DownloadedFile>>, AiMuxError> {
        let requested = downloads.len();
        let files = (self.0)(downloads).await?;
        if files.len() != requested {
            return Err(AiMuxError::invalid_argument(format!(
                "the download function returned {} results for {requested} URLs",
                files.len()
            )));
        }
        Ok(files)
    }
}

impl fmt::Debug for DownloadFunction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DownloadFunction(<callback>)")
    }
}

pub use crate::util::download::{create_default_download_function, create_download};
