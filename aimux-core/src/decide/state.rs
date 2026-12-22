//! Caller-facing [`DecisionState`] normalization to provider-facing
//! [`DecisionModelV4State`] (`ai@7.1.1 src/decide/decision-state.ts`).

use serde_json::Value;

use aimux_provider::AbortSignal;
use aimux_provider::content::UserContentPart;
use aimux_provider::decision_model::{
    DecisionModelV4State, DecisionModelV4StatePart, DecisionState, DecisionStatePart,
};
use aimux_provider::download::DownloadFunction;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::SupportedUrls;
use aimux_provider::language_model_message::{FilePart, LanguageModelMessage, TextPart, UserPart};
use aimux_provider::shared::{FileBytes, FileData};
use aimux_provider_utils::message::{ModelMessage, UserContent};
use aimux_provider_utils::{
    MediaTypeData, detect_media_type, get_top_level_media_type, is_full_media_type,
};

use crate::prompt::{convert_with_downloaded_assets, download_assets};
use crate::util::timeout;

/// Exact upstream message thrown when URL-backed file state is passed without
/// an explicit `download` hook (`ai@7.1.1 src/decide/decision-state.ts:62-67`).
const MISSING_DOWNLOAD_MESSAGE: &str = "URL file state requires experimental_download. For untrusted URLs, use createDownload({ fetch }) with a transport that validates DNS at connection time.";

/// Convert caller-facing [`DecisionState`] into provider-facing
/// [`DecisionModelV4State`] (`ai@7.1.1 src/decide/decision-state.ts:29-84`).
///
/// Remote URL file parts are downloaded only when `download` is provided;
/// when `download` is `None`, any planned URL download fails immediately with
/// the upstream `DownloadError` message without touching the network.
pub(super) async fn prepare_decision_state(
    state: DecisionState,
    download: Option<DownloadFunction>,
    abort_signal: Option<&AbortSignal>,
    op_timeout: timeout::OperationTimeout,
) -> Result<DecisionModelV4State, AiMuxError> {
    match state {
        DecisionState::Text(text) => Ok(vec![DecisionModelV4StatePart::Text(TextPart {
            text,
            provider_options: None,
        })]),
        DecisionState::Object(object) => Ok(vec![DecisionModelV4StatePart::Json {
            value: Value::Object(object),
        }]),
        DecisionState::Parts(parts) => {
            let mut non_file_parts = Vec::with_capacity(parts.len());
            let mut file_parts = Vec::new();
            for part in &parts {
                match part {
                    DecisionStatePart::Text {
                        text,
                        provider_options,
                    } => non_file_parts.push(DecisionModelV4StatePart::Text(TextPart {
                        text: text.clone(),
                        provider_options: provider_options.clone(),
                    })),
                    DecisionStatePart::Json { value } => {
                        non_file_parts.push(DecisionModelV4StatePart::Json {
                            value: value.clone(),
                        });
                    }
                    DecisionStatePart::File {
                        data,
                        media_type,
                        filename,
                        provider_options,
                    } => file_parts.push(UserContentPart::File {
                        data: data.clone(),
                        media_type: media_type.clone(),
                        filename: filename.clone(),
                        provider_options: provider_options.clone(),
                    }),
                }
            }
            if file_parts.is_empty() {
                return Ok(non_file_parts);
            }

            let messages = vec![ModelMessage::User {
                content: UserContent::Parts(file_parts),
                provider_options: None,
            }];

            // Do not silently fetch URL state through a default transport:
            // callers must opt in with a guarded `download` hook
            // (`ai@7.1.1 src/decide/decision-state.ts:56-70`).
            let download_fn = download.unwrap_or_else(|| {
                DownloadFunction::new(|requests| async move {
                    if !requests.is_empty() {
                        return Err(AiMuxError::other(MISSING_DOWNLOAD_MESSAGE));
                    }
                    Ok(Vec::new())
                })
            });

            let supported_urls = SupportedUrls::default();
            let assets = timeout::run(
                download_assets(&messages, &download_fn, &supported_urls),
                abort_signal,
                op_timeout,
            )
            .await?;

            let prompt = convert_with_downloaded_assets(&messages, None, None, &assets)?;
            let mut converted_files = match prompt.into_iter().next() {
                Some(LanguageModelMessage::User { content, .. }) => content.into_iter(),
                _ => return Err(AiMuxError::other("Expected user message.")),
            };

            let mut prepared = Vec::with_capacity(parts.len());
            for part in parts {
                match part {
                    DecisionStatePart::Text {
                        text,
                        provider_options,
                    } => prepared.push(DecisionModelV4StatePart::Text(TextPart {
                        text,
                        provider_options,
                    })),
                    DecisionStatePart::Json { value } => {
                        prepared.push(DecisionModelV4StatePart::Json { value });
                    }
                    DecisionStatePart::File { .. } => {
                        let Some(UserPart::File(mut file)) = converted_files.next() else {
                            return Err(AiMuxError::other("Expected converted file state part."));
                        };
                        refine_inline_media_type(&mut file)?;
                        prepared.push(DecisionModelV4StatePart::File(file));
                    }
                }
            }
            Ok(prepared)
        }
    }
}

/// Upgrade a partial inline media type (such as `"image"` or `"image/*"`) via
/// byte-signature sniffing when possible, matching `convertToLanguageModelPrompt`
/// (`ai@7.1.1 src/decide/decide.test.ts:775-805`).
fn refine_inline_media_type(file: &mut FilePart) -> Result<(), AiMuxError> {
    if is_full_media_type(&file.media_type) {
        return Ok(());
    }
    let data = match &file.data {
        FileData::Data {
            data: FileBytes::Binary(bytes),
        } => MediaTypeData::Bytes(bytes),
        FileData::Data {
            data: FileBytes::Base64(b64),
        } => MediaTypeData::Base64(b64),
        _ => return Ok(()),
    };
    let top_level = get_top_level_media_type(&file.media_type);
    if let Some(detected) = detect_media_type(data, Some(top_level))? {
        file.media_type = detected.to_owned();
    }
    Ok(())
}
