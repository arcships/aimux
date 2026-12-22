//! The Deepgram transcription model (`deepgram-transcription-model.ts`) and
//! its response schema (`deepgram-api-types.ts`).

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Number, Value};

use aimux_provider::error::AiMuxError;
use aimux_provider::shared::{SharedProviderMetadata, Warning};
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionModel, TranscriptionRequest, TranscriptionResponse,
    TranscriptionResult, TranscriptionSegment,
};
use aimux_provider_utils::HttpBody;

use crate::shared::{EndpointConfig, audio_input_to_bytes};

use super::error::deepgram_failed_response_handler;
use super::options::{NAMESPACE, is_js_whitespace, parse_deepgram_options, query_params};

// ── Response schema ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct DeepgramWord {
    word: String,
    start: f64,
    end: f64,
}

#[derive(Debug, Deserialize)]
struct DeepgramAlternative {
    transcript: String,
    #[serde(default)]
    words: Option<Vec<DeepgramWord>>,
}

#[derive(Debug, Deserialize)]
struct DeepgramChannel {
    #[serde(default, rename = "detected_language")]
    detected_language: Option<String>,
    alternatives: Vec<DeepgramAlternative>,
}

#[derive(Debug, Deserialize)]
struct DeepgramResults {
    #[serde(default)]
    channels: Option<Vec<DeepgramChannel>>,
}

#[derive(Debug, Deserialize)]
struct DeepgramMetadata {
    #[serde(default)]
    duration: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DeepgramResponse {
    #[serde(default)]
    metadata: Option<DeepgramMetadata>,
    #[serde(default)]
    results: Option<DeepgramResults>,
}

// ── Provider metadata ───────────────────────────────────────────────────────

fn required_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    match object.get(key) {
        Some(Value::String(value)) => Some(value.clone()),
        _ => None,
    }
}

/// `Some(None)` when the field is absent or `null`, `None` when it has another
/// type.
fn nullable_string(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        _ => None,
    }
}

fn required_number(object: &Map<String, Value>, key: &str) -> Option<Number> {
    match object.get(key) {
        Some(Value::Number(value)) => Some(value.clone()),
        _ => None,
    }
}

/// `Some(None)` when the field is absent or `null`, `None` when it has another
/// type.
fn nullable_number(object: &Map<String, Value>, key: &str) -> Option<Option<Number>> {
    match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Number(value)) => Some(Some(value.clone())),
        _ => None,
    }
}

/// A JSON number as JavaScript would write it back: an integral float is
/// written without the fractional part.
fn number_value(number: &Number) -> Value {
    if let Some(value) = number.as_i64() {
        return Value::from(value);
    }
    if let Some(value) = number.as_u64() {
        return Value::from(value);
    }
    if let Some(value) = number.as_f64() {
        if value.fract() == 0.0 && (i64::MIN as f64..=i64::MAX as f64).contains(&value) {
            return Value::from(value as i64);
        }
        return Value::from(value);
    }
    Value::Null
}

fn insert_string(object: &mut Map<String, Value>, key: &str, value: String) {
    object.insert(key.to_string(), Value::String(value));
}

fn insert_number(object: &mut Map<String, Value>, key: &str, value: &Number) {
    object.insert(key.to_string(), number_value(value));
}

fn field<'a>(object: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    object.and_then(|object| object.get(key))
}

fn parse_block<T>(
    value: Option<&Value>,
    parse: impl Fn(&Map<String, Value>) -> Option<T>,
) -> Option<T> {
    parse(value?.as_object()?)
}

/// The well-formed items of a list, each validated on its own. `None` when the
/// value is not a list, or when it has items and none is well formed; an empty
/// list stays empty.
fn parse_items_slice<T>(
    items: &[Value],
    parse: impl Fn(&Map<String, Value>) -> Option<T>,
) -> Option<Vec<T>> {
    let parsed: Vec<T> = items
        .iter()
        .filter_map(|item| item.as_object().and_then(|object| parse(object)))
        .collect();
    if !items.is_empty() && parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn parse_items<T>(
    value: Option<&Value>,
    parse: impl Fn(&Map<String, Value>) -> Option<T>,
) -> Option<Vec<T>> {
    parse_items_slice(value?.as_array()?, parse)
}

fn parse_segments<T, R>(
    block: Option<&Value>,
    parse_segment: impl Fn(&Map<String, Value>) -> Option<T>,
    read: impl Fn(&T) -> Option<R>,
) -> Option<Vec<R>> {
    let block = block?.as_object()?;
    let segments = parse_items(block.get("segments"), parse_segment)?;
    let kept: Vec<R> = segments
        .iter()
        .filter_map(|segment| read(segment))
        .collect();
    if !segments.is_empty() && kept.is_empty() {
        None
    } else {
        Some(kept)
    }
}

#[derive(Default)]
struct ParsedSummary {
    short: Option<String>,
    result: Option<String>,
}

fn parse_summary(object: &Map<String, Value>) -> Option<ParsedSummary> {
    Some(ParsedSummary {
        short: nullable_string(object, "short")?,
        result: nullable_string(object, "result")?,
    })
}

struct RawTopicSegment {
    text: String,
    start_word: Number,
    end_word: Number,
    topics: Vec<Value>,
}

fn parse_topic_segment(object: &Map<String, Value>) -> Option<RawTopicSegment> {
    let text = required_string(object, "text")?;
    let start_word = required_number(object, "start_word")?;
    let end_word = required_number(object, "end_word")?;
    let topics = match object.get("topics") {
        Some(Value::Array(topics)) => topics.clone(),
        _ => return None,
    };
    Some(RawTopicSegment {
        text,
        start_word,
        end_word,
        topics,
    })
}

fn parse_topic(object: &Map<String, Value>) -> Option<(String, Number)> {
    Some((
        required_string(object, "topic")?,
        required_number(object, "confidence_score")?,
    ))
}

fn read_topic_segment(segment: &RawTopicSegment) -> Option<Value> {
    let topics = parse_items_slice(&segment.topics, parse_topic)?;
    let mut object = Map::new();
    insert_string(&mut object, "text", segment.text.clone());
    insert_number(&mut object, "startWord", &segment.start_word);
    insert_number(&mut object, "endWord", &segment.end_word);
    let topics = topics
        .into_iter()
        .map(|(topic, confidence)| {
            let mut item = Map::new();
            insert_string(&mut item, "topic", topic);
            insert_number(&mut item, "confidenceScore", &confidence);
            Value::Object(item)
        })
        .collect();
    object.insert("topics".to_string(), Value::Array(topics));
    Some(Value::Object(object))
}

struct RawIntentSegment {
    text: String,
    start_word: Number,
    end_word: Number,
    intents: Vec<Value>,
}

fn parse_intent_segment(object: &Map<String, Value>) -> Option<RawIntentSegment> {
    let text = required_string(object, "text")?;
    let start_word = required_number(object, "start_word")?;
    let end_word = required_number(object, "end_word")?;
    let intents = match object.get("intents") {
        Some(Value::Array(intents)) => intents.clone(),
        _ => return None,
    };
    Some(RawIntentSegment {
        text,
        start_word,
        end_word,
        intents,
    })
}

fn parse_intent(object: &Map<String, Value>) -> Option<(String, Number)> {
    Some((
        required_string(object, "intent")?,
        required_number(object, "confidence_score")?,
    ))
}

fn read_intent_segment(segment: &RawIntentSegment) -> Option<Value> {
    let intents = parse_items_slice(&segment.intents, parse_intent)?;
    let mut object = Map::new();
    insert_string(&mut object, "text", segment.text.clone());
    insert_number(&mut object, "startWord", &segment.start_word);
    insert_number(&mut object, "endWord", &segment.end_word);
    let intents = intents
        .into_iter()
        .map(|(intent, confidence)| {
            let mut item = Map::new();
            insert_string(&mut item, "intent", intent);
            insert_number(&mut item, "confidenceScore", &confidence);
            Value::Object(item)
        })
        .collect();
    object.insert("intents".to_string(), Value::Array(intents));
    Some(Value::Object(object))
}

struct RawSentimentSegment {
    text: String,
    start_word: Number,
    end_word: Number,
    sentiment: String,
    sentiment_score: Number,
}

fn parse_sentiment_segment(object: &Map<String, Value>) -> Option<RawSentimentSegment> {
    Some(RawSentimentSegment {
        text: required_string(object, "text")?,
        start_word: required_number(object, "start_word")?,
        end_word: required_number(object, "end_word")?,
        sentiment: required_string(object, "sentiment")?,
        sentiment_score: required_number(object, "sentiment_score")?,
    })
}

fn read_sentiment_segment(segment: &RawSentimentSegment) -> Option<Value> {
    let mut object = Map::new();
    insert_string(&mut object, "text", segment.text.clone());
    insert_number(&mut object, "startWord", &segment.start_word);
    insert_number(&mut object, "endWord", &segment.end_word);
    insert_string(&mut object, "sentiment", segment.sentiment.clone());
    insert_number(&mut object, "sentimentScore", &segment.sentiment_score);
    Some(Value::Object(object))
}

fn parse_sentiment_average(object: &Map<String, Value>) -> Option<(String, Number)> {
    Some((
        required_string(object, "sentiment")?,
        required_number(object, "sentiment_score")?,
    ))
}

struct ParsedEntity {
    label: String,
    value: String,
    raw_value: Option<String>,
    confidence: Option<Number>,
    start_word: Number,
    end_word: Number,
}

fn parse_entity(object: &Map<String, Value>) -> Option<ParsedEntity> {
    let label = required_string(object, "label")?;
    let value = required_string(object, "value")?;
    let confidence = nullable_number(object, "confidence")?;
    let start_word = required_number(object, "start_word")?;
    let end_word = required_number(object, "end_word")?;
    let raw_value = object
        .get("raw_value")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(ParsedEntity {
        label,
        value,
        raw_value,
        confidence,
        start_word,
        end_word,
    })
}

fn parse_entities(entities: Option<&Value>, channel_index: usize) -> Option<Vec<Value>> {
    let parsed = parse_items(entities, parse_entity)?;
    Some(
        parsed
            .into_iter()
            .map(|entity| {
                let mut object = Map::new();
                object.insert(
                    "channelIndex".to_string(),
                    Value::from(channel_index as u64),
                );
                insert_string(&mut object, "label", entity.label);
                insert_string(&mut object, "value", entity.value);
                if let Some(raw_value) = entity.raw_value {
                    insert_string(&mut object, "rawValue", raw_value);
                }
                if let Some(confidence) = &entity.confidence {
                    insert_number(&mut object, "confidence", confidence);
                }
                insert_number(&mut object, "startWord", &entity.start_word);
                insert_number(&mut object, "endWord", &entity.end_word);
                Value::Object(object)
            })
            .collect(),
    )
}

struct ParsedWord {
    word: String,
    start: Number,
    end: Number,
    speaker: Option<Number>,
    speaker_confidence: Option<Number>,
}

fn parse_word(object: &Map<String, Value>) -> Option<ParsedWord> {
    let word = required_string(object, "word")?;
    let _punctuated_word = nullable_string(object, "punctuated_word")?;
    let start = required_number(object, "start")?;
    let end = required_number(object, "end")?;
    let speaker = nullable_number(object, "speaker")?;
    let speaker_confidence = nullable_number(object, "speaker_confidence")?;
    Some(ParsedWord {
        word,
        start,
        end,
        speaker,
        speaker_confidence,
    })
}

fn parse_speaker_labels(words: Option<&Value>, channel_index: usize) -> Option<Vec<Value>> {
    let words = words?.as_array()?;
    let with_speaker: Vec<&Map<String, Value>> = words
        .iter()
        .filter_map(|word| {
            let object = word.as_object()?;
            match object.get("speaker") {
                None | Some(Value::Null) => None,
                Some(_) => Some(object),
            }
        })
        .collect();
    let parsed: Vec<ParsedWord> = with_speaker
        .iter()
        .filter_map(|object| parse_word(object))
        .collect();
    if !with_speaker.is_empty() && parsed.is_empty() {
        return None;
    }
    let labels: Vec<Value> = parsed
        .into_iter()
        .filter_map(|word| {
            let speaker = word.speaker?;
            let mut label = Map::new();
            label.insert(
                "channelIndex".to_string(),
                Value::from(channel_index as u64),
            );
            insert_string(&mut label, "text", word.word);
            insert_number(&mut label, "startSecond", &word.start);
            insert_number(&mut label, "endSecond", &word.end);
            insert_number(&mut label, "speaker", &speaker);
            if let Some(confidence) = &word.speaker_confidence {
                insert_number(&mut label, "speakerConfidence", confidence);
            }
            Some(Value::Object(label))
        })
        .collect();
    if labels.is_empty() {
        None
    } else {
        Some(labels)
    }
}

struct ParsedUtterance {
    transcript: String,
    start: Number,
    end: Number,
    channel: Option<Number>,
    speaker: Option<Number>,
    confidence: Option<Number>,
}

fn parse_utterance(object: &Map<String, Value>) -> Option<ParsedUtterance> {
    Some(ParsedUtterance {
        transcript: required_string(object, "transcript")?,
        start: required_number(object, "start")?,
        end: required_number(object, "end")?,
        channel: nullable_number(object, "channel")?,
        speaker: nullable_number(object, "speaker")?,
        confidence: nullable_number(object, "confidence")?,
    })
}

fn token_count(value: Option<&Value>) -> Option<u64> {
    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
    let Value::Number(number) = value? else {
        return None;
    };
    if let Some(value) = number.as_i64() {
        return (0..=MAX_SAFE_INTEGER as i64)
            .contains(&value)
            .then_some(value as u64);
    }
    if let Some(value) = number.as_u64() {
        return (value <= MAX_SAFE_INTEGER).then_some(value);
    }
    let value = number.as_f64()?;
    if value.is_finite() && value.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER as f64).contains(&value)
    {
        return Some(value as u64);
    }
    None
}

fn parse_feature_usage(value: Option<&Value>) -> Option<Map<String, Value>> {
    let object = value?.as_object()?;
    let mut usage = Map::new();
    if let Some(model_uuid) = object.get("model_uuid").and_then(Value::as_str) {
        insert_string(&mut usage, "modelUuid", model_uuid.to_string());
    }
    if let Some(input_tokens) = token_count(object.get("input_tokens")) {
        usage.insert("inputTokens".to_string(), Value::from(input_tokens));
    }
    if let Some(output_tokens) = token_count(object.get("output_tokens")) {
        usage.insert("outputTokens".to_string(), Value::from(output_tokens));
    }
    if usage.is_empty() { None } else { Some(usage) }
}

/// `extractDeepgramTranscriptionProviderMetadata`
/// (deepgram-transcription-provider-metadata.ts): builds
/// `providerMetadata.deepgram` from the raw response. Each feature block and
/// each list item is validated on its own, so a malformed one is left out and
/// never fails the transcription.
fn extract_deepgram_transcription_provider_metadata(
    raw_response: &Value,
) -> Option<Map<String, Value>> {
    let raw = raw_response.as_object()?;
    let results = raw.get("results").and_then(Value::as_object);
    let metadata = raw.get("metadata").and_then(Value::as_object);
    let mut content = Map::new();

    if let Some(summary) = parse_block(field(results, "summary"), parse_summary) {
        if summary.short.is_some() || summary.result.is_some() {
            let mut object = Map::new();
            if let Some(short) = summary.short {
                insert_string(&mut object, "short", short);
            }
            if let Some(result) = summary.result {
                insert_string(&mut object, "result", result);
            }
            content.insert("summary".to_string(), Value::Object(object));
        }
    }

    let topic_segments = parse_segments(
        field(results, "topics"),
        parse_topic_segment,
        read_topic_segment,
    );
    if let Some(segments) = topic_segments {
        let mut object = Map::new();
        object.insert("segments".to_string(), Value::Array(segments));
        content.insert("topics".to_string(), Value::Object(object));
    }

    let intent_segments = parse_segments(
        field(results, "intents"),
        parse_intent_segment,
        read_intent_segment,
    );
    if let Some(segments) = intent_segments {
        let mut object = Map::new();
        object.insert("segments".to_string(), Value::Array(segments));
        content.insert("intents".to_string(), Value::Object(object));
    }

    let sentiment_segments = parse_segments(
        field(results, "sentiments"),
        parse_sentiment_segment,
        read_sentiment_segment,
    );
    let sentiment_average = match field(results, "sentiments").and_then(Value::as_object) {
        Some(sentiments) => parse_block(sentiments.get("average"), parse_sentiment_average),
        None => None,
    };
    if sentiment_segments.is_some() || sentiment_average.is_some() {
        let mut object = Map::new();
        object.insert(
            "segments".to_string(),
            Value::Array(sentiment_segments.unwrap_or_default()),
        );
        if let Some((sentiment, score)) = sentiment_average {
            let mut average = Map::new();
            insert_string(&mut average, "sentiment", sentiment);
            insert_number(&mut average, "sentimentScore", &score);
            object.insert("average".to_string(), Value::Object(average));
        }
        content.insert("sentiments".to_string(), Value::Object(object));
    }

    let channels = field(results, "channels").and_then(Value::as_array);
    let mut entities: Vec<Value> = Vec::new();
    let mut entities_returned = false;
    let mut speaker_labels: Vec<Value> = Vec::new();
    if let Some(channels) = channels {
        for (channel_index, channel) in channels.iter().enumerate() {
            let Some(channel) = channel.as_object() else {
                continue;
            };
            let Some(alternatives) = channel.get("alternatives").and_then(Value::as_array) else {
                continue;
            };
            let Some(alternative) = alternatives.first().and_then(Value::as_object) else {
                continue;
            };
            if let Some(channel_entities) =
                parse_entities(alternative.get("entities"), channel_index)
            {
                entities_returned = true;
                entities.extend(channel_entities);
            }
            if let Some(labels) = parse_speaker_labels(alternative.get("words"), channel_index) {
                speaker_labels.extend(labels);
            }
        }
    }
    if entities_returned {
        content.insert("entities".to_string(), Value::Array(entities));
    }
    if !speaker_labels.is_empty() {
        content.insert("speakerLabels".to_string(), Value::Array(speaker_labels));
    }

    let utterances = parse_items(field(results, "utterances"), parse_utterance);
    if let Some(utterances) = utterances {
        let utterances = utterances
            .into_iter()
            .map(|utterance| {
                let mut object = Map::new();
                object.insert(
                    "channelIndex".to_string(),
                    match utterance.channel {
                        Some(channel) => number_value(&channel),
                        None => Value::from(0u64),
                    },
                );
                insert_string(&mut object, "text", utterance.transcript);
                insert_number(&mut object, "startSecond", &utterance.start);
                insert_number(&mut object, "endSecond", &utterance.end);
                if let Some(speaker) = &utterance.speaker {
                    insert_number(&mut object, "speaker", speaker);
                }
                if let Some(confidence) = &utterance.confidence {
                    insert_number(&mut object, "confidence", confidence);
                }
                Value::Object(object)
            })
            .collect();
        content.insert("utterances".to_string(), Value::Array(utterances));
    }

    let mut usage = Map::new();
    if let Some(summary) = parse_feature_usage(field(metadata, "summary_info")) {
        usage.insert("summary".to_string(), Value::Object(summary));
    }
    if let Some(topics) = parse_feature_usage(field(metadata, "topics_info")) {
        usage.insert("topics".to_string(), Value::Object(topics));
    }
    if let Some(intents) = parse_feature_usage(field(metadata, "intents_info")) {
        usage.insert("intents".to_string(), Value::Object(intents));
    }
    if let Some(sentiment) = parse_feature_usage(field(metadata, "sentiment_info")) {
        usage.insert("sentiment".to_string(), Value::Object(sentiment));
    }
    if !usage.is_empty() {
        content.insert("usage".to_string(), Value::Object(usage));
    }

    if content.is_empty() {
        None
    } else {
        Some(content)
    }
}

fn sanitize_warning_text(value: &str) -> String {
    let mut sanitized = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\n' => sanitized.push_str("\\n"),
            '\r' => sanitized.push_str("\\r"),
            '\t' => sanitized.push_str("\\t"),
            '\u{2028}' => sanitized.push_str("\\u2028"),
            '\u{2029}' => sanitized.push_str("\\u2029"),
            character if character.is_control() => {
                sanitized.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => sanitized.push(character),
        }
    }
    sanitized
}

fn to_option_name(parameter: &str) -> String {
    let mut name = String::with_capacity(parameter.len());
    let mut characters = parameter.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '_' {
            if let Some(&next) = characters.peek() {
                if next.is_ascii_lowercase() {
                    characters.next();
                    name.push(next.to_ascii_uppercase());
                    continue;
                }
            }
            name.push('_');
        } else {
            name.push(character);
        }
    }
    name
}

/// `extractDeepgramResponseWarnings`: features Deepgram accepted but did not
/// run, reported in `metadata.warnings`.
fn extract_deepgram_response_warnings(raw_response: &Value) -> Vec<Warning> {
    let Some(metadata) = raw_response
        .as_object()
        .and_then(|raw| raw.get("metadata"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let Some(warnings) = metadata.get("warnings").and_then(Value::as_array) else {
        return Vec::new();
    };
    warnings
        .iter()
        .filter_map(|warning| {
            let warning = warning.as_object()?;
            let message = warning
                .get("message")
                .and_then(Value::as_str)
                .map(sanitize_warning_text);
            let parameter = warning
                .get("parameter")
                .and_then(Value::as_str)
                .map(|parameter| parameter.trim_matches(is_js_whitespace))
                .filter(|parameter| !parameter.is_empty())
                .map(str::to_string);
            let unsupported = warning
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.starts_with("unsupported"));
            if unsupported {
                if let Some(parameter) = &parameter {
                    return Some(Warning::Unsupported {
                        feature: format!(
                            "providerOptions.deepgram.{}",
                            sanitize_warning_text(&to_option_name(parameter))
                        ),
                        details: message,
                    });
                }
            }
            let message = message?;
            Some(Warning::Other {
                message: match parameter {
                    Some(parameter) => {
                        format!("Deepgram {}: {message}", sanitize_warning_text(&parameter))
                    }
                    None => format!("Deepgram: {message}"),
                },
            })
        })
        .collect()
}

// ── Model ───────────────────────────────────────────────────────────────────

pub struct DeepgramTranscriptionModel {
    model_id: String,
    config: EndpointConfig,
}

impl DeepgramTranscriptionModel {
    pub(crate) fn from_config(model_id: String, config: EndpointConfig) -> Self {
        Self { model_id, config }
    }
}

#[async_trait]
impl TranscriptionModel for DeepgramTranscriptionModel {
    fn provider(&self) -> &str {
        &self.config.provider
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn do_generate(
        &self,
        options: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError> {
        let dg_options = parse_deepgram_options(options.provider_options.as_ref())?;
        let mut warnings: Vec<Warning> = Vec::new();

        let params = query_params(&self.model_id, &dg_options);
        // `new URLSearchParams(...).toString()`: form-encoded.
        let query_string = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params.iter().map(|(key, value)| (*key, value.as_str())))
            .finish();

        let exchange = self.config.exchange(options.headers.as_ref()).await?;
        let url = exchange.url(&format!("/v1/listen?{query_string}"));

        let audio_bytes = audio_input_to_bytes(&options.audio)?;

        let resp = aimux_provider_utils::post_to_api(
            exchange.request(url, options),
            HttpBody::Bytes(audio_bytes, options.media_type.clone()),
            aimux_provider_utils::create_json_response_handler::<DeepgramResponse>(),
            deepgram_failed_response_handler(),
        )
        .await?;

        let response_headers = resp.response_headers;

        let raw_body = resp.raw_value.unwrap_or(Value::Null);
        let parsed = resp.value;
        warnings.extend(extract_deepgram_response_warnings(&raw_body));
        let provider_metadata = extract_deepgram_transcription_provider_metadata(&raw_body)
            .map(|metadata| SharedProviderMetadata::from([(NAMESPACE.to_string(), metadata)]));

        let channel = parsed
            .results
            .as_ref()
            .and_then(|r| r.channels.as_ref())
            .and_then(|c| c.first());

        let text = channel
            .and_then(|ch| ch.alternatives.first())
            .map(|alt| alt.transcript.clone())
            .unwrap_or_default();

        let segments: Vec<TranscriptionSegment> = channel
            .and_then(|ch| ch.alternatives.first())
            .and_then(|alt| alt.words.as_ref())
            .map(|words| {
                words
                    .iter()
                    .map(|w| TranscriptionSegment {
                        text: w.word.clone(),
                        start_second: w.start,
                        end_second: w.end,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let language = channel.and_then(|ch| ch.detected_language.clone());

        let duration_in_seconds = parsed.metadata.as_ref().and_then(|m| m.duration);

        let timestamp = aimux_provider::Timestamp::now();

        Ok(TranscriptionResult {
            words: None,
            text,
            segments,
            language,
            duration_in_seconds,
            warnings,
            request: Some(TranscriptionRequest { body: None }),
            response: TranscriptionResponse {
                timestamp: Some(timestamp),
                model_id: Some(self.model_id.clone()),
                headers: Some(response_headers),
                body: Some(raw_body),
            },
            provider_metadata,
        })
    }
}
