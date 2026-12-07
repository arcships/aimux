//! Synthetic contracts from official implementations, never presented as live recordings.
use aimux_provider::shared::SharedProviderOptions;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use aimux_core::decide::{DecideOptions, DecideResult, decide};
use aimux_core::recording::{self, RingRecorder};
use aimux_core::replay::{MockDecisionReplayModel, replay_decision_with_model};
use aimux_provider::decision_model::*;
use aimux_provider::{AbortSignal, AiMuxError, Provider};
use aimux_providers::{
    DecisionProbabilitySource, JevConfig, JevProvider, PresetSettings, create_provider,
};
use serde_json::{Value, json};
use serial_test::serial;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use aimux_providers::test_support::replay;

fn object(value: Value) -> serde_json::Map<String, Value> {
    value
        .as_object()
        .cloned()
        .expect("provider options must be an object")
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/runtime_decisions.json")).unwrap()
}
fn options() -> DecideOptions {
    serde_json::from_value(fixture()["options"].clone()).unwrap()
}
/// `providerMetadata.<provider>.probabilitySource`.
fn source(result: &DecideResult, provider: &str) -> DecisionProbabilitySource {
    result.provider_metadata.as_ref().unwrap()[provider]["probabilitySource"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}
fn runtime(provider: &str, api_key: Option<&str>, base_url: String) -> Arc<dyn Provider> {
    create_provider(
        provider,
        PresetSettings {
            api_key: api_key.map(|key| key.to_string().into()),
            base_url: Some(base_url),
            ..Default::default()
        },
    )
    .unwrap()
}
fn model(provider: &str, server: &MockServer) -> Arc<dyn DecisionModel> {
    runtime(
        provider,
        Some("runtime-secret"),
        format!("{}/v1", server.uri()),
    )
    .decision_model(if provider.starts_with("cloudflare") {
        "@cf/cloudflare/clef"
    } else {
        "served-decision"
    })
    .unwrap()
    .unwrap()
}
/// Rebuild from the caller's registry, which names the provider as recorded.
fn rebuild(
    record: &aimux_core::recording::ProviderRecord,
    provider: Arc<dyn Provider>,
) -> Result<Arc<dyn DecisionModel>, AiMuxError> {
    let registry = aimux_core::create_provider_registry(
        std::collections::BTreeMap::from([(record.provider_id.clone(), provider)]),
        Default::default(),
    );
    aimux_providers::rebuild_decision_provider(record, &registry)
}
struct Stop;
impl Drop for Stop {
    fn drop(&mut self) {
        recording::init_recording(None);
    }
}

async fn replay(
    provider: &str,
    server: &MockServer,
    request: DecideOptions,
    count: usize,
) -> DecideResult {
    let model = model(provider, server);
    let recorder = Arc::new(RingRecorder::new());
    recording::init_recording(Some(recorder.clone()));
    let _stop = Stop;
    let result = decide(model.as_ref(), request.clone()).await.unwrap();
    recording::init_recording(None);
    let recordings = recorder.completed();
    assert_eq!(recordings.len(), 1);
    assert_eq!(recordings[0].exchanges.len(), count);
    assert!(recordings[0].exchanges.iter().all(|e| e.attempt == 1));
    assert!(
        !serde_json::to_string(&recordings)
            .unwrap()
            .contains("runtime-secret")
    );
    let offline =
        MockDecisionReplayModel::new(provider, model.model_id(), recordings.clone()).unwrap();
    let replayed = decide(&offline, request).await.unwrap();
    assert_eq!(
        serde_json::to_value(&replayed.answers).unwrap(),
        serde_json::to_value(&result.answers).unwrap()
    );
    assert_eq!(replayed.provider_metadata, result.provider_metadata);
    let server = MockServer::start().await;
    replay::mount_recording(&server, &recordings[0]).await;
    let rebuilt = rebuild(
        &recordings[0].provider,
        runtime(provider, Some("new-key"), format!("{}/v1", server.uri())),
    )
    .unwrap();
    let again = replay_decision_with_model(&recordings[0], rebuilt.as_ref())
        .await
        .unwrap();
    assert_eq!(again.provider_metadata, result.provider_metadata);
    assert_eq!(
        serde_json::to_value(again.answers).unwrap(),
        serde_json::to_value(&result.answers).unwrap()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), count);
    result
}

#[tokio::test]
#[serial]
async fn official_systemone_providers_record_and_replay_their_own_routes() {
    for provider in [
        "ollama",
        "llamacpp",
        "localai",
        "laya",
        "vllm",
        "sglang",
        "cloudflare",
        "cloudflare_workers_ai",
    ] {
        let server = MockServer::start().await;
        let mut expected = fixture()["request"].clone();
        let mut response = fixture()["response"].clone();
        let endpoint = if provider.starts_with("cloudflare") {
            expected["model"] = json!("clef");
            response = json!({"success":true,"result":response,"errors":[],"messages":[]});
            "/run/@cf/cloudflare/clef"
        } else {
            "/v1/systemone"
        };
        Mock::given(method("POST"))
            .and(path(endpoint))
            .and(header("authorization", "Bearer runtime-secret"))
            .and(body_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(&response))
            .expect(1)
            .mount(&server)
            .await;
        let result = replay(provider, &server, options(), 1).await;
        assert_eq!(source(&result, provider), DecisionProbabilitySource::Native);
        assert_eq!(result.usage.input_tokens, Some(20));
        assert_eq!(result.response.model_id.as_deref(), Some("served-decision"));
        assert_eq!(result.response.body.unwrap(), response);
    }
}

#[tokio::test]
#[serial]
async fn media_is_native_per_runtime_and_recorded_for_replay() {
    let full: Value = serde_json::from_str(include_str!(
        "../../contract-tests/fixtures/decision-openai-full.json"
    ))
    .unwrap();
    let mut image = full["options"]["providerOptions"]["openai"]["images"][0].clone();
    image.as_object_mut().unwrap().remove("detail");
    for provider in [
        "ollama",
        "llamacpp",
        "localai",
        "vllm",
        "sglang",
        "cloudflare",
    ] {
        let server = MockServer::start().await;
        let mut request = options();
        request.provider_options = Some(SharedProviderOptions::from([(
            provider.into(),
            object(json!({"images": [image.clone()]})),
        )]));
        let mut expected = fixture()["request"].clone();
        let encoded = image["data"].as_str().unwrap();
        let data_url = format!("data:image/png;base64,{encoded}");
        expected["images"] = match provider {
            "ollama" => json!([encoded]),
            "sglang" => json!([{"url":data_url}]),
            _ => json!([data_url]),
        };
        let mut response = fixture()["response"].clone();
        if provider == "cloudflare" {
            expected["model"] = json!("clef");
            response = json!({"success":true,"result":response});
        }
        Mock::given(body_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server)
            .await;
        replay(provider, &server, request, 1).await;
    }
}

/// A decision answers every question (`ai@7.0.128
/// src/decide/validate-decision.ts:197-202`): a question vLLM skipped fails
/// the call; Laya's abstention keeps its prediction and is answer metadata.
#[tokio::test]
#[serial]
async fn conditional_skips_fail_and_abstention_is_answer_metadata() {
    for provider in ["vllm", "laya"] {
        let server = MockServer::start().await;
        let mut request = options();
        let mut response = fixture()["response"].clone();
        let mut expected = fixture()["request"].clone();
        if provider == "vllm" {
            request.provider_options = Some(SharedProviderOptions::from([(
                "vllm".into(),
                object(
                    json!({"samples":"auto","steps":4,"questions":{"severity":{"ask_if":{"team":["billing"]}}}}),
                ),
            )]));
            expected["samples"] = json!("auto");
            expected["steps"] = json!(4);
            expected["questions"]["severity"]["ask_if"] = json!({"team":["billing"]});
            response["answers"]["severity"] = Value::Null;
            response["diagnostics"] = json!({"skipped":{"severity":{"because":"team","was":"support","wanted":["billing"]}}});
        } else {
            request.provider_options = Some(SharedProviderOptions::from([(
                "laya".into(),
                object(json!({"min_confidence":0.8,"lang":"en"})),
            )]));
            expected["min_confidence"] = json!(0.8);
            expected["lang"] = json!("en");
            response["answers"]["severity"]["abstention"] = json!("abstained");
            response["answers"]["severity"]["action"] = json!({"handoff":0.9});
        }
        Mock::given(body_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server)
            .await;
        if provider == "vllm" {
            let AiMuxError::ApiCall(error) = decide(model(provider, &server).as_ref(), request)
                .await
                .unwrap_err()
            else {
                panic!("expected HTTP context");
            };
            assert_eq!(error.status_code, Some(200));
            assert!(
                error.message.contains("vllm skipped question \"severity\""),
                "{}",
                error.message
            );
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        } else {
            let result = replay(provider, &server, request, 1).await;
            assert!(matches!(
                result.answers["severity"],
                DecisionAnswer::Score { .. }
            ));
            assert_eq!(
                result.provider_metadata.unwrap()["laya"]["answers"]["severity"]["abstention"],
                "abstained"
            );
        }
    }
}

#[tokio::test]
#[serial]
async fn sglang_native_decisions_keeps_label_mass_separate_from_confidence() {
    let server = MockServer::start().await;
    let mut request = options();
    request.provider_options = Some(SharedProviderOptions::from([(
        "sglang".into(),
        object(
            json!({"protocol":"decisions","temperature":0.7,"return_prompt_token_ids":true,"prompt_format_version":1}),
        ),
    )]));
    let response = json!({"object":"decisions","model":"served-decision","prompt_format_version":1,"answers":{
        "urgent":{"type":"yes_no","probabilities":{"yes":0.75,"no":0.25},"label_mass":0.1},
        "team":{"type":"choice","choice":"support","probabilities":{"billing":0.25,"support":0.75},"label_mass":0.15,"prompt_token_ids":[1,2],"label_token_ids":[3,4]},
        "severity":{"type":"score","score":1.5,"probabilities":{"0":0.125,"1":0.25,"2":0.625},"label_mass":0.2}
    },"usage":{"prompt_tokens":20,"completion_tokens":0,"total_tokens":20}});
    Mock::given(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response.clone()))
        .mount(&server)
        .await;
    let result = replay("sglang", &server, request, 1).await;
    assert_eq!(
        source(&result, "sglang"),
        DecisionProbabilitySource::LogitScoring
    );
    // Label mass is not confidence: no per-answer metadata.
    assert!(
        result.provider_metadata.as_ref().unwrap()["sglang"]
            .get("answers")
            .is_none()
    );
    assert!(matches!(
        &result.answers["team"],
        DecisionAnswer::Choice { choice, .. } if choice == "support"
    ));
    assert_eq!(result.response.body.unwrap(), response);
    let wire: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(
        wire["questions"][0],
        json!({"id":"urgent","type":"yes_no","question":"Needs a response today?"})
    );
    assert_eq!(
        wire["questions"][1]["options"],
        json!([{"name":"billing","description":"Invoices"},{"name":"support"}])
    );
    assert_eq!(wire["temperature"], 0.7);
}

#[tokio::test]
#[serial]
async fn sglang_systemone_reports_the_actual_readout_source_through_replay() {
    for label_mass in [None, Some(0.0), Some(0.2)] {
        let server = MockServer::start().await;
        let mut response = fixture()["response"].clone();
        if let Some(mass) = label_mass {
            for answer in response["answers"].as_object_mut().unwrap().values_mut() {
                answer["x_label_mass"] = json!(mass);
            }
        }
        Mock::given(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&response))
            .mount(&server)
            .await;
        let result = replay("sglang", &server, options(), 1).await;
        assert_eq!(
            source(&result, "sglang"),
            if label_mass.is_some() {
                DecisionProbabilitySource::LogitScoring
            } else {
                DecisionProbabilitySource::Native
            }
        );
        assert_eq!(
            result.provider_metadata.as_ref().unwrap()["sglang"]["answers"]["team"]["confidence"],
            response["answers"]["team"]["confidence"]
        );
        assert_eq!(result.response.body.unwrap(), response);
    }
}

fn scoring_options(provider: &str) -> DecideOptions {
    let mut request = options();
    request.provider_options = Some(SharedProviderOptions::from([(
        provider.into(),
        object(
            json!({"protocol":if provider=="sglang" {"score"} else {"generative_scoring"},"modelRevision":"weights-commit","tokenizerRevision":"tokenizer-commit","promptFormatVersion":"test-v1","encoded":{
                "urgent":{"promptTokenIds":[11,12],"labelTokenIds":[1,2]},
                "team":{"promptTokenIds":[21,22],"labelTokenIds":[3,4]},
                "severity":{"promptTokenIds":[31,32],"labelTokenIds":[5,6,7]}
            }}),
        ),
    )]));
    request
}

#[tokio::test]
#[serial]
async fn explicit_scoring_preserves_every_exchange_usage_and_replays() {
    for provider in ["sglang", "vllm"] {
        let server = MockServer::start().await;
        if provider == "sglang" {
            Mock::given(path("/v1/score")).and(body_json(json!({"model":"served-decision","query":[],"items":[[11,12],[21,22],[31,32]],"label_token_ids":[[1,2],[3,4],[5,6,7]],"apply_softmax":true,"temperature":1.0,"return_token_logprobs":true})))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"model":"served-decision","scores":[[0.75,0.25],[0.25,0.75],[0.125,0.25,0.625]],"token_logprobs":[[-1.0,-2.0],[-2.0,-1.0],[-3.0,-2.0,-1.0]],"usage":{"prompt_tokens":20,"completion_tokens":0}}))).mount(&server).await;
        } else {
            Mock::given(path("/generative_scoring")).respond_with(|request:&Request| {
                let body:Value=request.body_json().unwrap();
                assert_eq!(body["add_special_tokens"],false); assert_eq!(body["apply_softmax"],true);assert_eq!(body["query"],json!([]));
                let index=body["label_token_ids"][0].as_u64().unwrap() as usize;
                let score=[0.0,0.75,0.25,0.25,0.75,0.125,0.25,0.625][index];
                ResponseTemplate::new(200).set_body_json(json!({"model":"served-decision","data":[{"index":0,"score":score}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}))
            }).mount(&server).await;
        }
        let result = replay(
            provider,
            &server,
            scoring_options(provider),
            if provider == "sglang" { 1 } else { 7 },
        )
        .await;
        assert!(matches!(
            result.answers["severity"],
            DecisionAnswer::Score { score, .. } if score == 1.5
        ));
        assert_eq!(
            source(&result, provider),
            DecisionProbabilitySource::LogitScoring
        );
        if provider == "vllm" {
            assert_eq!(result.usage.input_tokens, Some(14));
            assert_eq!(result.usage.output_tokens, Some(7));
        }
    }
}

#[tokio::test]
#[serial]
async fn malformed_native_answers_keep_http_context_and_never_fall_back() {
    for provider in [
        "ollama",
        "llamacpp",
        "localai",
        "laya",
        "vllm",
        "sglang",
        "cloudflare",
    ] {
        let server = MockServer::start().await;
        let mut response = fixture()["response"].clone();
        response["answers"]["team"]["probabilities"]["support"] = json!(0.3);
        if provider == "cloudflare" {
            response = json!({"success":true,"result":response});
        }
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server)
            .await;
        assert!(matches!(
            decide(model(provider, &server).as_ref(), options()).await,
            Err(AiMuxError::ApiCall(_))
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
#[serial]
async fn decision_conversion_errors_use_transport_redaction_without_changing_wire_requests() {
    for provider in ["sglang", "jev"] {
        for failure in ["schema", "semantic", "http"] {
            let server = MockServer::start().await;
            let mut response = match failure {
                "schema" => json!({"unexpected":true}),
                "http" => json!({"error":{"message":"bad request","code":"invalid_request"}}),
                _ => {
                    let mut response = fixture()["response"].clone();
                    response["answers"]["team"]["probabilities"]["support"] = json!(0.3);
                    response
                }
            };
            response["metadata"] = json!({"api_key":"response-secret","large":"界".repeat(30_000)});
            let status = if failure == "http" { 400 } else { 200 };
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("x-request-id", "review-request")
                        .insert_header("set-cookie", "session=secret")
                        .set_body_json(&response),
                )
                .expect(1)
                .mount(&server)
                .await;
            let model = if provider == "jev" {
                JevProvider::new(JevConfig::new("dummy").with_endpoint(format!(
                    "{}/v1/systemone?api_key=query-secret",
                    server.uri()
                )))
                .decision_model("served-decision")
                .unwrap()
                .unwrap()
            } else {
                model(provider, &server)
            };
            let mut request = options();
            request.state = serde_json::from_value(json!({
                "api_key":"request-secret",
                "nested":[{"accessToken":"nested-secret","Authorization":"auth-secret"}],
                "large":"x".repeat(5000),
                "message":"route this ticket"
            }))
            .unwrap();
            let error = decide(model.as_ref(), request.clone()).await.unwrap_err();
            let AiMuxError::ApiCall(error) = error else {
                panic!("expected contextual API error");
            };
            assert_eq!(error.status_code, Some(status));
            assert!(!error.is_retryable);
            assert_eq!(error.url, format!("{}/v1/systemone", server.uri()));
            let state = &error.request_body_values["state"];
            assert_eq!(state["api_key"], "[REDACTED]");
            assert_eq!(state["nested"][0]["accessToken"], "[REDACTED]");
            assert_eq!(state["nested"][0]["Authorization"], "[REDACTED]");
            assert_eq!(state["large"], "[STRING 5000 bytes]");
            assert_eq!(state["message"], "route this ticket");
            assert_eq!(error.request_body_values["model"], "served-decision");
            assert_eq!(
                error.response_headers.as_ref().unwrap()["x-request-id"],
                "review-request"
            );
            assert_eq!(
                error.response_headers.as_ref().unwrap()["set-cookie"],
                "[REDACTED]"
            );
            // Jev's schema failure is already handled by the typed transport parser.
            if failure != "schema" || provider != "jev" {
                let data = error.data.as_ref().unwrap();
                assert_eq!(data["metadata"]["api_key"], "[REDACTED]");
                assert_eq!(data["metadata"]["large"], "[STRING 90000 bytes]");
                let raw_body = error.response_body.as_ref().unwrap();
                assert!(raw_body.ends_with("…(truncated)"));
                assert!(raw_body.len() <= 64 * 1024 + "…(truncated)".len());
            }
            let calls = server.received_requests().await.unwrap();
            assert_eq!(calls.len(), 1);
            let wire: Value = calls[0].body_json().unwrap();
            assert_eq!(wire["state"], serde_json::to_value(&request.state).unwrap());
            if provider == "jev" {
                assert_eq!(calls[0].url.query(), Some("api_key=query-secret"));
            }
        }
    }
}

#[tokio::test]
#[serial]
async fn unsupported_fields_and_bad_encodings_fail_before_http() {
    let server = MockServer::start().await;
    for provider in ["sglang", "vllm"] {
        for mutation in [0, 1, 2, 3] {
            let mut request = scoring_options(provider);
            let opts = request
                .provider_options
                .as_mut()
                .unwrap()
                .get_mut(provider)
                .unwrap();
            match mutation {
                0 => opts["encoded"]["urgent"]["labelTokenIds"] = json!([1, 1]),
                1 => {
                    opts["encoded"].as_object_mut().unwrap().remove("team");
                }
                2 => opts["tokenizerRevision"] = json!(""),
                _ => opts["encoded"]["severity"]["promptTokenIds"] = json!([]),
            }
            assert!(matches!(
                decide(model(provider, &server).as_ref(), request).await,
                Err(AiMuxError::InvalidArgument { .. })
            ));
        }
    }
    let mut request = options();
    request.provider_options = Some(SharedProviderOptions::from([(
        "ollama".into(),
        object(json!({"temperature":0.7})),
    )]));
    assert!(
        decide(model("ollama", &server).as_ref(), request)
            .await
            .is_err()
    );
    let mut request = options();
    request.provider_options = Some(SharedProviderOptions::from([(
        "vllm".into(),
        object(json!({"ask":["urgent"]})),
    )]));
    assert!(
        decide(model("vllm", &server).as_ref(), request)
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn retry_and_cancellation_use_shared_transport() {
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let responder = calls.clone();
    Mock::given(path("/v1/systemone"))
        .respond_with(move |_: &Request| {
            if responder.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "0")
                    .set_body_json(json!({"error":{"message":"busy"}}))
            } else {
                ResponseTemplate::new(200).set_body_json(&fixture()["response"])
            }
        })
        .mount(&server)
        .await;
    let mut request = options();
    request.max_retries = Some(1);
    decide(model("ollama", &server).as_ref(), request)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let delayed = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_json(&fixture()["response"]),
        )
        .mount(&delayed)
        .await;
    let controller = AbortSignal::new();
    let mut request = options();
    request.abort_signal = Some(controller.clone());
    let model = model("localai", &delayed);
    let (result, ()) = tokio::join!(decide(model.as_ref(), request), async {
        tokio::time::sleep(Duration::from_millis(40)).await;
        controller.abort();
    });
    assert!(matches!(result, Err(AiMuxError::Aborted(_))));
}

#[test]
fn local_presets_record_identity_and_rebuild_from_the_registry() {
    for provider in ["ollama", "llamacpp", "localai", "laya", "sglang", "vllm"] {
        let handle = runtime(provider, None, "http://127.0.0.1:1/v1".into());
        let model = handle.decision_model("served-alias").unwrap().unwrap();
        assert_eq!(model.provider(), provider);
        let record =
            aimux_core::recording::ProviderRecord::from_model(model.provider(), model.model_id());
        assert_eq!(record.provider_id, provider);
        let rebuilt = rebuild(&record, handle.clone()).unwrap();
        assert_eq!(rebuilt.provider(), provider);
        // Another runtime registered under the recorded name is refused.
        let other = if provider == "vllm" { "sglang" } else { "vllm" };
        assert!(
            rebuild(
                &record,
                runtime(other, None, "http://127.0.0.1:1/v1".into())
            )
            .is_err()
        );
    }
    // ai@7.0.128 src/decide/decision-provider.ts:7-11: not offered.
    assert!(
        runtime("deepseek", Some("key"), "http://127.0.0.1:1/v1".into())
            .decision_model("any")
            .is_none()
    );
}

#[tokio::test]
#[serial]
async fn local_runtime_key_is_read_from_its_optional_variable() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&fixture()["response"]))
        .mount(&server)
        .await;
    let base_url = format!("{}/v1", server.uri());
    // SAFETY: serial test; no other thread reads the environment meanwhile.
    unsafe { std::env::remove_var("VLLM_API_KEY") };
    let model = runtime("vllm", None, base_url.clone())
        .decision_model("served-decision")
        .unwrap()
        .unwrap();
    decide(model.as_ref(), options()).await.unwrap();
    // SAFETY: as above.
    unsafe { std::env::set_var("VLLM_API_KEY", "from-env") };
    decide(model.as_ref(), options()).await.unwrap();
    // SAFETY: as above.
    unsafe { std::env::remove_var("VLLM_API_KEY") };
    let requests = server.received_requests().await.unwrap();
    assert!(requests[0].headers.get("authorization").is_none());
    assert_eq!(requests[1].headers["authorization"], "Bearer from-env");
}

#[tokio::test]
#[serial]
async fn scoring_rejects_wrong_dimensions_and_inconsistent_probabilities() {
    for scores in [
        json!([[0.75, 0.25]]),
        json!([[0.75, 0.25], [0.25], [0.125, 0.25, 0.625]]),
        json!([[0.75, 0.75], [0.25, 0.75], [0.125, 0.25, 0.625]]),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/v1/score"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"model":"served-decision","scores":scores})),
            )
            .mount(&server)
            .await;
        assert!(matches!(
            decide(model("sglang", &server).as_ref(), scoring_options("sglang")).await,
            Err(AiMuxError::ApiCall(_))
        ));
    }
    let server = MockServer::start().await;
    Mock::given(path("/generative_scoring"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"model":"served-decision","data":[{"index":0,"score":0.9}]})),
        )
        .mount(&server)
        .await;
    assert!(matches!(
        decide(model("vllm", &server).as_ref(), scoring_options("vllm")).await,
        Err(AiMuxError::InvalidResponseData { .. })
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
}

#[tokio::test]
#[serial]
async fn runtime_errors_preserve_native_message_code_and_status() {
    for (provider, body, message) in [
        (
            "ollama",
            json!({"error":"missing decision model"}),
            "missing decision model",
        ),
        (
            "laya",
            json!({"detail":"unsupported checkpoint"}),
            "unsupported checkpoint",
        ),
        (
            "cloudflare",
            json!({"success":false,"errors":[{"code":1234,"message":"wrong model"}]}),
            "wrong model",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(body))
            .mount(&server)
            .await;
        let AiMuxError::ApiCall(error) = decide(model(provider, &server).as_ref(), options())
            .await
            .unwrap_err()
        else {
            panic!("expected native API error")
        };
        assert_eq!(error.status_code, Some(400));
        assert_eq!(error.message, message);
        assert!(!error.is_retryable);
        if provider == "cloudflare" {
            assert_eq!(error.provider_code.as_deref(), Some("1234"));
        }
    }
}

/// Each runtime's criteria, question and image limits are checked before
/// any request (they were the model's capabilities before
/// `DecisionModelV4`, which has none).
#[tokio::test]
#[serial]
async fn runtime_limits_are_checked_before_http() {
    let server = MockServer::start().await;
    let image = json!({"data": "iVBORw0KGgo=", "mediaType": "image/png"});
    let with_images = |provider: &str, count: usize| {
        let mut request = options();
        request.provider_options = Some(SharedProviderOptions::from([(
            provider.into(),
            object(json!({"images": vec![image.clone(); count]})),
        )]));
        request
    };
    let with_choices = |count: usize| {
        let mut request = options();
        if let Some(DecisionQuestion::Choice { criteria, .. }) = request.questions.get_mut("team") {
            *criteria = (0..count).map(|i| (format!("team{i}"), None)).collect();
        }
        request
    };
    let with_levels = |count: usize| {
        let mut request = options();
        if let Some(DecisionQuestion::Score { criteria, .. }) =
            request.questions.get_mut("severity")
        {
            *criteria = (0..count)
                .map(|i| Some(format!("level{i}").into()))
                .collect();
        }
        request
    };
    let mut many_questions = options();
    for i in 0..62 {
        many_questions.questions.insert(
            format!("extra{i}"),
            DecisionQuestion::Boolean {
                instructions: Some("Urgent?".into()),
                criteria: None,
            },
        );
    }
    for (provider, request, unsupported) in [
        ("laya", with_images("laya", 1), true),
        ("localai", with_images("localai", 9), false),
        ("cloudflare", with_images("cloudflare", 5), false),
        ("ollama", many_questions.clone(), false),
        ("cloudflare", many_questions, false),
        ("ollama", with_choices(1), false),
        ("laya", with_choices(101), false),
        ("cloudflare", with_choices(256), false),
        ("laya", with_levels(33), false),
        ("llamacpp", with_levels(11), false),
    ] {
        let error = decide(model(provider, &server).as_ref(), request)
            .await
            .unwrap_err();
        if unsupported {
            assert!(
                matches!(error, AiMuxError::UnsupportedFunctionality(_)),
                "{error:?}"
            );
        } else {
            assert!(
                matches!(error, AiMuxError::InvalidArgument { .. }),
                "{provider}: {error:?}"
            );
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
