//! Shared sensitive-key detection, recursive JSON redaction, and URL
//! sanitization for transport logging, error context, and recording.

/// Returns `true` when `name` matches the shared credential-key policy and its
/// value must be redacted.
///
/// Names are ASCII-lowercased and matched with `-`/`_` stripped:
/// - exact `cookie` / `set-cookie`
/// - suffix `key` / `token` / `auth`
/// - substring `secret` / `authorization` / `apikey`
///
/// `token` is matched as a suffix rather than a substring so usage counters
/// such as `max_output_tokens`, `prompt_tokens`, and `completion_tokens` remain
/// visible.
#[must_use]
pub fn is_sensitive_key(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 128 {
        let mut n_buf = [0u8; 128];
        let mut sq_buf = [0u8; 128];
        let mut sq_len = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            let low = b.to_ascii_lowercase();
            n_buf[i] = low;
            if low != b'-' && low != b'_' {
                sq_buf[sq_len] = low;
                sq_len += 1;
            }
        }
        let n = &n_buf[..bytes.len()];
        let squashed = &sq_buf[..sq_len];
        return n == b"cookie"
            || n == b"set-cookie"
            || squashed.ends_with(b"key")
            || squashed.ends_with(b"token")
            || squashed.ends_with(b"auth")
            || contains_subslice(squashed, b"secret")
            || contains_subslice(n, b"authorization")
            || contains_subslice(squashed, b"apikey");
    }
    let n = name.to_ascii_lowercase();
    let squashed: String = n.chars().filter(|c| *c != '-' && *c != '_').collect();
    n == "cookie"
        || n == "set-cookie"
        || squashed.ends_with("key")
        || squashed.ends_with("token")
        || squashed.ends_with("auth")
        || squashed.contains("secret")
        || n.contains("authorization")
        || squashed.contains("apikey")
}

#[inline]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Recursively replaces the value of every JSON object key satisfying
/// [`is_sensitive_key`] with `"[REDACTED]"`.
#[must_use]
pub fn redact_json(mut value: serde_json::Value) -> serde_json::Value {
    redact_json_in_place(&mut value);
    value
}

/// Returns `true` when [`redact_json`] would modify `value`.
#[must_use]
pub fn json_would_redact(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(k, v)| {
            if is_sensitive_key(k) {
                v.as_str() != Some("[REDACTED]")
            } else {
                json_would_redact(v)
            }
        }),
        serde_json::Value::Array(items) => items.iter().any(json_would_redact),
        _ => false,
    }
}

fn redact_json_in_place(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_sensitive_key(k) {
                    *v = serde_json::Value::String("[REDACTED]".into());
                } else {
                    redact_json_in_place(v);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                redact_json_in_place(item);
            }
        }
        _ => {}
    }
}

/// Returns `parsed` with its query string, fragment, and userinfo
/// (`user:password@`) stripped so URLs shown in logs, errors, and recordings
/// omit credentials.
#[must_use]
pub fn sanitize_url(parsed: &url::Url) -> String {
    if parsed.query().is_none()
        && parsed.fragment().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
    {
        return parsed.as_str().to_owned();
    }
    let mut clean = parsed.clone();
    clean.set_query(None);
    clean.set_fragment(None);
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.into()
}

/// Sanitizes an arbitrary URL string, falling back to string-level stripping of
/// query, fragment, and authority userinfo when `url::Url::parse` rejects the
/// input.
#[must_use]
pub fn sanitize_url_str(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => sanitize_url(&parsed),
        Err(_) => sanitize_unparseable_url(url),
    }
}

pub(crate) fn sanitize_unparseable_url(url: &str) -> String {
    let without_query_or_fragment = url.split(['?', '#']).next().unwrap_or(url);
    if let Some((scheme, rest)) = without_query_or_fragment.split_once("://") {
        let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
        if let Some(at) = authority.rfind('@') {
            return format!("{scheme}://{}", &rest[at + 1..]);
        }
    }
    without_query_or_fragment.to_owned()
}

/// Sanitizes an HTTP `Location` header value before persisting it in
/// recordings or public error context.
///
/// Strips userinfo (`user:password@`), query strings (`?...`), and fragments
/// (`#...`) from absolute, scheme-relative (`//host/...`), and path-relative
/// URLs. Fails closed to `"[REDACTED]"` for opaque schemes (such as `data:`),
/// query/fragment-only values, or inputs that cannot be parsed safely.
#[must_use]
pub fn sanitize_location_header(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if parsed.cannot_be_a_base() {
            return "[REDACTED]".to_owned();
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.into();
    }
    const PLACEHOLDER_HOST: &str = "location-sanitize.invalid";
    let base = url::Url::parse("https://location-sanitize.invalid")
        .expect("static placeholder base URL is valid");
    let Ok(mut joined) = base.join(trimmed) else {
        return "[REDACTED]".to_owned();
    };
    if joined.cannot_be_a_base() {
        return "[REDACTED]".to_owned();
    }
    let has_authority = matches!(
        trimmed.as_bytes().get(..2),
        Some([b'/' | b'\\', b'/' | b'\\'])
    ) || joined.host_str() != Some(PLACEHOLDER_HOST)
        || joined.port().is_some()
        || !joined.username().is_empty()
        || joined.password().is_some();
    if has_authority {
        joined.set_query(None);
        joined.set_fragment(None);
        let _ = joined.set_username("");
        let _ = joined.set_password(None);
        let serialized: String = joined.into();
        return serialized
            .strip_prefix("https:")
            .map_or_else(|| "[REDACTED]".to_owned(), str::to_owned);
    }
    let stripped = trimmed.split(['?', '#']).next().unwrap_or_default();
    if stripped.is_empty() {
        "[REDACTED]".to_owned()
    } else {
        stripped.to_owned()
    }
}

/// Body log truncation limit in bytes (RFC-0014 §4.3).
pub(crate) const BODY_LOG_LIMIT: usize = 4096;
const ERROR_CONTEXT_MAX_DEPTH: usize = 8;
const ERROR_CONTEXT_MAX_ITEMS: usize = 128;
const ERROR_CONTEXT_MAX_STRING: usize = 4096;

/// Whether request/response body trace logging is enabled (`AIMUX_LOG_BODY=1`).
#[must_use]
pub(crate) fn body_logging_enabled() -> bool {
    std::env::var("AIMUX_LOG_BODY")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn truncate_body(body: &str) -> &str {
    if body.len() <= BODY_LOG_LIMIT {
        return body;
    }
    let mut end = BODY_LOG_LIMIT;
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    &body[..end]
}

/// Redact and truncate a body for trace logging.
#[must_use]
pub(crate) fn redact_body(body: &str) -> String {
    let truncated = truncate_body(body);
    match serde_json::from_str::<serde_json::Value>(truncated) {
        Ok(value) => serde_json::to_string(&redact_error_context(value))
            .unwrap_or_else(|_| truncated.to_owned()),
        Err(_) => truncated.to_owned(),
    }
}

/// Redact and bound structured values before exposing them in an API error.
#[must_use]
pub fn redact_error_context(value: serde_json::Value) -> serde_json::Value {
    redact_value(value, 0)
}

fn redact_value(value: serde_json::Value, depth: usize) -> serde_json::Value {
    use serde_json::Value;
    if depth >= ERROR_CONTEXT_MAX_DEPTH {
        return Value::String("[MAX_DEPTH]".to_owned());
    }
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len().min(ERROR_CONTEXT_MAX_ITEMS));
            for (index, (key, value)) in map.into_iter().enumerate() {
                if index == ERROR_CONTEXT_MAX_ITEMS {
                    out.insert("__truncated__".into(), Value::Bool(true));
                    break;
                }
                if is_sensitive_key(&key) {
                    out.insert(key, Value::String("[REDACTED]".to_owned()));
                } else {
                    out.insert(key, redact_value(value, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            let original_len = items.len();
            let mut items: Vec<_> = items
                .into_iter()
                .take(ERROR_CONTEXT_MAX_ITEMS)
                .map(|value| redact_value(value, depth + 1))
                .collect();
            if original_len > ERROR_CONTEXT_MAX_ITEMS {
                items.push(serde_json::json!({
                    "__truncated_items__": original_len - ERROR_CONTEXT_MAX_ITEMS
                }));
            }
            Value::Array(items)
        }
        Value::String(value) if value.len() > ERROR_CONTEXT_MAX_STRING => {
            Value::String(format!("[STRING {} bytes]", value.len()))
        }
        other => other,
    }
}

/// Sanitize request values before storing them in a public `ApiCallError`.
#[must_use]
pub(crate) fn redact_request_values(body: &crate::http::HttpBody) -> serde_json::Value {
    match body {
        crate::http::HttpBody::Json(value) => redact_error_context(value.clone()),
        crate::http::HttpBody::Bytes(bytes, content_type) => serde_json::json!({
            "content_type": content_type,
            "length": bytes.len(),
        }),
        crate::http::HttpBody::Empty => serde_json::json!({}),
    }
}
