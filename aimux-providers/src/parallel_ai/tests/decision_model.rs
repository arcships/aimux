//! Parallel Decisions model tests (`parallel-decision-model.ts` and
//! `parallel-decision-api.ts`).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use aimux_provider::AbortSignal;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionModelV4StatePart,
    DecisionQuestionType, DecisionUsage,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider::search_model::{SearchCallOptions, SearchModel};
use aimux_provider::types::{ReasoningEffort, Warning};
use aimux_provider_utils::Resolvable;

use crate::parallel_ai::{
    PARALLEL_SUPPORTED_QUESTION_TYPES, ParallelAiProvider, ParallelAiProviderSettings,
    ParallelDecisionModel, create_parallel_ai,
};
use crate::test_support::mock_fetch::{Canned, MockFetch};

fn fixture() -> Value {
    json!({
        "answers": {
            "department": {
                "type": "choice",
                "choice": "billing",
                "probabilities": { "billing": 0.8, "technical": 0.2 },
                "confidence": 0.7
            },
            "severity": {
                "type": "score",
                "score": 1.6,
                "probabilities": { "0": 0.1, "1": 0.2, "2": 0.7 },
                "legend": { "0": "Low", "1": "Medium", "2": "High" },
                "confidence": 0.55
            },
            "requestsRefund": {
                "type": "noul",
                "noul": 0.36
            }
        },
        "citations": [
            { "url": "https://example.com/a", "title": "A", "excerpts": ["first"] },
            { "url": "https://example.com/b", "title": null, "excerpts": [] },
            { "url": "https://example.com/c", "excerpts": ["only"] }
        ],
        "decision_id": "dec_123",
        "mode": "fast",
        "usage": { "input_tokens": 123, "output_tokens": 0 }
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

fn canned(body: &Value, status: u16) -> Canned {
    Canned {
        status,
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("x-request-id".into(), "req-test".into()),
        ],
        body: serde_json::to_vec(body).expect("response body is JSON"),
    }
}

fn setup(body: &Value, status: u16) -> (ParallelDecisionModel, ParallelAiProvider, Arc<MockFetch>) {
    let mock = MockFetch::new(vec![canned(body, status)]);
    let provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        base_url: Some("https://example.com/v1/".into()),
        headers: Some(HashMap::from([(
            "x-provider".to_string(),
            Some("configured".to_string()),
        )])),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.decision("fast");
    (model, provider, mock)
}

#[tokio::test]
async fn calls_decisions_with_all_three_question_types_and_maps_answers_and_metadata() {
    let body_fixture = fixture();
    let (model, provider, mock) = setup(&body_fixture, 200);
    let mut opts = call_options(options_json());
    opts.abort_signal = Some(AbortSignal::new());
    opts.headers = Some([("x-call".to_string(), "forwarded".to_string())].into());

    let trait_model = provider
        .decision_model("fast")
        .expect("parallel_ai provides decision models")
        .expect("model builds");
    assert_eq!(trait_model.provider(), "parallel.decision");
    assert_eq!(trait_model.model_id(), "fast");
    assert_eq!(trait_model.specification_version(), "v4");
    assert_eq!(
        trait_model.supported_question_types(),
        PARALLEL_SUPPORTED_QUESTION_TYPES
    );
    assert_eq!(
        trait_model.supported_question_types(),
        [
            DecisionQuestionType::Boolean,
            DecisionQuestionType::Choice,
            DecisionQuestionType::Score
        ]
    );

    let result = model.do_decide(&opts).await.expect("decision succeeds");
    assert_eq!(model.provider(), "parallel.decision");
    assert_eq!(model.model_id(), "fast");
    assert_eq!(
        serde_json::to_value(&result.answers).expect("answers serialize"),
        json!({
            "department": {
                "type": "choice",
                "choice": "billing",
                "probabilities": { "billing": 0.8, "technical": 0.2 }
            },
            "severity": {
                "type": "score",
                "score": 1.6,
                "probabilities": { "0": 0.1, "1": 0.2, "2": 0.7 }
            },
            "requestsRefund": {
                "type": "boolean",
                "probability": 0.36
            }
        })
    );
    assert_eq!(
        result.usage,
        Some(DecisionUsage {
            input_tokens: Some(123),
            output_tokens: Some(0),
        })
    );
    assert!(result.warnings.is_empty());
    let response = result.response.as_ref().expect("response info");
    assert_eq!(response.id.as_deref(), Some("dec_123"));
    assert_eq!(response.model_id.as_deref(), Some("fast"));
    assert_eq!(
        response.headers.as_ref().expect("headers")["x-request-id"],
        "req-test"
    );
    assert_eq!(response.body.as_ref(), Some(&body_fixture));
    assert_eq!(
        Value::Object(
            result
                .provider_metadata
                .as_ref()
                .expect("provider metadata")["parallel"]
                .clone()
        ),
        json!({
            "citations": [
                { "url": "https://example.com/a", "title": "A", "excerpts": ["first"] },
                { "url": "https://example.com/b", "title": null, "excerpts": [] },
                { "url": "https://example.com/c", "excerpts": ["only"] }
            ],
            "confidence": { "department": 0.7, "severity": 0.55 },
            "decisionId": "dec_123",
            "legend": { "severity": { "0": "Low", "1": "Medium", "2": "High" } },
            "mode": "fast"
        })
    );

    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].url, "https://example.com/v1/decisions");
    assert_eq!(seen[0].headers["x-api-key"], "test-key");
    assert_eq!(seen[0].headers["x-provider"], "configured");
    assert_eq!(seen[0].headers["x-call"], "forwarded");
    assert_eq!(
        seen[0].headers["user-agent"],
        "ai-sdk-parallel/3.0.26 ai-sdk-provider-utils/5.0.98"
    );
    assert_eq!(
        seen[0].json_body(),
        json!({
            "mode": "fast",
            "state": { "message": "A billing issue with a workaround." },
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
                    "type": "noul",
                    "instructions": "Is a refund requested?"
                }
            }
        })
    );
}

#[tokio::test]
async fn serializes_structured_questions_and_single_multi_and_empty_state() {
    let mock = MockFetch::new(vec![
        canned(&fixture(), 200),
        canned(&fixture(), 200),
        canned(&fixture(), 200),
    ]);
    let provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        base_url: Some("https://example.com/v1".into()),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.decision("fast");

    let mut opts = call_options(json!({
        "state": [{ "type": "text", "text": "hello" }],
        "questions": {
            "department": {
                "type": "choice",
                "instructions": { "task": "Pick a team" },
                "criteria": {
                    "billing": { "handles": ["payments"] },
                    "technical": null
                }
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
    model.do_decide(&opts).await.expect("single state");
    let body = mock.seen()[0].json_body();
    assert_eq!(body["state"], "hello");
    assert_eq!(
        body["questions"],
        json!({
            "department": {
                "type": "choice",
                "instructions": { "task": "Pick a team" },
                "criteria": {
                    "billing": { "handles": ["payments"] },
                    "technical": null
                }
            },
            "severity": {
                "type": "score",
                "instructions": "Rate severity",
                "criteria": [{ "level": "low" }, ["medium"], "high"]
            },
            "requestsRefund": {
                "type": "noul",
                "instructions": "Refund?",
                "criteria": {
                    "true": { "requests": "money back" },
                    "false": null
                }
            }
        })
    );

    opts.state = vec![
        DecisionModelV4StatePart::text("hello"),
        DecisionModelV4StatePart::json(json!({ "a": 1 })),
        DecisionModelV4StatePart::text("second"),
    ];
    model.do_decide(&opts).await.expect("multi state");
    assert_eq!(
        mock.seen()[1].json_body()["state"],
        json!(["hello", { "a": 1 }, "second"])
    );

    opts.state.clear();
    model.do_decide(&opts).await.expect("empty state");
    assert_eq!(mock.seen()[2].json_body()["state"], json!([]));
}

#[tokio::test]
async fn warns_about_generation_settings_and_unknown_provider_options_and_sends_include_excerpts() {
    let (model, _, mock) = setup(&fixture(), 200);
    let mut opts = call_options(options_json());
    opts.max_output_tokens = Some(100);
    opts.reasoning = Some(ReasoningEffort::High);
    opts.provider_options = Some(
        serde_json::from_value(json!({
            "parallel": {
                "includeExcerpts": false,
                "thinkingConfig": { "type": "enabled" },
                "cachedContent": "cache-id"
            }
        }))
        .expect("provider options"),
    );

    let result = model.do_decide(&opts).await.expect("decision succeeds");
    assert_eq!(
        result.warnings,
        vec![
            Warning::Unsupported {
                feature: "maxOutputTokens".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "reasoning".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "providerOptions.parallel.thinkingConfig".into(),
                details: None,
            },
            Warning::Unsupported {
                feature: "providerOptions.parallel.cachedContent".into(),
                details: None,
            },
        ]
    );
    let body = mock.seen()[0].json_body();
    assert_eq!(body["include_excerpts"], false);
    let mut keys: Vec<&str> = body
        .as_object()
        .expect("object body")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["include_excerpts", "mode", "questions", "state"]);
}

#[tokio::test]
async fn rejects_invalid_include_excerpts_provider_options_before_http() {
    for value in [json!("yes"), json!(null), json!(1)] {
        let (model, _, mock) = setup(&fixture(), 200);
        let mut opts = call_options(options_json());
        opts.provider_options = Some(
            serde_json::from_value(json!({ "parallel": { "includeExcerpts": value } }))
                .expect("provider options"),
        );
        let error = model
            .do_decide(&opts)
            .await
            .expect_err("invalid provider option");
        assert!(
            matches!(error, AiMuxError::InvalidArgument { .. }),
            "unexpected error: {error:?}"
        );
        assert!(mock.seen().is_empty());
    }
}

#[tokio::test]
async fn validates_questions_state_and_abort_before_http() {
    let (model, _, mock) = setup(&fixture(), 200);

    let mut empty = call_options(options_json());
    empty.questions.clear();
    assert!(matches!(
        model.do_decide(&empty).await,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    let questions: Map<String, Value> = (0..101)
        .map(|index| {
            (
                format!("q{index}"),
                json!({ "type": "boolean", "instructions": "ok?" }),
            )
        })
        .collect();
    let too_many = call_options(json!({
        "state": [{ "type": "text", "text": "x" }],
        "questions": Value::Object(questions)
    }));
    assert!(matches!(
        model.do_decide(&too_many).await,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    for id in ["bad name", "bad.name", "bad/name", "bad:name", ""] {
        let mut questions = Map::new();
        questions.insert(
            id.to_owned(),
            json!({ "type": "boolean", "instructions": "ok?" }),
        );
        let opts = call_options(json!({
            "state": [{ "type": "text", "text": "x" }],
            "questions": Value::Object(questions)
        }));
        assert!(
            matches!(
                model.do_decide(&opts).await,
                Err(AiMuxError::InvalidArgument { .. })
            ),
            "expected InvalidArgument for question id {id:?}"
        );
    }

    let box_opts = call_options(json!({
        "state": [{ "type": "text", "text": "photo" }],
        "questions": { "box": { "type": "box", "instructions": "Find a box" } }
    }));
    assert!(matches!(
        model.do_decide(&box_opts).await,
        Err(AiMuxError::UnsupportedFunctionality(_))
    ));

    let too_many_choices: Map<String, Value> = (0..256)
        .map(|index| (format!("c{index}"), Value::Null))
        .collect();
    let too_many_scores: Vec<Value> = (0..11).map(|_| json!("Level")).collect();
    let bad_questions = [
        json!({ "type": "choice", "instructions": "Choose", "criteria": { "only": null } }),
        json!({ "type": "choice", "instructions": "Choose", "criteria": Value::Object(too_many_choices) }),
        json!({ "type": "score", "instructions": "Rate", "criteria": ["One"] }),
        json!({ "type": "score", "instructions": "Rate", "criteria": too_many_scores }),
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

    let mut with_file = call_options(options_json());
    with_file.state = vec![DecisionModelV4StatePart::File(
        aimux_provider::language_model_message::FilePart {
            data: aimux_provider::shared::FileData::Data {
                data: aimux_provider::shared::FileBytes::Binary(vec![1, 2, 3]),
            },
            media_type: "image/png".into(),
            filename: None,
            provider_options: None,
        },
    )];
    assert!(matches!(
        model.do_decide(&with_file).await,
        Err(AiMuxError::UnsupportedFunctionality(_))
    ));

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
async fn maps_refusals_and_omits_absent_confidence_and_legend() {
    let refusal_body = json!({
        "answers": {
            "department": { "type": "refusal" },
            "severity": { "type": "refusal" },
            "requestsRefund": { "type": "refusal" }
        },
        "citations": [],
        "decision_id": "dec_refused",
        "mode": "fast",
        "usage": { "input_tokens": 0, "output_tokens": 0 }
    });
    let (model, _, _) = setup(&refusal_body, 200);
    let result = model
        .do_decide(&call_options(options_json()))
        .await
        .expect("refusals are preserved");
    assert_eq!(result.answers["department"], DecisionAnswer::Refusal);
    assert_eq!(result.answers["severity"], DecisionAnswer::Refusal);
    assert_eq!(result.answers["requestsRefund"], DecisionAnswer::Refusal);
    assert_eq!(
        Value::Object(
            result
                .provider_metadata
                .as_ref()
                .expect("provider metadata")["parallel"]
                .clone()
        ),
        json!({
            "citations": [],
            "confidence": {},
            "decisionId": "dec_refused",
            "legend": {},
            "mode": "fast"
        })
    );

    let mut body = fixture();
    body["answers"]["department"]
        .as_object_mut()
        .expect("answer object")
        .remove("confidence");
    body["answers"]["severity"]
        .as_object_mut()
        .expect("answer object")
        .remove("confidence");
    let (model, _, _) = setup(&body, 200);
    let result = model
        .do_decide(&call_options(options_json()))
        .await
        .expect("decision succeeds");
    let metadata = result
        .provider_metadata
        .as_ref()
        .expect("provider metadata")["parallel"]
        .clone();
    assert_eq!(metadata["confidence"], json!({}));
    assert_eq!(
        metadata["legend"],
        json!({ "severity": { "0": "Low", "1": "Medium", "2": "High" } })
    );
}

#[tokio::test]
async fn rejects_answer_set_mismatches_and_invalid_distributions() {
    let base = fixture();

    let mut missing = base.clone();
    missing["answers"]
        .as_object_mut()
        .expect("answers object")
        .remove("requestsRefund");
    let mut extra = base.clone();
    extra["answers"]["extra"] = json!({ "type": "refusal" });

    let mut wrong_type = base.clone();
    wrong_type["answers"]["requestsRefund"] = base["answers"]["department"].clone();

    let mut unknown_option = base.clone();
    unknown_option["answers"]["department"] = json!({
        "type": "choice",
        "choice": "unknown",
        "probabilities": { "billing": 0.8, "technical": 0.2 }
    });

    let mut bad_score_range = base.clone();
    bad_score_range["answers"]["severity"]["score"] = json!(3.0);

    let mut bad_sum = base.clone();
    bad_sum["answers"]["department"]["probabilities"] = json!({ "billing": 0.8, "technical": 0.3 });

    let mut not_max = base.clone();
    not_max["answers"]["department"]["choice"] = json!("billing");
    not_max["answers"]["department"]["probabilities"] = json!({ "billing": 0.4, "technical": 0.6 });

    for body in [
        missing,
        extra,
        wrong_type,
        unknown_option,
        bad_score_range,
        bad_sum,
        not_max,
    ] {
        let (model, _, _) = setup(&body, 200);
        let error = model
            .do_decide(&call_options(options_json()))
            .await
            .expect_err("invalid answers must fail");
        assert!(
            matches!(error, AiMuxError::InvalidResponseData { .. }),
            "expected InvalidResponseData for {body}, got {error:?}"
        );
    }
}

#[tokio::test]
async fn rejects_non_schema_responses_and_out_of_range_probabilities_as_api_errors() {
    let base = fixture();
    let mut bodies = Vec::new();

    for noul in [-0.1_f64, 1.1_f64] {
        let mut body = base.clone();
        body["answers"]["requestsRefund"] = json!({ "type": "noul", "noul": noul });
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["answers"]["requestsRefund"] = json!({ "type": "other" });
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["answers"]["severity"]
            .as_object_mut()
            .expect("answer object")
            .remove("legend");
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["answers"]["department"]["confidence"] = json!(1.5);
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["usage"] = json!({ "input_tokens": 10, "output_tokens": 1 });
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["usage"] = json!({ "input_tokens": -1, "output_tokens": 0 });
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body["usage"] = json!({ "input_tokens": 1.5, "output_tokens": 0 });
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body.as_object_mut().expect("object").remove("citations");
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body.as_object_mut().expect("object").remove("decision_id");
        bodies.push(body);
    }
    {
        let mut body = base.clone();
        body.as_object_mut().expect("object").remove("mode");
        bodies.push(body);
    }

    for body in bodies {
        let (model, _, _) = setup(&body, 200);
        let error = model
            .do_decide(&call_options(options_json()))
            .await
            .expect_err("response must fail schema decoding");
        assert!(
            matches!(error, AiMuxError::ApiCall(_)),
            "expected ApiCall for {body}, got {error:?}"
        );
    }
}

#[tokio::test]
async fn maps_error_bodies_with_message_and_falls_back_to_status_text() {
    let (model, _, _) = setup(&json!({ "error": { "message": "Unauthorized" } }), 401);
    let error = model
        .do_decide(&call_options(options_json()))
        .await
        .expect_err("401 fails");
    assert!(
        matches!(
            &error,
            AiMuxError::ApiCall(call) if call.status_code == Some(401) && call.message == "Unauthorized"
        ),
        "unexpected error: {error:?}"
    );

    let (model, _, _) = setup(&json!({ "message": "not the parallel envelope" }), 500);
    let error = model
        .do_decide(&call_options(options_json()))
        .await
        .expect_err("500 fails");
    assert!(
        matches!(
            &error,
            AiMuxError::ApiCall(call) if call.status_code == Some(500) && call.message == "Internal Server Error"
        ),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn default_provider_uses_upstream_base_url_and_keeps_search_working() {
    let mock = MockFetch::new(vec![
        canned(&fixture(), 200),
        Canned::json(&json!({
            "results": [{
                "url": "https://www.rust-lang.org",
                "title": "Rust",
                "excerpts": ["A language."]
            }]
        })),
    ]);
    let provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .expect("valid settings");

    provider
        .decision("fast")
        .do_decide(&call_options(options_json()))
        .await
        .expect("decision succeeds");
    provider
        .search_model()
        .do_search(&SearchCallOptions::new("rust"))
        .await
        .expect("search succeeds");

    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].url, "https://api.parallel.ai/v1/decisions");
    assert_eq!(seen[1].url, "https://api.parallel.ai/v1/search");
    assert_eq!(seen[0].headers["x-api-key"], "test-key");
    assert_eq!(
        seen[0].headers["user-agent"],
        "ai-sdk-parallel/3.0.26 ai-sdk-provider-utils/5.0.98"
    );
    assert_eq!(seen[1].headers["x-api-key"], "test-key");
}

#[tokio::test]
async fn custom_names_and_empty_model_ids_follow_the_provider_contract() {
    let provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        ..Default::default()
    })
    .expect("valid settings");
    assert_eq!(provider.decision("fast").provider(), "parallel.decision");
    let error = provider
        .decision_model("")
        .expect("decision model is offered")
        .err()
        .expect("empty model id fails");
    assert!(
        matches!(
            &error,
            AiMuxError::NoSuchModel { model_id, model_type }
                if model_id.is_empty() && model_type == "decisionModel"
        ),
        "unexpected error: {error:?}"
    );

    let custom = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("test-key".into())),
        name: Some("custom".into()),
        ..Default::default()
    })
    .expect("valid settings");
    assert_eq!(custom.decision("fast").provider(), "custom.decision");
}

#[tokio::test]
async fn custom_path_prefixed_base_urls_keep_explicit_search_and_decision_routes() {
    let search_mock = MockFetch::new(vec![Canned::json(&json!({
        "results": [{
            "url": "https://www.rust-lang.org",
            "title": "Rust",
            "excerpts": ["A language."]
        }]
    }))]);
    let search_provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("proxy-search-key".into())),
        base_url: Some("https://gateway.example/parallel/".into()),
        fetch: Some(search_mock.transport()),
        ..Default::default()
    })
    .expect("valid custom search base URL");

    search_provider
        .search_model()
        .do_search(&SearchCallOptions::new("rust"))
        .await
        .expect("search through path-prefixed proxy succeeds");

    let search_seen = search_mock.seen();
    assert_eq!(search_seen.len(), 1);
    assert_eq!(
        search_seen[0].url,
        "https://gateway.example/parallel/v1/search"
    );
    assert_eq!(search_seen[0].headers["x-api-key"], "proxy-search-key");

    let decision_mock = MockFetch::new(vec![canned(&fixture(), 200)]);
    let decision_provider = create_parallel_ai(ParallelAiProviderSettings {
        api_key: Some(Resolvable::Value("proxy-decision-key".into())),
        base_url: Some("https://gateway.example/parallel/v1/".into()),
        fetch: Some(decision_mock.transport()),
        ..Default::default()
    })
    .expect("valid custom decision API root");

    decision_provider
        .decision("fast")
        .do_decide(&call_options(options_json()))
        .await
        .expect("decision through custom API root succeeds");

    let decision_seen = decision_mock.seen();
    assert_eq!(decision_seen.len(), 1);
    assert_eq!(
        decision_seen[0].url,
        "https://gateway.example/parallel/v1/decisions"
    );
    assert_eq!(decision_seen[0].headers["x-api-key"], "proxy-decision-key");

    // Offline provider assembly preserves canonical default endpoints for both modalities.
    let offline_mock = MockFetch::new(vec![
        canned(&fixture(), 200),
        Canned::json(&json!({ "results": [] })),
    ]);
    let offline = crate::offline::create_offline_provider("parallel_ai", offline_mock.transport())
        .expect("offline parallel_ai provider");
    offline
        .decision_model("fast")
        .expect("decision modality")
        .expect("valid model")
        .do_decide(&call_options(options_json()))
        .await
        .expect("offline decision succeeds");
    offline
        .search_model("parallel-search")
        .expect("search modality")
        .expect("valid model")
        .do_search(&SearchCallOptions::new("rust"))
        .await
        .expect("offline search succeeds");
    let offline_seen = offline_mock.seen();
    assert_eq!(offline_seen.len(), 2);
    assert_eq!(offline_seen[0].url, "https://api.parallel.ai/v1/decisions");
    assert_eq!(offline_seen[1].url, "https://api.parallel.ai/v1/search");
}
