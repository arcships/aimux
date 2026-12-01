use crate::redaction::{is_sensitive_key, redact_json, sanitize_url_str};

#[test]
fn sensitive_key_policy_matches_credentials_without_redacting_usage_counters() {
    for key in [
        "token",
        "access_token",
        "accessToken",
        "access-token",
        "x-access-token",
        "refreshToken",
        "id_token",
        "x-amz-security-token",
        "Authorization",
        "x-api-key",
        "apiKey",
        "X-Prodia-Key",
        "Ocp-Apim-Subscription-Key",
        "ocp_apim_subscription_key",
        "x-portkey-virtual-key",
        "helicone-auth",
        "x-api-secret",
        "cookie",
        "set-cookie",
    ] {
        assert!(is_sensitive_key(key), "{key} must be redacted");
    }
    for key in ["maxTokens", "inputTokens", "outputTokens", "model"] {
        assert!(!is_sensitive_key(key), "{key} must stay visible");
    }
}

#[test]
fn redact_json_hides_sensitive_values_everywhere() {
    let v = serde_json::json!({
        "headers": {
            "Authorization": "Bearer sk-abc",
            "X-Request-Id": "ok",
            "x-goog-api-key": "gkey",
            "x-amz-security-token": "sts-tok"
        },
        "providerOptions": {
            "headers": { "Cookie": "s=1" },
            "openai": {
                "api_key": "sk-secret",
                "token": "bearer-secret",
                "access_token": "oauth-secret"
            }
        },
        "usage": {
            "maxOutputTokens": 4096,
            "inputTokens": 10,
            "outputTokens": 20
        },
        "temperature": 0.5,
    });
    let r = redact_json(v);
    assert_eq!(r["headers"]["Authorization"], "[REDACTED]");
    assert_eq!(r["headers"]["x-goog-api-key"], "[REDACTED]");
    assert_eq!(r["headers"]["x-amz-security-token"], "[REDACTED]");
    assert_eq!(r["headers"]["X-Request-Id"], "ok");
    assert_eq!(r["providerOptions"]["headers"]["Cookie"], "[REDACTED]");
    assert_eq!(r["providerOptions"]["openai"]["api_key"], "[REDACTED]");
    assert_eq!(r["providerOptions"]["openai"]["token"], "[REDACTED]");
    assert_eq!(r["providerOptions"]["openai"]["access_token"], "[REDACTED]");
    assert_eq!(r["usage"]["maxOutputTokens"], 4096);
    assert_eq!(r["usage"]["inputTokens"], 10);
    assert_eq!(r["usage"]["outputTokens"], 20);
    assert_eq!(r["temperature"], 0.5);
}

#[test]
fn sanitize_url_str_drops_userinfo_and_query() {
    assert_eq!(
        sanitize_url_str("https://user:secret@api.example.com/v1/chat?key=sk-1"),
        "https://api.example.com/v1/chat"
    );
    assert_eq!(
        sanitize_url_str("https://user:secret@bad host/v1?key=sk-1"),
        "https://bad host/v1"
    );
}
