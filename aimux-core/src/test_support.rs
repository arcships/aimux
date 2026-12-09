//! Test doubles shared by `aimux-core` unit and integration tests.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Mutex;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde_json::json;

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::shared::{RequestInfo, StreamResponseInfo};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, Usage};

enum StreamSource {
    Queued(Mutex<Vec<Vec<Result<StreamPart, AiMuxError>>>>),
    Synthesized {
        content: Vec<GenerateContent>,
        finish_reason: FinishReason,
    },
}

/// A [`LanguageModel`] test double that replays scripted results or streams.
pub struct ScriptedModel {
    provider: &'static str,
    model_id: &'static str,
    generate: Mutex<Option<GenerateResult>>,
    streams: StreamSource,
    include_mock_stream_metadata: bool,
    /// Keep each scripted stream open after its last part.
    pub hang_after_script: bool,
}

impl ScriptedModel {
    /// Model returning a fixed [`GenerateResult`] from `do_generate`.
    #[must_use]
    pub fn generating(result: GenerateResult) -> Self {
        Self {
            provider: "mock.chat",
            model_id: "mock-model",
            generate: Mutex::new(Some(result)),
            streams: StreamSource::Queued(Mutex::new(Vec::new())),
            include_mock_stream_metadata: true,
            hang_after_script: false,
        }
    }

    /// Model emitting a scripted sequence of [`StreamPart`] items from `do_stream`.
    #[must_use]
    pub fn streaming(parts: Vec<Result<StreamPart, AiMuxError>>) -> Self {
        Self {
            provider: "mock.chat",
            model_id: "mock-model",
            generate: Mutex::new(None),
            streams: StreamSource::Queued(Mutex::new(vec![parts])),
            include_mock_stream_metadata: true,
            hang_after_script: false,
        }
    }

    /// Model answering with fixed content from both `do_generate` and `do_stream`.
    #[must_use]
    pub fn from_content(content: Vec<GenerateContent>, finish_reason: FinishReason) -> Self {
        let result = GenerateResult {
            structured_output_text: None,
            content: content.clone(),
            finish_reason: finish_reason.clone(),
            usage: Usage::default(),
            warnings: vec![],
            provider_metadata: None,
            response: None,
            request: None,
        };
        Self {
            provider: "scripted.chat",
            model_id: "scripted-1",
            generate: Mutex::new(Some(result)),
            streams: StreamSource::Synthesized {
                content,
                finish_reason,
            },
            include_mock_stream_metadata: false,
            hang_after_script: false,
        }
    }
}

fn synthesize_stream_parts(
    content: &[GenerateContent],
    finish_reason: FinishReason,
) -> Vec<Result<StreamPart, AiMuxError>> {
    let mut parts = vec![StreamPart::StreamStart { warnings: vec![] }];
    for (index, item) in content.iter().enumerate() {
        let id = format!("b{index}");
        match item {
            GenerateContent::Text { text, .. } => {
                parts.push(StreamPart::TextStart {
                    id: id.clone(),
                    provider_metadata: None,
                });
                if let Some((split, _)) = text.char_indices().nth(1) {
                    for delta in [&text[..split], &text[split..]] {
                        parts.push(StreamPart::TextDelta {
                            id: id.clone(),
                            delta: delta.into(),
                            provider_metadata: None,
                        });
                    }
                } else if !text.is_empty() {
                    parts.push(StreamPart::TextDelta {
                        id: id.clone(),
                        delta: text.clone(),
                        provider_metadata: None,
                    });
                }
                parts.push(StreamPart::TextEnd {
                    id,
                    provider_metadata: None,
                });
            }
            GenerateContent::Reasoning(reasoning) => {
                parts.push(StreamPart::ReasoningStart {
                    id: id.clone(),
                    provider_metadata: None,
                });
                parts.push(StreamPart::ReasoningDelta {
                    id: id.clone(),
                    delta: reasoning.text.clone(),
                    provider_metadata: None,
                });
                parts.push(StreamPart::ReasoningEnd {
                    id,
                    provider_metadata: reasoning.provider_metadata.clone(),
                });
            }
            GenerateContent::ToolCall(call) => parts.push(StreamPart::ToolCall(call.clone())),
            other => panic!("not scripted: {other:?}"),
        }
    }
    parts.push(StreamPart::Finish {
        finish_reason,
        usage: Usage::default(),
        provider_metadata: None,
    });
    parts.into_iter().map(Ok).collect()
}

#[async_trait]
impl LanguageModel for ScriptedModel {
    fn provider(&self) -> &str {
        self.provider
    }

    fn model_id(&self) -> &str {
        self.model_id
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        Ok(self
            .generate
            .lock()
            .unwrap()
            .clone()
            .expect("a scripted generate result"))
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        let parts = match &self.streams {
            StreamSource::Queued(streams) => streams.lock().unwrap().remove(0),
            StreamSource::Synthesized {
                content,
                finish_reason,
            } => synthesize_stream_parts(content, finish_reason.clone()),
        };
        let stream = futures::stream::iter(parts);
        let stream: Pin<Box<dyn Stream<Item = Result<StreamPart, AiMuxError>> + Send>> =
            if self.hang_after_script {
                Box::pin(stream.chain(futures::stream::pending()))
            } else {
                Box::pin(stream)
            };
        let (request, response) = if self.include_mock_stream_metadata {
            (
                Some(RequestInfo {
                    body: Some(json!({ "model": self.model_id })),
                }),
                Some(StreamResponseInfo {
                    headers: Some(HashMap::from([(
                        "x-request-id".to_string(),
                        "req-1".to_string(),
                    )])),
                    body: Some(json!({ "id": "resp-1" })),
                }),
            )
        } else {
            (None, None)
        };
        Ok(StreamResult {
            stream,
            request,
            response,
        })
    }
}
