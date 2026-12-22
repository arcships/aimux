//! Offline contract tests using official examples and recorded live responses.
//! No live credentials or external requests are needed to replay them.

use std::sync::Arc;

use aimux_provider::decision_model::*;
use aimux_provider::{AiMuxError, Provider};
use aimux_providers::{JevConfig, JevProvider};
use indexmap::IndexMap;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture() -> Value {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/jev_systemone.json")).unwrap();
    fixture["response"].clone()
}

#[tokio::test]
async fn optional_usage_counts_do_not_discard_valid_answers() {
    for usage in [
        json!({}),
        json!({"input_tokens":null,"output_tokens":null}),
        json!({"input_tokens":12}),
        json!({"output_tokens":7}),
        json!({"input_tokens":null,"output_tokens":7}),
    ] {
        let server = MockServer::start().await;
        let mut response = fixture();
        response["usage"] = usage.clone();
        mount(&server, 200, response).await;
        let result = model(&server).do_decide(&options()).await.unwrap();
        assert_eq!(result.answers.len(), 3);
        let input = usage["input_tokens"].as_u64().map(|n| n as u32);
        let output = usage["output_tokens"].as_u64().map(|n| n as u32);
        assert_eq!(
            result.usage,
            Some(DecisionUsage {
                input_tokens: input,
                output_tokens: output,
            })
        );
        assert_eq!(result.response.unwrap().body.unwrap()["usage"], usage);
    }
    let server = MockServer::start().await;
    let mut response = fixture();
    response.as_object_mut().unwrap().remove("usage");
    mount(&server, 200, response).await;
    assert!(model(&server).do_decide(&options()).await.is_err());
}

#[tokio::test]
async fn official_choice_requires_a_maximum_probability_and_accepts_ties() {
    for (probabilities, selected, valid) in [
        (
            json!({"billing":1.0,"technical":0.0,"sales":0.0}),
            "technical",
            false,
        ),
        // ai@7.1.1 validate-decision.ts:241: 0.35 - 0.33 > 2 * 0.005 (not a rounded tie).
        (
            json!({"billing":0.35,"technical":0.33,"sales":0.32}),
            "technical",
            false,
        ),
        // ai@7.1.1 validate-decision.ts:241: 0.34 - 0.33 <= 2 * 0.005 (valid rounded tie).
        (
            json!({"billing":0.34,"technical":0.33,"sales":0.33}),
            "technical",
            true,
        ),
        (
            json!({"billing":0.5,"technical":0.5,"sales":0.0}),
            "technical",
            true,
        ),
        (
            json!({"billing":0.5,"technical":0.5,"sales":0.0}),
            "billing",
            true,
        ),
        (
            json!({"billing":1.0,"technical":0.0,"sales":0.0}),
            "billing",
            true,
        ),
    ] {
        let server = MockServer::start().await;
        let mut response = fixture();
        response["answers"]["department"]["probabilities"] = probabilities;
        response["answers"]["department"]["choice"] = json!(selected);
        mount(&server, 200, response).await;
        let result = model(&server).do_decide(&options()).await;
        assert_eq!(result.is_ok(), valid);
        if !valid {
            let AiMuxError::ApiCall(error) = result.unwrap_err() else {
                panic!("expected HTTP context");
            };
            assert_eq!(error.status_code, Some(200));
            assert!(!error.is_retryable);
            // ai@7.0.128 src/decide/validate-decision.ts:233-242
            assert!(
                error.message.ends_with(
                    "Question \"department\" did not select a highest-probability option."
                ),
                "{}",
                error.message
            );
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

fn questions() -> DecisionQuestions {
    serde_json::from_value(json!({
        "is_urgent": {
            "type": "boolean",
            "instructions": "The message conveys urgency or time-sensitivity"
        },
        "department": {
            "type": "choice",
            "instructions": "Which team should handle this",
            "criteria": {"billing": null, "technical": null, "sales": null}
        },
        "frustration": {
            "type": "score",
            "instructions": "How frustrated the customer appears",
            "criteria": [
                "Calm, just stating facts",
                "Frustrated but civil",
                "Very angry, strong language"
            ]
        }
    }))
    .unwrap()
}

fn options() -> DecisionCallOptions {
    DecisionCallOptions::new(
        vec![DecisionModelV4StatePart::json(
            json!({"ticket": "Billed twice"}),
        )],
        questions(),
    )
}

fn model(server: &MockServer) -> Arc<dyn DecisionModel> {
    let config = JevConfig::new("test-key").with_endpoint(format!("{}/v1/systemone", server.uri()));
    JevProvider::new(config)
        .decision_model("jev-latest")
        .unwrap()
        .unwrap()
}

async fn mount(server: &MockServer, status: u16, response: Value) {
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("Authorization", "Bearer test-key"))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_json(response)
                .insert_header("X-Request-ID", "test-request"),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn official_contract_round_trip_preserves_types_and_raw_metadata() {
    let server = MockServer::start().await;
    mount(&server, 200, fixture()).await;
    let model = model(&server);
    let result = model.do_decide(&options()).await.unwrap();
    assert_eq!(
        result.answers.keys().collect::<Vec<_>>(),
        ["is_urgent", "department", "frustration"]
    );
    assert_eq!(
        result.answers["is_urgent"],
        DecisionAnswer::Boolean { probability: 1.0 }
    );
    assert_eq!(
        result.answers["department"],
        DecisionAnswer::Choice {
            choice: "technical".into(),
            probabilities: Some(IndexMap::from([
                ("technical".to_string(), 0.85),
                ("sales".to_string(), 0.0),
                ("billing".to_string(), 0.15),
            ])),
        }
    );
    assert_eq!(
        result.answers["frustration"],
        DecisionAnswer::Score {
            score: 1.0,
            probabilities: Some(IndexMap::from([
                ("0".to_string(), 0.0),
                ("1".to_string(), 1.0),
                ("2".to_string(), 0.0),
            ])),
        }
    );
    let response = result.response.as_ref().unwrap();
    assert_eq!(response.model_id.as_deref(), Some("jev-1.13.0"));
    assert_eq!(
        result.usage,
        Some(DecisionUsage {
            input_tokens: Some(392),
            output_tokens: Some(65),
        })
    );
    assert_eq!(
        result.rounding,
        Some(DecisionRounding {
            probability_decimals: Some(2),
            score_decimals: Some(2),
        })
    );
    assert_eq!(response.body.as_ref().unwrap(), &fixture());
    assert_eq!(
        Value::Object(result.provider_metadata.as_ref().unwrap()["jev"].clone()),
        json!({
            "probabilitySource": "native",
            "answers": {"department": {"confidence": 0.78}, "frustration": {"confidence": 1.0}},
            "confidence": {"department": 0.78, "frustration": 1.0},
            "legend": {
                "frustration": {
                    "0": "Calm, just stating facts",
                    "1": "Frustrated but civil",
                    "2": "Very angry, strong language"
                }
            }
        })
    );
    assert_eq!(
        response.headers.as_ref().unwrap()["x-request-id"],
        "test-request"
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["state"], json!({"ticket": "Billed twice"}));
    assert_eq!(
        body["questions"]["is_urgent"],
        json!({"type":"noul", "instructions":"The message conveys urgency or time-sensitivity"})
    );
    assert_eq!(
        body["questions"]["department"]["criteria"],
        json!({"billing":null, "technical":null, "sales":null})
    );
    assert_eq!(
        body["questions"]["frustration"]["criteria"],
        json!([
            "Calm, just stating facts",
            "Frustrated but civil",
            "Very angry, strong language"
        ])
    );
}

#[tokio::test]
async fn malformed_answers_fail_with_http_context_without_retry() {
    let mut responses = Vec::new();
    let mut missing = fixture();
    missing["answers"]
        .as_object_mut()
        .unwrap()
        .remove("department");
    responses.push(missing);
    let mut extra = fixture();
    extra["answers"]["unasked"] = json!({"type":"noul", "noul":0.5});
    responses.push(extra);
    let mut unknown = fixture();
    unknown["answers"]["department"]["choice"] = json!("unknown");
    responses.push(unknown);
    let mut range = fixture();
    range["answers"]["is_urgent"]["noul"] = json!(1.2);
    responses.push(range);
    let mut keys = fixture();
    keys["answers"]["frustration"]["probabilities"] = json!({"0":0,"1":1.0,"4":0});
    responses.push(keys);
    let mut wrong_type = fixture();
    wrong_type["answers"]["department"] = json!({"type":"noul", "noul":0.8});
    responses.push(wrong_type);
    let mut distribution = fixture();
    distribution["answers"]["department"]["probabilities"]["technical"] = json!(0.4);
    responses.push(distribution);
    let mut missing_distribution = fixture();
    missing_distribution["answers"]["department"]
        .as_object_mut()
        .unwrap()
        .remove("probabilities");
    responses.push(missing_distribution);
    let mut legend = fixture();
    legend["answers"]["frustration"]["legend"]["0"] = json!("Other");
    responses.push(legend);
    let mut score = fixture();
    score["answers"]["frustration"]["score"] = json!(4);
    responses.push(score);
    let mut contradictory_score = fixture();
    contradictory_score["answers"]["frustration"]["score"] = json!(0);
    responses.push(contradictory_score);
    let mut missing_confidence = fixture();
    missing_confidence["answers"]["department"]
        .as_object_mut()
        .unwrap()
        .remove("confidence");
    responses.push(missing_confidence);
    let mut missing_usage = fixture();
    missing_usage.as_object_mut().unwrap().remove("usage");
    responses.push(missing_usage);
    for response in responses {
        let server = MockServer::start().await;
        mount(&server, 200, response).await;
        let error = model(&server).do_decide(&options()).await.unwrap_err();
        let AiMuxError::ApiCall(error) = error else {
            panic!("expected contextual API error")
        };
        assert_eq!(error.status_code, Some(200));
        assert!(error.url.ends_with("/v1/systemone"));
        assert_eq!(error.request_body_values["model"], "jev-latest");
        assert!(error.response_body.is_some());
        assert!(!error.is_retryable);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

/// `@ai-sdk/provider@4.0.22 src/decision-model/v4/decision-model-v4.ts:6-16`.
#[test]
fn official_defaults_and_model_properties() {
    let config = JevConfig::new("test-key");
    assert_eq!(config.endpoint, "https://api.typesafe.ai/v1/systemone");
    let model = JevProvider::new(config)
        .decision_model("jev-latest")
        .unwrap()
        .unwrap();
    assert_eq!(model.specification_version(), "v4");
    assert_eq!(model.provider(), "jev");
    assert_eq!(model.model_id(), "jev-latest");
    assert_eq!(model.supported_question_types(), DecisionQuestionType::ALL);
}

#[tokio::test]
async fn official_requests_accept_single_and_255_choices_and_more_than_20_questions() {
    for choice_count in [1, 255] {
        let server = MockServer::start().await;
        let id = "问题.with punctuation";
        let labels: Vec<String> = (0..choice_count).map(|i| format!("label{i}")).collect();
        let mut questions = DecisionQuestions::new();
        questions.insert(
            id.into(),
            DecisionQuestion::Choice {
                instructions: Some("a".repeat(1001).into()),
                criteria: labels.iter().map(|label| (label.clone(), None)).collect(),
            },
        );
        let probabilities: serde_json::Map<String, Value> = labels
            .iter()
            .enumerate()
            .map(|(i, label)| (label.clone(), json!(if i == 0 { 1.0 } else { 0.0 })))
            .collect();
        let mut answers = serde_json::Map::from_iter([(
            id.to_string(),
            json!({"type":"choice", "choice":labels[0],
                "probabilities": probabilities, "confidence":1.0}),
        )]);
        for i in 0..21 {
            let id = format!("q{i}");
            questions.insert(
                id.clone(),
                DecisionQuestion::Boolean {
                    instructions: Some("Urgent?".into()),
                    criteria: None,
                },
            );
            answers.insert(id, json!({"type":"noul", "noul":1.0}));
        }
        let state = vec![DecisionModelV4StatePart::json(json!([{"ticket": "Help"}]))];
        mount(
            &server,
            200,
            json!({"model":"jev-1.13.0", "answers":answers,
            "usage":{"input_tokens":100,"output_tokens":10}}),
        )
        .await;
        model(&server)
            .do_decide(&DecisionCallOptions::new(state, questions))
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body["questions"][id]["criteria"].as_object().unwrap().len(),
            choice_count
        );
        assert_eq!(body["questions"][id]["criteria"][&labels[0]], Value::Null);
        assert_eq!(body["questions"].as_object().unwrap().len(), 22);
    }
}

#[tokio::test]
async fn structured_official_fields_and_legends_survive_without_stringification() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../contract-tests/fixtures/decision-native.json"
    ))
    .unwrap();
    let mut req = fixture["request"].clone();
    let state = req["state"].take();
    req["state"] = json!([{ "type": "json", "value": state }]);
    let request: DecisionCallOptions = serde_json::from_value(req).unwrap();
    let server = MockServer::start().await;
    mount(&server, 200, fixture["response"].clone()).await;
    let model = model(&server);
    let result = model.do_decide(&request).await.unwrap();
    assert_eq!(result.rounding.unwrap().probability_decimals, Some(2));
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let questions = &fixture["request"]["questions"];
    assert_eq!(
        body["questions"]["urgent"]["instructions"],
        questions["urgent"]["instructions"]
    );
    assert_eq!(
        body["questions"]["urgent"]["criteria"],
        questions["urgent"]["criteria"]
    );
    assert_eq!(
        body["questions"]["department"]["criteria"],
        questions["department"]["criteria"]
    );
    assert_eq!(
        body["questions"]["severity"]["criteria"],
        questions["severity"]["criteria"]
    );
    assert_eq!(
        serde_json::to_value(&result.answers["severity"]).unwrap(),
        json!({"type": "score", "score": 0.25, "probabilities": {"0": 0.75, "1": 0.25}})
    );
    assert_eq!(
        result.provider_metadata.as_ref().unwrap()["jev"]["legend"]["severity"],
        fixture["response"]["answers"]["severity"]["legend"]
    );
    assert_eq!(
        result.provider_metadata.as_ref().unwrap()["jev"]["confidence"],
        json!({"department": 0.6, "severity": 0.5})
    );
}

#[tokio::test]
async fn systemone_boolean_requires_instructions_or_non_null_criteria_before_http() {
    let server = MockServer::start().await;
    for bad in [
        DecisionQuestion::Boolean {
            instructions: None,
            criteria: None,
        },
        DecisionQuestion::Boolean {
            instructions: None,
            criteria: Some(DecisionBooleanCriteria {
                true_: None,
                false_: None,
            }),
        },
        DecisionQuestion::Boolean {
            instructions: None,
            criteria: Some(DecisionBooleanCriteria {
                true_: Some(None),
                false_: Some(None),
            }),
        },
    ] {
        let mut qs = DecisionQuestions::new();
        qs.insert("flag".into(), bad);
        let err = model(&server)
            .do_decide(&DecisionCallOptions::new(
                vec![DecisionModelV4StatePart::text("ticket")],
                qs,
            ))
            .await
            .unwrap_err();
        assert!(matches!(err, AiMuxError::InvalidArgument { .. }), "{err:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    // A non-null true or false criterion satisfies SystemOne when instructions is None.
    for criteria in [
        DecisionBooleanCriteria {
            true_: Some(Some("urgent".into())),
            false_: None,
        },
        DecisionBooleanCriteria {
            true_: Some(None),
            false_: Some(Some("routine".into())),
        },
    ] {
        let server = MockServer::start().await;
        mount(
            &server,
            200,
            json!({
                "model": "jev-1.13.0",
                "answers": {"flag": {"type": "noul", "noul": 0.75}},
                "usage": {"input_tokens": 10, "output_tokens": 2}
            }),
        )
        .await;
        let mut qs = DecisionQuestions::new();
        qs.insert(
            "flag".into(),
            DecisionQuestion::Boolean {
                instructions: None,
                criteria: Some(criteria),
            },
        );
        let result = model(&server)
            .do_decide(&DecisionCallOptions::new(
                vec![DecisionModelV4StatePart::text("ticket")],
                qs,
            ))
            .await
            .unwrap();
        assert_eq!(
            result.answers["flag"],
            DecisionAnswer::Boolean { probability: 0.75 }
        );
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert!(body["questions"]["flag"].get("instructions").is_none());
    }
}

#[tokio::test]
async fn systemone_emits_warnings_for_max_output_tokens_and_reasoning() {
    let server = MockServer::start().await;
    mount(&server, 200, fixture()).await;
    let mut request = options();
    request.max_output_tokens = Some(128);
    request.reasoning = Some(aimux_provider::types::ReasoningEffort::High);
    let result = model(&server).do_decide(&request).await.unwrap();
    let features: Vec<&str> = result
        .warnings
        .iter()
        .filter_map(|w| match w {
            aimux_provider::shared::Warning::Unsupported { feature, .. } => Some(feature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(features, vec!["maxOutputTokens", "reasoning"]);
}

#[tokio::test]
async fn typesafe_box_long_context_warnings_and_confidence_legend_metadata() {
    use aimux_provider::types::{ReasoningEffort, Warning};
    use aimux_providers::{TypeSafeAiProviderSettings, create_typesafe_ai};

    let server = MockServer::start().await;
    let box_val = DecisionBox {
        top: 0.25,
        bottom: 0.82,
        left: 0.44,
        right: 0.84,
    };
    let mut response = fixture();
    response["answers"]["target"] = json!({
        "type": "box",
        "box": { "top": 0.25, "bottom": 0.82, "left": 0.44, "right": 0.84 },
        "confidence": 0.92
    });
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("Authorization", "Bearer ts-key"))
        .and(header("TypeSafe-Danger-Zone-Images", "true"))
        .and(header("TypeSafe-Danger-Zone-Long-Context", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response.clone()))
        .mount(&server)
        .await;

    let provider = create_typesafe_ai(TypeSafeAiProviderSettings {
        api_key: Some("ts-key".to_string().into()),
        base_url: Some(format!("{}/v1/", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider
        .decision_model("jev-1.16.0")
        .expect("typesafe offers decision")
        .unwrap();
    assert_eq!(model.provider(), "typesafe.decision");
    assert_eq!(model.supported_question_types(), DecisionQuestionType::ALL);

    let mut opts = options();
    opts.questions.insert(
        "target".into(),
        DecisionQuestion::Box {
            instructions: Some("The mug".into()),
        },
    );
    opts.max_output_tokens = Some(512);
    opts.reasoning = Some(ReasoningEffort::High);
    opts.provider_options = Some(
        serde_json::from_value(json!({
            "typesafe": { "longContext": true, "temperature": 0 }
        }))
        .unwrap(),
    );

    let result = model.do_decide(&opts).await.unwrap();
    assert_eq!(
        result.answers["target"],
        DecisionAnswer::Box { box_: box_val }
    );
    assert_eq!(
        result.warnings,
        vec![
            Warning::Unsupported {
                feature: "providerOptions.typesafe.temperature".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "maxOutputTokens".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "reasoning".into(),
                details: None,
            },
        ]
    );
    let ts_meta = &result.provider_metadata.as_ref().unwrap()["typesafe"];
    assert_eq!(
        ts_meta["confidence"],
        json!({ "department": 0.78, "frustration": 1.0, "target": 0.92 })
    );
    assert_eq!(
        ts_meta["legend"],
        json!({
            "frustration": {
                "0": "Calm, just stating facts",
                "1": "Frustrated but civil",
                "2": "Very angry, strong language"
            }
        })
    );

    let req_body: Value =
        serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(
        req_body["questions"]["target"],
        json!({ "type": "box", "instructions": "The mug" })
    );
}

#[tokio::test]
async fn typesafe_images_upload_via_multipart_with_assets_and_reference_controls() {
    use aimux_providers::{TypeSafeAiProviderSettings, create_typesafe_ai};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("TypeSafe-Danger-Zone-Images", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.16.0",
            "answers": {
                "cat": { "type": "noul", "noul": 0.95 }
            },
            "usage": { "input_tokens": 120, "output_tokens": 10 }
        })))
        .mount(&server)
        .await;

    let provider = create_typesafe_ai(TypeSafeAiProviderSettings {
        api_key: Some("ts-key".to_string().into()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider.decision("jev-1.16.0");

    // 1. Explicit reference already in JSON state stays native JSON + insertReference: false image
    let mut opts: DecisionCallOptions = serde_json::from_value(json!({
        "state": [
            { "type": "json", "value": { "photo": "[found]", "note": "wet box" } }
        ],
        "questions": {
            "cat": { "type": "boolean", "instructions": "Does [found] match [poster]?" }
        },
        "providerOptions": {
            "typesafe": {
                "images": [
                    { "data": "/9j/4A==", "mediaType": "image/jpeg", "reference": "[poster]", "insertReference": false }
                ]
            }
        }
    }))
    .unwrap();
    opts.state.push(DecisionModelV4StatePart::File(
        aimux_provider::language_model_message::FilePart {
            data: aimux_provider::shared::FileData::Data {
                data: aimux_provider::shared::FileBytes::Base64("iVBORw==".into()),
            },
            media_type: "image/png".into(),
            filename: None,
            provider_options: Some(
                serde_json::from_value(json!({ "typesafe": { "reference": "[found]" } })).unwrap(),
            ),
        },
    ));

    let result = model.do_decide(&opts).await.unwrap();
    assert_eq!(
        result.answers["cat"],
        DecisionAnswer::Boolean { probability: 0.95 }
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let ct = requests[0]
        .headers
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("multipart/form-data; boundary="), "{ct}");
    let raw_body = String::from_utf8_lossy(&requests[0].body);
    assert!(raw_body.contains("name=\"request\"; filename=\"request.json\""));
    assert!(raw_body.contains("name=\"image-0\"; filename=\"image-0.png\""));
    assert!(raw_body.contains("Content-Type: image/png"));
    assert!(raw_body.contains("name=\"image-1\"; filename=\"image-1.jpeg\""));
    assert!(raw_body.contains("Content-Type: image/jpeg"));
    // Extract the request.json JSON payload from the multipart body.
    let json_start = raw_body.find("{\"model\":").expect("request json part");
    let json_end = raw_body[json_start..].find("\r\n--").unwrap() + json_start;
    let payload: Value = serde_json::from_str(&raw_body[json_start..json_end]).unwrap();
    assert_eq!(
        payload["state"],
        json!({ "photo": "[found]", "note": "wet box" })
    );
    assert_eq!(
        payload["assets"],
        json!({
            "[found]": { "type": "image", "part": "image-0" },
            "[poster]": { "type": "image", "part": "image-1" }
        })
    );

    // 2. Reject invalid image options before HTTP
    for bad in [
        // insertReference: false without explicit reference
        json!({ "typesafe": { "images": [{ "data": "iVBORw==", "mediaType": "image/png", "insertReference": false }] } }),
        // duplicate reference
        json!({ "typesafe": { "images": [
            { "data": "iVBORw==", "mediaType": "image/png", "reference": "[dup]" },
            { "data": "/9j/4A==", "mediaType": "image/jpeg", "reference": "[dup]" }
        ] } }),
        // blank reference
        json!({ "typesafe": { "images": [{ "data": "iVBORw==", "mediaType": "image/png", "reference": "  " }] } }),
        // invalid longContext type
        json!({ "typesafe": { "longContext": "true" } }),
        json!({ "typesafe": { "longContext": null } }),
    ] {
        let mut bad_opts = opts.clone();
        bad_opts.provider_options = Some(serde_json::from_value(bad).unwrap());
        assert!(matches!(
            model.do_decide(&bad_opts).await,
            Err(AiMuxError::InvalidArgument { .. })
        ));
    }

    // Unsupported image media type -> UnsupportedFunctionality
    let mut bad_media = opts.clone();
    bad_media.provider_options = Some(
        serde_json::from_value(json!({
            "typesafe": { "images": [{ "data": "AAAA", "mediaType": "image/webp" }] }
        }))
        .unwrap(),
    );
    assert!(matches!(
        model.do_decide(&bad_media).await,
        Err(AiMuxError::UnsupportedFunctionality(_))
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
#[serial_test::serial]
async fn typesafe_env_vars_prefer_typesafe_ai_and_fall_back_to_legacy_key() {
    use aimux_providers::{JevConfig, TypeSafeAiProviderSettings, create_typesafe_ai};

    struct EnvGuard(&'static str, Option<std::ffi::OsString>);
    impl EnvGuard {
        fn set(k: &'static str, v: Option<&str>) -> Self {
            let prev = std::env::var_os(k);
            // SAFETY: serialized via #[serial].
            unsafe {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
            Self(k, prev)
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: serialized via #[serial].
            unsafe {
                match &self.1 {
                    Some(val) => std::env::set_var(self.0, val),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/custom/v1/systemone"))
        .and(header("Authorization", "Bearer primary-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture()))
        .mount(&server)
        .await;

    let _g1 = EnvGuard::set("TYPESAFE_AI_API_KEY", Some("primary-key"));
    let _g2 = EnvGuard::set("TYPESAFE_API_KEY", Some("legacy-key"));
    let _g3 = EnvGuard::set(
        "TYPESAFE_AI_BASE_URL",
        Some(&format!("{}/custom/v1/", server.uri())),
    );

    let provider = create_typesafe_ai(TypeSafeAiProviderSettings::default()).unwrap();
    provider
        .decision("jev-latest")
        .do_decide(&options())
        .await
        .unwrap();

    // JevConfig::from_env picks TYPESAFE_AI_API_KEY + TYPESAFE_AI_BASE_URL first.
    let jev_cfg = JevConfig::from_env().unwrap();
    assert_eq!(jev_cfg.api_key, "primary-key");
    assert_eq!(
        jev_cfg.endpoint,
        format!("{}/custom/v1/systemone", server.uri())
    );

    // Removing TYPESAFE_AI_API_KEY falls back to TYPESAFE_API_KEY.
    let _g4 = EnvGuard::set("TYPESAFE_AI_API_KEY", None);
    let fallback_cfg = JevConfig::from_env().unwrap();
    assert_eq!(fallback_cfg.api_key, "legacy-key");
}
