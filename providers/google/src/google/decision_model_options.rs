//! Call-level and per-file provider options for native Gemini Decisions
//! (`google-decision-model-options.ts`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use aimux_provider::shared::SharedProviderOptions;
use aimux_provider::types::Warning;
use aimux_provider::{AiMuxError, ErrorCause};

use super::options::Namespace;

/// Visual resolution for image, PDF, and video inputs in Gemini Decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoogleDecisionResolution {
    Low,
    Medium,
    High,
    UltraHigh,
}

/// A multimodal file part passed through `providerOptions.<ns>.files` (or `images`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoogleDecisionFileInput {
    pub media_type: String,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default, alias = "uri")]
    pub url: Option<String>,
    #[serde(default)]
    pub resolution: Option<GoogleDecisionResolution>,
}

pub(crate) struct ParsedGoogleDecisionOptions {
    pub media_resolution: Option<GoogleDecisionResolution>,
    pub files: Vec<GoogleDecisionFileInput>,
    pub warnings: Vec<Warning>,
}

pub(crate) fn parse_google_decision_options(
    namespace: Namespace,
    provider_options: Option<&SharedProviderOptions>,
) -> Result<ParsedGoogleDecisionOptions, AiMuxError> {
    let Some(all) = provider_options else {
        return Ok(ParsedGoogleDecisionOptions {
            media_resolution: None,
            files: Vec::new(),
            warnings: Vec::new(),
        });
    };

    let Some((matched_ns, map)) = namespace
        .read_keys()
        .iter()
        .find_map(|key| all.get(*key).map(|obj| (*key, obj)))
    else {
        return Ok(ParsedGoogleDecisionOptions {
            media_resolution: None,
            files: Vec::new(),
            warnings: Vec::new(),
        });
    };

    let media_resolution = match map.get("mediaResolution") {
        None => None,
        Some(Value::Null) => {
            return Err(AiMuxError::invalid_argument(format!(
                "Invalid argument for parameter providerOptions.{matched_ns}.mediaResolution: expected one of low, medium, high, ultra_high"
            )));
        }
        Some(value) => Some(serde_json::from_value::<GoogleDecisionResolution>(value.clone()).map_err(|error| {
            AiMuxError::InvalidArgument {
                message: format!(
                    "Invalid argument for parameter providerOptions.{matched_ns}.mediaResolution: {error}"
                ),
                cause: Some(ErrorCause::source(&error)),
            }
        })?),
    };

    let mut files = Vec::new();
    for field in ["images", "files"] {
        match map.get(field) {
            None | Some(Value::Null) => {}
            Some(value) => {
                let parsed: Vec<GoogleDecisionFileInput> =
                    serde_json::from_value(value.clone()).map_err(|error| {
                        AiMuxError::InvalidArgument {
                            message: format!(
                                "Invalid argument for parameter providerOptions.{matched_ns}.{field}: {error}"
                            ),
                            cause: Some(ErrorCause::source(&error)),
                        }
                    })?;
                files.extend(parsed);
            }
        }
    }

    let warnings = map
        .keys()
        .filter(|key| !matches!(key.as_str(), "mediaResolution" | "files" | "images"))
        .map(|key| Warning::Unsupported {
            feature: format!("providerOptions.{matched_ns}.{key}"),
            details: None,
        })
        .collect();

    Ok(ParsedGoogleDecisionOptions {
        media_resolution,
        files,
        warnings,
    })
}

pub(crate) fn parse_file_part_options(
    namespace: Namespace,
    provider_options: Option<&SharedProviderOptions>,
) -> Result<(Option<GoogleDecisionResolution>, Vec<Warning>), AiMuxError> {
    let Some(all) = provider_options else {
        return Ok((None, Vec::new()));
    };
    let Some((matched_ns, map)) = namespace
        .read_keys()
        .iter()
        .find_map(|key| all.get(*key).map(|obj| (*key, obj)))
    else {
        return Ok((None, Vec::new()));
    };

    let resolution_field = if map.contains_key("resolution") {
        Some(("resolution", &map["resolution"]))
    } else {
        map.get("mediaResolution")
            .map(|value| ("mediaResolution", value))
    };

    let resolution = match resolution_field {
        None => None,
        Some((field, Value::Null)) => {
            return Err(AiMuxError::invalid_argument(format!(
                "Invalid argument for parameter providerOptions.{matched_ns}.{field}: expected one of low, medium, high, ultra_high"
            )));
        }
        Some((field, value)) => Some(
            serde_json::from_value::<GoogleDecisionResolution>(value.clone()).map_err(|error| {
                AiMuxError::InvalidArgument {
                    message: format!(
                        "Invalid argument for parameter providerOptions.{matched_ns}.{field}: {error}"
                    ),
                    cause: Some(ErrorCause::source(&error)),
                }
            })?,
        ),
    };

    let warnings = map
        .keys()
        .filter(|key| !matches!(key.as_str(), "resolution" | "mediaResolution"))
        .map(|key| Warning::Unsupported {
            feature: format!("providerOptions.{matched_ns}.{key}"),
            details: None,
        })
        .collect();

    Ok((resolution, warnings))
}

pub(crate) fn encode_file_input(
    file: &GoogleDecisionFileInput,
    default_resolution: Option<GoogleDecisionResolution>,
) -> Result<Value, AiMuxError> {
    let wire_type = if file.media_type == "application/pdf" {
        "document"
    } else {
        match file.media_type.split('/').next().unwrap_or_default() {
            "image" => "image",
            "audio" => "audio",
            "video" => "video",
            "document" => "document",
            _ => {
                return Err(AiMuxError::UnsupportedFunctionality(format!(
                    "Google decision file media type: {}",
                    file.media_type
                )));
            }
        }
    };

    if wire_type == "audio" && file.resolution.is_some() {
        return Err(AiMuxError::invalid_argument(
            "Google Decisions does not support resolution for audio.",
        ));
    }

    let resolution = if wire_type == "audio" {
        None
    } else {
        file.resolution.or(default_resolution)
    };

    let mut part = Map::new();
    part.insert("type".into(), json!(wire_type));
    part.insert("mime_type".into(), json!(file.media_type));
    if let Some(res) = resolution {
        part.insert("resolution".into(), serde_json::to_value(res)?);
    }
    match (&file.data, &file.url) {
        (Some(data), None) => {
            part.insert("data".into(), json!(data));
        }
        (None, Some(url)) => {
            part.insert("uri".into(), json!(url));
        }
        _ => {
            return Err(AiMuxError::invalid_argument(
                "Google decision file input requires exactly one of `data` or `url`.",
            ));
        }
    }
    Ok(Value::Object(part))
}
