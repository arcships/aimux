//! Native Gemini Decisions API tests (ported from `@ai-sdk/google`
//! `src/google-decision.test.ts`).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use aimux_provider::AbortSignal;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionModelV4StatePart,
    DecisionQuestionType, DecisionUsage,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider::types::Warning;

use crate::google::{GoogleDecisionModel, GoogleProvider, GoogleProviderSettings, create_google};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

fn fixture() -> Value {
    json!({
        "answers": {
            "requestsRefund": {
                "confidence": 0.6375181188885488,
                "noul": 0.36248188111145113,
                "type": "noul"
            },
            "department": {
                "confidence": 0.8624268048164867,
                "choice": "billing",
                "probabilities": {
                    "billing": 0.8624268048164867,
                    "technical": 0.13757319518351327
                },
                "type": "choice"
            },
            "severity": {
                "confidence": 0.5849037405969755,
                "score": 0.8093588003103453,
                "probabilities": {
                    "0": 0.3028687295463396,
                    "1": 0.5849037405969755,
                    "2": 0.11222752985668494
                },
                "legend": {
                    "0": "Low",
                    "1": "Medium",
                    "2": "High"
                },
                "type": "score"
            }
        },
        "usage": {
            "total_tokens": 193,
            "total_input_tokens": 193,
            "input_tokens_by_modality": [
                { "modality": "text", "tokens": 193 }
            ],
            "total_output_tokens": 0
        }
    })
}

fn options_json() -> Value {
    json!({
        "state": [{ "type": "json", "value": { "message": "A billing issue with a workaround." } }],
        "questions": {
            "department": {
                "type": "choice",
                "instructions": "Pick the team.",
                "criteria": { "technical": "Bugs", "billing": "Charges" }
            },
            "severity": {
                "type": "score",
                "instructions": ["Rate severity."],
                "criteria": ["Low", "Medium", "High"]
            },
            "requestsRefund": {
                "type": "boolean",
                "instructions": "Is a refund requested?"
            }
        }
    })
}

fn call_options(value: Value) -> DecisionCallOptions {
    serde_json::from_value(value).expect("decision options deserialize")
}

fn setup(body: &Value, status: u16) -> (GoogleDecisionModel, GoogleProvider, Arc<MockFetch>) {
    let mock = MockFetch::new(vec![Canned {
        status,
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("x-request-id".into(), "req-test".into()),
        ],
        body: serde_json::to_vec(body).unwrap(),
    }]);
    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some("https://example.com/v1beta/".into()),
        headers: Some(HashMap::from([(
            "x-provider".to_string(),
            Some("configured".to_string()),
        )])),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.decision("gemini-decision-1");
    (model, provider, mock)
}

#[tokio::test]
async fn calls_decisions_directly_with_all_three_question_types_and_preserves_native_probabilities()
{
    let body_fixture = fixture();
    let (model, provider, mock) = setup(&body_fixture, 200);
    let mut opts = call_options(options_json());
    opts.abort_signal = Some(AbortSignal::new());
    opts.headers = Some([("x-call".to_string(), "forwarded".to_string())].into());

    let trait_model = provider
        .decision_model("gemini-decision-1")
        .expect("google provides decision models")
        .expect("model builds");
    assert_eq!(trait_model.provider(), "google.decision");

    let result = model.do_decide(&opts).await.unwrap();
    assert_eq!(model.provider(), "google.decision");
    assert_eq!(model.model_id(), "gemini-decision-1");
    assert_eq!(model.specification_version(), "v4");
    assert_eq!(
        model.supported_question_types(),
        DecisionQuestionType::LANGUAGE_MODEL
    );
    assert_eq!(
        serde_json::to_value(&result.answers).unwrap(),
        json!({
            "department": {
                "type": "choice",
                "choice": "billing",
                "probabilities": {
                    "billing": 0.8624268048164867,
                    "technical": 0.13757319518351327
                }
            },
            "severity": {
                "type": "score",
                "score": 0.8093588003103453,
                "probabilities": {
                    "0": 0.3028687295463396,
                    "1": 0.5849037405969755,
                    "2": 0.11222752985668494
                }
            },
            "requestsRefund": {
                "type": "boolean",
                "probability": 0.36248188111145113
            }
        })
    );
    assert_eq!(
        result.usage,
        Some(DecisionUsage {
            input_tokens: Some(193),
            output_tokens: Some(0),
        })
    );
    assert!(result.warnings.is_empty());
    let response = result.response.as_ref().unwrap();
    assert_eq!(response.model_id.as_deref(), Some("gemini-decision-1"));
    assert_eq!(
        response.headers.as_ref().unwrap()["x-request-id"],
        "req-test"
    );
    assert_eq!(response.body.as_ref().unwrap(), &body_fixture);
    assert_eq!(
        Value::Object(result.provider_metadata.as_ref().unwrap()["google"].clone()),
        json!({
            "confidence": {
                "requestsRefund": 0.6375181188885488,
                "department": 0.8624268048164867,
                "severity": 0.5849037405969755
            },
            "legend": {
                "severity": { "0": "Low", "1": "Medium", "2": "High" }
            },
            "usage": body_fixture["usage"]
        })
    );

    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].url, "https://example.com/v1beta/decisions");
    assert_eq!(seen[0].headers["x-goog-api-key"], "test-key");
    assert_eq!(seen[0].headers["x-provider"], "configured");
    assert_eq!(seen[0].headers["x-call"], "forwarded");
    assert!(seen[0].headers["user-agent"].contains("ai-sdk-google/"));
    assert_eq!(
        seen[0].json_body(),
        json!({
            "model": "gemini-decision-1",
            "input": [{ "type": "text", "text": "{\"message\":\"A billing issue with a workaround.\"}" }],
            "questions": {
                "department": {
                    "type": "choice",
                    "instructions": "Pick the team.",
                    "criteria": { "technical": "Bugs", "billing": "Charges" }
                },
                "severity": {
                    "type": "score",
                    "instructions": "[\"Rate severity.\"]",
                    "criteria": ["Low", "Medium", "High"]
                },
                "requestsRefund": {
                    "type": "noul",
                    "instructions": "Is a refund requested?"
                }
            }
        })
    );
}

#[tokio::test]
async fn serializes_structured_instructions_and_criteria_and_omits_null_boolean_descriptions() {
    let (model, _, mock) = setup(&fixture(), 200);
    let opts = call_options(json!({
        "state": [{ "type": "text", "text": "Ticket text" }],
        "questions": {
            "department": {
                "type": "choice",
                "instructions": { "task": "Pick a team" },
                "criteria": { "billing": { "handles": ["payments"] }, "technical": null }
            },
            "severity": {
                "type": "score",
                "instructions": "Rate severity",
                "criteria": [{ "level": "low" }, ["medium"], "high"]
            },
            "requestsRefund": {
                "type": "boolean",
                "instructions": "Refund?",
                "criteria": {
                    "true": { "requests": "money back" },
                    "false": null
                }
            }
        }
    }));

    model.do_decide(&opts).await.unwrap();
    let body = mock.seen()[0].json_body();
    assert_eq!(
        body["questions"],
        json!({
            "department": {
                "type": "choice",
                "instructions": "{\"task\":\"Pick a team\"}",
                "criteria": { "billing": "{\"handles\":[\"payments\"]}", "technical": null }
            },
            "severity": {
                "type": "score",
                "instructions": "Rate severity",
                "criteria": ["{\"level\":\"low\"}", "[\"medium\"]", "high"]
            },
            "requestsRefund": {
                "type": "noul",
                "instructions": "Refund?",
                "criteria": { "true_description": "{\"requests\":\"money back\"}" }
            }
        })
    );
}

#[tokio::test]
async fn warns_about_generation_settings_and_unknown_provider_options_without_sending_them() {
    let (model, _, mock) = setup(&fixture(), 200);
    let mut opts = call_options(options_json());
    opts.max_output_tokens = Some(100);
    opts.reasoning = Some(aimux_provider::types::ReasoningEffort::High);
    opts.provider_options = Some(
        serde_json::from_value(json!({
            "google": {
                "thinkingConfig": { "thinkingLevel": "high" },
                "cachedContent": "cache-id"
            }
        }))
        .unwrap(),
    );

    let result = model.do_decide(&opts).await.unwrap();
    assert!(result.warnings.contains(&Warning::Unsupported {
        feature: "maxOutputTokens".into(),
        details: None,
    }));
    assert!(result.warnings.contains(&Warning::Unsupported {
        feature: "reasoning".into(),
        details: None,
    }));
    assert!(result.warnings.contains(&Warning::Unsupported {
        feature: "providerOptions.google.thinkingConfig".into(),
        details: None,
    }));
    assert!(result.warnings.contains(&Warning::Unsupported {
        feature: "providerOptions.google.cachedContent".into(),
        details: None,
    }));
    let body = mock.seen()[0].json_body();
    let mut keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["input", "model", "questions"]);
}

#[tokio::test]
async fn sends_multimodal_files_with_call_default_and_per_file_resolution() {
    let (model, _, mock) = setup(&fixture(), 200);
    let mut opts = call_options(options_json());
    opts.state = vec![
        DecisionModelV4StatePart::text("Check these files."),
        DecisionModelV4StatePart::File(aimux_provider::language_model_message::FilePart {
            data: aimux_provider::shared::FileData::Data {
                data: aimux_provider::shared::FileBytes::Base64("AQID".into()),
            },
            media_type: "image/png".into(),
            filename: None,
            provider_options: Some(
                serde_json::from_value(json!({ "google": { "resolution": "ultra_high" } }))
                    .unwrap(),
            ),
        }),
        DecisionModelV4StatePart::File(aimux_provider::language_model_message::FilePart {
            data: aimux_provider::shared::FileData::Data {
                data: aimux_provider::shared::FileBytes::Base64("BAUG".into()),
            },
            media_type: "application/pdf".into(),
            filename: None,
            provider_options: None,
        }),
    ];
    opts.provider_options = Some(
        serde_json::from_value(json!({
            "google": {
                "mediaResolution": "low",
                "files": [
                    { "mediaType": "video/mp4", "url": "https://example.com/clip.mp4" },
                    { "mediaType": "audio/mp3", "data": "BwgJ" }
                ]
            }
        }))
        .unwrap(),
    );

    let result = model.do_decide(&opts).await.unwrap();
    assert!(result.warnings.is_empty());
    let body = mock.seen()[0].json_body();
    assert_eq!(
        body["input"],
        json!([
            { "type": "text", "text": "Check these files." },
            { "type": "image", "mime_type": "image/png", "resolution": "ultra_high", "data": "AQID" },
            { "type": "document", "mime_type": "application/pdf", "resolution": "low", "data": "BAUG" },
            { "type": "video", "mime_type": "video/mp4", "resolution": "low", "uri": "https://example.com/clip.mp4" },
            { "type": "audio", "mime_type": "audio/mp3", "data": "BwgJ" }
        ])
    );
}

#[tokio::test]
async fn rejects_resolution_on_audio_invalid_resolution_and_unsupported_media_before_http() {
    let (model, _, mock) = setup(&fixture(), 200);

    let mut audio_res = call_options(options_json());
    audio_res.provider_options = Some(
        serde_json::from_value(json!({
            "google": {
                "files": [{ "mediaType": "audio/mp3", "data": "BwgJ", "resolution": "low" }]
            }
        }))
        .unwrap(),
    );
    assert!(matches!(
        model.do_decide(&audio_res).await,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    for bad_res in [json!("extreme"), json!(null), json!(42)] {
        let mut opts = call_options(options_json());
        opts.provider_options = Some(
            serde_json::from_value(json!({
                "google": { "mediaResolution": bad_res }
            }))
            .unwrap(),
        );
        assert!(matches!(
            model.do_decide(&opts).await,
            Err(AiMuxError::InvalidArgument { .. })
        ));
    }

    for bad_media in ["text/plain", "application/octet-stream"] {
        let mut opts = call_options(options_json());
        opts.provider_options = Some(
            serde_json::from_value(json!({
                "google": {
                    "files": [{ "mediaType": bad_media, "data": "AQID" }]
                }
            }))
            .unwrap(),
        );
        assert!(matches!(
            model.do_decide(&opts).await,
            Err(AiMuxError::UnsupportedFunctionality(_))
        ));
    }

    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn returns_refusals_for_all_questions_when_prompt_feedback_blocks_input() {
    let prompt_feedback = json!({
        "block_reason": "SAFETY",
        "block_reason_message": "Blocked input."
    });
    let (model, _, _) = setup(
        &json!({
            "prompt_feedback": prompt_feedback,
            "usage": fixture()["usage"]
        }),
        200,
    );

    let result = model
        .do_decide(&call_options(options_json()))
        .await
        .unwrap();
    assert_eq!(result.answers["department"], DecisionAnswer::Refusal);
    assert_eq!(result.answers["severity"], DecisionAnswer::Refusal);
    assert_eq!(result.answers["requestsRefund"], DecisionAnswer::Refusal);
    assert_eq!(
        result.provider_metadata.as_ref().unwrap()["google"]["promptFeedback"],
        prompt_feedback
    );
    assert_eq!(
        result.usage,
        Some(DecisionUsage {
            input_tokens: Some(193),
            output_tokens: Some(0),
        })
    );
}

#[tokio::test]
async fn rejects_malformed_answers_and_invalid_probabilities() {
    let f = fixture();
    let bad_bodies = [
        json!({}),
        json!({ "answers": {} }),
        json!({ "answers": { "department": f["answers"]["department"] } }),
        json!({
            "answers": {
                "department": f["answers"]["department"],
                "severity": f["answers"]["severity"],
                "requestsRefund": f["answers"]["requestsRefund"],
                "extra": { "type": "noul", "noul": 0.5 }
            }
        }),
        json!({
            "answers": {
                "department": f["answers"]["department"],
                "severity": f["answers"]["severity"],
                "requestsRefund": f["answers"]["department"]
            }
        }),
        json!({
            "answers": {
                "department": {
                    "type": "choice",
                    "choice": "unknown",
                    "probabilities": { "billing": 0.8, "technical": 0.2 }
                },
                "severity": f["answers"]["severity"],
                "requestsRefund": f["answers"]["requestsRefund"]
            }
        }),
        json!({
            "answers": {
                "department": f["answers"]["department"],
                "severity": {
                    "type": "score",
                    "score": 3.0,
                    "probabilities": { "0": 0.0, "1": 0.0, "2": 1.0 }
                },
                "requestsRefund": f["answers"]["requestsRefund"]
            }
        }),
    ];
    for body in bad_bodies {
        let (model, _, _) = setup(&body, 200);
        let err = model
            .do_decide(&call_options(options_json()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AiMuxError::InvalidResponseData { .. }),
            "expected InvalidResponseData for {body}, got {err:?}"
        );
    }

    for noul in [-0.1_f64, 1.1_f64] {
        let mut body = fixture();
        body["answers"]["requestsRefund"] = json!({ "type": "noul", "noul": noul });
        let (model, _, _) = setup(&body, 200);
        let err = model
            .do_decide(&call_options(options_json()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AiMuxError::ApiCall(_)),
            "expected ApiCall for noul={noul}, got {err:?}"
        );
    }
}

#[tokio::test]
async fn accepts_absent_optional_response_metadata() {
    let mut body = fixture();
    body["answers"]["department"]["confidence"] = Value::Null;
    body["answers"]["severity"]["confidence"] = Value::Null;
    body["answers"]["severity"]["legend"] = Value::Null;
    body["answers"]["requestsRefund"]["confidence"] = Value::Null;
    body["usage"] = Value::Null;
    body["prompt_feedback"] = Value::Null;

    let (model, _, _) = setup(&body, 200);
    let result = model
        .do_decide(&call_options(options_json()))
        .await
        .unwrap();
    assert_eq!(result.usage, None);
    assert_eq!(
        Value::Object(result.provider_metadata.as_ref().unwrap()["google"].clone()),
        json!({ "confidence": {}, "legend": {} })
    );
}

#[tokio::test]
async fn rejects_rubric_constraints_box_empty_questions_and_abort_before_http() {
    let (model, _, mock) = setup(&fixture(), 200);

    // Empty questions
    let mut empty = call_options(options_json());
    empty.questions.clear();
    assert!(matches!(
        model.do_decide(&empty).await,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    // Box question
    let box_opts = call_options(json!({
        "state": [{ "type": "text", "text": "photo" }],
        "questions": { "box": { "type": "box", "instructions": "Find a box" } }
    }));
    assert!(matches!(
        model.do_decide(&box_opts).await,
        Err(AiMuxError::UnsupportedFunctionality(_))
    ));

    // Rubric limits & missing instructions
    let too_many_choices: serde_json::Map<String, Value> =
        (0..256).map(|i| (format!("c{i}"), Value::Null)).collect();
    let too_many_scores: Vec<Value> = (0..256).map(|_| json!("Level")).collect();
    let bad_questions = [
        json!({ "type": "choice", "instructions": "Choose", "criteria": { "only": null } }),
        json!({ "type": "choice", "instructions": "Choose", "criteria": too_many_choices }),
        json!({ "type": "score", "instructions": "Rate", "criteria": ["One"] }),
        json!({ "type": "score", "instructions": "Rate", "criteria": too_many_scores }),
        json!({ "type": "score", "instructions": "Rate", "criteria": ["Low", null] }),
        json!({ "type": "score", "instructions": "Rate", "criteria": ["Low", ""] }),
        json!({ "type": "boolean", "criteria": { "true": "Yes" } }),
    ];
    for question in bad_questions {
        let opts = call_options(json!({
            "state": [{ "type": "text", "text": "test" }],
            "questions": { "q": question }
        }));
        assert!(
            matches!(
                model.do_decide(&opts).await,
                Err(AiMuxError::InvalidArgument { .. })
            ),
            "expected InvalidArgument for {question}"
        );
    }

    // Pre-aborted signal
    let signal = AbortSignal::new();
    signal.abort();
    let mut aborted = call_options(options_json());
    aborted.abort_signal = Some(signal);
    assert!(matches!(
        model.do_decide(&aborted).await,
        Err(AiMuxError::Aborted(_))
    ));

    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn handles_google_rpc_and_string_code_decision_errors_without_fallback() {
    let (model, _, mock) = setup(
        &json!({
            "error": {
                "code": 403,
                "message": "EAP access required",
                "status": "PERMISSION_DENIED",
                "details": [{ "reason": "ACCESS_DENIED" }]
            }
        }),
        403,
    );
    let AiMuxError::ApiCall(err) = model
        .do_decide(&call_options(options_json()))
        .await
        .unwrap_err()
    else {
        panic!("expected ApiCall");
    };
    assert_eq!(err.status_code, Some(403));
    assert_eq!(err.message, "EAP access required");
    assert_eq!(err.provider_code.as_deref(), Some("PERMISSION_DENIED"));
    assert_eq!(mock.seen().len(), 1);

    let (model, _, _) = setup(
        &json!({
            "error": {
                "message": "must have between 1 and 1000 questions",
                "code": "invalid_request"
            }
        }),
        400,
    );
    let AiMuxError::ApiCall(err) = model
        .do_decide(&call_options(options_json()))
        .await
        .unwrap_err()
    else {
        panic!("expected ApiCall");
    };
    assert_eq!(err.status_code, Some(400));
    assert_eq!(err.message, "must have between 1 and 1000 questions");
    assert_eq!(err.provider_code.as_deref(), Some("invalid_request"));
}

#[tokio::test]
async fn preserves_custom_provider_name_and_default_api_version() {
    let mock = MockFetch::new(vec![Canned::json(&fixture())]);
    let custom = create_google(GoogleProviderSettings {
        api_key: Some("test-key".into()),
        name: Some("custom.generative-ai".into()),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .unwrap();
    let custom_model = custom.decision("custom-model");
    assert_eq!(custom_model.provider(), "custom.decision");
    custom_model
        .do_decide(&call_options(options_json()))
        .await
        .unwrap();
    assert_eq!(
        mock.seen()[0].url,
        "https://generativelanguage.googleapis.com/v1beta/decisions"
    );
    assert_eq!(mock.seen()[0].json_body()["model"], "custom-model");
}
