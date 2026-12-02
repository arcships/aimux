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

/// Returns `parsed` with its query string and userinfo (`user:password@`)
/// stripped so URLs shown in logs, errors, and recordings omit credentials.
#[must_use]
pub fn sanitize_url(parsed: &url::Url) -> String {
    if parsed.query().is_none() && parsed.username().is_empty() && parsed.password().is_none() {
        return parsed.as_str().to_owned();
    }
    let mut clean = parsed.clone();
    clean.set_query(None);
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.into()
}

/// Sanitizes an arbitrary URL string, falling back to string-level stripping of
/// query and authority userinfo when `url::Url::parse` rejects the input.
#[must_use]
pub fn sanitize_url_str(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => sanitize_url(&parsed),
        Err(_) => sanitize_unparseable_url(url),
    }
}

pub(crate) fn sanitize_unparseable_url(url: &str) -> String {
    let without_query = url.split('?').next().unwrap_or(url);
    if let Some((scheme, rest)) = without_query.split_once("://") {
        let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
        if let Some(at) = authority.rfind('@') {
            return format!("{scheme}://{}", &rest[at + 1..]);
        }
    }
    without_query.to_owned()
}
