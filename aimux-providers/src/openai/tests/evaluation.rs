use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::openai::{OpenAIProviderSettings, create_openai};
use crate::test_support::mock_fetch::{Canned, MockFetch};
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModel, DecisionModelV4StatePart, DecisionQuestionType,
    DecisionQuestions,
};
use aimux_provider::error::AiMuxError;
use aimux_provider_utils::DecisionLanguageModel;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/evaluation.json")).unwrap()
}

fn questions(value: Value) -> DecisionQuestions {
    serde_json::from_value(value).unwrap()
}

fn base_questions() -> Value {
    json!({
        "department": {
            "type": "choice",
            "instructions": "Pick the team.",
            "criteria": { "technical": "Bugs", "billing": "Charges" },
        },
        "severity": {
            "type": "score",
            "instructions": "Rate severity.",
            "criteria": ["Low", "Medium", "High"],
        },
    })
}

/// The upstream `options`.
fn options() -> DecisionCallOptions {
    DecisionCallOptions::new(
        vec![DecisionModelV4StatePart::text(
            "A billing issue with a workaround.",
        )],
        questions(base_questions()),
    )
}

/// `setup(body)`: the evaluation model on a mock transport answering `body`.
fn setup(body: &Value) -> (DecisionLanguageModel, Arc<MockFetch>) {
    let mut response = Canned::json(body);
    response
        .headers
        .push(("x-request-id".into(), "req-test".into()));
    let fetch = MockFetch::new(vec![response]);
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some("https://example.com/v1".into()),
        headers: Some(HashMap::from([(
            "x-provider".to_string(),
            Some("configured".to_string()),
        )])),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap();
    (provider.evaluation("gpt-5.6-luna"), fetch)
}

/// `toMatchObject`: every key of `expected` matches in `actual` (objects
/// recursively, arrays element by element with the same length).
fn assert_matches_object(actual: &Value, expected: &Value) {
    fn matches(actual: &Value, expected: &Value) -> bool {
        match (actual, expected) {
            (Value::Object(actual), Value::Object(expected)) => expected
                .iter()
                .all(|(key, value)| actual.get(key).is_some_and(|a| matches(a, value))),
            (Value::Array(actual), Value::Array(expected)) => {
                actual.len() == expected.len()
                    && actual.iter().zip(expected).all(|(a, e)| matches(a, e))
            }
            _ => actual == expected,
        }
    }
    assert!(
        matches(actual, expected),
        "expected {actual:#} to match {expected:#}"
    );
}

#[tokio::test]
async fn evaluates_through_the_configured_responses_api_with_strict_structured_output() {
    let fixture = fixture();
    let (model, fetch) = setup(&fixture);

    let result = model
        .do_decide(&DecisionCallOptions {
            headers: Some(HashMap::from([(
                "x-call".to_string(),
                "forwarded".to_string(),
            )])),
            ..options()
        })
        .await
        .unwrap();

    assert_eq!(model.provider(), "openai.evaluation");
    assert_eq!(
        model.supported_question_types(),
        [
            DecisionQuestionType::Choice,
            DecisionQuestionType::Score,
            DecisionQuestionType::Boolean,
        ]
    );
    assert_eq!(
        serde_json::to_value(&result.answers).unwrap(),
        json!({
            "department": { "type": "choice", "choice": "billing" },
            "severity": { "type": "score", "score": 1.25 },
        })
    );
    assert_eq!(
        serde_json::to_value(result.usage).unwrap(),
        json!({
            "inputTokens": fixture["usage"]["input_tokens"],
            "outputTokens": fixture["usage"]["output_tokens"],
        })
    );
    assert_eq!(
        result
            .response
            .as_ref()
            .and_then(|response| response.headers.as_ref())
            .and_then(|headers| headers.get("x-request-id"))
            .map(String::as_str),
        Some("req-test")
    );
    assert!(
        result
            .provider_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.contains_key("openai"))
    );
    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].url, "https://example.com/v1/responses");
    assert_eq!(
        seen[0].headers.get("authorization").map(String::as_str),
        Some("Bearer test-key")
    );
    assert_eq!(
        seen[0].headers.get("x-provider").map(String::as_str),
        Some("configured")
    );
    assert_eq!(
        seen[0].headers.get("x-call").map(String::as_str),
        Some("forwarded")
    );
    assert_matches_object(
        &seen[0].json_body(),
        &json!({
            "model": "gpt-5.6-luna",
            "reasoning": { "effort": "none" },
            "text": {
                "format": {
                    "type": "json_schema",
                    "name": "decision",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "required": ["q0", "q1"],
                        "additionalProperties": false,
                        "properties": {
                            "q0": { "type": "string", "enum": ["c0", "c1"] },
                            "q1": { "type": "number" },
                        },
                    },
                },
            },
        }),
    );
}

#[tokio::test]
async fn allows_provider_options_to_override_the_default_reasoning_effort() {
    let (model, fetch) = setup(&fixture());

    model
        .do_decide(&DecisionCallOptions {
            provider_options: Some(
                serde_json::from_value(json!({ "openai": { "reasoningEffort": "high" } })).unwrap(),
            ),
            ..options()
        })
        .await
        .unwrap();

    assert_matches_object(
        &fetch.seen()[0].json_body()["reasoning"],
        &json!({ "effort": "high" }),
    );
}

#[tokio::test]
async fn evaluates_boolean_alongside_choice_and_score_in_one_responses_request() {
    let mut body = fixture();
    body["output"][0]["content"][0]["text"] = json!(r#"{"q0":"c1","q1":1.25,"q2":0.02}"#);
    let (model, fetch) = setup(&body);
    let mut all_questions = base_questions();
    all_questions["flag"] = json!({ "type": "boolean", "instructions": "Is a refund requested?" });

    let result = model
        .do_decide(&DecisionCallOptions {
            questions: questions(all_questions),
            ..options()
        })
        .await
        .unwrap();

    assert_eq!(
        serde_json::to_value(&result.answers).unwrap(),
        json!({
            "department": { "type": "choice", "choice": "billing" },
            "severity": { "type": "score", "score": 1.25 },
            "flag": { "type": "boolean", "probability": 0.02 },
        })
    );
    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_matches_object(
        &seen[0].json_body()["text"]["format"]["schema"],
        &json!({
            "properties": { "q2": { "type": "number" } },
            "required": ["q0", "q1", "q2"],
        }),
    );
}

#[tokio::test]
async fn rejects_truncated_output_even_when_its_text_is_valid_json() {
    let mut body = fixture();
    body["status"] = json!("incomplete");
    body["incomplete_details"] = json!({ "reason": "max_output_tokens" });
    let (model, _fetch) = setup(&body);

    let error = model.do_decide(&options()).await.unwrap_err();

    assert!(
        matches!(error, AiMuxError::InvalidResponseData { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn rejects_a_refusal_instead_of_returning_partial_answers() {
    let mut body = fixture();
    body["output"] = json!([{
        "type": "message",
        "id": "msg-refusal",
        "role": "assistant",
        "status": "completed",
        "content": [{ "type": "refusal", "refusal": "Cannot evaluate this." }],
    }]);
    let (model, _fetch) = setup(&body);

    let error = model.do_decide(&options()).await.unwrap_err();

    assert!(matches!(error, AiMuxError::ApiCall(_)), "{error:?}");
}

// ── Older ports (previously `tests/openai_decision_test.rs`) ──
//
// Official-contract tests against a local HTTP server; no live API access.

mod older_decision {
    use std::collections::HashMap;
    use std::sync::Arc;

    use crate::PresetSettings;
    use crate::openai::{OpenAIProvider, OpenAIProviderSettings, create_openai};
    use aimux_provider::decision_model::*;
    use aimux_provider::shared::SharedProviderOptions;
    use aimux_provider::{AiMuxError, Provider};
    use indexmap::IndexMap;
    use serde_json::{Value, json};
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn object(value: Value) -> serde_json::Map<String, Value> {
        value
            .as_object()
            .cloned()
            .expect("provider options must be an object")
    }

    fn fixture() -> Value {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/openai_decisions.json"
        )))
        .unwrap()
    }
    fn call_options_from_fixture(mut value: Value) -> DecisionCallOptions {
        let state = value["state"].take();
        value["state"] = match state {
            Value::String(text) => json!([{ "type": "text", "text": text }]),
            Value::Array(_) => state,
            other => json!([{ "type": "json", "value": other }]),
        };
        serde_json::from_value(value).unwrap()
    }
    fn options() -> DecisionCallOptions {
        call_options_from_fixture(fixture()["options"].clone())
    }
    fn provider(server: &MockServer, api_key: &str) -> OpenAIProvider {
        create_openai(OpenAIProviderSettings {
            api_key: Some(api_key.into()),
            base_url: Some(format!("{}/v1", server.uri())),
            organization: Some("org-test".into()),
            project: Some("proj-test".into()),
            headers: Some(HashMap::from([(
                "X-Client".into(),
                Some("decision-tests".into()),
            )])),
            ..Default::default()
        })
        .unwrap()
    }
    fn model(server: &MockServer) -> Arc<dyn DecisionModel> {
        provider(server, "decision-secret")
            .decision_model("gpt-6-luna")
            .unwrap()
            .unwrap()
    }
    async fn mount(server: &MockServer, response: Value) {
        Mock::given(method("POST"))
            .and(path("/v1/decisions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn native_wire_maps_all_questions_to_v4_answers() {
        let server = MockServer::start().await;
        let mut expected = fixture()["request"].clone();
        expected["safety_identifier"] = json!("opaque-user");
        Mock::given(method("POST"))
            .and(path("/v1/decisions"))
            .and(header("authorization", "Bearer decision-secret"))
            .and(header("openai-organization", "org-test"))
            .and(header("openai-project", "proj-test"))
            .and(header("x-client", "decision-tests"))
            .and(header("x-per-call", "yes"))
            .and(body_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(&fixture()["response"]))
            .expect(1)
            .mount(&server)
            .await;
        let mut request = options();
        request.headers = Some(HashMap::from([("X-Per-Call".into(), "yes".into())]));
        request.provider_options = Some(aimux_provider::shared::SharedProviderOptions::from([
            (
                "openai".into(),
                object(json!({"safetyIdentifier":"opaque-user"})),
            ),
            ("other-provider".into(), object(json!({"ignored":true}))),
        ]));
        let result = model(&server).do_decide(&request).await.unwrap();
        assert_eq!(
            result.answers.keys().collect::<Vec<_>>(),
            ["urgent", "team", "severity"]
        );
        assert_eq!(
            result.answers["urgent"],
            DecisionAnswer::Boolean { probability: 0.925 }
        );
        assert_eq!(
            result.answers["team"],
            DecisionAnswer::Choice {
                choice: "support".into(),
                probabilities: Some(IndexMap::from([
                    ("billing".to_string(), 0.0625),
                    ("support".to_string(), 0.9375),
                ])),
            }
        );
        assert_eq!(
            result.answers["severity"],
            DecisionAnswer::Score {
                score: 1.5,
                probabilities: Some(IndexMap::from([
                    ("0".to_string(), 0.125),
                    ("1".to_string(), 0.25),
                    ("2".to_string(), 0.625),
                ])),
            }
        );
        assert_eq!(result.rounding, None);
        assert_eq!(
            Value::Object(result.provider_metadata.unwrap()["openai"].clone()),
            json!({
                "probabilitySource": "native",
                "answers": {"team": {"confidence": 0.9}, "severity": {"confidence": 0.6}}
            })
        );
        let response = result.response.as_ref().unwrap();
        assert_eq!(response.body.as_ref().unwrap(), &fixture()["response"]);
        assert_eq!(response.model_id.as_deref(), Some("gpt-6-luna"));
        assert_eq!(
            result.usage,
            Some(DecisionUsage {
                input_tokens: Some(100),
                output_tokens: Some(0),
            })
        );
    }

    /// `@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-result.ts:34-37`:
    /// a provider reports a refused question as `DecisionAnswer::Refusal`, and
    /// `aimux_core::decide::decide()` surfaces the refusal error without retrying.
    #[tokio::test]
    async fn a_refused_question_returns_refusal_answer() {
        let server = MockServer::start().await;
        let mut response = fixture()["response"].clone();
        response["answers"][0] = json!({"name": "urgent", "type": "refusal"});
        mount(&server, response).await;
        let result = model(&server).do_decide(&options()).await.unwrap();
        assert_eq!(result.answers["urgent"], DecisionAnswer::Refusal);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn response_order_and_usage_metadata_do_not_discard_answers() {
        for usage in [
            Value::Null,
            json!({}),
            json!({"input_tokens":12}),
            json!({"input_tokens":1,"output_tokens":0,"total_tokens":9,"input_tokens_details":{"cached_tokens":2,"cache_write_tokens":0}}),
        ] {
            let server = MockServer::start().await;
            let mut response = fixture()["response"].clone();
            response["usage"] = usage.clone();
            response["answers"].as_array_mut().unwrap().reverse();
            response["answers"][1]["probabilities"]
                .as_array_mut()
                .unwrap()
                .reverse();
            mount(&server, response).await;
            let result = model(&server).do_decide(&options()).await.unwrap();
            assert_eq!(
                result.answers.keys().collect::<Vec<_>>(),
                ["urgent", "team", "severity"]
            );
            let count = |key: &str| usage.get(key).and_then(Value::as_u64);
            let parsed_usage = result.usage.unwrap_or_default();
            assert_eq!(parsed_usage.input_tokens, count("input_tokens"));
            assert_eq!(parsed_usage.output_tokens, count("output_tokens"));
        }
    }

    #[tokio::test]
    async fn json_state_is_sent_as_text_evidence() {
        let server = MockServer::start().await;
        mount(&server, fixture()["response"].clone()).await;
        let mut request = options();
        let state = json!({"messages":[{"role":"user","content":"ordinary JSON"}]});
        request.state = vec![DecisionModelV4StatePart::json(state.clone())];
        model(&server).do_decide(&request).await.unwrap();
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(body["input"], serde_json::to_string(&state).unwrap());
    }

    #[tokio::test]
    async fn malformed_answers_fail_with_http_context() {
        let mut cases = Vec::new();
        for (pointer, value) in [
            ("/answers/0/name", json!("unknown")),
            ("/answers/0/name", Value::Null),
            ("/answers/0/probability", json!(1.1)),
            ("/answers/1/choice", json!(true)),
            ("/answers/1/choice", json!("unknown")),
            ("/answers/1/probabilities/1/value", json!("billing")),
            ("/answers/1/probabilities/1/probability", json!(0.5)),
            ("/answers/2/probabilities/1/value", json!(0)),
            ("/answers/2/probabilities/1/value", json!(9)),
            ("/answers/2/probabilities/1/label", json!("wrong")),
            ("/answers/2/score", json!(0.1)),
            ("/answers/2/name", json!("urgent")),
            ("/answers/2/type", json!("skipped")),
        ] {
            let mut response = fixture()["response"].clone();
            *response.pointer_mut(pointer).unwrap() = value;
            cases.push(response);
        }
        let mut missing = fixture()["response"].clone();
        missing["answers"].as_array_mut().unwrap().pop();
        cases.push(missing);
        let mut extra = fixture()["response"].clone();
        extra["answers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"extra","type":"refusal"}));
        cases.push(extra);
        for response in cases {
            let server = MockServer::start().await;
            mount(&server, response).await;
            let error = model(&server).do_decide(&options()).await.unwrap_err();
            let AiMuxError::ApiCall(error) = error else {
                panic!("expected HTTP context: {error}");
            };
            assert_eq!(error.status_code, Some(200));
            assert!(!error.is_retryable);
            assert!(error.response_body.is_some());
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn unsupported_native_fields_and_limits_fail_before_http() {
        let server = MockServer::start().await;
        let mut cases = Vec::new();
        let mut guidance = fixture()["options"].clone();
        guidance["questions"]["urgent"]["instructions"] = json!({"rule":"structured"});
        cases.push(guidance);
        let mut criteria = fixture()["options"].clone();
        criteria["questions"]["urgent"]["criteria"] = json!({"true":"yes"});
        cases.push(criteria);
        let mut levels = fixture()["options"].clone();
        levels["questions"]["severity"]["criteria"][0] = json!({"label":"low", "unsupported":true});
        cases.push(levels);
        let mut choice = fixture()["options"].clone();
        choice["questions"]["team"]["criteria"]
            .as_object_mut()
            .unwrap()
            .remove("support");
        cases.push(choice);
        let mut opts = fixture()["options"].clone();
        opts["providerOptions"] = json!({"openai":{"temperature":1}});
        cases.push(opts);
        let mut values = fixture()["options"].clone();
        values["providerOptions"] = json!({"openai":{"choiceValues":{"urgent":{"yes":true}}}});
        cases.push(values);
        // aimux's own options are camelCase; the snake_case names are unknown.
        for snake in [
            json!({"safety_identifier":"opaque-user"}),
            json!({"choice_values":{"team":{"billing":true}}}),
            json!({"images":[{"data":"iVBORw0KGgo=","media_type":"image/png"}]}),
        ] {
            let mut options = fixture()["options"].clone();
            options["providerOptions"] = json!({ "openai": snake });
            cases.push(options);
        }
        for request in cases {
            let request = call_options_from_fixture(request);
            assert!(model(&server).do_decide(&request).await.is_err());
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// The native model is the provider's decision model; a provider without
    /// one offers none.
    #[test]
    fn factory_is_explicit_and_preserves_the_provider_boundary() {
        let provider = crate::create_provider(
            "openai",
            PresetSettings {
                api_key: Some("key".to_string().into()),
                ..Default::default()
            },
        )
        .unwrap();
        let model = provider
            .decision_model("deployment-alias")
            .unwrap()
            .unwrap();
        assert_eq!(model.model_id(), "deployment-alias");
        assert_eq!(model.provider(), "openai");
        assert_eq!(
            model.supported_question_types(),
            DecisionQuestionType::LANGUAGE_MODEL
        );
        assert!(matches!(
            provider.decision_model(" "),
            Some(Err(AiMuxError::InvalidArgument { .. }))
        ));
        let other = crate::create_provider(
            "deepseek",
            PresetSettings {
                api_key: Some("key".to_string().into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(other.decision_model("any").is_none());
    }

    /// partial: `evaluates through the configured Responses API with strict structured output`; full port in src/openai/tests/evaluation.rs.
    /// `@ai-sdk/openai@4.0.83 src/openai-provider.ts:355-358`: the evaluation
    /// model decides through the Responses model as `"{name}.evaluation"`, with
    /// the structured output named `evaluation` (`src/openai-evaluation.test.ts:77`).
    #[tokio::test]
    async fn evaluation_model_decides_through_the_responses_api() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "resp_1",
                "object": "response",
                "created_at": 1_700_000_000,
                "status": "completed",
                "model": "gpt-6-luna",
                "output": [{
                    "id": "msg_1",
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "{\"q0\":0.75,\"q1\":\"c1\",\"q2\":1.5}",
                        "annotations": []
                    }]
                }],
                "usage": {"input_tokens": 30, "output_tokens": 5, "total_tokens": 35}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let model = provider(&server, "decision-secret").evaluation("gpt-6-luna");
        assert_eq!(model.provider(), "openai.evaluation");
        assert_eq!(model.model_id(), "gpt-6-luna");
        let result = model.do_decide(&options()).await.unwrap();
        assert_eq!(
            result.answers["urgent"],
            DecisionAnswer::Boolean { probability: 0.75 }
        );
        assert_eq!(
            result.answers["team"],
            DecisionAnswer::Choice {
                choice: "support".into(),
                probabilities: None,
            }
        );
        assert_eq!(
            result.usage,
            Some(DecisionUsage {
                input_tokens: Some(30),
                output_tokens: Some(5),
            })
        );
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(body["text"]["format"]["name"], "decision");
    }

    #[tokio::test]
    async fn malformed_image_answers_bound_error_context_but_preserve_wire_and_response_evidence() {
        use base64::Engine;

        let bytes = vec![42; 8192];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let server = MockServer::start().await;
        let raw =
            json!({"model":"gpt-6-luna","answers":[],"metadata":{"api_key":"response-secret"}});
        mount(&server, raw.clone()).await;
        let mut request = options();
        request.provider_options = Some(SharedProviderOptions::from([(
            "openai".into(),
            object(
                json!({"images": [{"data": encoded, "mediaType": "image/png", "detail": "low"}]}),
            ),
        )]));
        let error = model(&server).do_decide(&request).await.unwrap_err();
        let AiMuxError::ApiCall(error) = error else {
            panic!("expected contextual API error");
        };
        let data_url = format!("data:image/png;base64,{encoded}");
        assert_eq!(error.status_code, Some(200));
        assert!(!error.is_retryable);
        assert_eq!(
            error.request_body_values["input"][0]["content"][0]["image_url"],
            format!("[STRING {} bytes]", data_url.len())
        );
        assert_eq!(error.request_body_values["model"], "gpt-6-luna");
        assert_eq!(
            error.data.as_ref().unwrap()["metadata"]["api_key"],
            "[REDACTED]"
        );
        assert_eq!(
            serde_json::from_str::<Value>(error.response_body.as_ref().unwrap()).unwrap(),
            raw
        );
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls.len(), 1);
        let wire: Value = calls[0].body_json().unwrap();
        assert_eq!(wire["input"][0]["content"][0]["image_url"], data_url);
        assert_eq!(wire["input"][0]["content"][0]["detail"], "low");
    }

    #[tokio::test]
    async fn bad_media_and_duplicate_native_values_are_rejected_before_http() {
        let contract: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contract-tests/fixtures/decision-openai-full.json"
        )))
        .unwrap();
        let server = MockServer::start().await;
        for (pointer, value) in [
            ("/providerOptions/openai/images/0/data", json!("bad!")),
            ("/providerOptions/openai/images/0/detail", json!("unknown")),
            (
                "/providerOptions/openai/images/0/mediaType",
                json!("text/plain"),
            ),
            (
                "/providerOptions/openai/choiceValues/choice/text_true",
                json!(true),
            ),
            ("/questions/score/criteria/1/label", json!("low")),
        ] {
            let mut request = contract["options"].clone();
            *request.pointer_mut(pointer).unwrap() = value;
            let request = call_options_from_fixture(request);
            assert!(model(&server).do_decide(&request).await.is_err());
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn multimodal_v4_file_state_maps_to_input_image() {
        let server = MockServer::start().await;
        mount(&server, fixture()["response"].clone()).await;
        let mut request = options();
        request.state = vec![
            DecisionModelV4StatePart::text("Inspect package"),
            DecisionModelV4StatePart::File(aimux_provider::language_model_message::FilePart {
                data: aimux_provider::shared::FileData::Data {
                    data: aimux_provider::shared::FileBytes::Base64("iVBORw0KGgo=".into()),
                },
                media_type: "image/png".into(),
                filename: None,
                provider_options: Some(
                    serde_json::from_value(json!({ "openai": { "detail": "high" } })).unwrap(),
                ),
            }),
        ];
        model(&server).do_decide(&request).await.unwrap();
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(
            body["input"],
            json!([{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "Inspect package" },
                    { "type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo=", "detail": "high" }
                ]
            }])
        );
    }

    #[tokio::test]
    async fn missing_instructions_are_rejected_as_invalid_argument_before_http() {
        let server = MockServer::start().await;
        for question_id in ["urgent", "team", "severity"] {
            let mut request = options();
            match request.questions.get_mut(question_id).unwrap() {
                DecisionQuestion::Boolean { instructions, .. }
                | DecisionQuestion::Choice { instructions, .. }
                | DecisionQuestion::Score { instructions, .. }
                | DecisionQuestion::Box { instructions } => *instructions = None,
            }
            let err = model(&server).do_decide(&request).await.unwrap_err();
            assert!(
                matches!(err, AiMuxError::InvalidArgument { .. }),
                "{question_id}: {err:?}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn native_decisions_emit_warnings_for_max_output_tokens_and_reasoning() {
        let server = MockServer::start().await;
        mount(&server, fixture()["response"].clone()).await;
        let mut request = options();
        request.max_output_tokens = Some(64);
        request.reasoning = Some(aimux_provider::types::ReasoningEffort::Medium);
        let result = model(&server).do_decide(&request).await.unwrap();
        let features: Vec<&str> = result
            .warnings
            .iter()
            .filter_map(|w| match w {
                aimux_provider::shared::Warning::Unsupported { feature, .. } => {
                    Some(feature.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(features, vec!["maxOutputTokens", "reasoning"]);
    }
}

/// The native decision URL goes through the model's URL callback.
#[test]
fn native_decision_url_passes_endpoint_to_url_callback() {
    use crate::openai::config::{OpenAIModelConfig, OpenAIUrl};
    use aimux_provider_utils::provider_support::decision::DecisionEndpoint;
    use aimux_provider_utils::{Credential, ProviderHeaders};

    let mut config = OpenAIModelConfig::fixed(
        "openai".into(),
        "https://example.com/v1".into(),
        ProviderHeaders::bearer(Credential::None, Vec::new(), None),
        None,
        None,
    );
    config.url = OpenAIUrl::Base("https://example.com/decisions-host".into());
    assert_eq!(
        DecisionEndpoint::url(&config, "/decisions").unwrap(),
        "https://example.com/decisions-host/decisions"
    );
}
