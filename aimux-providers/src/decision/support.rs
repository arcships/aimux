//! Shared transport, provider options and metadata of the native decision
//! adapters (aimux extensions; the AI SDK's own decision models wrap a
//! language model, see `aimux_provider_utils::DecisionLanguageModel`).
use std::collections::HashMap;
use std::sync::Arc;

use aimux_provider::AiMuxError;
use aimux_provider::ErrorCause;
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModelV4StatePart, DecisionQuestion,
};
use aimux_provider::language_model_message::FilePart;
use aimux_provider::shared::{FileBytes, FileData, ResponseInfo, SharedProviderMetadata, Warning};
use aimux_provider_utils::HttpRequest;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// How a native decision provider produced its probabilities. This is
/// provenance, not a calibration guarantee (RFC-0037). Reported as
/// `providerMetadata.<provider>.probabilitySource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionProbabilitySource {
    Native,
    LogitScoring,
    ModelEstimate,
}

impl DecisionProbabilitySource {
    /// The wire name (`"native"`, `"logit_scoring"`, `"model_estimate"`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::LogitScoring => "logit_scoring",
            Self::ModelEstimate => "model_estimate",
        }
    }
}

impl std::str::FromStr for DecisionProbabilitySource {
    type Err = AiMuxError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "native" => Ok(Self::Native),
            "logit_scoring" => Ok(Self::LogitScoring),
            "model_estimate" => Ok(Self::ModelEstimate),
            _ => Err(AiMuxError::invalid_argument(format!(
                "unknown decision probability source: {value:?}"
            ))),
        }
    }
}

/// An inline image shared by all questions, placed before the textual
/// state: an entry of `providerOptions.<provider>.images`,
/// `{data, mediaType, detail?}` as the AI SDK's image parts name the media
/// type.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DecisionImage {
    /// Base64 image bytes.
    pub data: String,
    pub media_type: String,
    /// Provider image detail, for example OpenAI's `low`, `high`, `auto`,
    /// `original`.
    #[serde(default)]
    pub detail: Option<String>,
}

/// Take `images` out of a provider's options.
pub(crate) fn take_images(
    options: &mut Map<String, Value>,
) -> Result<Vec<DecisionImage>, AiMuxError> {
    match options.remove("images") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(images) => serde_json::from_value(images).map_err(|e| AiMuxError::InvalidArgument {
            message: format!("decision images: {e}"),
            cause: Some(ErrorCause::source(&e)),
        }),
    }
}

/// The connection a decision adapter borrows from the provider that made it:
/// native OpenAI, or an OpenAI-compatible preset (a local runtime,
/// Cloudflare). The provider implements it on its own model config, so the
/// decision code names no provider. Headers are resolved per request, like
/// every other model of that provider.
#[async_trait::async_trait]
pub(crate) trait DecisionEndpoint: Send + Sync {
    /// The full URL of `path` under the provider's base URL.
    fn url(&self, path: &str) -> Result<String, AiMuxError>;

    /// The provider's base URL; adapters append their own endpoint paths.
    fn base_url(&self) -> Result<String, AiMuxError> {
        Ok(self.url("")?.trim_end_matches('/').to_string())
    }

    /// A request to `url` with the provider's headers and transport.
    async fn request(
        &self,
        url: &str,
        options: &DecisionCallOptions,
    ) -> Result<HttpRequest, AiMuxError>;
}

/// The endpoint a decision model posts to.
pub(crate) type DecisionConfig = Arc<dyn DecisionEndpoint>;

pub(crate) struct InlineImage {
    pub data_url: String,
    pub base64: String,
    pub decoded_len: usize,
}

pub(crate) fn inline_image(image: &DecisionImage) -> Result<InlineImage, AiMuxError> {
    if !image.media_type.starts_with("image/") || image.media_type.contains([';', ',']) {
        return Err(AiMuxError::invalid_argument(
            "decision image requires an image MIME type",
        ));
    }
    // The image's bytes are a base64 string, read as the AI SDK reads
    // base64 (`convertBase64ToUint8Array`) and sent on verbatim.
    let decoded_len = aimux_provider::wire::decode_base64(&image.data)
        .map_err(|e| AiMuxError::InvalidArgument {
            message: format!("decision image base64: {e}"),
            cause: Some(ErrorCause::source(&e)),
        })?
        .len();
    let base64 = image.data.clone();
    if decoded_len == 0 {
        return Err(AiMuxError::invalid_argument("decision image is empty"));
    }
    Ok(InlineImage {
        data_url: format!("data:{};base64,{base64}", image.media_type),
        base64,
        decoded_len,
    })
}

/// Convert a V4 [`FilePart`] from decision state into a [`DecisionImage`].
pub(crate) fn state_file_to_decision_image(
    file: &FilePart,
    detail: Option<String>,
) -> Result<DecisionImage, AiMuxError> {
    if aimux_provider_utils::get_top_level_media_type(&file.media_type) != "image" {
        return Err(AiMuxError::UnsupportedFunctionality(format!(
            "'Decision file media type: {}' functionality not supported.",
            file.media_type
        )));
    }
    let data = match &file.data {
        FileData::Data {
            data: FileBytes::Binary(bytes),
        } => base64::engine::general_purpose::STANDARD.encode(bytes),
        FileData::Data {
            data: FileBytes::Base64(b64),
        } => b64.clone(),
        FileData::Url { .. } | FileData::Reference { .. } | FileData::Text { .. } => {
            return Err(AiMuxError::UnsupportedFunctionality(
                "decision provider requires inline image data for file state parts".into(),
            ));
        }
    };
    Ok(DecisionImage {
        data,
        media_type: file.media_type.clone(),
        detail,
    })
}

/// Split V4 multimodal state parts into the wire `state` JSON value and any
/// inline image parts for SystemOne / runtime decision endpoints.
pub(crate) fn extract_state_wire_and_images(
    state: &[DecisionModelV4StatePart],
) -> Result<(Value, Vec<DecisionImage>), AiMuxError> {
    let mut non_file = Vec::new();
    let mut images = Vec::new();
    for part in state {
        match part {
            DecisionModelV4StatePart::Text(text) => {
                non_file.push(Value::String(text.text.clone()));
            }
            DecisionModelV4StatePart::Json { value } => non_file.push(value.clone()),
            DecisionModelV4StatePart::File(file) => {
                images.push(state_file_to_decision_image(file, None)?);
            }
        }
    }
    let wire_state = match non_file.len() {
        0 => Value::String(String::new()),
        1 => non_file.into_iter().next().unwrap_or(Value::Null),
        _ => Value::Array(non_file),
    };
    Ok((wire_state, images))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageWireFormat {
    Unsupported,
    RawBase64,
    DataUrl,
    UrlObjectWithDetail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageRestriction {
    None,
    LocalAi,
    Cloudflare,
}

/// Encode inline images onto a SystemOne or SGLang decision request body.
pub(crate) fn encode_images(
    provider: &str,
    wire_format: ImageWireFormat,
    restriction: ImageRestriction,
    images: &[DecisionImage],
    body: &mut Value,
) -> Result<(), AiMuxError> {
    if images.is_empty() {
        return Ok(());
    }
    let mut wire = Vec::with_capacity(images.len());
    let mut total = 0;
    let mut encoded_total = 0;
    for image in images {
        let inline = inline_image(image)?;
        total += inline.decoded_len;
        encoded_total += inline.data_url.len();
        match restriction {
            ImageRestriction::None => {}
            ImageRestriction::LocalAi => {
                if !matches!(image.media_type.as_str(), "image/png" | "image/jpeg") {
                    return Err(AiMuxError::invalid_argument(format!(
                        "{provider} unsupported image format or image exceeds 4 MiB"
                    )));
                }
            }
            ImageRestriction::Cloudflare => {
                let allowed = matches!(
                    image.media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp"
                );
                if !allowed || inline.decoded_len > 4 * 1024 * 1024 {
                    return Err(AiMuxError::invalid_argument(format!(
                        "{provider} unsupported image format or image exceeds 4 MiB"
                    )));
                }
            }
        }
        if wire_format != ImageWireFormat::UrlObjectWithDetail && image.detail.is_some() {
            return Err(AiMuxError::UnsupportedFunctionality(format!(
                "{provider} does not support image detail"
            )));
        }
        wire.push(match wire_format {
            ImageWireFormat::RawBase64 => json!(inline.base64),
            ImageWireFormat::UrlObjectWithDetail => {
                let mut value = json!({"url": inline.data_url});
                if let Some(detail) = &image.detail {
                    value["detail"] = json!(detail);
                }
                value
            }
            ImageWireFormat::DataUrl | ImageWireFormat::Unsupported => json!(inline.data_url),
        });
    }
    if restriction != ImageRestriction::None && total > 8 * 1024 * 1024 {
        return Err(AiMuxError::invalid_argument(format!(
            "{provider} images exceed 8 MiB decoded"
        )));
    }
    if restriction == ImageRestriction::LocalAi && encoded_total > 12 * 1024 * 1024 {
        return Err(AiMuxError::invalid_argument(
            "LocalAI image URLs exceed 12 MiB",
        ));
    }
    body["images"] = json!(wire);
    Ok(())
}

/// Forward only allowlisted passthrough keys from provider options into `body`.
pub(crate) fn copy_options(
    body: &mut Value,
    options: Map<String, Value>,
    allowed: &[&str],
) -> Result<(), AiMuxError> {
    for (key, value) in options {
        if !allowed.contains(&key.as_str()) {
            return Err(AiMuxError::invalid_argument(format!(
                "unsupported decision option {key}"
            )));
        }
        body[key] = value;
    }
    Ok(())
}

pub(crate) async fn post<T>(
    config: &DecisionConfig,
    options: &DecisionCallOptions,
    url: &str,
    body: Value,
    convert: impl FnOnce(Value, HashMap<String, String>) -> Result<T, AiMuxError>,
) -> Result<T, AiMuxError> {
    let response = aimux_provider_utils::post_json_to_api(
        config.request(url, options).await?,
        body.clone(),
        aimux_provider_utils::create_json_response_handler::<Value>(),
        aimux_provider_utils::create_json_error_response_handler(|data| {
            let error = data
                .get("error")
                .or_else(|| data.get("detail"))
                .or_else(|| {
                    data.get("errors")
                        .and_then(Value::as_array)
                        .and_then(|v| v.first())
                })
                .unwrap_or(data);
            aimux_provider_utils::ProviderErrorParts {
                message: error
                    .as_str()
                    .or_else(|| error.get("message").and_then(Value::as_str))
                    .unwrap_or_default()
                    .into(),
                provider_code: error
                    .get("code")
                    .or_else(|| error.get("type"))
                    .and_then(|code| match code {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    }),
            }
        }),
    )
    .await?;
    let raw = response.value;
    let headers = response.response_headers;
    convert(raw.clone(), headers.clone()).map_err(|error| {
        aimux_provider_utils::invalid_response_api_call(&error, 200, url, body, raw, headers)
    })
}

pub(crate) fn invalid(message: impl Into<String>) -> AiMuxError {
    AiMuxError::invalid_response_data(message.into())
}

/// What a native provider reports beyond the V4 result, under its provider
/// key: the probability source, and per answer what the wire adds (such as
/// `confidence`). The raw response stays in `response.body`.
pub(crate) fn provider_metadata(
    provider: &str,
    probability_source: DecisionProbabilitySource,
    answers: Map<String, Value>,
) -> SharedProviderMetadata {
    let mut metadata = Map::new();
    metadata.insert(
        "probabilitySource".into(),
        json!(probability_source.as_str()),
    );
    if !answers.is_empty() {
        metadata.insert("answers".into(), Value::Object(answers));
    }
    SharedProviderMetadata::from([(provider.into(), metadata)])
}

/// Emit `Warning::Unsupported` entries when V4 language-model-only call options
/// (`maxOutputTokens`, `reasoning`) are passed to a native decision endpoint.
pub(crate) fn unsupported_native_call_warnings(
    options: &DecisionCallOptions,
    provider: &str,
) -> Vec<Warning> {
    let mut warnings = Vec::new();
    if options.max_output_tokens.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "maxOutputTokens".into(),
            details: Some(format!(
                "{provider} native decision endpoint does not support maxOutputTokens"
            )),
        });
    }
    if options.reasoning.is_some() {
        warnings.push(Warning::Unsupported {
            feature: "reasoning".into(),
            details: Some(format!(
                "{provider} native decision endpoint does not support reasoning"
            )),
        });
    }
    warnings
}

/// The V4 response information of a native exchange: the model the server
/// reports, its headers and its body.
pub(crate) fn response_info(
    model: Option<&str>,
    headers: HashMap<String, String>,
    raw: Value,
) -> ResponseInfo {
    ResponseInfo {
        model_id: model.filter(|m| !m.trim().is_empty()).map(str::to_owned),
        headers: Some(headers),
        body: Some(raw),
        ..Default::default()
    }
}

/// The number of candidates a question offers: its options, its levels, or
/// the two Boolean outcomes.
pub(crate) fn candidate_count(question: &DecisionQuestion) -> usize {
    match question {
        DecisionQuestion::Choice { criteria, .. } => criteria.len(),
        DecisionQuestion::Score { criteria, .. } => criteria.len(),
        DecisionQuestion::Box { .. } => 0,
        DecisionQuestion::Boolean { .. } => 2,
    }
}

pub(crate) fn options(
    request: &DecisionCallOptions,
    provider: &str,
) -> Result<serde_json::Map<String, Value>, AiMuxError> {
    match request
        .provider_options
        .as_ref()
        .and_then(|options| options.get(provider))
    {
        None => Ok(serde_json::Map::new()),
        Some(options) => Ok(options.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decision image bytes are a base64 string, read as `atob` reads it
    /// (`provider-utils` `uint8-utils.ts:6-23`) and sent on verbatim.
    #[test]
    fn inline_image_reads_base64_as_the_ai_sdk_does() {
        let image = |data: &str| DecisionImage {
            data: data.into(),
            media_type: "image/png".into(),
            detail: None,
        };
        let padded = inline_image(&image("AAEC+v8=")).unwrap();
        assert_eq!(padded.base64, "AAEC+v8=");
        assert_eq!(padded.data_url, "data:image/png;base64,AAEC+v8=");
        let unpadded = inline_image(&image("AAEC+v8")).unwrap();
        assert_eq!(
            (unpadded.base64.as_str(), unpadded.decoded_len),
            ("AAEC+v8", 5)
        );
        assert!(inline_image(&image("not base64!")).is_err());
    }
}
