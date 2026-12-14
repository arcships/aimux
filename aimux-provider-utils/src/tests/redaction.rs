use crate::extract_response_headers::extract_response_header_pairs;
use crate::redaction::{is_sensitive_key, redact_json, sanitize_location_header, sanitize_url_str};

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

#[test]
fn sanitize_location_header_strips_credentials_query_and_fragment_across_url_forms() {
    assert_eq!(
        sanitize_location_header(
            "https://cdn.example.com/v1/file.bin?X-Amz-Signature=SECRET&token=TOK#frag=SECRET"
        ),
        "https://cdn.example.com/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header(
            "https://user:secret@cdn.example.com:8443/v1/file.bin?sig=SECRET#top"
        ),
        "https://cdn.example.com:8443/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header(
            "//user:secret@cdn.example.com/v1/file.bin?X-Amz-Signature=SECRET#frag"
        ),
        "//cdn.example.com/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header("//cdn.example.com/v1/file.bin?sig=SECRET"),
        "//cdn.example.com/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header(r"\\user:secret@cdn.example.com/v1/file.bin?sig=SECRET"),
        "//cdn.example.com/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header("//user:secret@location-sanitize.invalid/v1/file.bin?sig=SECRET"),
        "//location-sanitize.invalid/v1/file.bin"
    );
    assert_eq!(
        sanitize_location_header("/path/file.bin?sig=SECRET#frag=SECRET"),
        "/path/file.bin"
    );
    assert_eq!(
        sanitize_location_header("file.bin?token=SECRET#frag"),
        "file.bin"
    );
    assert_eq!(
        sanitize_location_header("../nested/file.bin?sig=SECRET"),
        "../nested/file.bin"
    );
    assert_eq!(sanitize_location_header("?sig=SECRET"), "[REDACTED]");
    assert_eq!(sanitize_location_header("#token=SECRET"), "[REDACTED]");
    assert_eq!(
        sanitize_location_header("data:text/plain,SECRET"),
        "[REDACTED]"
    );
    assert_eq!(
        sanitize_location_header("https://user:secret@bad host/v1?key=SECRET"),
        "[REDACTED]"
    );
    assert_eq!(sanitize_location_header("   "), "");
}

#[test]
fn extract_response_header_pairs_sanitizes_location_headers() {
    let mut headers = http::HeaderMap::new();
    headers.append(
        http::header::LOCATION,
        "https://cdn.example.com/blob?X-Amz-Signature=SECRET#frag"
            .parse()
            .unwrap(),
    );
    headers.append(
        http::header::HeaderName::from_static("location"),
        "/rel/blob?token=SECRET".parse().unwrap(),
    );
    headers.append(
        http::header::LOCATION,
        http::HeaderValue::from_bytes(b"/bad-\xff?sig=SECRET").unwrap(),
    );
    headers.insert(
        http::header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    headers.insert(http::header::SET_COOKIE, "sid=SECRET".parse().unwrap());

    let pairs = extract_response_header_pairs(&headers);
    assert!(pairs.contains(&("location".into(), "https://cdn.example.com/blob".into())));
    assert!(pairs.contains(&("location".into(), "/rel/blob".into())));
    assert!(pairs.contains(&("location".into(), "[REDACTED]".into())));
    assert!(pairs.contains(&("content-type".into(), "application/octet-stream".into())));
    assert!(pairs.contains(&("set-cookie".into(), "[REDACTED]".into())));
    for (_, value) in &pairs {
        assert!(!value.contains("SECRET"), "leaked secret in {value}");
    }
}

#[test]
fn redaction_module_exposes_error_context_body_and_request_value_redaction() {
    let redacted = crate::redaction::redact_error_context(serde_json::json!({
        "api_key": "sk-secret",
        "model": "gpt-4o"
    }));
    assert_eq!(redacted["api_key"], "[REDACTED]");
    assert_eq!(redacted["model"], "gpt-4o");

    let body = crate::redaction::redact_body(r#"{"token":"secret","ok":true}"#);
    assert!(body.contains(r#""token":"[REDACTED]""#));
    assert!(!body.contains("secret"));

    let req_val = crate::redaction::redact_request_values(&crate::http::HttpBody::Json(
        serde_json::json!({ "authorization": "Bearer secret", "k": 1 }),
    ));
    assert_eq!(req_val["authorization"], "[REDACTED]");
    assert_eq!(req_val["k"], 1);

    let _ = crate::redaction::body_logging_enabled();
}

#[test]
fn redact_json_body() {
    let body = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"api_key":"sk-secret","nested":{"authorization":"Bearer xyz","token":"t"}}"#;
    let out = crate::redaction::redact_body(body);
    assert!(!out.contains("sk-secret"), "api_key value leaked: {out}");
    assert!(!out.contains("Bearer xyz"), "authorization leaked: {out}");
    assert!(
        out.contains("\"api_key\":\"[REDACTED]\""),
        "api_key not redacted: {out}"
    );
    assert!(
        out.contains("\"authorization\":\"[REDACTED]\""),
        "authorization not redacted: {out}"
    );
    assert!(
        out.contains("\"model\":\"gpt-4o\""),
        "innocent field changed: {out}"
    );
}

#[test]
fn redact_truncates_long_body() {
    let body = "x".repeat(crate::redaction::BODY_LOG_LIMIT + 500);
    let out = crate::redaction::redact_body(&body);
    assert!(out.len() <= crate::redaction::BODY_LOG_LIMIT);
}

#[test]
fn truncation_respects_utf8_char_boundaries() {
    let body = format!("{}中中", "x".repeat(crate::redaction::BODY_LOG_LIMIT - 1));
    let out = crate::redaction::redact_body(&body);
    assert_eq!(out, "x".repeat(crate::redaction::BODY_LOG_LIMIT - 1));
}

#[test]
fn redact_non_json_passthrough() {
    let body = "not json at all";
    assert_eq!(crate::redaction::redact_body(body), body);
}
