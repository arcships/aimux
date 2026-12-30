//! The response and stream-event schemas of `cohere-chat-language-model.ts`.

use serde::Deserialize;
use serde_json::Value;

use super::convert_usage::UsageResponse;

// ── Non-streaming response ──

#[derive(Debug, Deserialize)]
pub struct ChatResponse {
    #[serde(default)]
    pub generation_id: Option<String>,
    pub message: MessageResponse,
    pub finish_reason: String,
    #[serde(default)]
    pub usage: Option<UsageResponse>,
    /// Returned when `logprobs` is requested.
    #[serde(default)]
    pub logprobs: Option<Vec<CohereLogprob>>,
}

/// The log probabilities of the tokens of one text chunk
/// (`cohereLogprobsSchema`). Only a JSON object is accepted, as `z.object`.
#[derive(Debug, Clone, PartialEq)]
pub struct CohereLogprob {
    pub text: Option<Option<String>>,
    pub token_ids: Option<Option<Vec<serde_json::Number>>>,
    pub logprobs: Option<Option<Vec<serde_json::Number>>>,
}

impl<'de> Deserialize<'de> for CohereLogprob {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected an object"));
        }
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default, deserialize_with = "nullish")]
            text: Option<Option<String>>,
            #[serde(default, deserialize_with = "nullish")]
            token_ids: Option<Option<Vec<serde_json::Number>>>,
            #[serde(default, deserialize_with = "nullish")]
            logprobs: Option<Option<Vec<serde_json::Number>>>,
        }
        let fields: Fields = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            text: fields.text,
            token_ids: fields.token_ids,
            logprobs: fields.logprobs,
        })
    }
}

impl CohereLogprob {
    /// The wire object, keeping absent keys omitted and explicit `null`.
    pub fn to_value(&self) -> Value {
        let mut object = serde_json::Map::new();
        if let Some(text) = &self.text {
            object.insert(
                "text".to_string(),
                text.as_ref()
                    .map_or(Value::Null, |text| Value::String(text.clone())),
            );
        }
        if let Some(token_ids) = &self.token_ids {
            object.insert(
                "token_ids".to_string(),
                token_ids.as_ref().map_or(Value::Null, |ids| {
                    Value::Array(ids.iter().cloned().map(Value::Number).collect())
                }),
            );
        }
        if let Some(logprobs) = &self.logprobs {
            object.insert(
                "logprobs".to_string(),
                logprobs.as_ref().map_or(Value::Null, |logprobs| {
                    Value::Array(logprobs.iter().cloned().map(Value::Number).collect())
                }),
            );
        }
        Value::Object(object)
    }
}

/// A `.nullish()` field: absent is `None`, `null` is `Some(None)`.
fn nullish<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct MessageResponse {
    #[serde(rename = "role")]
    _role: String,
    /// Content items: text or thinking.
    #[serde(default)]
    pub content: Option<Vec<ContentItem>>,
    /// Tool plan string (narration of tool use).
    #[serde(default, rename = "tool_plan")]
    _tool_plan: Option<String>,
    /// Tool calls requested by the model.
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCallResponse>>,
    /// Citations from RAG documents.
    #[serde(default)]
    pub citations: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum ContentItem {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking { thinking: String },
}

#[derive(Debug, Deserialize)]
pub struct ToolCallResponse {
    pub id: String,
    pub function: FunctionCallResponse,
}

#[derive(Debug, Deserialize)]
pub struct FunctionCallResponse {
    pub name: String,
    pub arguments: String,
}

// ── Streaming response ──
//
// Cohere streams SSE events with a named `event:` field. The JSON payload
// always has a `type` field matching the event name. We parse as a generic
// `Value` and dispatch on the `type` field in the model code.

#[derive(Debug, Deserialize)]
pub struct StreamEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub index: Option<f64>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub delta: Option<StreamDelta>,
    /// Returned on `content-delta` when `logprobs` is requested.
    #[serde(default)]
    pub logprobs: Option<CohereLogprob>,
}

#[derive(Debug, Deserialize, Default)]
pub struct StreamDelta {
    #[serde(default)]
    pub message: Option<StreamMessage>,
    #[serde(default)]
    pub finish_reason: Option<String>,
    #[serde(default)]
    pub usage: Option<StreamUsage>,
}

#[derive(Debug, Deserialize, Default)]
pub struct StreamMessage {
    /// Content can be {type:"text",text:""} or {type:"thinking",thinking:""}.
    #[serde(default)]
    pub content: Option<Value>,
    /// Tool call data (for tool-call-start / tool-call-delta).
    #[serde(default)]
    pub tool_calls: Option<Value>,
    /// Tool plan string.
    #[serde(default, rename = "tool_plan")]
    _tool_plan: Option<String>,
}

pub type StreamUsage = UsageResponse;

impl StreamEvent {
    pub fn parse(raw: Value) -> Result<Self, aimux_provider::error::AiMuxError> {
        let valid = match raw["type"].as_str() {
            Some("citation-start" | "citation-end" | "tool-call-end") => true,
            Some("message-start") => raw
                .get("id")
                .is_none_or(|id| id.is_null() || id.is_string()),
            Some("content-end") => raw["index"].is_number(),
            Some("content-start" | "content-delta") => {
                let content = &raw["delta"]["message"]["content"];
                raw["index"].is_number()
                    && if raw["type"] == "content-delta" {
                        (content["text"].is_string() || content["thinking"].is_string())
                            && logprobs_is_valid(raw.get("logprobs"))
                    } else {
                        match content["type"].as_str() {
                            Some("text") => content["text"].is_string(),
                            Some("thinking") => content["thinking"].is_string(),
                            _ => false,
                        }
                    }
            }
            Some("message-end") => {
                raw["delta"]["finish_reason"].is_string() && raw["delta"]["usage"].is_object()
            }
            Some("tool-plan-delta") => raw["delta"]["message"]["tool_plan"].is_string(),
            Some("tool-call-start" | "tool-call-delta") => {
                let tool = &raw["delta"]["message"]["tool_calls"];
                tool["function"]["arguments"].is_string()
                    && (raw["type"] == "tool-call-delta"
                        || (tool["id"].is_string()
                            && tool["type"] == "function"
                            && tool["function"]["name"].is_string()))
            }
            _ => false,
        };
        if valid {
            // Strip fields outside the selected upstream event schema before deserialization.
            let mut value = serde_json::json!({ "type": raw["type"] });
            match raw["type"].as_str().unwrap() {
                "content-start" | "content-delta" => {
                    value["index"] = raw["index"].clone();
                    value["delta"] = serde_json::json!({ "message": { "content": raw["delta"]["message"]["content"] } });
                    if raw["type"] == "content-delta" && raw.get("logprobs").is_some() {
                        value["logprobs"] = raw["logprobs"].clone();
                    }
                }
                "content-end" => value["index"] = raw["index"].clone(),
                "message-start" => value["id"] = raw["id"].clone(),
                "message-end" => {
                    value["delta"] = serde_json::json!({ "finish_reason": raw["delta"]["finish_reason"], "usage": raw["delta"]["usage"] })
                }
                "tool-call-start" | "tool-call-delta" => {
                    value["delta"] = serde_json::json!({ "message": { "tool_calls": raw["delta"]["message"]["tool_calls"] } })
                }
                "tool-plan-delta" => {
                    value["delta"] = serde_json::json!({ "message": { "tool_plan": raw["delta"]["message"]["tool_plan"] } })
                }
                _ => {}
            }
            if let Ok(event) = serde_json::from_value(value) {
                return Ok(event);
            }
        }
        Err(aimux_provider::error::AiMuxError::invalid_response_data(
            format!("Invalid Cohere stream event: {raw}"),
        ))
    }
}

/// `cohereLogprobsSchema().nullish()`: absent, `null` and a valid object are
/// accepted.
fn logprobs_is_valid(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(value) => serde_json::from_value::<CohereLogprob>(value.clone()).is_ok(),
    }
}
