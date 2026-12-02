use crate::fetch::RequestCredentials;
use crate::http::{
    HttpBody, HttpMethod, HttpRequest, build_fetch_request, request_body_size,
    sanitized_request_url,
};

/// AI SDK `credentialedOrigin`: the caller headers go only to that
/// origin. Anywhere else only the `user-agent` is sent, with the
/// credentials omitted, from the first request on (fal's video status
/// poll, #441).
#[test]
fn prepare_sends_caller_headers_only_to_the_credentialed_origin() {
    let origin = "https://queue.fal.run/fal-ai/luma-dream-machine";
    let prepare = |url: &str| {
        HttpRequest {
            url: url.into(),
            headers: vec![
                ("authorization".into(), "Key test-api-key".into()),
                ("user-agent".into(), "ai-sdk/fal/3.0.54".into()),
            ],
            validate_url: true,
            trusted_origin: Some(origin.into()),
            credentialed_origin: Some(origin.into()),
            ..HttpRequest::default()
        }
        .prepare(HttpMethod::Get, HttpBody::Empty)
    };

    let same_origin = prepare("https://queue.fal.run/fal-ai/luma-dream-machine/requests/1");
    assert_eq!(same_origin.headers.len(), 2);
    assert_eq!(same_origin.credentials, RequestCredentials::Include);

    let other_origin = prepare("https://elsewhere.example/requests/1");
    assert_eq!(
        other_origin.headers,
        vec![("user-agent".to_string(), "ai-sdk/fal/3.0.54".to_string())]
    );
    assert_eq!(other_origin.credentials, RequestCredentials::Omit);
}

#[test]
fn sanitized_request_url_drops_userinfo_and_query() {
    assert_eq!(
        sanitized_request_url("https://user:secret@api.example.com/v1/chat?key=sk-1"),
        "https://api.example.com/v1/chat"
    );
    assert_eq!(
        sanitized_request_url("https://token@api.example.com/v1"),
        "https://api.example.com/v1"
    );
    assert_eq!(
        sanitized_request_url("https://user:secret@bad host/v1?key=sk-1"),
        "https://bad host/v1"
    );
    assert_eq!(
        sanitized_request_url("https://api.example.com/v1/chat?key=sk-1"),
        "https://api.example.com/v1/chat"
    );
}

/// The URL parsed when the request is prepared gives the same sanitized
/// text as parsing it again, and an invalid URL is still only reported
/// when the request is built for the transport.
#[test]
fn prepared_request_sanitizes_from_the_url_parsed_once() {
    for url in [
        "https://user:secret@api.example.com/v1/chat?key=sk-1",
        "https://token@api.example.com/v1",
        "https://user:secret@bad host/v1?key=sk-1",
        "https://api.example.com/v1/chat?key=sk-1",
        "https://API.example.com",
        "https://api.example.com/v1/chat",
    ] {
        let prepared = HttpRequest {
            url: url.into(),
            ..HttpRequest::default()
        }
        .prepare(HttpMethod::Get, HttpBody::Empty);
        assert_eq!(
            prepared.sanitized_url(),
            sanitized_request_url(url),
            "{url}"
        );
    }
    let invalid = HttpRequest {
        url: "https://user:secret@bad host/v1?key=sk-1".into(),
        ..HttpRequest::default()
    }
    .prepare(HttpMethod::Get, HttpBody::Empty);
    assert_eq!(invalid.host_str(), "unknown");
    let error = build_fetch_request(&invalid).expect_err("invalid URL");
    assert!(
        matches!(&error, aimux_provider::AiMuxError::InvalidArgument { message, .. }
            if message.starts_with("invalid request URL: ")),
        "{error:?}"
    );
}

#[test]
fn prepared_request_caches_and_shares_wire_body_bytes_across_builds_and_clones() {
    let req = HttpRequest {
        url: "https://api.example.com/v1/chat/completions".into(),
        ..Default::default()
    };
    let payload = serde_json::json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "x".repeat(16 * 1024)}],
    });
    let prepared = req.prepare(HttpMethod::Post, HttpBody::Json(payload));
    let size = request_body_size(&prepared);
    let fetch_req_1 = build_fetch_request(&prepared).unwrap();
    let cloned = prepared.clone();
    let fetch_req_2 = build_fetch_request(&cloned).unwrap();

    assert!(std::sync::Arc::ptr_eq(&prepared.body, &cloned.body));
    assert_eq!(size, fetch_req_1.body.len() as u64);
    assert_eq!(
        fetch_req_1.body.as_ptr(),
        fetch_req_2.body.as_ptr(),
        "wire Bytes buffer must be serialized once and shared via O(1) Bytes::clone"
    );
}
