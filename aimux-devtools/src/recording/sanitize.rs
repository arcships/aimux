//! Schema 3 HTTP header/body/chunk eligibility checks and line-limit enforcement
//! (RFC-0048 §3).

use aimux_provider_utils::{
    ExchangePolicy, ExchangePolicyLookup, is_sensitive_key, json_would_redact,
};
use base64::Engine;

use crate::recording::exchange::{RecordedHeader, ResponseChunk, TruncationInfo};
use crate::recording::schema::{
    CapturePolicy, Captured, ForbiddenReason, MissingReason, RECORDING_LINE_LIMIT, Recording,
};

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn base64_encoded_len(raw_len: usize) -> usize {
    raw_len.div_ceil(3).saturating_mul(4)
}

/// Filters HTTP headers according to `policy`, preserving order and duplicates.
#[must_use]
pub(crate) fn record_headers(
    headers: &http::HeaderMap,
    policy: &ExchangePolicy,
) -> Vec<RecordedHeader> {
    headers
        .iter()
        .map(|(name, value)| {
            let name_str = name.as_str().to_owned();
            let stored = if policy.stores_header_value(&name_str) {
                value.to_str().ok().map(str::to_owned)
            } else {
                None
            };
            RecordedHeader {
                name: name_str,
                value: stored,
            }
        })
        .collect()
}

fn content_type_media(headers: &http::HeaderMap) -> Option<(String, Option<String>)> {
    let raw = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())?;
    let mut parts = raw.split(';');
    let essence = parts.next()?.trim().to_ascii_lowercase();
    let boundary = parts.find_map(|param| {
        let (k, v) = param.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("boundary") {
            let trimmed = v.trim().trim_matches('"');
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        } else {
            None
        }
    });
    Some((essence, boundary))
}

fn is_json_media(media: &str) -> bool {
    media == "application/json" || media == "text/json" || media.ends_with("+json")
}

/// Classifies an observed HTTP request body under `capture_policy` and remaining base64 budget.
pub(crate) fn classify_request_body(
    body: &[u8],
    headers: &http::HeaderMap,
    capture_policy: CapturePolicy,
    budget_remaining: &mut usize,
) -> (Captured<String>, Option<TruncationInfo>) {
    if body.is_empty() {
        return (Captured::NotApplicable, None);
    }
    if capture_policy == CapturePolicy::Metadata {
        return (
            Captured::Forbidden {
                reason: ForbiddenReason::CapturePolicy,
            },
            None,
        );
    }
    let encoded_len = base64_encoded_len(body.len());
    if encoded_len > *budget_remaining {
        return (
            Captured::Missing {
                reason: MissingReason::SizeLimit,
            },
            Some(TruncationInfo {
                original_bytes: body.len() as u64,
                captured_bytes: 0,
            }),
        );
    }
    let Some((media, boundary)) = content_type_media(headers) else {
        return (
            Captured::Forbidden {
                reason: ForbiddenReason::UnknownMedia,
            },
            None,
        );
    };
    let check = if is_json_media(&media) {
        check_json_bytes(body)
    } else if media == "multipart/form-data" {
        match boundary {
            Some(b) => check_multipart_bytes(body, &b),
            None => Err(ForbiddenReason::Unparsed),
        }
    } else if media == "application/x-www-form-urlencoded" {
        if url::form_urlencoded::parse(body).any(|(k, _)| is_sensitive_key(&k)) {
            Err(ForbiddenReason::SensitiveField)
        } else {
            Ok(())
        }
    } else {
        Err(ForbiddenReason::UnknownMedia)
    };
    match check {
        Ok(()) => {
            *budget_remaining = budget_remaining.saturating_sub(encoded_len);
            (
                Captured::Captured {
                    value: encode_base64(body),
                },
                None,
            )
        }
        Err(reason) => (Captured::Forbidden { reason }, None),
    }
}

/// Classifies buffered raw response chunks before enqueueing into the recorder.
pub(crate) fn classify_response_chunks(
    raw_chunks: &[(u64, bytes::Bytes)],
    headers: &http::HeaderMap,
    capture_policy: CapturePolicy,
    truncated: bool,
) -> Captured<Vec<ResponseChunk>> {
    if capture_policy == CapturePolicy::Metadata {
        return Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy,
        };
    }
    if truncated {
        return Captured::Missing {
            reason: MissingReason::SizeLimit,
        };
    }
    let total_len: usize = raw_chunks.iter().map(|(_, b)| b.len()).sum();
    if total_len == 0 {
        return Captured::Captured { value: Vec::new() };
    }
    let Some((media, _)) = content_type_media(headers) else {
        return Captured::Forbidden {
            reason: ForbiddenReason::UnknownMedia,
        };
    };
    let mut joined = Vec::with_capacity(total_len);
    for (_, bytes) in raw_chunks {
        joined.extend_from_slice(bytes);
    }
    let check = if is_json_media(&media) {
        check_json_bytes(&joined)
    } else if media == "text/event-stream" {
        check_sse_bytes(&joined)
    } else {
        Err(ForbiddenReason::UnknownMedia)
    };
    match check {
        Ok(()) => Captured::Captured {
            value: raw_chunks
                .iter()
                .map(|(offset_us, bytes)| ResponseChunk {
                    offset_us: *offset_us,
                    data: encode_base64(bytes),
                })
                .collect(),
        },
        Err(reason) => Captured::Forbidden { reason },
    }
}

fn check_json_bytes(bytes: &[u8]) -> Result<(), ForbiddenReason> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| ForbiddenReason::Unparsed)?;
    if json_would_redact(&value) {
        Err(ForbiddenReason::SensitiveField)
    } else {
        Ok(())
    }
}

fn check_sse_bytes(bytes: &[u8]) -> Result<(), ForbiddenReason> {
    let text = std::str::from_utf8(bytes).map_err(|_| ForbiddenReason::Unparsed)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut data_lines: Vec<&str> = Vec::new();
    let mut pos = 0usize;
    let raw = text.as_bytes();
    while pos < raw.len() {
        let start = pos;
        while pos < raw.len() && raw[pos] != b'\n' && raw[pos] != b'\r' {
            pos += 1;
        }
        let line = &text[start..pos];
        if pos < raw.len() {
            if raw[pos] == b'\r' && pos + 1 < raw.len() && raw[pos + 1] == b'\n' {
                pos += 2;
            } else {
                pos += 1;
            }
        }
        if line.is_empty() {
            flush_sse_event(&mut data_lines)?;
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, rest) = match line.split_once(':') {
            Some((f, r)) => (f, r.strip_prefix(' ').unwrap_or(r)),
            None => (line, ""),
        };
        match field {
            "event" | "id" | "retry" => {}
            "data" => data_lines.push(rest),
            _ => return Err(ForbiddenReason::Unparsed),
        }
    }
    flush_sse_event(&mut data_lines)
}

fn flush_sse_event(data_lines: &mut Vec<&str>) -> Result<(), ForbiddenReason> {
    if data_lines.is_empty() {
        return Ok(());
    }
    let joined = data_lines.join("\n");
    data_lines.clear();
    let trimmed = joined.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Ok(());
    }
    check_json_bytes(joined.as_bytes())
}

fn check_multipart_bytes(body: &[u8], boundary: &str) -> Result<(), ForbiddenReason> {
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
        return Err(ForbiddenReason::Unparsed);
    }
    let last_end = positions[positions.len() - 1] + delim_bytes.len();
    if body.get(last_end..last_end + 2) != Some(b"--") {
        return Err(ForbiddenReason::Unparsed);
    }
    for window in positions.windows(2) {
        let mut start = window[0] + delim_bytes.len();
        if body.get(start..start + 2) == Some(b"\r\n") {
            start += 2;
        } else if body.get(start..start + 1) == Some(b"\n") {
            start += 1;
        } else {
            return Err(ForbiddenReason::Unparsed);
        }
        let mut end = window[1];
        if end >= start + 2 && &body[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end >= start + 1 && body[end - 1] == b'\n' {
            end -= 1;
        }
        let part = &body[start..end];
        let (headers_bytes, part_body) =
            split_part_headers(part).ok_or(ForbiddenReason::Unparsed)?;
        let headers_text =
            std::str::from_utf8(headers_bytes).map_err(|_| ForbiddenReason::Unparsed)?;
        let mut part_is_json = false;
        for line in headers_text.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("content-disposition")
                    && let Some(field_name) = extract_quoted_param(v, "name")
                    && is_sensitive_key(field_name)
                {
                    return Err(ForbiddenReason::SensitiveField);
                }
                if k.eq_ignore_ascii_case("content-type") {
                    let media = v
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if is_json_media(&media) {
                        part_is_json = true;
                    }
                }
            }
        }
        if part_is_json {
            check_json_bytes(part_body)?;
        }
    }
    Ok(())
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

fn extract_quoted_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    for part in header.split(';') {
        if let Some((k, v)) = part.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

/// Downgrades payload fields to `missing: size-limit` when the serialized JSON
/// exceeds [`RECORDING_LINE_LIMIT`], guaranteeing every written line is readable.
pub(crate) fn enforce_line_limit(
    rec: &mut Recording,
    policy: ExchangePolicyLookup,
) -> Result<String, serde_json::Error> {
    rec.replayability = rec.replayability(policy);
    let line = serde_json::to_string(rec)?;
    if line.len() <= RECORDING_LINE_LIMIT {
        return Ok(line);
    }
    if rec.input.is_captured() {
        rec.input = Captured::Missing {
            reason: MissingReason::SizeLimit,
        };
    }
    for ex in &mut rec.exchanges {
        if ex.request.body.is_captured() {
            ex.request.body = Captured::Missing {
                reason: MissingReason::SizeLimit,
            };
        }
        if ex.chunks.is_captured() {
            ex.chunks = Captured::Missing {
                reason: MissingReason::SizeLimit,
            };
        }
    }
    if rec.outcome.error_detail.is_captured() {
        rec.outcome.error_detail = Captured::Missing {
            reason: MissingReason::SizeLimit,
        };
    }
    if rec.outcome.decision_result.is_captured() {
        rec.outcome.decision_result = Captured::Missing {
            reason: MissingReason::SizeLimit,
        };
    }
    rec.replayability = rec.replayability(policy);
    serde_json::to_string(rec)
}
