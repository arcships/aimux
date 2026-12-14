//! Contract tests for `ExchangePolicy`, `HeaderClass`, policy-aware URL
//! sanitization, and `json_would_redact` (RFC-0048 §3 / §5.1 / §5.2).

use aimux_provider_utils::{
    BASELINE_EXCHANGE_POLICY, ExchangePolicy, HeaderClass, baseline_exchange_policy,
    json_would_redact, redact_json,
};
use serde_json::json;

const TEST_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &["x-custom-sig"],
    semantic_headers: &["anthropic-version", "anthropic-beta", "x-api-key"],
    nonsemantic_headers: &["x-request-nonce", "authorization"],
    authentication_query: &["sig", "session_id"],
};

#[test]
fn header_classification_enforces_authentication_precedence_and_baselines() {
    // Authentication wins even when listed in semantic or nonsemantic arrays,
    // and `is_sensitive_key` always forces Authentication.
    for auth in [
        "Authorization",
        "authorization",
        "Proxy-Authorization",
        "Cookie",
        "Set-Cookie",
        "X-Api-Key",
        "x-goog-api-key",
        "Ocp-Apim-Subscription-Key",
        "X-Amz-Security-Token",
        "X-Amz-Date",
        "X-Amz-Content-Sha256",
        "X-Amz-Signature",
        "X-Custom-Sig",
    ] {
        assert_eq!(
            TEST_POLICY.classify_header(auth),
            HeaderClass::Authentication,
            "{auth}"
        );
        assert!(!TEST_POLICY.stores_header_value(auth), "{auth}");
    }

    // Baseline + policy semantic headers store values.
    for semantic in [
        "Content-Type",
        "Accept",
        "Retry-After",
        "Retry-After-Ms",
        "Anthropic-Version",
        "anthropic-beta",
    ] {
        assert_eq!(
            TEST_POLICY.classify_header(semantic),
            HeaderClass::Semantic,
            "{semantic}"
        );
        assert!(TEST_POLICY.stores_header_value(semantic), "{semantic}");
    }

    // Baseline + policy proven-nonsemantic headers store values.
    for nonsemantic in [
        "User-Agent",
        "Content-Length",
        "Host",
        "Accept-Encoding",
        "Connection",
        "X-Request-Nonce",
    ] {
        assert_eq!(
            TEST_POLICY.classify_header(nonsemantic),
            HeaderClass::ProvenNonsemantic,
            "{nonsemantic}"
        );
        assert!(
            TEST_POLICY.stores_header_value(nonsemantic),
            "{nonsemantic}"
        );
    }

    // Unknown headers default to Unregistered and never store values.
    for unknown in ["X-Trace-Id", "cf-ray", "x-typesafe-request-id", "server"] {
        assert_eq!(
            TEST_POLICY.classify_header(unknown),
            HeaderClass::Unregistered,
            "{unknown}"
        );
        assert!(!TEST_POLICY.stores_header_value(unknown), "{unknown}");
    }

    assert_eq!(
        baseline_exchange_policy("unknown"),
        BASELINE_EXCHANGE_POLICY
    );
}

#[test]
fn sanitize_url_strips_credentials_and_auth_query_while_preserving_semantic_query() {
    let parsed = url::Url::parse(
        "https://user:pass@generativelanguage.googleapis.com/v1beta/models/gemini:streamGenerateContent?alt=sse&key=AIzaSecret&tag=a&sig=drop&tag=b&api_token=tok#frag",
    )
    .unwrap();
    assert_eq!(
        TEST_POLICY.sanitize_url(&parsed),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini:streamGenerateContent?alt=sse&tag=a&tag=b"
    );

    let all_auth =
        url::Url::parse("https://api.example.test/v1/chat?key=secret&session_id=s1#hash").unwrap();
    assert_eq!(
        TEST_POLICY.sanitize_url(&all_auth),
        "https://api.example.test/v1/chat"
    );

    // Unparseable URLs fail closed by stripping query, fragment, and userinfo.
    assert_eq!(
        TEST_POLICY.sanitize_url_str("https://user:pw@bad host/path?alt=sse&key=s#frag"),
        "https://bad host/path"
    );
}

#[test]
fn json_would_redact_matches_redact_json_inequality() {
    let cases = [
        json!({"prompt": "hello", "max_output_tokens": 128, "prompt_tokens": 10}),
        json!({"api_key": "sk-secret"}),
        json!({"nested": [{"x_auth_token": "tok"}]}),
        json!({"headers": {"set-cookie": "[REDACTED]"}}),
        json!({"headers": {"set-cookie": "sid=123"}}),
        json!({"api_key": null}),
        json!({"api_key": 42}),
        json!({"client_secret_id": "abc"}),
    ];
    for value in cases {
        let expected = redact_json(value.clone()) != value;
        assert_eq!(json_would_redact(&value), expected, "value: {value}");
    }
}
