//! Reqwest-backed leaf transports ([`ReqwestFetch`] and [`PinnedFetch`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::Client;
use url::Url;

use aimux_provider::SourceError;

use super::{Fetch, FetchError, FetchRequest, FetchResponse, ProxyConfig};

/// The real network leaf: reqwest over rustls, routed by its own
/// [`ProxyConfig`], with its own connection pool per tokio runtime (clones
/// share the pool).
///
/// The pool has a connect timeout but no client-wide response timeout: it
/// also serves streaming exchanges, so the non-streaming response bound lives
/// per exchange in the helper layer and `aimux-core` owns the operation
/// deadline.
#[derive(Debug, Clone)]
pub struct ReqwestFetch {
    proxy: ProxyConfig,
    pool_max_idle_per_host: usize,
    clients: Arc<Mutex<HashMap<Option<tokio::runtime::Id>, Client>>>,
}

impl Default for ReqwestFetch {
    fn default() -> Self {
        Self::new(ProxyConfig::default())
    }
}

impl ReqwestFetch {
    /// A transport routed by `proxy`.
    #[must_use]
    pub fn new(proxy: ProxyConfig) -> Self {
        Self {
            proxy,
            pool_max_idle_per_host: 64,
            clients: Arc::default(),
        }
    }

    /// Set the maximum number of idle connections retained per origin and
    /// runtime. The default is 64. Setting it to zero disables idle pooling.
    #[must_use]
    pub fn with_pool_max_idle_per_host(mut self, limit: usize) -> Self {
        if self.pool_max_idle_per_host != limit {
            self.pool_max_idle_per_host = limit;
            self.clients = Arc::default();
        }
        self
    }

    /// The proxy routing of this transport.
    #[must_use]
    pub fn proxy(&self) -> &ProxyConfig {
        &self.proxy
    }

    // One client (and so one connection pool) PER RUNTIME, not per
    // transport: pooled connections are driven by tasks spawned onto the
    // runtime that made the request, so when that runtime shuts down its
    // pooled connections become unusable while staying checked in — and the
    // OS can recycle their ports to fresh servers, handing later requests a
    // dead connection. Production processes run a single runtime and still
    // get exactly one client. Runtimes leave no drop signal, so dead entries
    // are undetectable; the map is instead bounded by `CLIENTS_PER_TRANSPORT`.
    fn client(&self) -> Result<Client, FetchError> {
        let key = tokio::runtime::Handle::try_current().ok().map(|h| h.id());
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build_client(&self.proxy, self.pool_max_idle_per_host).map_err(|error| {
            FetchError::Other(SourceError::with_cause(
                format!("HTTP client initialization failed: {error}"),
                &error,
            ))
        })?;
        if clients.len() >= CLIENTS_PER_TRANSPORT {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }
}

#[async_trait]
impl Fetch for ReqwestFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let client = self.client()?;
        send(&client, request).await
    }
}

/// One non-redirecting hop of a validated download.
///
/// When constructed with [`PinnedFetch::direct`], `no_proxy()` disables both
/// configured and environment proxies so the TCP connection is always pinned
/// directly to the validated DNS answers (`resolve_to_addrs`), defeating TTL-0
/// rebinding.
///
/// When constructed with [`PinnedFetch::new`], the hop's [`ProxyConfig`] is
/// applied so reqwest makes the per-URL routing decision itself (D26): when a
/// proxy carries the request, the proxy resolves the target (and
/// `resolve_to_addrs` is not consulted); any request routed `DIRECT` still
/// connects only through the validated, pinned addresses. An empty pin list is
/// used for a hop on the configured `trusted_origin`, which connects normally.
#[derive(Debug, Clone)]
pub struct PinnedFetch {
    addresses: Vec<IpAddr>,
    proxy: Option<ProxyConfig>,
}

impl Default for PinnedFetch {
    fn default() -> Self {
        Self {
            addresses: Vec::new(),
            proxy: Some(ProxyConfig::default()),
        }
    }
}

impl PinnedFetch {
    /// Pin the connection to these validated addresses, routed by `proxy`.
    #[must_use]
    pub fn new(addresses: Vec<IpAddr>, proxy: ProxyConfig) -> Self {
        Self {
            addresses,
            proxy: Some(proxy),
        }
    }

    /// Pin the connection to these validated addresses on a direct route
    /// (`no_proxy()`), bypassing both configured and environment proxies.
    #[must_use]
    pub fn direct(addresses: Vec<IpAddr>) -> Self {
        Self {
            addresses,
            proxy: None,
        }
    }

    fn client(&self, url: &Url) -> Result<Client, FetchError> {
        let builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(10_000))
            .redirect(reqwest::redirect::Policy::none());
        let builder = match &self.proxy {
            Some(proxy) => apply_proxy(builder, proxy),
            None => builder.no_proxy(),
        };
        if self.addresses.is_empty() {
            return builder.build().map_err(|error| {
                let error = error.without_url();
                FetchError::Other(SourceError::with_cause(
                    format!("download client initialization failed: {error}"),
                    &error,
                ))
            });
        }
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::Other("download url has no host".into()))?;
        let port = url.port_or_known_default().unwrap_or(80);
        let socket_addresses: Vec<_> = self
            .addresses
            .iter()
            .map(|address| std::net::SocketAddr::new(*address, port))
            .collect();
        builder
            .resolve_to_addrs(host, &socket_addresses)
            .build()
            .map_err(|error| {
                let error = error.without_url();
                FetchError::Other(SourceError::with_cause(
                    format!("pinned download client initialization failed: {error}"),
                    &error,
                ))
            })
    }
}

#[async_trait]
impl Fetch for PinnedFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let client = self.client(&request.url)?;
        send(&client, request).await
    }
}

async fn send(client: &Client, request: FetchRequest) -> Result<FetchResponse, FetchError> {
    let mut builder = client
        .request(request.method, request.url)
        .headers(request.headers);
    if !request.body.is_empty() {
        builder = builder.body(request.body);
    }
    if let Some(timeout) = request.timeout {
        builder = builder.timeout(timeout);
    }
    let response = builder.send().await.map_err(map_reqwest_error)?;
    let status = response.status();
    let headers = response.headers().clone();
    let url = response.url().clone();
    Ok(FetchResponse {
        status,
        headers,
        url,
        body: response
            .bytes_stream()
            .map(|chunk| chunk.map_err(map_reqwest_error))
            .boxed(),
    })
}

/// The request URL is reported separately, sanitized, so it is dropped from
/// reqwest's own text, which would repeat it with its query string.
fn map_reqwest_error(error: reqwest::Error) -> FetchError {
    let error = error.without_url();
    if error.is_builder() {
        FetchError::Other(SourceError::new(&error))
    } else if error.is_connect() {
        FetchError::Connect(SourceError::new(&error))
    } else if error.is_timeout() {
        FetchError::Timeout
    } else {
        FetchError::Io(SourceError::new(&error))
    }
}

const CLIENTS_PER_TRANSPORT: usize = 8;

fn build_client(
    proxy: &ProxyConfig,
    pool_max_idle_per_host: usize,
) -> Result<Client, reqwest::Error> {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(10_000))
        .pool_max_idle_per_host(pool_max_idle_per_host)
        .pool_idle_timeout(Some(Duration::from_secs(30)))
        .tcp_keepalive(Some(Duration::from_secs(20)));
    apply_proxy(builder, proxy).build()
}

fn apply_proxy(mut builder: reqwest::ClientBuilder, proxy: &ProxyConfig) -> reqwest::ClientBuilder {
    let http = proxy.http_url.as_deref().or(proxy.all_url.as_deref());
    let https = proxy.https_url.as_deref().or(proxy.all_url.as_deref());
    if let Some(url) = http
        && let Ok(reqwest_proxy) = reqwest::Proxy::http(url)
    {
        builder = apply_no_proxy(builder, reqwest_proxy, &proxy.no_proxy);
    }
    if let Some(url) = https
        && let Ok(reqwest_proxy) = reqwest::Proxy::https(url)
    {
        builder = apply_no_proxy(builder, reqwest_proxy, &proxy.no_proxy);
    }
    builder
}

fn apply_no_proxy(
    builder: reqwest::ClientBuilder,
    proxy: reqwest::Proxy,
    no_proxy: &Option<String>,
) -> reqwest::ClientBuilder {
    match no_proxy.as_deref().map(reqwest::NoProxy::from_string) {
        Some(Some(no_proxy)) => builder.proxy(proxy.no_proxy(Some(no_proxy))),
        _ => builder.proxy(proxy),
    }
}
