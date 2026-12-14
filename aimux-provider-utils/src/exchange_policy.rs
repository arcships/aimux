//! Shared HTTP header and query-parameter classification policy for Schema 3
//! recording and transport replay (RFC-0048 §3 / §5.1 / §5.2).

use crate::redaction::{is_sensitive_key, sanitize_unparseable_url};

/// Header names always treated as authentication material regardless of provider policy.
pub const BASELINE_AUTHENTICATION_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-amz-security-token",
    "x-amz-date",
    "x-amz-content-sha256",
    "x-amz-credential",
    "x-amz-signature",
    "x-amz-signedheaders",
];

/// Header names whose values are semantically relevant across all HTTP providers.
pub const BASELINE_SEMANTIC_HEADERS: &[&str] =
    &["content-type", "accept", "retry-after", "retry-after-ms"];

/// Transport-layer headers proven nonsemantic for Exact request matching (RFC-0048 §5.2).
pub const BASELINE_NONSEMANTIC_HEADERS: &[&str] = &[
    "user-agent",
    "content-length",
    "host",
    "accept-encoding",
    "connection",
];

/// Query parameter names always stripped from recorded URLs and Exact match views.
pub const BASELINE_AUTHENTICATION_QUERY: &[&str] = &[
    "x-amz-signature",
    "x-amz-credential",
    "x-amz-security-token",
    "x-amz-date",
];

/// Baseline policy applied when a provider has no additional header/query rules.
pub const BASELINE_EXCHANGE_POLICY: ExchangePolicy = ExchangePolicy {
    version: 1,
    authentication_headers: &[],
    semantic_headers: &[],
    nonsemantic_headers: &[],
    authentication_query: &[],
};

/// Classification of an HTTP header name under an [`ExchangePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeaderClass {
    /// Credential, cookie, or signature header: never stores values, excluded from Exact matching.
    Authentication,
    /// Protocol-relevant header: stores values and participates in Exact matching.
    Semantic,
    /// Transport-managed header: stores values and is ignored by Exact matching.
    ProvenNonsemantic,
    /// Unregistered header: stores name only and blocks Exact matching when present on requests.
    Unregistered,
}

/// Provider-scoped HTTP header and query classification rules shared by
/// `aimux-providers` and `aimux-devtools` (RFC-0048 §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExchangePolicy {
    pub version: u32,
    pub authentication_headers: &'static [&'static str],
    pub semantic_headers: &'static [&'static str],
    pub nonsemantic_headers: &'static [&'static str],
    pub authentication_query: &'static [&'static str],
}

/// Lookup function resolving a recorded `model.provider` string to its [`ExchangePolicy`].
pub type ExchangePolicyLookup = fn(model_provider: &str) -> ExchangePolicy;

/// Default [`ExchangePolicyLookup`] returning [`BASELINE_EXCHANGE_POLICY`].
#[must_use]
pub fn baseline_exchange_policy(_model_provider: &str) -> ExchangePolicy {
    BASELINE_EXCHANGE_POLICY
}

fn contains_ascii_ci(list: &[&str], name: &str) -> bool {
    list.iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

impl ExchangePolicy {
    /// Classifies `name` with fail-closed authentication precedence.
    #[must_use]
    pub fn classify_header(&self, name: &str) -> HeaderClass {
        if is_sensitive_key(name)
            || contains_ascii_ci(BASELINE_AUTHENTICATION_HEADERS, name)
            || contains_ascii_ci(self.authentication_headers, name)
        {
            return HeaderClass::Authentication;
        }
        if contains_ascii_ci(BASELINE_SEMANTIC_HEADERS, name)
            || contains_ascii_ci(self.semantic_headers, name)
        {
            return HeaderClass::Semantic;
        }
        if contains_ascii_ci(BASELINE_NONSEMANTIC_HEADERS, name)
            || contains_ascii_ci(self.nonsemantic_headers, name)
        {
            return HeaderClass::ProvenNonsemantic;
        }
        HeaderClass::Unregistered
    }

    /// Returns `true` when header values for `name` may be persisted in Schema 3 recordings.
    #[must_use]
    pub fn stores_header_value(&self, name: &str) -> bool {
        matches!(
            self.classify_header(name),
            HeaderClass::Semantic | HeaderClass::ProvenNonsemantic
        )
    }

    /// Returns `true` when query parameter `name` carries credentials and must be stripped.
    #[must_use]
    pub fn is_authentication_query_param(&self, name: &str) -> bool {
        is_sensitive_key(name)
            || contains_ascii_ci(BASELINE_AUTHENTICATION_QUERY, name)
            || contains_ascii_ci(self.authentication_query, name)
    }

    /// Sanitizes `parsed` by removing userinfo, fragment, and authentication query
    /// parameters while preserving all remaining query parameters in order.
    #[must_use]
    pub fn sanitize_url(&self, parsed: &url::Url) -> String {
        let mut clean = parsed.clone();
        clean.set_fragment(None);
        let _ = clean.set_username("");
        let _ = clean.set_password(None);
        if parsed.query().is_some() {
            let kept: Vec<(String, String)> = parsed
                .query_pairs()
                .filter(|(k, _)| !self.is_authentication_query_param(k))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            if kept.is_empty() {
                clean.set_query(None);
            } else {
                let mut pairs = clean.query_pairs_mut();
                pairs.clear();
                for (k, v) in &kept {
                    pairs.append_pair(k, v);
                }
            }
        }
        clean.into()
    }

    /// Sanitizes an arbitrary URL string, failing closed to stripping all query,
    /// fragment, and userinfo components when `url::Url::parse` fails.
    #[must_use]
    pub fn sanitize_url_str(&self, raw: &str) -> String {
        match url::Url::parse(raw) {
            Ok(parsed) => self.sanitize_url(&parsed),
            Err(_) => sanitize_unparseable_url(raw),
        }
    }
}
