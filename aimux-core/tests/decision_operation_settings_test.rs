//! Verifies that `decide` propagates `OperationSettings` through
//! `DecisionLanguageModel` to the underlying language model (moved from
//! `aimux-provider-utils/tests/decision_language_model_test.rs` under RFC-0044 C3).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Value, json};

use aimux_core::decide::{DecideOptions, decide};
use aimux_core::operation::OperationSettings;
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionInput, DecisionModel, DecisionQuestion,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::{CallOptions, TimeoutConfiguration};
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use aimux_provider_utils::DecisionLanguageModel;

struct MockLanguageModel {
    operations: Mutex<Vec<Option<OperationSettings>>>,
}

#[async_trait]
impl LanguageModel for MockLanguageModel {
    fn provider(&self) -> &str {
        "test.language"
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.operations
            .lock()
            .unwrap()
            .push(OperationSettings::current());
        Ok(GenerateResult {
            structured_output_text: None,
            content: vec![GenerateContent::Text {
                text: r#"{"q0":"c1"}"#.to_owned(),
                provider_metadata: None,
            }],
            finish_reason: FinishReason {
                unified: FinishReasonUnified::Stop,
                raw: Some("end".into()),
            },
            usage: Usage::default(),
            warnings: Vec::new(),
            provider_metadata: None,
            request: None,
            response: None,
        })
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        unreachable!("decisions never stream")
    }
}

fn questions() -> IndexMap<String, DecisionQuestion> {
    serde_json::from_value(json!({
        "category": {
            "type": "choice",
            "instructions": ["Pick label"],
            "criteria": { "A": "first", "B": "second" }
        }
    }))
    .unwrap()
}

#[tokio::test]
async fn the_language_model_call_runs_in_the_decision_operation_settings() {
    let mock = Arc::new(MockLanguageModel {
        operations: Mutex::default(),
    });
    let model = DecisionLanguageModel::new(mock.clone(), Some("test.decision".into()));
    let timeout = TimeoutConfiguration {
        total_ms: Some(30_000),
        ..Default::default()
    };
    let mut settings = DecideOptions::new("A state", questions());
    settings.max_retries = Some(0);
    settings.timeout = Some(timeout);
    decide(&model, settings).await.unwrap();
    let direct_opts = DecisionCallOptions::new(
        serde_json::from_value::<DecisionInput>(Value::String("A state".into())).unwrap(),
        questions(),
    );
    model.do_decide(&direct_opts).await.unwrap();
    assert_eq!(
        *mock.operations.lock().unwrap(),
        [
            Some(OperationSettings {
                max_retries: Some(0),
                timeout: Some(timeout),
                session_id: None,
            }),
            None,
        ]
    );
}
