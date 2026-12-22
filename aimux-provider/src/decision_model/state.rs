//! Multimodal decision state types: provider-facing [`DecisionModelV4StatePart`]
//! (`@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-state.ts`)
//! and caller-facing [`DecisionState`] / [`DecisionStatePart`]
//! (`ai@7.1.1 src/decide/decision-state.ts`).

use std::fmt;

use schemars::JsonSchema;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::content::FilePartData;
use crate::language_model_message::{FilePart, TextPart};
use crate::shared::{FileBytes, FileData, JsonObject, SharedProviderOptions};

/// Ordered multimodal state passed to [`DecisionModel::do_decide`](super::DecisionModel::do_decide)
/// (`DecisionModelV4State`, `@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-state.ts:7`).
pub type DecisionModelV4State = Vec<DecisionModelV4StatePart>;

/// One part of a provider-facing [`DecisionModelV4State`]
/// (`DecisionModelV4StatePart`, `@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-state.ts:9-12`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum DecisionModelV4StatePart {
    Text(TextPart),
    File(FilePart),
    Json { value: Value },
}

impl DecisionModelV4StatePart {
    /// A plain text state part (no provider options).
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextPart {
            text: text.into(),
            provider_options: None,
        })
    }

    /// A JSON state part.
    #[must_use]
    pub fn json(value: Value) -> Self {
        Self::Json { value }
    }

    /// A file state part.
    #[must_use]
    pub fn file(file: FilePart) -> Self {
        Self::File(file)
    }
}

/// One part of a caller-facing [`DecisionState`]
/// (`ai@7.1.1 src/decide/decision-state.ts:19-22`): text, a file, or JSON data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum DecisionStatePart {
    /// A text segment.
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_options: Option<SharedProviderOptions>,
    },
    /// A file (`FilePart`, `@ai-sdk/provider-utils` `types/content-part.ts:62-102`).
    File {
        data: FilePartData,
        media_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_options: Option<SharedProviderOptions>,
    },
    /// Arbitrary JSON data.
    Json { value: Value },
}

impl DecisionStatePart {
    /// A text state part (no provider options).
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            provider_options: None,
        }
    }

    /// A JSON state part.
    #[must_use]
    pub fn json(value: Value) -> Self {
        Self::Json { value }
    }

    /// A file state part with inline binary bytes.
    #[must_use]
    pub fn file(data: Vec<u8>, media_type: impl Into<String>) -> Self {
        Self::File {
            data: FilePartData::Tagged(FileData::Data {
                data: FileBytes::Binary(data),
            }),
            media_type: media_type.into(),
            filename: None,
            provider_options: None,
        }
    }

    /// A file state part with an already-base64-encoded string.
    #[must_use]
    pub fn file_base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::File {
            data: FilePartData::Tagged(FileData::Data {
                data: FileBytes::Base64(data.into()),
            }),
            media_type: media_type.into(),
            filename: None,
            provider_options: None,
        }
    }

    /// A file state part referenced by URL.
    #[must_use]
    pub fn file_url(url: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::File {
            data: FilePartData::Tagged(FileData::Url {
                url: url.into(),
                original_url: None,
            }),
            media_type: media_type.into(),
            filename: None,
            provider_options: None,
        }
    }
}

/// Shared text, JSON object, or ordered multimodal parts for a decision
/// (`ai@7.1.1 src/decide/decision-state.ts:14-17`).
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-aimux-codec" = "ordered-untagged"))]
pub enum DecisionState {
    Text(String),
    Object(JsonObject),
    Parts(Vec<DecisionStatePart>),
}

impl From<&str> for DecisionState {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for DecisionState {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<JsonObject> for DecisionState {
    fn from(value: JsonObject) -> Self {
        Self::Object(value)
    }
}

impl From<Vec<DecisionStatePart>> for DecisionState {
    fn from(value: Vec<DecisionStatePart>) -> Self {
        Self::Parts(value)
    }
}

/// Decode [`DecisionState`] by JSON kind so an invalid state part preserves
/// its own tag/field error rather than an untagged catch-all message
/// (RFC-0042 §7.2).
impl<'de> Deserialize<'de> for DecisionState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KindVisitor;

        impl<'de> Visitor<'de> for KindVisitor {
            type Value = DecisionState;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string, a JSON object, or an array of decision state parts")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(DecisionState::Text(value.to_owned()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(DecisionState::Text(value))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                JsonObject::deserialize(de::value::MapAccessDeserializer::new(map))
                    .map(DecisionState::Object)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Vec::<DecisionStatePart>::deserialize(de::value::SeqAccessDeserializer::new(seq))
                    .map(DecisionState::Parts)
            }
        }

        deserializer.deserialize_any(KindVisitor)
    }
}
