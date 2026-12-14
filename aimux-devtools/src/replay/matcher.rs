//! Causal exchange selection and Exact/Sequential HTTP request matching
//! (RFC-0048 §5.2).

use std::collections::{BTreeMap, BTreeSet};

use aimux_provider_utils::{ExchangePolicy, ExchangePolicyLookup, FetchRequest, HeaderClass};
use bytes::Bytes;
use url::Url;

use crate::recording::{Captured, Exchange, RecordedExchangePhase, RecordedHeader, Recording};
use crate::replay::canonical_json::json_bytes_equal;
use crate::replay::multipart::{
    content_type_equal_ignoring_boundary, extract_boundary, is_json_media, multipart_bytes_equal,
    parse_content_type,
};
use crate::replay::{ExchangeMatcher, ReplayError};

/// Normalization ruleset version for [`ExchangeMatcher::Exact`] (RFC-0048 §5.2).
pub const EXACT_NORMALIZER_VERSION: u32 = 1;

/// Pre-decoded per-exchange state prepared once when creating a [`crate::replay::ReplaySession`].
pub(crate) struct PreparedExchange {
    pub(crate) policy: ExchangePolicy,
    pub(crate) parsed_url: Option<Url>,
    pub(crate) request_body: Option<Vec<u8>>,
    pub(crate) response_chunks: Vec<Bytes>,
}

/// Computes the deterministic `ReplaySummary.normalizer` version string.
pub(crate) fn build_normalizer_string(
    recording: &Recording,
    matcher: ExchangeMatcher,
    policy_lookup: ExchangePolicyLookup,
) -> String {
    match matcher {
        ExchangeMatcher::Sequential => "sequential-1".to_owned(),
        ExchangeMatcher::Exact => {
            let mut providers: BTreeMap<&str, u32> = BTreeMap::new();
            for ex in &recording.exchanges {
                if ex.phase != RecordedExchangePhase::Model {
                    continue;
                }
                let model_provider = exchange_model_provider(recording, ex);
                let version = policy_lookup(model_provider).version;
                providers.insert(model_provider, version);
            }
            if providers.is_empty() {
                format!("exact-{EXACT_NORMALIZER_VERSION}")
            } else {
                let parts: Vec<String> = providers
                    .into_iter()
                    .map(|(p, v)| format!("{p}@{v}"))
                    .collect();
                format!("exact-{EXACT_NORMALIZER_VERSION};{}", parts.join(","))
            }
        }
    }
}

/// Resolves the `model.provider` identity owning `exchange`.
pub(crate) fn exchange_model_provider<'a>(
    recording: &'a Recording,
    exchange: &Exchange,
) -> &'a str {
    recording
        .model_calls
        .iter()
        .find(|mc| mc.seq == exchange.model_call.seq && mc.attempt == exchange.model_call.attempt)
        .map_or(recording.target.model.provider.as_str(), |mc| {
            mc.model.provider.as_str()
        })
}

/// Returns indices of unconsumed `model` exchanges whose causal predecessors
/// within `(seq, attempt)` and prior attempts of the same `seq` are all consumed.
pub(crate) fn eligible_model_candidates(exchanges: &[Exchange], consumed: &[bool]) -> Vec<usize> {
    let mut out = Vec::new();
    for (idx, ex) in exchanges.iter().enumerate() {
        if ex.phase != RecordedExchangePhase::Model || consumed[idx] {
            continue;
        }
        let blocked = exchanges.iter().enumerate().any(|(other_idx, other)| {
            if other.phase != RecordedExchangePhase::Model || consumed[other_idx] {
                return false;
            }
            if other.model_call.seq != ex.model_call.seq {
                return false;
            }
            if other.model_call.attempt == ex.model_call.attempt {
                other.exchange_index < ex.exchange_index
            } else {
                ex.model_call.attempt > 1 && other.model_call.attempt < ex.model_call.attempt
            }
        });
        if !blocked {
            out.push(idx);
        }
    }
    out
}

/// Selects the matching exchange index for `request` under `matcher`.
pub(crate) fn match_request(
    request: &FetchRequest,
    exchanges: &[Exchange],
    prepared: &[PreparedExchange],
    consumed: &[bool],
    matcher: ExchangeMatcher,
) -> Result<usize, ReplayError> {
    let aux_candidates: Vec<usize> = exchanges
        .iter()
        .enumerate()
        .filter(|(idx, ex)| ex.phase != RecordedExchangePhase::Model && !consumed[*idx])
        .map(|(idx, _)| idx)
        .collect();
    let model_candidates = eligible_model_candidates(exchanges, consumed);

    match matcher {
        ExchangeMatcher::Sequential => {
            if let Some(aux_idx) = match_exact_pool(request, exchanges, prepared, &aux_candidates)?
            {
                return Ok(aux_idx);
            }
            let Some(&first) = model_candidates.first() else {
                return Err(ReplayError::ReplayMiss {
                    summary: format!(
                        "{} {}: no remaining unconsumed model exchanges",
                        request.method,
                        request.url.path()
                    ),
                });
            };
            let ex = &exchanges[first];
            let rec_path = prepared[first]
                .parsed_url
                .as_ref()
                .map_or(ex.request.url.as_str(), Url::path);
            if request.method.as_str() == ex.request.method && request.url.path() == rec_path {
                Ok(first)
            } else {
                Err(ReplayError::ReplayOutOfOrder {
                    exchange_id: ex.exchange_id.clone(),
                })
            }
        }
        ExchangeMatcher::Exact => {
            let mut pool = Vec::with_capacity(model_candidates.len() + aux_candidates.len());
            pool.extend_from_slice(&model_candidates);
            pool.extend_from_slice(&aux_candidates);
            if pool.is_empty() {
                return Err(ReplayError::ReplayMiss {
                    summary: format!(
                        "{} {}: no remaining unconsumed candidate exchanges",
                        request.method,
                        request.url.path()
                    ),
                });
            }
            let mut matches = Vec::new();
            let mut best_diff: Option<Vec<String>> = None;
            for &idx in &pool {
                match compare_exact(request, &exchanges[idx], &prepared[idx]) {
                    Ok(()) => matches.push(idx),
                    Err(diffs) => {
                        if best_diff
                            .as_ref()
                            .is_none_or(|prev| diffs.len() < prev.len())
                        {
                            best_diff = Some(diffs);
                        }
                    }
                }
            }
            resolve_matches(&matches, exchanges, request, best_diff)
        }
    }
}

fn match_exact_pool(
    request: &FetchRequest,
    exchanges: &[Exchange],
    prepared: &[PreparedExchange],
    pool: &[usize],
) -> Result<Option<usize>, ReplayError> {
    if pool.is_empty() {
        return Ok(None);
    }
    let matches: Vec<usize> = pool
        .iter()
        .copied()
        .filter(|&idx| compare_exact(request, &exchanges[idx], &prepared[idx]).is_ok())
        .collect();
    if matches.is_empty() {
        return Ok(None);
    }
    resolve_matches(&matches, exchanges, request, None).map(Some)
}

fn resolve_matches(
    matches: &[usize],
    exchanges: &[Exchange],
    request: &FetchRequest,
    best_diff: Option<Vec<String>>,
) -> Result<usize, ReplayError> {
    match matches {
        [] => {
            let detail = best_diff
                .filter(|d| !d.is_empty())
                .map_or_else(|| "no matching candidate".to_owned(), |d| d.join(", "));
            Err(ReplayError::ReplayMiss {
                summary: format!(
                    "{} {}: mismatch on {detail}",
                    request.method,
                    request.url.path()
                ),
            })
        }
        [only] => Ok(*only),
        [first, rest @ ..] => {
            if rest
                .iter()
                .all(|&other| responses_equal(&exchanges[*first], &exchanges[other]))
            {
                Ok(*first)
            } else {
                Err(ReplayError::ReplayAmbiguous {
                    exchange_ids: matches
                        .iter()
                        .map(|&i| exchanges[i].exchange_id.clone())
                        .collect(),
                })
            }
        }
    }
}

fn responses_equal(a: &Exchange, b: &Exchange) -> bool {
    if a.terminal != b.terminal {
        return false;
    }
    let head_eq = match (&a.response, &b.response) {
        (None, None) => true,
        (Some(ra), Some(rb)) => {
            ra.status == rb.status && valued_headers(&ra.headers) == valued_headers(&rb.headers)
        }
        _ => false,
    };
    if !head_eq {
        return false;
    }
    match (&a.chunks, &b.chunks) {
        (Captured::Captured { value: ca }, Captured::Captured { value: cb }) => {
            ca.len() == cb.len() && ca.iter().zip(cb.iter()).all(|(x, y)| x.data == y.data)
        }
        (Captured::NotApplicable, Captured::NotApplicable) => true,
        _ => false,
    }
}

fn valued_headers(headers: &[RecordedHeader]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .filter_map(|h| h.value.as_deref().map(|v| (h.name.as_str(), v)))
        .collect()
}

fn compare_exact(
    request: &FetchRequest,
    exchange: &Exchange,
    prep: &PreparedExchange,
) -> Result<(), Vec<String>> {
    let mut diffs = Vec::new();
    let policy = &prep.policy;

    if request.method.as_str() != exchange.request.method {
        diffs.push("method".to_owned());
    }
    let Some(rec_url) = prep.parsed_url.as_ref() else {
        diffs.push("url".to_owned());
        return Err(diffs);
    };
    if request.url.path() != rec_url.path() {
        diffs.push("path".to_owned());
    }

    let req_query: Vec<(String, String)> = request
        .url
        .query_pairs()
        .filter(|(k, _)| !policy.is_authentication_query_param(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let rec_query: Vec<(String, String)> = rec_url
        .query_pairs()
        .filter(|(k, _)| !policy.is_authentication_query_param(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if req_query != rec_query {
        let mut names = BTreeSet::new();
        for (k, _) in req_query.iter().chain(rec_query.iter()) {
            names.insert(k.as_str());
        }
        let label = names.into_iter().collect::<Vec<_>>().join(",");
        diffs.push(format!("query [{label}]"));
    }

    compare_headers(request, exchange, policy, &mut diffs);
    compare_body(request, exchange, prep, &mut diffs);

    if diffs.is_empty() { Ok(()) } else { Err(diffs) }
}

fn compare_headers(
    request: &FetchRequest,
    exchange: &Exchange,
    policy: &ExchangePolicy,
    diffs: &mut Vec<String>,
) {
    let mut req_headers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in &request.headers {
        let name_str = name.as_str().to_ascii_lowercase();
        match policy.classify_header(&name_str) {
            HeaderClass::Authentication | HeaderClass::ProvenNonsemantic => continue,
            HeaderClass::Semantic | HeaderClass::Unregistered => {
                let val = value.to_str().unwrap_or("").trim().to_owned();
                req_headers.entry(name_str).or_default().push(val);
            }
        }
    }

    let mut rec_headers: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    for h in &exchange.request.headers {
        let name_str = h.name.to_ascii_lowercase();
        match policy.classify_header(&name_str) {
            HeaderClass::Authentication | HeaderClass::ProvenNonsemantic => continue,
            HeaderClass::Semantic | HeaderClass::Unregistered => {
                rec_headers
                    .entry(name_str)
                    .or_default()
                    .push(h.value.as_deref().map(|v| v.trim().to_owned()));
            }
        }
    }

    let all_names: BTreeSet<&str> = req_headers
        .keys()
        .chain(rec_headers.keys())
        .map(String::as_str)
        .collect();
    let mut diff_names = Vec::new();
    for name in all_names {
        let left = req_headers.get(name);
        let right = rec_headers.get(name);
        let matched = match (left, right) {
            (Some(l), Some(r)) if l.len() == r.len() => l.iter().zip(r.iter()).all(|(a, b)| {
                let Some(b_val) = b.as_deref() else {
                    return false;
                };
                if name == "content-type" {
                    content_type_equal_ignoring_boundary(a, b_val)
                } else {
                    a == b_val
                }
            }),
            _ => false,
        };
        if !matched {
            diff_names.push(name);
        }
    }
    if !diff_names.is_empty() {
        diffs.push(format!("headers [{}]", diff_names.join(",")));
    }
}

fn compare_body(
    request: &FetchRequest,
    exchange: &Exchange,
    prep: &PreparedExchange,
    diffs: &mut Vec<String>,
) {
    match &exchange.request.body {
        Captured::NotApplicable => {
            if !request.body.is_empty() {
                diffs.push("body".to_owned());
            }
        }
        Captured::Captured { .. } => {
            let Some(rec_bytes) = prep.request_body.as_deref() else {
                diffs.push("body".to_owned());
                return;
            };
            let req_ct = request
                .headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok());
            let rec_ct = exchange
                .request
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case("content-type"))
                .and_then(|h| h.value.as_deref());
            let media = req_ct
                .and_then(parse_content_type)
                .map(|(m, _)| m)
                .or_else(|| rec_ct.and_then(parse_content_type).map(|(m, _)| m));

            let equal = match media.as_deref() {
                Some(m) if is_json_media(m) => {
                    json_bytes_equal(request.body.as_ref(), rec_bytes).unwrap_or(false)
                }
                Some("multipart/form-data") => match (
                    req_ct.and_then(extract_boundary),
                    rec_ct.and_then(extract_boundary),
                ) {
                    (Some(rb), Some(cb)) => {
                        multipart_bytes_equal(request.body.as_ref(), &rb, rec_bytes, &cb)
                            .unwrap_or(false)
                    }
                    _ => false,
                },
                _ => request.body.as_ref() == rec_bytes,
            };
            if !equal {
                diffs.push("body".to_owned());
            }
        }
        Captured::Forbidden { .. } | Captured::Missing { .. } => {
            diffs.push("body".to_owned());
        }
    }
}
