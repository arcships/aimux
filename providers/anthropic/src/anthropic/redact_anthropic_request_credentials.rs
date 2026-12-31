//! Redact Anthropic MCP server credentials from telemetry request-body copies.
//!
//! Port of `redact-anthropic-request-credentials.ts`: Messages and Message
//! Batches bodies can carry credentials in `mcp_servers[].authorization_token`
//! (or `requests[].params.mcp_servers[].authorization_token` for batches). The
//! credentials still go to Anthropic; only the copy exposed in the result's
//! `request.body` (telemetry/debugging) is redacted.

use serde_json::{Map, Value};

const REDACTED: &str = "[redacted]";

/// Return a telemetry-safe copy of an Anthropic request body.
///
/// Mirrors `withAnthropicRequestTelemetryRedaction`: only
/// `mcp_servers[].authorization_token` and the batch form
/// `requests[].params.mcp_servers[].authorization_token` are replaced, with
/// `[redacted]`. Bodies without a token are returned unchanged.
#[must_use]
pub(crate) fn with_anthropic_request_telemetry_redaction(value: &Value) -> Value {
    let Some(body) = value.as_object() else {
        return value.clone();
    };

    let has_mcp_server_token = has_mcp_server_authorization_token(body.get("mcp_servers"));
    let has_batch_token = has_batch_request_mcp_token(body.get("requests"));
    if !has_mcp_server_token && !has_batch_token {
        return value.clone();
    }

    let mut redacted = body.clone();
    if has_mcp_server_token && let Some(mcp_servers) = body.get("mcp_servers") {
        redacted.insert("mcp_servers".to_string(), redact_mcp_servers(mcp_servers));
    }
    if has_batch_token && let Some(Value::Array(requests)) = body.get("requests") {
        redacted.insert(
            "requests".to_string(),
            Value::Array(requests.iter().map(redact_batch_request).collect()),
        );
    }
    Value::Object(redacted)
}

/// Message Batches nest per-request Messages params under `requests[].params`.
fn redact_batch_request(request: &Value) -> Value {
    let Some(object) = request.as_object() else {
        return request.clone();
    };
    let Some(Value::Object(params)) = object.get("params") else {
        return request.clone();
    };
    if !has_mcp_server_authorization_token(params.get("mcp_servers")) {
        return request.clone();
    }

    let mut redacted_params = params.clone();
    if let Some(mcp_servers) = params.get("mcp_servers") {
        redacted_params.insert("mcp_servers".to_string(), redact_mcp_servers(mcp_servers));
    }
    let mut redacted = object.clone();
    redacted.insert("params".to_string(), Value::Object(redacted_params));
    Value::Object(redacted)
}

fn redact_mcp_servers(mcp_servers: &Value) -> Value {
    let Value::Array(servers) = mcp_servers else {
        return mcp_servers.clone();
    };
    Value::Array(
        servers
            .iter()
            .map(|server| {
                let Some(object) = server.as_object() else {
                    return server.clone();
                };
                if !has_authorization_token(object) {
                    return server.clone();
                }
                let mut redacted = object.clone();
                redacted.insert(
                    "authorization_token".to_string(),
                    Value::String(REDACTED.to_string()),
                );
                Value::Object(redacted)
            })
            .collect(),
    )
}

fn has_authorization_token(server: &Map<String, Value>) -> bool {
    server
        .get("authorization_token")
        .is_some_and(|token| !token.is_null())
}

fn has_mcp_server_authorization_token(mcp_servers: Option<&Value>) -> bool {
    matches!(
        mcp_servers,
        Some(Value::Array(servers))
            if servers.iter().any(|server| {
                server
                    .as_object()
                    .is_some_and(has_authorization_token)
            })
    )
}

fn has_batch_request_mcp_token(requests: Option<&Value>) -> bool {
    matches!(
        requests,
        Some(Value::Array(requests))
            if requests.iter().any(|request| {
                request.as_object().is_some_and(|object| {
                    matches!(
                        object.get("params"),
                        Some(Value::Object(params))
                            if has_mcp_server_authorization_token(params.get("mcp_servers"))
                    )
                })
            })
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::with_anthropic_request_telemetry_redaction;

    #[test]
    fn redacts_top_level_mcp_server_authorization_token() {
        let body = json!({
            "model": "claude",
            "mcp_servers": [
                {
                    "type": "url",
                    "name": "with-token",
                    "url": "https://example.com/mcp",
                    "authorization_token": "secret",
                },
                {
                    "type": "url",
                    "name": "null-token",
                    "url": "https://example.com/mcp",
                    "authorization_token": null,
                },
                {
                    "type": "url",
                    "name": "no-token",
                    "url": "https://example.com/mcp",
                },
            ],
            "messages": [],
        });
        let redacted = with_anthropic_request_telemetry_redaction(&body);
        assert_eq!(
            redacted["mcp_servers"][0]["authorization_token"],
            "[redacted]"
        );
        assert_eq!(redacted["mcp_servers"][0]["name"], "with-token");
        assert_eq!(
            redacted["mcp_servers"][1]["authorization_token"],
            json!(null)
        );
        assert!(
            redacted["mcp_servers"][2]
                .get("authorization_token")
                .is_none()
        );
        assert_eq!(redacted["model"], "claude");
    }

    #[test]
    fn redacts_batch_request_mcp_server_authorization_token() {
        let body = json!({
            "requests": [
                {
                    "custom_id": "one",
                    "params": {
                        "mcp_servers": [
                            { "authorization_token": "batch-secret", "name": "a" },
                        ],
                    },
                },
                {
                    "custom_id": "two",
                    "params": {
                        "mcp_servers": [{ "name": "b" }],
                    },
                },
            ],
        });
        let redacted = with_anthropic_request_telemetry_redaction(&body);
        assert_eq!(
            redacted["requests"][0]["params"]["mcp_servers"][0]["authorization_token"],
            "[redacted]"
        );
        assert_eq!(
            redacted["requests"][0]["params"]["mcp_servers"][0]["name"],
            "a"
        );
        assert_eq!(redacted["requests"][0]["custom_id"], "one");
        assert!(
            redacted["requests"][1]["params"]["mcp_servers"][0]
                .get("authorization_token")
                .is_none()
        );
    }

    #[test]
    fn leaves_bodies_without_credentials_unchanged() {
        let body = json!({
            "model": "claude",
            "mcp_servers": [{ "name": "a", "authorization_token": null }],
        });
        assert_eq!(with_anthropic_request_telemetry_redaction(&body), body);

        let value = json!(["not", "an", "object"]);
        assert_eq!(with_anthropic_request_telemetry_redaction(&value), value);
    }
}
