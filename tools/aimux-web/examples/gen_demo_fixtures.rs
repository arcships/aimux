//! Demo fixture generator — several Schema 3 `Recording`s with varied
//! providers / sessions / statuses for the console preview screenshots.
//!
//! Usage: `cargo run -p aimux-web --example gen_demo_fixtures [out.jsonl]`

use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest,
    ExchangeResponse, ExchangeTerminal, ExchangeTiming, ForbiddenReason, InputRecord,
    ModelCallRecord, ModelCallRef, OutcomeRecord, OutcomeStatus, RECORDING_SCHEMA,
    RecordedExchangePhase, RecordedHeader, RecordedModel, RecordedOutcomeError, Recording,
    RecordingOperation, RecordingTarget, Replayability, ResponseChunk,
};
use aimux_provider::language_model_message::{AssistantPart, LanguageModelMessage, TextPart};
use aimux_provider::options::CallOptions;
use aimux_provider_utils::baseline_exchange_policy;
use base64::Engine;

const AGENT_SYSTEM: &str =
    "You are a helpful assistant. Always use the calculator tool for arithmetic, then answer.";

#[allow(
    clippy::too_many_arguments,
    reason = "Each demo call specifies its metadata, response and usage independently"
)]
fn recording(
    call_id: &str,
    recorded_at: &str,
    provider: &str,
    model_id: &str,
    prompt: Vec<LanguageModelMessage>,
    session: Option<&str>,
    step: Option<u32>,
    status: OutcomeStatus,
    finish: Option<&str>,
    body: &str,
    latency_ms: u64,
    usage: serde_json::Value,
) -> Recording {
    let options = CallOptions {
        prompt: prompt.clone(),
        max_output_tokens: Some(64),
        temperature: Some(0.0),
        ..Default::default()
    };
    let is_sse = body.contains("data:");
    let resp_ct = if is_sse {
        "text/event-stream"
    } else {
        "application/json"
    };
    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: call_id.into(),
        recorded_at: recorded_at.into(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref: None,
            model: RecordedModel {
                provider: provider.into(),
                model_id: model_id.into(),
            },
        },
        session_id: session.map(str::to_string),
        session_step: step,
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
                provider: provider.into(),
                model_id: model_id.into(),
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
                url: "https://api.example.com/v1/chat/completions".to_string(),
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some("application/json".into()),
                }],
                body: Captured::Captured {
                    value: base64::engine::general_purpose::STANDARD
                        .encode(r#"{"model":"demo","messages":[]}"#),
                },
            },
            response: Some(ExchangeResponse {
                status: if status == OutcomeStatus::Error {
                    500
                } else {
                    200
                },
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some(resp_ct.into()),
                }],
            }),
            chunks: Captured::Captured {
                value: vec![ResponseChunk {
                    offset_us: latency_ms * 1000,
                    data: base64::engine::general_purpose::STANDARD.encode(body.as_bytes()),
                }],
            },
            timing: ExchangeTiming {
                response_head_offset_us: Some(latency_ms * 1000),
                terminal_offset_us: Some(latency_ms * 1000),
            },
            terminal: Some(ExchangeTerminal::Completed {
                by: CompletionReason::Eof,
            }),
            truncated: None,
        }],
        outcome: OutcomeRecord {
            status,
            finish_reason: finish.map(str::to_string),
            usage: Some(usage),
            error: if status == OutcomeStatus::Error {
                Some(RecordedOutcomeError {
                    name: "AI_APICallError".into(),
                })
            } else {
                None
            },
            error_detail: if status == OutcomeStatus::Error {
                Captured::Forbidden {
                    reason: ForbiddenReason::UnverifiedText,
                }
            } else {
                Captured::NotApplicable
            },
            decision_result: Captured::NotApplicable,
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);
    rec
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "demo.jsonl".to_string());

    let sse_pg = "data: {\"id\":\"chatcmpl-demo-pg\",\"model\":\"gpt-4o-mini\"}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"1 + 1 = 2\"}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5}}\n\n\
data: [DONE]\n\n";

    let sse_agent = "data: {\"id\":\"chatcmpl-demo-agent\",\"model\":\"gpt-4o\"}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"17 × 19 = 323\"}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":64,\"completion_tokens\":9}}\n\n\
data: [DONE]\n\n";

    let recs = vec![
        recording(
            "call-demo-pg",
            "2026-08-14T09:31:10.000Z",
            "openai.chat",
            "gpt-4o",
            vec![LanguageModelMessage::user_text("what is 1 + 1?")],
            Some("sess-playground"),
            Some(0),
            OutcomeStatus::Success,
            Some("stop"),
            sse_pg,
            320,
            serde_json::json!({
                "inputTokens": { "total": 12, "cacheRead": 0 },
                "outputTokens": { "total": 5 }
            }),
        ),
        recording(
            "call-demo-agent",
            "2026-08-14T09:32:02.000Z",
            "openai.chat",
            "gpt-4o",
            vec![
                LanguageModelMessage::System {
                    content: AGENT_SYSTEM.into(),
                    provider_options: None,
                },
                LanguageModelMessage::user_text("what is 17 * 19?"),
            ],
            Some("sess-agent"),
            Some(0),
            OutcomeStatus::Success,
            Some("stop"),
            sse_agent,
            412,
            serde_json::json!({
                "inputTokens": { "total": 64, "cacheRead": 0 },
                "outputTokens": { "total": 9 }
            }),
        ),
        recording(
            "call-demo-ds-1",
            "2026-08-14T09:28:40.000Z",
            "deepseek.chat",
            "deepseek-chat",
            vec![
                LanguageModelMessage::System {
                    content: "You are a careful technical analyst.".into(),
                    provider_options: None,
                },
                LanguageModelMessage::user_text("Explain how prefix caching works."),
            ],
            Some("sess-deepseek"),
            Some(0),
            OutcomeStatus::Success,
            Some("stop"),
            "{\"choices\":[{\"message\":{\"content\":\"Prefix caching reuses the KV cache...\"}}]}",
            810,
            serde_json::json!({
                "inputTokens": { "total": 2300, "cacheRead": 0 },
                "outputTokens": { "total": 210 }
            }),
        ),
        recording(
            "call-demo-ds-2",
            "2026-08-14T09:29:01.000Z",
            "deepseek.chat",
            "deepseek-chat",
            vec![
                LanguageModelMessage::System {
                    content: "You are a careful technical analyst.".into(),
                    provider_options: None,
                },
                LanguageModelMessage::user_text("Explain how prefix caching works."),
                LanguageModelMessage::Assistant {
                    content: vec![AssistantPart::Text(TextPart {
                        text: "Prefix caching reuses the KV cache...".into(),
                        provider_options: None,
                    })],
                    provider_options: None,
                },
                LanguageModelMessage::user_text("What is the hit rate formula?"),
            ],
            Some("sess-deepseek"),
            Some(1),
            OutcomeStatus::Success,
            Some("stop"),
            "{\"choices\":[{\"message\":{\"content\":\"cache_read / input_total\"}}]}",
            796,
            serde_json::json!({
                "inputTokens": { "total": 2650, "cacheRead": 2300 },
                "outputTokens": { "total": 18 }
            }),
        ),
        recording(
            "call-demo-err",
            "2026-08-14T09:25:15.000Z",
            "groq.chat",
            "llama-3.3-70b-versatile",
            vec![LanguageModelMessage::user_text("hi")],
            Some("sess-err"),
            Some(0),
            OutcomeStatus::Error,
            None,
            "{}",
            1200,
            serde_json::json!({ "inputTokens": null, "outputTokens": null }),
        ),
        recording(
            "call-demo-anth",
            "2026-08-14T09:10:05.000Z",
            "anthropic.messages",
            "claude-3-5-sonnet-latest",
            vec![LanguageModelMessage::user_text("Write a haiku about Rust.")],
            None,
            None,
            OutcomeStatus::Success,
            Some("stop"),
            "{\"choices\":[{\"message\":{\"content\":\"Ownership, borrowing — memory safe by design...\"}}]}",
            540,
            serde_json::json!({
                "inputTokens": { "total": 42, "cacheRead": 0 },
                "outputTokens": { "total": 24 }
            }),
        ),
    ];

    let mut out_str = String::new();
    for r in &recs {
        out_str.push_str(&serde_json::to_string(r).unwrap());
        out_str.push('\n');
    }
    std::fs::write(&out, out_str).unwrap();
    println!("wrote {} recordings to {out}", recs.len());
}
