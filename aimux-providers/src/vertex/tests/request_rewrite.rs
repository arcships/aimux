//! Vertex request body conversions and caller transform order.

use crate::openai_compatible::{CompatibleBodyRewrite, TransformRequestBody};
use crate::vertex::partner_provider::{maas_request_body, xai_request_body};
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn vertex_maas_defaults_max_tokens_only_for_llama_4() {
    let rewrite = CompatibleBodyRewrite {
        host: Some(maas_request_body),
        user: None,
    };
    assert_eq!(
        rewrite.apply(json!({"model": "meta/llama-4-scout-17b-16e-instruct-maas"})),
        json!({"model": "meta/llama-4-scout-17b-16e-instruct-maas", "max_tokens": 8192})
    );
    assert_eq!(
        rewrite.apply(
            json!({"model": "meta/llama-4-maverick-17b-128e-instruct-maas", "max_tokens": 64})
        ),
        json!({"model": "meta/llama-4-maverick-17b-128e-instruct-maas", "max_tokens": 64})
    );
    assert_eq!(
        rewrite.apply(json!({"model": "deepseek-ai/deepseek-r1-0528-maas"})),
        json!({"model": "deepseek-ai/deepseek-r1-0528-maas"})
    );
}

#[test]
fn vertex_xai_drops_reasoning_effort() {
    assert_eq!(
        CompatibleBodyRewrite {
            host: Some(xai_request_body),
            user: None
        }
        .apply(json!({"model": "grok-4", "reasoning_effort": "high"})),
        json!({"model": "grok-4"})
    );
}

#[test]
fn host_rewrite_runs_before_the_user_transform() {
    let user: TransformRequestBody = Arc::new(|mut body: Value| {
        body["seen_max_tokens"] = body["max_tokens"].clone();
        body
    });
    let body = CompatibleBodyRewrite {
        host: Some(maas_request_body),
        user: Some(user),
    }
    .apply(json!({"model": "meta/llama-4-scout-17b-16e-instruct-maas"}));
    assert_eq!(body["seen_max_tokens"], 8192);
    assert_eq!(
        CompatibleBodyRewrite::default().apply(json!({"model": "m"})),
        json!({"model": "m"})
    );
}
