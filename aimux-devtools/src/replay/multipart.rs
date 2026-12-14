//! MIME `multipart/form-data` and `Content-Type` normalization helpers for
//! Schema 3 Exact matching (RFC-0048 §5.2).

use crate::replay::canonical_json::json_bytes_equal;

/// Returns `true` when `media` is a JSON media type (`application/json`, `text/json`, `*+json`).
pub(crate) fn is_json_media(media: &str) -> bool {
    media == "application/json" || media == "text/json" || media.ends_with("+json")
}

/// Parses a `Content-Type` header into `(lowercased_media_essence, params)` where
/// each parameter is `(lowercased_key, trimmed_unquoted_value)`.
pub(crate) fn parse_content_type(raw: &str) -> Option<(String, Vec<(String, String)>)> {
    let mut parts = raw.split(';');
    let essence = parts.next()?.trim().to_ascii_lowercase();
    if essence.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    for param in parts {
        let trimmed = param.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_owned();
            if !key.is_empty() {
                params.push((key, val));
            }
        }
    }
    Some((essence, params))
}

/// Extracts the `boundary` parameter from a `Content-Type` header value.
pub(crate) fn extract_boundary(raw: &str) -> Option<String> {
    let (_, params) = parse_content_type(raw)?;
    params
        .into_iter()
        .find(|(k, v)| k == "boundary" && !v.is_empty())
        .map(|(_, v)| v)
}

/// Compares two `Content-Type` header values while ignoring the `boundary`
/// parameter on `multipart/*` media types.
pub(crate) fn content_type_equal_ignoring_boundary(a: &str, b: &str) -> bool {
    let (Some((media_a, mut params_a)), Some((media_b, mut params_b))) =
        (parse_content_type(a), parse_content_type(b))
    else {
        return a.trim() == b.trim();
    };
    if media_a != media_b {
        return false;
    }
    if media_a.starts_with("multipart/") {
        params_a.retain(|(k, _)| k != "boundary");
        params_b.retain(|(k, _)| k != "boundary");
    }
    params_a.sort();
    params_b.sort();
    params_a == params_b
}

struct MultipartPart<'a> {
    field_name: Option<String>,
    filename: Option<String>,
    media_type: Option<String>,
    body: &'a [u8],
}

/// Compares two `multipart/form-data` bodies ignoring their boundary delimiters.
/// Compares parts in order by field name, filename, media type, and body
/// (canonical JSON for JSON parts, byte-exact otherwise).
pub(crate) fn multipart_bytes_equal(
    req_body: &[u8],
    req_boundary: &str,
    rec_body: &[u8],
    rec_boundary: &str,
) -> Result<bool, &'static str> {
    let req_parts = parse_multipart(req_body, req_boundary)?;
    let rec_parts = parse_multipart(rec_body, rec_boundary)?;
    if req_parts.len() != rec_parts.len() {
        return Ok(false);
    }
    for (left, right) in req_parts.iter().zip(rec_parts.iter()) {
        if left.field_name != right.field_name
            || left.filename != right.filename
            || left.media_type != right.media_type
        {
            return Ok(false);
        }
        let is_json = left.media_type.as_deref().is_some_and(is_json_media);
        if is_json {
            if !json_bytes_equal(left.body, right.body)? {
                return Ok(false);
            }
        } else if left.body != right.body {
            return Ok(false);
        }
    }
    Ok(true)
}

fn parse_multipart<'a>(
    body: &'a [u8],
    boundary: &str,
) -> Result<Vec<MultipartPart<'a>>, &'static str> {
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut positions = Vec::new();
    let mut i = 0usize;
    while i + delim_bytes.len() <= body.len() {
        if &body[i..i + delim_bytes.len()] == delim_bytes {
            positions.push(i);
            i += delim_bytes.len();
        } else {
            i += 1;
        }
    }
    if positions.len() < 2 {
        return Err("multipart body missing boundary delimiters");
    }
    let last_end = positions[positions.len() - 1] + delim_bytes.len();
    if body.get(last_end..last_end + 2) != Some(b"--") {
        return Err("multipart body missing closing delimiter");
    }
    let mut parts = Vec::with_capacity(positions.len() - 1);
    for window in positions.windows(2) {
        let mut start = window[0] + delim_bytes.len();
        if body.get(start..start + 2) == Some(b"\r\n") {
            start += 2;
        } else if body.get(start..start + 1) == Some(b"\n") {
            start += 1;
        } else {
            return Err("invalid line break after multipart boundary");
        }
        let mut end = window[1];
        if end >= start + 2 && &body[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end > start && body[end - 1] == b'\n' {
            end -= 1;
        }
        let raw_part = &body[start..end];
        let (headers_bytes, part_body) =
            split_part_headers(raw_part).ok_or("multipart part missing header separator")?;
        let headers_text =
            std::str::from_utf8(headers_bytes).map_err(|_| "non-UTF-8 multipart part headers")?;
        let mut field_name = None;
        let mut filename = None;
        let mut media_type = None;
        for line in headers_text.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("content-disposition") {
                    field_name = extract_param(val, "name").map(str::to_owned);
                    filename = extract_param(val, "filename").map(str::to_owned);
                } else if key.eq_ignore_ascii_case("content-type")
                    && let Some((media, _)) = parse_content_type(val)
                {
                    media_type = Some(media);
                }
            }
        }
        parts.push(MultipartPart {
            field_name,
            filename,
            media_type,
            body: part_body,
        });
    }
    Ok(parts)
}

fn split_part_headers(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(pos) = part.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((&part[..pos], &part[pos + 4..]));
    }
    if let Some(pos) = part.windows(2).position(|w| w == b"\n\n") {
        return Some((&part[..pos], &part[pos + 2..]));
    }
    None
}

fn extract_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    for segment in header.split(';') {
        if let Some((k, v)) = segment.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}
