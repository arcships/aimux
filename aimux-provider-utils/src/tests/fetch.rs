use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use crate::fetch::{
    Fetch, FetchError, FetchRequest, FetchResponse, ProxyConfig, ReqwestFetch, default_fetch,
    default_transport, set_default_transport,
};

/// A fake HTTP proxy answering every request with `ok`; returns its URL
/// and the request lines it saw.
async fn fake_proxy() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                log.lock()
                    .unwrap()
                    .push(text.lines().next().unwrap_or_default().to_string());
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    (format!("http://{address}"), seen)
}

fn get(url: &str) -> FetchRequest {
    FetchRequest::new(Method::GET, Url::parse(url).unwrap())
}

/// The proxy belongs to the transport, as the AI SDK leaves routing to
/// the `fetch` a provider is given: a `ReqwestFetch` with a proxy sends
/// through it, whatever the process default is.
#[tokio::test]
async fn a_transport_routes_through_its_own_proxy() {
    let (proxy, seen) = fake_proxy().await;
    let transport = ReqwestFetch::new(ProxyConfig {
        http_url: Some(proxy),
        ..ProxyConfig::default()
    });
    let response = transport
        .fetch(get("http://upstream.invalid/v1/models"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["GET http://upstream.invalid/v1/models HTTP/1.1"]
    );
}

#[tokio::test]
async fn idle_pool_reuses_connections_across_bursts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::Barrier;

    const BURST: usize = 64;
    async fn connections_used(transport: ReqwestFetch) -> usize {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);
        let server = tokio::spawn(async move {
            let barrier = Arc::new(Barrier::new(BURST));
            while let Ok((socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                let barrier = Arc::clone(&barrier);
                tokio::spawn(async move {
                    let mut socket = BufReader::new(socket);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match socket.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) if line == "\r\n" => {
                                barrier.wait().await;
                                if socket
                                    .get_mut()
                                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(_) => {}
                        }
                    }
                });
            }
        });
        for _ in 0..2 {
            tokio::time::timeout(
                Duration::from_secs(10),
                futures::future::join_all((0..BURST).map(|_| async {
                    let response = transport.fetch(get(&url)).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let mut body = response.bytes_stream();
                    assert_eq!(body.next().await.unwrap().unwrap(), "ok");
                    assert!(body.next().await.is_none());
                })),
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        server.abort();
        accepted.load(Ordering::Relaxed)
    }

    let direct = ReqwestFetch::new(ProxyConfig {
        all_url: Some("http://127.0.0.1:9".into()),
        no_proxy: Some("127.0.0.1".into()),
        ..ProxyConfig::default()
    });
    assert_eq!(connections_used(direct.clone()).await, BURST);
    assert_eq!(
        connections_used(direct.clone().with_pool_max_idle_per_host(10)).await,
        2 * BURST - 10
    );
    assert_eq!(
        connections_used(direct.with_pool_max_idle_per_host(2)).await,
        2 * BURST - 2
    );
}

/// A refused connection keeps reqwest's whole chain down to the OS error,
/// and drops the URL, whose query may carry an API key.
#[tokio::test]
async fn a_refused_connection_keeps_its_chain_without_the_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (_peer, _) = listener.accept().await.unwrap();
    let address = connection.local_addr().unwrap();
    let direct = ProxyConfig {
        all_url: Some("http://127.0.0.1:9".into()),
        no_proxy: Some("127.0.0.1".into()),
        ..ProxyConfig::default()
    };
    let error = ReqwestFetch::new(direct)
        .fetch(get(&format!("http://{address}/v1?key=SECRET")))
        .await
        .unwrap_err();
    let FetchError::Connect(source) = &error else {
        panic!("{error:?}")
    };
    let chain: Vec<&str> = std::iter::successors(Some(source), |error| error.cause.as_deref())
        .map(|error| error.message.as_str())
        .collect();
    assert!(chain.len() > 1, "{chain:?}");
    assert!(
        chain.iter().all(|message| !message.contains("SECRET")),
        "{chain:?}"
    );
    assert!(
        chain.last().unwrap().to_lowercase().contains("refused"),
        "{chain:?}"
    );

    let api = crate::handle_fetch_error::fetch_error_to_ai_mux_error(
        error.clone(),
        "https://api.example/v1",
        &serde_json::Value::Null,
    );
    let aimux_provider::AiMuxError::ApiCall(api) = api else {
        panic!("{api:?}")
    };
    assert!(api.is_retryable);
    assert!(
        matches!(&api.cause, Some(aimux_provider::ErrorCause::Source(cause)) if cause == source),
        "{:?}",
        api.cause
    );
}

/// `default_fetch` is read per request: replacing the default transport
/// reroutes a transport handle taken later, and the WebSocket connector
/// and download hops read the same settings.
#[tokio::test]
#[serial_test::serial]
async fn the_default_transport_can_be_replaced() {
    let (proxy, seen) = fake_proxy().await;
    let previous = default_transport();
    let config = ProxyConfig {
        http_url: Some(proxy),
        no_proxy: Some("localhost,127.0.0.1".to_string()),
        ..ProxyConfig::default()
    };
    set_default_transport(ReqwestFetch::new(config.clone()));
    assert_eq!(default_transport().proxy(), &config);
    let response = default_fetch()
        .fetch(get("http://upstream.invalid/v1"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(seen.lock().unwrap().len(), 1);
    set_default_transport((*previous).clone());
    assert_eq!(default_transport().proxy(), previous.proxy());
}

#[tokio::test]
async fn from_bytes_serves_the_body_once() {
    let url = Url::parse("https://example.test/").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(http::header::CONTENT_LENGTH, "5".parse().unwrap());
    let response = FetchResponse::from_bytes(StatusCode::OK, headers, url, Bytes::from("hello"));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.content_length(), Some(5));
    let chunks: Vec<_> = response.bytes_stream().collect().await;
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].as_ref().unwrap(), &Bytes::from("hello"));
}

#[test]
fn default_fetch_is_a_single_process_wide_leaf() {
    assert!(Arc::ptr_eq(&default_fetch(), &default_fetch()));
}
