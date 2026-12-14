//! Dev fixture generator: writes a Schema 3 `Recording` as NDJSON for
//! testing console import without real API keys.
//!
//! Usage: `cargo run -p aimux-web --example gen_fixture [out.jsonl]`

use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest,
    ExchangeResponse, ExchangeTerminal, ExchangeTiming, InputRecord, ModelCallRecord, ModelCallRef,
    OutcomeRecord, OutcomeStatus, RECORDING_SCHEMA, RecordedExchangePhase, RecordedHeader,
    RecordedModel, Recording, RecordingOperation, RecordingTarget, Replayability, ResponseChunk,
};
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::baseline_exchange_policy;
use base64::Engine;

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "fixture.jsonl".to_string());

    let prompt = vec![
        LanguageModelMessage::System {
            content: "You are a helpful assistant. Always use the calculator tool.".into(),
            provider_options: None,
        },
        LanguageModelMessage::user_text("what is 1 + 1?"),
    ];

    let options = CallOptions {
        prompt: prompt.clone(),
        max_output_tokens: Some(64),
        temperature: Some(0.0),
        ..Default::default()
    };

    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: "call-fixture-1".into(),
        recorded_at: "2026-08-14T00:00:00.000Z".into(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o-mini".into(),
            },
        },
        session_id: Some("sess-fixture".into()),
        session_step: Some(0),
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord {
                prompt,
                options: serde_json::to_value(&options).unwrap(),
            },
        },
        model_calls: vec![ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o-mini".into(),
            },
        }],
        exchanges: vec![Exchange {
            exchange_id: "0.1.1".into(),
            phase: RecordedExchangePhase::Model,
            model_call: ModelCallRef { seq: 0, attempt: 1 },
            exchange_index: 1,
            boundary: ExchangeBoundary::TransportLeaf,
            request: ExchangeRequest {
                method: "POST".into(),
                url: "https://api.openai.com/v1/chat/completions".into(),
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some("application/json".into()),
                }],
                body: Captured::Captured {
                    value: base64::engine::general_purpose::STANDARD
                        .encode(r#"{"model":"gpt-4o-mini","messages":[]}"#),
                },
            },
            response: Some(ExchangeResponse {
                status: 200,
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some("application/json".into()),
                }],
            }),
            chunks: Captured::Captured {
                value: vec![ResponseChunk {
                    offset_us: 320_000,
                    data: base64::engine::general_purpose::STANDARD
                        .encode(r#"{"choices":[{"message":{"content":"1 + 1 = 2"}}]}"#),
                }],
            },
            timing: ExchangeTiming {
                response_head_offset_us: Some(320_000),
                terminal_offset_us: Some(320_000),
            },
            terminal: Some(ExchangeTerminal::Completed {
                by: CompletionReason::Eof,
            }),
            truncated: None,
        }],
        outcome: OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            usage: Some(serde_json::json!({
                "inputTokens": { "total": 12, "cacheRead": 0 },
                "outputTokens": { "total": 5 }
            })),
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);

    let jsonl = serde_json::to_string(&rec).unwrap();
    std::fs::write(&out, format!("{jsonl}\n")).unwrap();
    println!("wrote {out}");
}
