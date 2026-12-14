//! Operation settings integration with `aimux-devtools` (`TraceMiddleware`,
//! `Recorder`, and `replay_with_model`).

use std::sync::{Arc, Mutex};

use aimux_core::generate::{GenerateTextOptions, generate_text, stream_text};
use aimux_core::middleware::wrap_language_model;
use aimux_core::operation::OperationSettings;
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{Recorder, RingRecorder};
use aimux_devtools::trace::{
    DefaultSession, TraceMiddleware, TraceOptions, TraceRecord, TraceSink,
};
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::{CallOptions, TimeoutConfiguration};
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use async_trait::async_trait;
use futures::StreamExt;

#[derive(Default)]
struct Probe {
    options: Mutex<Vec<serde_json::Value>>,
    settings: Mutex<Vec<Option<OperationSettings>>>,
}

impl Probe {
    fn observe(&self, options: &CallOptions) {
        self.options
            .lock()
            .unwrap()
            .push(serde_json::to_value(options).unwrap());
        self.settings
            .lock()
            .unwrap()
            .push(OperationSettings::current());
    }
}

fn stop() -> FinishReason {
    FinishReason {
        unified: FinishReasonUnified::Stop,
        raw: None,
    }
}

#[async_trait]
impl LanguageModel for Probe {
    fn provider(&self) -> &str {
        "probe"
    }
    fn model_id(&self) -> &str {
        "probe-1"
    }
    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.observe(options);
        Ok(GenerateResult {
            content: vec![GenerateContent::Text {
                text: "ok".into(),
                provider_metadata: None,
            }],
            finish_reason: stop(),
            usage: Usage::default(),
            warnings: vec![],
            provider_metadata: None,
            response: None,
            request: None,
            structured_output_text: None,
        })
    }
    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        self.observe(options);
        let parts: Vec<Result<StreamPart, AiMuxError>> = vec![
            Ok(StreamPart::StreamStart { warnings: vec![] }),
            Ok(StreamPart::TextDelta {
                id: "t".into(),
                delta: "ok".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::Finish {
                finish_reason: stop(),
                usage: Usage::default(),
                provider_metadata: None,
            }),
        ];
        Ok(StreamResult {
            stream: Box::pin(futures::stream::iter(parts)),
            request: None,
            response: None,
        })
    }
}

fn settings() -> OperationSettings {
    OperationSettings {
        max_retries: Some(1),
        timeout: Some(TimeoutConfiguration {
            total_ms: Some(60_000),
            ..TimeoutConfiguration::default()
        }),
        session_id: Some("session-op".into()),
    }
}

fn options_with(settings: &OperationSettings) -> GenerateTextOptions {
    GenerateTextOptions {
        max_retries: settings.max_retries,
        timeout: settings.timeout,
        session_id: settings.session_id.clone(),
        ..Default::default()
    }
}

fn assert_no_operation_settings(options: &serde_json::Value) {
    for key in ["maxRetries", "timeout", "sessionId"] {
        assert!(
            options.get(key).is_none(),
            "call options carry `{key}`: {options}"
        );
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<TraceRecord>>);

impl TraceSink for Sink {
    fn record(&self, record: TraceRecord) {
        self.0.lock().unwrap().push(record);
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[tokio::test]
async fn the_trace_layer_takes_the_session_id_from_the_operation() {
    let sink = Arc::new(Sink::default());
    let mw = Arc::new(TraceMiddleware::new(TraceOptions {
        default_session: Some(DefaultSession {
            session_id: "session-default".into(),
            key: [7; 32],
        }),
        ..TraceOptions::new(sink.clone())
    }));
    let layer = wrap_language_model(Arc::new(Probe::default()), &[mw], None, None);

    generate_text(layer.as_ref(), "hi", options_with(&settings()))
        .await
        .unwrap();
    let result = stream_text(layer.as_ref(), "hi", options_with(&settings()))
        .await
        .unwrap();
    result.stream.collect::<Vec<_>>().await;
    generate_text(layer.as_ref(), "hi", GenerateTextOptions::default())
        .await
        .unwrap();

    let sessions: Vec<_> = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|record| record.session_id.clone())
        .collect();
    assert_eq!(
        sessions,
        vec![
            Some("session-op".to_string()),
            Some("session-op".to_string()),
            Some("session-default".to_string()),
        ]
    );
}

#[tokio::test]
async fn the_recorded_input_keeps_the_operation_settings_and_replay_restores_them() {
    let ring = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(ring.clone()).build();
    let probe = Probe::default();
    let result = devtools
        .scope(generate_text(
            &probe,
            "operation settings are recorded",
            GenerateTextOptions {
                abort_signal: Some(AbortSignal::new()),
                ..options_with(&settings())
            },
        ))
        .await;
    let call_id = result.unwrap().final_step().call_id.clone();
    ring.flush();
    let recording = ring.get(&call_id).expect("the call is recorded");

    let options = &recording.input.as_captured().unwrap().options;
    assert_eq!(options["maxRetries"], 1);
    assert_eq!(options["timeout"]["totalMs"], 60_000);
    assert_eq!(options["sessionId"], "session-op");

    let replayed = Probe::default();
    aimux_devtools::replay::replay_with_model(&recording, &replayed, None)
        .await
        .unwrap();
    assert_eq!(*replayed.settings.lock().unwrap(), vec![Some(settings())]);
    assert_no_operation_settings(&replayed.options.lock().unwrap()[0]);
}
