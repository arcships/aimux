use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use aimux_devtools::recording::RecordingError;
use aimux_devtools::replay::ReplayError;
use aimux_ops::envelope::{BindingError, ErrorDomain, ErrorEnvelope, OpsError, ProtocolError};
use aimux_ops::handle::HandleKind;
use aimux_provider::error::{AiMuxError, ApiCallError, RetryError, RetryErrorReason};
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../contract-tests/ops/errors")
        .join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

const AIMUX: &[&str] = &[
    "other",
    "json-parse",
    "invalid-response-data",
    "tool-call-not-found-for-approval",
    "invalid-argument",
    "invalid-prompt",
    "missing-tool-results",
    "token-expired",
    "unsupported-functionality",
    "no-such-model",
    "no-such-provider",
    "api-call",
    "timeout",
    "aborted",
    "retry",
    "no-such-tool",
    "invalid-tool-input",
    "tool-call-repair",
    "no-output-generated",
    "load-api-key",
    "load-setting",
    "tool-choice-violation",
    "type-validation",
];

fn recording_errors() -> Vec<(&'static str, OpsError)> {
    vec![
        (
            "recording-init",
            RecordingError::Init {
                path: "recordings/session.jsonl".into(),
                source: std::io::Error::other("permission denied"),
            }
            .into(),
        ),
        (
            "recording-open-file",
            RecordingError::OpenFile {
                path: "recordings/session.jsonl".into(),
                source: std::io::Error::other("permission denied"),
            }
            .into(),
        ),
        (
            "recording-spawn",
            RecordingError::Spawn {
                source: std::io::Error::other("thread limit"),
            }
            .into(),
        ),
        ("recording-writer-gone", RecordingError::WriterGone.into()),
        (
            "recording-flush-timeout",
            RecordingError::FlushTimeout.into(),
        ),
        (
            "recording-write",
            RecordingError::Write("disk full".into()).into(),
        ),
        (
            "recording-unsupported-recording-schema",
            ReplayError::UnsupportedRecordingSchema { found: 2 }.into(),
        ),
        (
            "recording-invalid-fixture",
            ReplayError::InvalidFixture {
                line: 1,
                message: "missing field `schema`".into(),
            }
            .into(),
        ),
        (
            "recording-replay-not-possible",
            ReplayError::ReplayNotPossible {
                reasons: vec!["exchange:0.1.1:truncated".into()],
            }
            .into(),
        ),
        (
            "recording-offline-construction-unavailable",
            ReplayError::OfflineConstructionUnavailable {
                provider: "amazon_bedrock".into(),
            }
            .into(),
        ),
        (
            "recording-replay-miss",
            ReplayError::ReplayMiss {
                summary: "POST /v1/chat/completions: body differs".into(),
            }
            .into(),
        ),
        (
            "recording-replay-ambiguous",
            ReplayError::ReplayAmbiguous {
                exchange_ids: vec!["0.1.1".into(), "1.1.1".into()],
            }
            .into(),
        ),
        (
            "recording-replay-out-of-order",
            ReplayError::ReplayOutOfOrder {
                exchange_id: "0.1.1".into(),
            }
            .into(),
        ),
        (
            "recording-replay-unused-exchange",
            ReplayError::ReplayUnusedExchange {
                exchange_ids: vec!["0.1.2".into()],
            }
            .into(),
        ),
        (
            "recording-replay-cancelled",
            ReplayError::ReplayCancelled.into(),
        ),
        (
            "recording-replay-resource-limit",
            ReplayError::ReplayResourceLimit {
                what: "line exceeded 8388608 bytes".into(),
            }
            .into(),
        ),
        (
            "recording-replay-beyond-recording",
            ReplayError::ReplayBeyondRecording {
                exchange_id: "0.1.1".into(),
            }
            .into(),
        ),
    ]
}

fn binding_errors() -> Vec<(&'static str, OpsError)> {
    vec![
        (
            "binding-null-pointer",
            BindingError::NullPointer {
                argument: "params_json",
            }
            .into(),
        ),
        (
            "binding-invalid-utf8",
            BindingError::InvalidUtf8 { argument: "op" }.into(),
        ),
        (
            "binding-invalid-wire-json",
            BindingError::InvalidWireJson {
                argument: "params_json".into(),
                message: "expected object".into(),
                cause: Some("expected object".into()),
            }
            .into(),
        ),
        (
            "binding-invalid-handle",
            BindingError::InvalidHandle {
                expected: vec![HandleKind::Language, HandleKind::Embedding],
                actual: Some(HandleKind::Provider),
            }
            .into(),
        ),
        ("binding-reentrant-call", BindingError::ReentrantCall.into()),
        (
            "binding-result-serialization",
            BindingError::ResultSerialization {
                message: "invalid result".into(),
                cause: None,
            }
            .into(),
        ),
        (
            "binding-callback-failure",
            BindingError::CallbackFailure("callback stopped".into()).into(),
        ),
    ]
}

fn protocol_errors() -> Vec<(&'static str, OpsError)> {
    vec![
        (
            "protocol-invalid-op",
            ProtocolError::InvalidOp("missing.op".into()).into(),
        ),
        (
            "protocol-invalid-params",
            ProtocolError::invalid_params("expected object").into(),
        ),
        (
            "protocol-unsupported-ops-version",
            ProtocolError::UnsupportedOpsVersion("2.0".into()).into(),
        ),
        (
            "protocol-concurrent-consumer",
            ProtocolError::ConcurrentConsumer.into(),
        ),
        (
            "protocol-invalid-state",
            ProtocolError::InvalidState("already finished".into()).into(),
        ),
        (
            "protocol-resource-limit",
            ProtocolError::ResourceLimit("input queue full".into()).into(),
        ),
        (
            "protocol-handle-exhausted",
            ProtocolError::HandleExhausted.into(),
        ),
    ]
}

fn assert_golden(name: &str, error: OpsError) {
    let expected = fixture(name);
    let envelope = error.envelope();
    assert_eq!(serde_json::to_value(&envelope).unwrap(), expected, "{name}");
    assert_eq!(error.code(), envelope.code, "{name}");
    let decoded: ErrorEnvelope = serde_json::from_value(expected.clone()).unwrap();
    assert_eq!(decoded, envelope, "{name}");
    assert_eq!(serde_json::to_value(decoded).unwrap(), expected, "{name}");
    assert!(expected.get("retryable").is_none(), "{name}");
    assert!(expected["error"].get("type").is_none(), "{name}");
    assert!(expected["error"]["name"].is_string(), "{name}");
}

#[test]
fn every_aimux_variant_matches_golden_and_round_trips() {
    for slug in AIMUX {
        let name = format!("aimux-{slug}");
        let error: AiMuxError = serde_json::from_value(fixture(&name)["error"].clone()).unwrap();
        assert_golden(&name, error.into());
    }
}

#[test]
fn every_recording_variant_matches_golden_and_round_trips() {
    for (name, error) in recording_errors() {
        assert_golden(name, error);
    }
}

#[test]
fn every_binding_variant_matches_golden_and_round_trips() {
    for (name, error) in binding_errors() {
        assert_golden(name, error);
    }
}

#[test]
fn every_protocol_variant_matches_golden_and_round_trips() {
    for (name, error) in protocol_errors() {
        assert_golden(name, error);
    }
}

#[test]
fn codes_preserve_existing_groups_and_have_disjoint_ranges() {
    let mut codes: BTreeMap<i32, BTreeSet<String>> = BTreeMap::new();
    for slug in AIMUX {
        let expected = fixture(&format!("aimux-{slug}"));
        let error: AiMuxError = serde_json::from_value(expected["error"].clone()).unwrap();
        let error = OpsError::from(error);
        assert!((1..=20).contains(&error.code()));
        assert_ne!(error.code(), 4, "retired code must stay unused");
        codes
            .entry(error.code())
            .or_default()
            .insert((*slug).into());
    }
    assert_eq!(codes.len(), 19);
    let aliases: BTreeMap<_, _> = codes
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .collect();
    assert_eq!(
        aliases,
        BTreeMap::from([
            (
                3,
                BTreeSet::from([
                    "invalid-response-data".into(),
                    "tool-call-not-found-for-approval".into(),
                    "tool-choice-violation".into(),
                    "type-validation".into(),
                ])
            ),
            (
                6,
                BTreeSet::from(["invalid-prompt".into(), "missing-tool-results".into()])
            ),
        ])
    );
    for (errors, range) in [
        (recording_errors(), 100..=116),
        (binding_errors(), 200..=206),
        (protocol_errors(), 300..=306),
    ] {
        let mut seen = BTreeSet::new();
        for (name, error) in errors {
            assert!(range.contains(&error.code()), "{name}");
            assert!(seen.insert(error.code()), "duplicate code for {name}");
        }
        assert_eq!(seen, range.collect());
    }
}

#[test]
fn unknown_variants_and_nested_nulls_survive_without_reclassification() {
    for kind in ["aimux", "recording", "binding", "protocol"] {
        let mut expected = fixture("unknown-aimux");
        expected["kind"] = json!(kind);
        let envelope: ErrorEnvelope = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(envelope.code, 21);
        assert_eq!(envelope.error["name"], "AI_FutureError");
        assert!(envelope.error["providerData"]["explicitNull"].is_null());
        assert_eq!(serde_json::to_value(envelope).unwrap(), expected);
    }
}

fn api(headers: &[(&str, &str)]) -> ApiCallError {
    ApiCallError {
        response_headers: Some(
            headers
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<HashMap<_, _>>(),
        ),
        is_retryable: true,
        ..ApiCallError::new("retry later", "https://example.test/v1", json!({}))
    }
}

#[test]
fn optional_payload_fields_distinguish_absent_and_explicit_null() {
    let absent = OpsError::from(AiMuxError::ApiCall(Box::new(ApiCallError::new(
        "reset",
        "https://example.test/v1",
        Value::Null,
    ))))
    .envelope();
    let mut api = ApiCallError::new("reset", "https://example.test/v1", Value::Null);
    api.data = Some(Value::Null);
    let explicit_null = OpsError::from(AiMuxError::ApiCall(Box::new(api))).envelope();
    assert!(absent.error.get("data").is_none());
    assert_eq!(explicit_null.error.get("data"), Some(&Value::Null));
    for envelope in [absent, explicit_null] {
        for key in [
            "statusCode",
            "providerCode",
            "responseBody",
            "responseHeaders",
        ] {
            assert!(envelope.error.get(key).is_none(), "{key}");
        }
        let wire = serde_json::to_value(&envelope).unwrap();
        let decoded: ErrorEnvelope = serde_json::from_value(wire).unwrap();
        assert_eq!(decoded, envelope);
    }
}

/// A serializer or parser failure keeps its error as the payload's `cause`.
#[test]
fn serde_failures_keep_their_error_as_cause() {
    let error = serde_json::from_str::<Value>("{").unwrap_err();
    let text = error.to_string();
    let envelope = OpsError::from(BindingError::result_serialization(&error)).envelope();
    assert_eq!(envelope.error["message"], text.as_str());
    assert_eq!(envelope.error["cause"], json!({ "message": text }));
    let envelope = OpsError::from(ProtocolError::invalid_params("bad")).envelope();
    assert!(envelope.error.get("cause").is_none());
}

/// The Rust `source()` chain runs through the binding and protocol domains to
/// the same error the payload's `cause` carries.
#[test]
fn binding_and_protocol_sources_are_their_cause() {
    use std::error::Error as _;
    let error = serde_json::from_str::<Value>("{").unwrap_err();
    let text = error.to_string();
    let binding = OpsError::from(BindingError::result_serialization(&error));
    let source = binding.source().and_then(|domain| domain.source()).unwrap();
    assert_eq!(source.to_string(), text);
    let protocol = OpsError::from(ProtocolError::InvalidParams {
        message: "bad".into(),
        cause: Some(aimux_provider::SourceError::new(&error)),
    });
    let source = protocol
        .source()
        .and_then(|domain| domain.source())
        .unwrap();
    assert_eq!(source.to_string(), text);
    let plain = OpsError::from(ProtocolError::invalid_params("bad"));
    assert!(plain.source().unwrap().source().is_none());
}

#[test]
fn invalid_handle_without_actual_kind_omits_the_field() {
    let error = OpsError::from(BindingError::InvalidHandle {
        expected: vec![HandleKind::Language],
        actual: None,
    })
    .envelope();
    assert_eq!(error.kind, ErrorDomain::Binding);
    assert_eq!(error.code, 203);
    assert_eq!(
        error.error,
        json!({"name":"InvalidHandle", "expected":["Language"]})
    );
}

#[test]
fn envelope_carries_response_headers_but_no_derived_retry_hint() {
    let attempt = AiMuxError::ApiCall(Box::new(api(&[("retry-after-ms", "1500")])));
    for error in [
        attempt.clone(),
        AiMuxError::Retry(RetryError {
            reason: RetryErrorReason::MaxRetriesExceeded,
            errors: vec![attempt.clone()],
        }),
        AiMuxError::ToolCallRepair {
            original_error: Box::new(attempt),
            cause: Box::new(AiMuxError::other("repair failed")),
        },
        AiMuxError::Timeout("timeout".into()),
        AiMuxError::Aborted("aborted".into()),
    ] {
        let payload = serde_json::to_value(&error).unwrap();
        let envelope = OpsError::from(error).envelope();
        assert_eq!(envelope.error, payload);
        let wire = serde_json::to_value(envelope).unwrap();
        let mut keys: Vec<_> = wire.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["code", "error", "kind", "message"]);
    }
    let direct = OpsError::from(AiMuxError::ApiCall(Box::new(api(&[(
        "retry-after-ms",
        "1500",
    )]))));
    assert_eq!(
        direct.envelope().error["responseHeaders"]["retry-after-ms"],
        "1500"
    );
}

#[test]
fn settings_errors_redact_secret_canary() {
    const VARIABLE: &str = "AIMUX_OPS_REDACTION_CANARY";
    const SECRET: &str = "sk-redaction-canary-do-not-expose";
    const CHILD: &str = "AIMUX_OPS_REDACTION_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let key = aimux_provider_utils::api_key::load_api_key(None, VARIABLE, "test provider")
            .unwrap_err();
        let setting = aimux_provider_utils::api_key::load_setting(None, VARIABLE, "test setting")
            .unwrap_err();
        assert!(matches!(key, AiMuxError::LoadApiKey { .. }));
        assert!(matches!(setting, AiMuxError::LoadSetting { .. }));
        for error in [key, setting] {
            let nested = AiMuxError::ToolCallRepair {
                original_error: Box::new(error.clone()),
                cause: Box::new(AiMuxError::Retry(RetryError {
                    reason: RetryErrorReason::MaxRetriesExceeded,
                    errors: vec![error.clone()],
                })),
            };
            for error in [error, nested] {
                let wire = serde_json::to_string(&OpsError::from(error).envelope()).unwrap();
                assert!(!wire.contains(SECRET), "secret leaked in envelope: {wire}");
            }
        }
        return;
    }

    // Separate processes avoid mutating the environment of parallel tests.
    let run = |value: Option<std::ffi::OsString>| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "settings_errors_redact_secret_canary"])
            .env(CHILD, "1")
            .env_remove(VARIABLE);
        if let Some(value) = value {
            command.env(VARIABLE, value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(None);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut invalid = SECRET.as_bytes().to_vec();
        invalid.push(0xff);
        run(Some(std::ffi::OsString::from_vec(invalid)));
    }
}
