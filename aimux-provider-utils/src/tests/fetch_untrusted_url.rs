use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{Method, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_provider::AiMuxError;

use crate::diagnostic_scope::{DiagnosticScope, ExchangeMeta, ExchangePhase};
use crate::fetch::{
    Fetch, FetchRequest, PinnedFetch, ProxyConfig, ReqwestFetch, default_transport,
    set_default_transport,
};
use crate::fetch_observer::{
    FetchExchangeTerminal, FetchObserver, ObservedRequest, ObservedResponseHead,
};
use crate::fetch_untrusted_url::{
    DownloadConnectionPolicy, DownloadUserAgentPolicy, MAX_DOWNLOAD_REDIRECTS,
    UntrustedDownloadError, UntrustedDownloadRequest, download_untrusted_url,
    download_untrusted_with_origins,
};

struct RestoreDefaultTransport(Arc<ReqwestFetch>);

impl Drop for RestoreDefaultTransport {
    fn drop(&mut self) {
        set_default_transport((*self.0).clone());
    }
}

fn direct_req(url: String, max_bytes: Option<usize>) -> UntrustedDownloadRequest {
    UntrustedDownloadRequest {
        url,
        abort_signal: None,
        max_bytes,
        connection: DownloadConnectionPolicy::Direct,
        user_agent: DownloadUserAgentPolicy::Fixed("aimux/0.7.0".into()),
    }
}

async fn fake_proxy(body: &'static [u8]) -> (String, Arc<Mutex<Vec<String>>>) {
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
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });
    (format!("http://{address}"), seen)
}

#[tokio::test]
#[serial_test::serial]
async fn connection_policies_enforce_direct_vs_default_transport_proxy() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/direct"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"direct-ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let port = server.address().port();

    let (proxy_url, proxy_seen) = fake_proxy(b"proxied-ok").await;
    let _restore = RestoreDefaultTransport(default_transport());
    // Keep parallel loopback mock-server tests direct while routing `.invalid` via fake_proxy.
    let proxy_cfg = ProxyConfig {
        http_url: Some(proxy_url),
        no_proxy: Some("localhost,127.0.0.1".into()),
        ..ProxyConfig::default()
    };
    set_default_transport(ReqwestFetch::new(proxy_cfg.clone()));

    // 1. DefaultTransportProxy routes through default_transport().proxy() (D26).
    let proxied = download_untrusted_with_origins(
        UntrustedDownloadRequest {
            url: "http://upstream.invalid/proxied".into(),
            abort_signal: None,
            max_bytes: None,
            connection: DownloadConnectionPolicy::DefaultTransportProxy,
            user_agent: DownloadUserAgentPolicy::RequestHeader,
        },
        Vec::new(),
        Some("http://upstream.invalid".into()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(proxied.data, b"proxied-ok");
    assert_eq!(proxy_seen.lock().unwrap().len(), 1);

    // 2. Direct policy bypasses default_transport proxy (never hits fake_proxy).
    let direct_err = download_untrusted_with_origins(
        direct_req("http://upstream.invalid/direct".into(), None),
        Vec::new(),
        Some("http://upstream.invalid".into()),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(direct_err, UntrustedDownloadError::Transport(_)),
        "{direct_err:?}"
    );
    assert_eq!(
        proxy_seen.lock().unwrap().len(),
        1,
        "Direct connection policy must not route through default_transport proxy"
    );

    // 3. PinnedFetch::direct connects directly to pinned addresses, bypassing proxy.
    let pinned_url = Url::parse(&format!("http://pinned-direct.invalid:{port}/direct")).unwrap();
    let resp = PinnedFetch::direct(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
        .fetch(FetchRequest::new(Method::GET, pinned_url))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(proxy_seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn fixed_user_agent_policy_sends_exact_header_across_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hop1"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/hop2"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/hop2"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/octet-stream")
                .set_body_bytes(b"payload".to_vec()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let response = download_untrusted_with_origins(
        direct_req(format!("{}/hop1", server.uri()), None),
        Vec::new(),
        Some(server.uri()),
        None,
    )
    .await
    .unwrap();

    assert_eq!(response.data, b"payload");
    assert_eq!(
        response.media_type.as_deref(),
        Some("application/octet-stream")
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for req in &requests {
        assert_eq!(req.headers.get("user-agent").unwrap(), "aimux/0.7.0");
    }
}

#[tokio::test]
async fn request_header_policy_strips_caller_headers_off_credentialed_origin_keeping_only_ua() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/asset"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let response = download_untrusted_with_origins(
        UntrustedDownloadRequest {
            url: format!("{}/asset", server.uri()),
            abort_signal: None,
            max_bytes: None,
            connection: DownloadConnectionPolicy::Direct,
            user_agent: DownloadUserAgentPolicy::RequestHeader,
        },
        vec![
            ("authorization".into(), "Bearer secret".into()),
            ("x-api-key".into(), "secret-key".into()),
            ("user-agent".into(), "custom-agent/1.0".into()),
        ],
        Some(server.uri()),
        Some("https://credentialed.example".into()),
    )
    .await
    .unwrap();

    assert_eq!(response.data, b"ok");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].headers.contains_key("authorization"));
    assert!(!requests[0].headers.contains_key("x-api-key"));
    assert_eq!(
        requests[0].headers.get("user-agent").unwrap(),
        "custom-agent/1.0"
    );
}

#[tokio::test]
async fn redirect_limit_allows_ten_hops_and_rejects_eleventh() {
    let server = MockServer::start().await;
    for hop in 0..MAX_DOWNLOAD_REDIRECTS {
        Mock::given(method("GET"))
            .and(path(format!("/hop-{hop}")))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("/hop-{}", hop + 1).as_str()),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/hop-{MAX_DOWNLOAD_REDIRECTS}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ten-ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let ok = download_untrusted_with_origins(
        direct_req(format!("{}/hop-0", server.uri()), None),
        Vec::new(),
        Some(server.uri()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok.data, b"ten-ok");

    let loop_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/loop"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/loop"))
        .mount(&loop_server)
        .await;

    let err = download_untrusted_with_origins(
        direct_req(format!("{}/loop", loop_server.uri()), None),
        Vec::new(),
        Some(loop_server.uri()),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        UntrustedDownloadError::TooManyRedirects {
            status: StatusCode::FOUND,
            max_redirects: MAX_DOWNLOAD_REDIRECTS,
        }
    ));
    assert_eq!(
        loop_server.received_requests().await.unwrap().len(),
        MAX_DOWNLOAD_REDIRECTS + 1
    );
}

#[tokio::test]
async fn non_http_redirect_scheme_and_http_status_and_size_limit_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/data-redirect"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "data:text/plain,forged"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 16]))
        .mount(&server)
        .await;

    let scheme_err = download_untrusted_with_origins(
        direct_req(format!("{}/data-redirect", server.uri()), None),
        Vec::new(),
        Some(server.uri()),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            &scheme_err,
            UntrustedDownloadError::NonHttpRedirectScheme {
                status: StatusCode::FOUND,
                scheme,
                sanitized_target,
            } if scheme == "data" && sanitized_target == "data:text/plain,forged"
        ),
        "{scheme_err:?}"
    );

    let status_err = download_untrusted_with_origins(
        direct_req(format!("{}/missing", server.uri()), None),
        Vec::new(),
        Some(server.uri()),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        status_err,
        UntrustedDownloadError::HttpStatus {
            status: StatusCode::NOT_FOUND
        }
    ));

    let cl_size_err = download_untrusted_with_origins(
        direct_req(format!("{}/big", server.uri()), Some(8)),
        Vec::new(),
        Some(server.uri()),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        cl_size_err,
        UntrustedDownloadError::SizeLimitExceeded { max_bytes: 8 }
    ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut req_buf = vec![0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let _ = socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n\
                      5\r\nhello\r\n5\r\nworld\r\n0\r\n\r\n",
                )
                .await;
        }
    });
    let origin = format!("http://{addr}");
    let chunk_size_err = download_untrusted_with_origins(
        direct_req(format!("{origin}/chunked"), Some(8)),
        Vec::new(),
        Some(origin),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        chunk_size_err,
        UntrustedDownloadError::SizeLimitExceeded { max_bytes: 8 }
    ));
}

#[tokio::test]
async fn diagnostic_scope_counts_each_redirect_hop_and_preserves_prepare_phase() {
    struct HopRecorder {
        started: Mutex<Vec<(String, ExchangePhase, u32)>>,
        locations: Mutex<Vec<String>>,
        finished: Mutex<Vec<(u32, FetchExchangeTerminal)>>,
    }

    impl FetchObserver for HopRecorder {
        fn on_request_started(&self, meta: &ExchangeMeta, _request: ObservedRequest<'_>) {
            self.started.lock().unwrap().push((
                meta.call_id.to_string(),
                meta.phase,
                meta.exchange_index,
            ));
        }

        fn on_response_head(&self, _meta: &ExchangeMeta, response: ObservedResponseHead<'_>) {
            for (k, v) in
                crate::extract_response_headers::extract_response_header_pairs(response.headers)
            {
                if k == "location" {
                    self.locations.lock().unwrap().push(v);
                }
            }
        }

        fn on_exchange_finished(
            &self,
            meta: &ExchangeMeta,
            _offset: Duration,
            terminal: &FetchExchangeTerminal,
        ) {
            self.finished
                .lock()
                .unwrap()
                .push((meta.exchange_index, terminal.clone()));
        }
    }

    let server = MockServer::start().await;
    let signed_abs = format!("{}/hop2?X-Amz-Signature=SIG1", server.uri());
    Mock::given(method("GET"))
        .and(path("/hop1"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", signed_abs.as_str()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/hop2"))
        .and(query_param("X-Amz-Signature", "SIG1"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "/final?token=SIG2#frag=SIG3"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/final"))
        .and(query_param("token", "SIG2"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"done".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let recorder = Arc::new(HopRecorder {
        started: Mutex::new(Vec::new()),
        locations: Mutex::new(Vec::new()),
        finished: Mutex::new(Vec::new()),
    });
    let observer: Arc<dyn FetchObserver> = recorder.clone();
    let scope = DiagnosticScope::new("prep-dl", vec![observer]).with_phase(ExchangePhase::Prepare);

    let response = DiagnosticScope::scope(
        Some(scope),
        download_untrusted_with_origins(
            direct_req(format!("{}/hop1", server.uri()), None),
            Vec::new(),
            Some(server.uri()),
            None,
        ),
    )
    .await
    .unwrap();

    assert_eq!(response.data, b"done");
    assert_eq!(
        *recorder.started.lock().unwrap(),
        vec![
            ("prep-dl".into(), ExchangePhase::Prepare, 1),
            ("prep-dl".into(), ExchangePhase::Prepare, 2),
            ("prep-dl".into(), ExchangePhase::Prepare, 3),
        ]
    );
    assert_eq!(
        *recorder.locations.lock().unwrap(),
        vec![format!("{}/hop2", server.uri()), "/final".to_owned()]
    );
    let finished = recorder.finished.lock().unwrap().clone();
    assert_eq!(finished.len(), 3);
    assert_eq!(finished[2], (3, FetchExchangeTerminal::Eof));
}

#[tokio::test]
async fn public_download_untrusted_url_rejects_loopback_before_connecting() {
    let err = download_untrusted_url(direct_req("http://127.0.0.1:9/secret".into(), None))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            UntrustedDownloadError::InvalidTarget(AiMuxError::InvalidArgument { ref message, .. })
                if message == "download URL targets a non-public address: 127.0.0.1"
        ),
        "{err:?}"
    );
}
