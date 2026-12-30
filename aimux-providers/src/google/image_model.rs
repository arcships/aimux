//! Google image generation delegates to the Gemini language model.

use super::api_types::GenerateContentResponse;
use super::convert_usage::convert_usage;
use super::image_settings::GoogleImageSettings;
use super::language_model::{build_request_body_with_warnings, validate_call_options};
use super::options::{GOOGLE, google_metadata};
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::{
    ImageCallOptions, ImageFile, ImageFileData, ImageModel, ImageOutputs, ImageResponse,
    ImageResult, ImageUsage,
};
use aimux_provider::language_model_message::{FilePart, LanguageModelMessage, TextPart, UserPart};
use aimux_provider::options::CallOptions;
use aimux_provider::shared::{FileBytes, FileData, Warning};
use aimux_provider::tool::{ProviderTool, Tool};
use aimux_provider::types::NamespacedKind;
use aimux_provider_utils::provider_support::shared::EndpointConfig;
use async_trait::async_trait;
use serde_json::json;

/// `googleImageModelOptionsSchema` (google-image-model-options.ts), read
/// under `google`. The rest of the namespace goes to the language model,
/// which checks it against its own schema.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleImageOptions {
    #[serde(default, deserialize_with = "aimux_provider_utils::optional_field")]
    google_search: Option<GoogleSearchArgs>,
}

/// `googleSearchToolArgsBaseSchema` (tool/google-search.ts), a
/// `z.looseObject`. Only checked: the tool's args are the value as given.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    dead_code,
    reason = "validated only; the tool args are the value as given"
)]
struct GoogleSearchArgs {
    #[serde(default, deserialize_with = "aimux_provider_utils::optional_field")]
    search_types: Option<SearchTypes>,
    #[serde(default, deserialize_with = "aimux_provider_utils::optional_field")]
    time_range_filter: Option<TimeRangeFilter>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    dead_code,
    reason = "validated only; the tool args are the value as given"
)]
struct SearchTypes {
    /// `z.object({})`: any object.
    #[serde(default, deserialize_with = "aimux_provider_utils::optional_field")]
    web_search: Option<serde_json::Map<String, serde_json::Value>>,
    /// `z.object({})`: any object.
    #[serde(default, deserialize_with = "aimux_provider_utils::optional_field")]
    image_search: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    dead_code,
    reason = "validated only; the tool args are the value as given"
)]
struct TimeRangeFilter {
    start_time: String,
    end_time: String,
}

/// `googleImageModelsWithFileInputSupport` (google-image-model.ts:35).
const MODELS_WITH_FILE_INPUTS: [&str; 3] = [
    "gemini-2.5-flash-image",
    "gemini-3-pro-image-preview",
    "gemini-3.1-flash-image-preview",
];

pub struct GoogleImageModel {
    model_id: String,
    settings: GoogleImageSettings,
    config: EndpointConfig,
}

impl GoogleImageModel {
    pub(crate) fn from_config(
        model_id: String,
        settings: GoogleImageSettings,
        config: EndpointConfig,
    ) -> Self {
        Self {
            model_id,
            settings,
            config,
        }
    }
}

#[async_trait]
impl ImageModel for GoogleImageModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn max_images_per_call(&self) -> Option<u32> {
        Some(self.settings.max_images_per_call.unwrap_or(1))
    }
    fn supports_file_inputs(&self) -> Option<bool> {
        MODELS_WITH_FILE_INPUTS
            .contains(&self.model_id.as_str())
            .then_some(true)
    }
    fn supports_mask_inputs(&self) -> Option<bool> {
        self.supports_file_inputs().map(|_| false)
    }

    async fn do_generate(&self, options: &ImageCallOptions) -> Result<ImageResult, AiMuxError> {
        if !self.model_id.starts_with("gemini-") {
            return Err(AiMuxError::UnsupportedFunctionality("Google image models other than Gemini are no longer supported. Use a model ID that starts with `gemini-`.".into()));
        }
        if options.mask.is_some() {
            return Err(AiMuxError::UnsupportedFunctionality(
                "Gemini image models do not support mask-based image editing.".into(),
            ));
        }
        let warnings = if options.size.is_some() {
            vec![Warning::Unsupported {
                feature: "size".into(),
                details: Some(
                    "This model does not support the `size` option. Use `aspectRatio` instead."
                        .into(),
                ),
            }]
        } else {
            Vec::new()
        };
        let mut content = Vec::new();
        if let Some(prompt) = &options.prompt {
            content.push(UserPart::Text(TextPart {
                text: prompt.clone(),
                provider_options: None,
            }));
        }
        for file in options.files.iter().flatten() {
            let (data, media_type) = match file {
                ImageFile::Url { url } => (
                    FileData::Url {
                        url: url.clone(),
                        original_url: None,
                    },
                    "image/*".into(),
                ),
                ImageFile::File { media_type, data } => (
                    FileData::Data {
                        data: match data {
                            ImageFileData::Base64(data) => FileBytes::Base64(data.clone()),
                            ImageFileData::Binary(data) => FileBytes::Binary(data.clone()),
                        },
                    },
                    media_type.clone(),
                ),
            };
            content.push(UserPart::File(FilePart {
                data,
                media_type,
                filename: None,
                provider_options: None,
            }));
        }
        let mut call = CallOptions::new(vec![LanguageModelMessage::User {
            content,
            provider_options: None,
        }]);
        call.seed = options.seed;
        call.headers = options.headers.clone();
        call.abort_signal = options.abort_signal.clone();
        // google-image-model.ts:169-173
        let image_options: GoogleImageOptions =
            aimux_provider_utils::parse_provider_options(GOOGLE, Some(&options.provider_options))?
                .unwrap_or_default();
        call.provider_options = Some(options.provider_options.clone());
        let google = call
            .provider_options
            .as_mut()
            .expect("set above")
            .entry(GOOGLE.into())
            .or_default();
        let search = google.remove("googleSearch");
        if image_options.google_search.is_some()
            && let Some(serde_json::Value::Object(args)) = search
        {
            call.tools = Some(
                vec![Tool::Provider(ProviderTool {
                    id: NamespacedKind::new("google.google_search")
                        .expect("google.google_search is namespaced"),
                    name: "google_search".into(),
                    args,
                    supports_deferred_results: None,
                })]
                .into(),
            );
        }
        google.insert("responseModalities".into(), json!(["IMAGE"]));
        let user_config = google.remove("imageConfig").filter(|v| !v.is_null());
        if options.aspect_ratio.is_some() || user_config.is_some() {
            let mut config = user_config
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            if let Some(ratio) = options.aspect_ratio {
                config.insert("aspectRatio".into(), json!(ratio.to_string()));
            }
            google.insert("imageConfig".into(), serde_json::Value::Object(config));
        }
        validate_call_options(&call)?;
        let (body, _) = build_request_body_with_warnings(&self.model_id, &call);
        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let response = aimux_provider_utils::post_json_to_api(
            exchange
                .request(
                    exchange.url(&format!("/models/{}:generateContent", self.model_id)),
                    options,
                )
                .generation_for(options),
            exchange.transform_body(body),
            aimux_provider_utils::create_json_response_handler::<GenerateContentResponse>(),
            super::google_failed_response_handler(),
        )
        .await?;
        let data = response.value;
        let candidate = data.candidates.into_iter().next().unwrap_or_default();
        let images: Vec<String> = candidate
            .content
            .as_ref()
            .and_then(|c| c.parts.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|part| {
                if part.get("thought").and_then(serde_json::Value::as_bool) == Some(true) {
                    return None;
                }
                let inline = part.get("inlineData")?;
                inline
                    .get("mimeType")?
                    .as_str()?
                    .starts_with("image/")
                    .then(|| {
                        inline
                            .get("data")
                            .and_then(serde_json::Value::as_str)
                            .map(String::from)
                    })
                    .flatten()
            })
            .collect();
        let metadata = google_metadata(json!({
            "promptFeedback": data.prompt_feedback,
            "groundingMetadata": candidate.grounding_metadata,
            "urlContextMetadata": candidate.url_context_metadata,
            "safetyRatings": candidate.safety_ratings,
            "usageMetadata": data.usage_metadata,
            "finishMessage": candidate.finish_message,
            "serviceTier": data.usage_metadata.as_ref().and_then(|u| u.service_tier.as_ref()),
            "finishReason": candidate.finish_reason.or_else(|| data.prompt_feedback.as_ref().and_then(|f| f.get("blockReason")).and_then(serde_json::Value::as_str).filter(|reason| !reason.is_empty() && *reason != "BLOCK_REASON_UNSPECIFIED" && *reason != "BLOCKED_REASON_UNSPECIFIED").map(String::from)),
            "images": images.iter().map(|_| json!({})).collect::<Vec<_>>(),
        }));
        let usage = data
            .usage_metadata
            .as_ref()
            .map(convert_usage)
            .unwrap_or_default();
        let input = usage.input_tokens.total;
        let output = usage.output_tokens.total;
        Ok(ImageResult {
            images: ImageOutputs::Base64(images),
            warnings,
            provider_metadata: Some(metadata),
            response: ImageResponse {
                timestamp: Some(aimux_provider::Timestamp::now()),
                model_id: Some(self.model_id.clone()),
                headers: Some(response.response_headers),
            },
            usage: Some(ImageUsage {
                input_tokens: input,
                output_tokens: output,
                total_tokens: Some(input.unwrap_or(0) + output.unwrap_or(0)),
            }),
        })
    }
}
