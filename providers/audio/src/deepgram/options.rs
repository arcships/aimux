//! The providerOptions of Deepgram transcription
//! (`deepgram-transcription-model-options.ts`) and their namespace.
//!
//! Deepgram reads `providerOptions.deepgram`, whatever the provider is named. This
//! module is the one place that spells the key.

use serde::Deserialize;
use serde_json::Value;

use aimux_provider::error::AiMuxError;
use aimux_provider::shared::SharedProviderOptions;

/// The providerOptions key.
pub(crate) const NAMESPACE: &str = "deepgram";

/// `deepgramTranscriptionModelOptionsSchema`
/// (deepgram-transcription-model-options.ts). Every key is `.nullish()`:
/// `null` reads as absent.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeepgramOptions {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    detect_language: Option<bool>,
    #[serde(default)]
    smart_format: Option<bool>,
    #[serde(default)]
    punctuate: Option<bool>,
    #[serde(default)]
    paragraphs: Option<bool>,
    #[serde(default)]
    summarize: Option<Summarize>,
    #[serde(default)]
    topics: Option<bool>,
    #[serde(default)]
    intents: Option<bool>,
    #[serde(default)]
    sentiment: Option<bool>,
    #[serde(default)]
    detect_entities: Option<bool>,
    #[serde(default)]
    redact: Option<Redact>,
    #[serde(default)]
    replace: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    redact_usage: Option<bool>,
    #[serde(default)]
    keyterm: Option<Keyterm>,
    #[serde(default)]
    diarize: Option<bool>,
    #[serde(default)]
    utterances: Option<bool>,
    #[serde(default)]
    utt_split: Option<f64>,
    #[serde(default)]
    filler_words: Option<bool>,
}

/// `summarize`: `z.union([z.literal('v2'), z.literal(false)])`.
#[derive(Debug, Clone, Copy)]
enum Summarize {
    V2,
    Off,
}

impl<'de> Deserialize<'de> for Summarize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(value) if value == "v2" => Ok(Self::V2),
            Value::Bool(false) => Ok(Self::Off),
            _ => Err(serde::de::Error::custom("expected 'v2' or false")),
        }
    }
}

impl Summarize {
    /// `String(value)`.
    fn as_str(self) -> &'static str {
        match self {
            Self::V2 => "v2",
            Self::Off => "false",
        }
    }
}

/// `redact`: boolean, singleton category string, or list of category strings.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Redact {
    Bool(bool),
    One(String),
    Many(Vec<String>),
}

impl Redact {
    /// Deepgram takes multiple redaction categories as repeated `redact`
    /// query parameters (`redact=pci&redact=pii`), not a comma-joined value.
    fn query_values(&self) -> Vec<&str> {
        match self {
            Self::Bool(true) => vec!["true"],
            Self::Bool(false) => vec!["false"],
            Self::One(value) => vec![value.as_str()],
            Self::Many(values) => values.iter().map(String::as_str).collect(),
        }
    }
}

/// `keyterm`: `z.union([z.string(), z.array(z.string())])`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Keyterm {
    One(String),
    Many(Vec<String>),
}

impl Keyterm {
    /// `getDeepgramKeyterms`: a single string is sent as given; a list skips
    /// empty and whitespace-only entries and sends nothing left as nothing.
    fn query_values(&self) -> Vec<&str> {
        match self {
            Self::One(value) => vec![value.as_str()],
            Self::Many(values) => values
                .iter()
                .filter(|value| !value.trim_matches(is_js_whitespace).is_empty())
                .map(String::as_str)
                .collect(),
        }
    }
}

pub(super) fn is_js_whitespace(character: char) -> bool {
    character.is_whitespace() || character == '\u{FEFF}'
}

/// `parseProviderOptions({ provider: 'deepgram', providerOptions, schema:
/// deepgramTranscriptionModelOptionsSchema })` (deepgram-transcription-model.ts
/// getArgs); all `None` without a `deepgram` namespace.
pub(super) fn parse_deepgram_options(
    provider_options: Option<&SharedProviderOptions>,
) -> Result<DeepgramOptions, AiMuxError> {
    Ok(
        aimux_provider_utils::parse_provider_options(NAMESPACE, provider_options)?
            .unwrap_or_default(),
    )
}

/// The query parameters of a transcription, in the order upstream builds its
/// body (deepgram-transcription-model.ts getArgs): `model`, then each option
/// that is set, as `String(value)`.
pub(super) fn query_params(model_id: &str, dg: &DeepgramOptions) -> Vec<(&'static str, String)> {
    let flag = |value: Option<bool>| value.map(|value| value.to_string());
    let mut params: Vec<(&'static str, String)> = vec![("model", model_id.to_string())];
    let mut push = |key: &'static str, value: Option<String>| {
        if let Some(value) = value {
            params.push((key, value));
        }
    };

    push("detect_entities", flag(dg.detect_entities));
    push("detect_language", flag(dg.detect_language));
    push("diarize", flag(dg.diarize));
    push("filler_words", flag(dg.filler_words));
    push("intents", flag(dg.intents));
    if let Some(keyterm) = &dg.keyterm {
        for entry in keyterm.query_values() {
            push("keyterm", Some(entry.to_string()));
        }
    }
    push("language", dg.language.clone());
    push("paragraphs", flag(dg.paragraphs));
    push("punctuate", flag(dg.punctuate));
    if let Some(redact) = &dg.redact {
        for entry in redact.query_values() {
            push("redact", Some(entry.to_string()));
        }
    }
    push("redact_usage", flag(dg.redact_usage));
    push("replace", dg.replace.clone());
    push("search", dg.search.clone());
    push("sentiment", flag(dg.sentiment));
    push("smart_format", flag(dg.smart_format));
    push(
        "summarize",
        dg.summarize.map(|value| value.as_str().to_string()),
    );
    push("topics", flag(dg.topics));
    push("utterances", flag(dg.utterances));
    push("utt_split", dg.utt_split.map(|value| value.to_string()));

    params
}
