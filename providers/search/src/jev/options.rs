//! TypeSafe AI decision model provider options and multimodal image preparation.

use std::sync::atomic::{AtomicU64, Ordering};

use aimux_provider::decision_model::DecisionModelV4StatePart;
use aimux_provider::language_model_message::FilePart;
use aimux_provider::shared::{FileBytes, FileData, SharedProviderOptions};
use aimux_provider::types::Warning;
use aimux_provider::{AiMuxError, ErrorCause};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(crate) const NAMESPACE: &str = "typesafe";
pub(crate) const LEGACY_NAMESPACE: &str = "jev";

static IMAGE_REF_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TypeSafeImageInput {
    pub data: String,
    pub media_type: String,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub insert_reference: Option<bool>,
    #[serde(default)]
    pub filename: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TypeSafeFilePartOptions {
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    insert_reference: Option<bool>,
}

pub(crate) struct ParsedTypeSafeOptions {
    pub long_context: bool,
    pub images: Vec<TypeSafeImageInput>,
    pub warnings: Vec<Warning>,
}

pub(crate) struct MultipartImagePart {
    pub name: String,
    pub filename: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

pub(crate) struct PreparedState {
    pub state: Value,
    pub assets: Map<String, Value>,
    pub image_parts: Vec<MultipartImagePart>,
}

pub(crate) fn parse_provider_options(
    provider_options: Option<&SharedProviderOptions>,
) -> Result<ParsedTypeSafeOptions, AiMuxError> {
    let Some(all) = provider_options else {
        return Ok(ParsedTypeSafeOptions {
            long_context: false,
            images: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let Some((namespace, map)) = [NAMESPACE, LEGACY_NAMESPACE]
        .into_iter()
        .find_map(|ns| all.get(ns).map(|obj| (ns, obj)))
    else {
        return Ok(ParsedTypeSafeOptions {
            long_context: false,
            images: Vec::new(),
            warnings: Vec::new(),
        });
    };

    let long_context = match map.get("longContext") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(AiMuxError::invalid_argument(format!(
                "Invalid argument for parameter providerOptions.{namespace}.longContext: expected boolean"
            )));
        }
    };

    let images = match map.get("images") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => {
            serde_json::from_value(value.clone()).map_err(|error| AiMuxError::InvalidArgument {
                message: format!(
                    "Invalid argument for parameter providerOptions.{namespace}.images: {error}"
                ),
                cause: Some(ErrorCause::source(&error)),
            })?
        }
    };

    let warnings = map
        .keys()
        .filter(|key| key.as_str() != "longContext" && key.as_str() != "images")
        .map(|key| Warning::Unsupported {
            feature: format!("providerOptions.{namespace}.{key}"),
            details: None,
        })
        .collect();

    Ok(ParsedTypeSafeOptions {
        long_context,
        images,
        warnings,
    })
}

fn file_part_to_image_input(file: &FilePart) -> Result<TypeSafeImageInput, AiMuxError> {
    let file_opts = if let Some(all) = &file.provider_options
        && let Some((ns, map)) = [NAMESPACE, LEGACY_NAMESPACE]
            .into_iter()
            .find_map(|ns| all.get(ns).map(|obj| (ns, obj)))
    {
        serde_json::from_value::<TypeSafeFilePartOptions>(Value::Object(map.clone())).map_err(
            |error| AiMuxError::InvalidArgument {
                message: format!("Invalid argument for parameter providerOptions.{ns}: {error}"),
                cause: Some(ErrorCause::source(&error)),
            },
        )?
    } else {
        TypeSafeFilePartOptions::default()
    };

    let data = match &file.data {
        FileData::Data {
            data: FileBytes::Base64(b64),
        } => b64.clone(),
        FileData::Data {
            data: FileBytes::Binary(bytes),
        } => base64::engine::general_purpose::STANDARD.encode(bytes),
        FileData::Url { .. } | FileData::Reference { .. } | FileData::Text { .. } => {
            return Err(AiMuxError::UnsupportedFunctionality(
                "TypeSafe AI decision file state requires inline image data".into(),
            ));
        }
    };

    Ok(TypeSafeImageInput {
        data,
        media_type: file.media_type.clone(),
        reference: file_opts.reference,
        insert_reference: file_opts.insert_reference,
        filename: file.filename.clone(),
    })
}

pub(crate) fn prepare_images_and_state(
    state: &[DecisionModelV4StatePart],
    option_images: &[TypeSafeImageInput],
) -> Result<PreparedState, AiMuxError> {
    let mut non_file = Vec::new();
    let mut images = Vec::new();
    for part in state {
        match part {
            DecisionModelV4StatePart::Text(text) => {
                non_file.push(Value::String(text.text.clone()));
            }
            DecisionModelV4StatePart::Json { value } => non_file.push(value.clone()),
            DecisionModelV4StatePart::File(file) => {
                images.push(file_part_to_image_input(file)?);
            }
        }
    }
    images.extend_from_slice(option_images);

    let wire_state = match non_file.len() {
        0 => Value::String(String::new()),
        1 => non_file.into_iter().next().unwrap_or(Value::Null),
        _ => Value::Array(non_file),
    };

    if images.is_empty() {
        return Ok(PreparedState {
            state: wire_state,
            assets: Map::new(),
            image_parts: Vec::new(),
        });
    }

    let mut state_strings = Vec::new();
    collect_json_strings(&wire_state, &mut state_strings);

    let mut assets = Map::new();
    let mut image_parts = Vec::with_capacity(images.len());
    let mut inserted_refs = Vec::new();

    for (index, image) in images.iter().enumerate() {
        let ext = match image.media_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpeg",
            other => {
                return Err(AiMuxError::UnsupportedFunctionality(format!(
                    "TypeSafe AI decision image media type: {other}"
                )));
            }
        };

        if let Some(reference) = &image.reference
            && reference.trim().is_empty()
        {
            return Err(AiMuxError::invalid_argument(
                "Invalid argument for parameter providerOptions.typesafe.reference: reference must be non-empty",
            ));
        }

        if image.insert_reference == Some(false) && image.reference.is_none() {
            return Err(AiMuxError::invalid_argument(
                "TypeSafe images with insertReference: false need an explicit reference.",
            ));
        }

        let bytes = aimux_provider::wire::decode_base64(&image.data).map_err(|error| {
            AiMuxError::InvalidArgument {
                message: format!("TypeSafe image base64: {error}"),
                cause: Some(ErrorCause::source(&error)),
            }
        })?;
        if bytes.is_empty() {
            return Err(AiMuxError::invalid_argument("TypeSafe image is empty"));
        }

        let reference = image
            .reference
            .clone()
            .unwrap_or_else(fresh_image_reference);
        if assets.contains_key(&reference) {
            return Err(AiMuxError::invalid_argument(format!(
                "Duplicate TypeSafe image reference: {reference}"
            )));
        }

        let should_insert = image
            .insert_reference
            .unwrap_or_else(|| !state_strings.iter().any(|text| text.contains(&reference)));

        let part_name = format!("image-{index}");
        let filename = image
            .filename
            .clone()
            .unwrap_or_else(|| format!("{part_name}.{ext}"));
        assets.insert(
            reference.clone(),
            json!({ "type": "image", "part": part_name }),
        );
        image_parts.push(MultipartImagePart {
            name: part_name,
            filename,
            media_type: image.media_type.clone(),
            bytes,
        });
        if should_insert {
            inserted_refs.push(reference);
        }
    }

    let request_state = if inserted_refs.is_empty() {
        wire_state
    } else {
        let base = match &wire_state {
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other)?,
        };
        if base.is_empty() {
            Value::String(inserted_refs.join("\n"))
        } else {
            Value::String(format!("{base}\n{}", inserted_refs.join("\n")))
        }
    };

    Ok(PreparedState {
        state: request_state,
        assets,
        image_parts,
    })
}

fn collect_json_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text.as_str()),
        Value::Array(items) => {
            for item in items {
                collect_json_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_json_strings(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn fresh_image_reference() -> String {
    let seq = IMAGE_REF_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = jiff::Timestamp::now().as_nanosecond();
    format!("tsimg-{nanos:x}-{seq}")
}
