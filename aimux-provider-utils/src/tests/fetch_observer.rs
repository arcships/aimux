use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use jiff::Timestamp;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_provider::{AbortSignal, SourceError};

use crate::diagnostic_scope::{DiagnosticScope, ExchangeMeta};
use crate::fetch::{Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse};
use crate::fetch_observer::{
    FetchErrorKind, FetchExchangeTerminal, FetchObserver, ObservedFetch, ObservedRequest,
    ObservedResponseHead, observe_fetch,
};
use crate::http::HttpRequest;
use crate::post_to_api::post_json_to_api;
use crate::resolvable::Resolvable;
use crate::response_handler::{
    create_json_response_handler, create_status_code_error_response_handler,
};
use crate::sigv4_fetch::{AwsCredentials, SigV4AuthFetch, SigV4Fetch, SigV4Signing};
use crate::user_agent_fetch::UserAgentFetch;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Started {
        exchange_id: String,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Bytes,
    },
    Head {
        exchange_id: String,
        status: u16,
    },
    Chunk {
        exchange_id: String,
        data: Bytes,
    },
    Finished {
        exchange_id: String,
        terminal: FetchExchangeTerminal,
    },
}

#[derive(Default)]
struct RecordingObserver {
    events: Mutex<Vec<Event>>,
}

impl RecordingObserver {
    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }
}

impl FetchObserver for RecordingObserver {
    fn on_request_started(&self, meta: &ExchangeMeta, request: ObservedRequest<'_>) {
        let mut headers: Vec<(String, String)> = request
            .headers
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
            .collect();
        headers.sort();
        self.events.lock().unwrap().push(Event::Started {
            exchange_id: meta.exchange_id(),
            method: request.method.as_str().to_owned(),
            url: request.url.as_str().to_owned(),
            headers,
            body: request.body.clone(),
        });
    }

    fn on_response_head(&self, meta: &ExchangeMeta, response: ObservedResponseHead<'_>) {
        self.events.lock().unwrap().push(Event::Head {
            exchange_id: meta.exchange_id(),
            status: response.status.as_u16(),
        });
    }

    fn on_response_chunk(&self, meta: &ExchangeMeta, _offset: Duration, chunk: &Bytes) {
        self.events.lock().unwrap().push(Event::Chunk {
            exchange_id: meta.exchange_id(),
            data: chunk.clone(),
        });
    }

    fn on_exchange_finished(
        &self,
        meta: &ExchangeMeta,
        _offset: Duration,
        terminal: &FetchExchangeTerminal,
    ) {
        self.events.lock().unwrap().push(Event::Finished {
            exchange_id: meta.exchange_id(),
            terminal: terminal.clone(),
        });
    }
}

struct CaptureLeaf {
    seen: Mutex<Vec<FetchRequest>>,
    body: Bytes,
}

#[async_trait]
impl Fetch for CaptureLeaf {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let url = request.url.clone();
        self.seen.lock().unwrap().push(request);
        Ok(FetchResponse::from_bytes(
            StatusCode::OK,
            HeaderMap::new(),
            url,
            self.body.clone(),
        ))
    }
}

fn fixed_time() -> Timestamp {
    jiff::tz::Offset::UTC
        .to_timestamp(jiff::civil::date(2025, 1, 2).at(3, 4, 5, 0))
        .unwrap()
}

#[tokio::test]
async fn observed_fetch_sits_after_sigv4_and_user_agent_decorators_and_never_doubles() {
    let leaf = Arc::new(CaptureLeaf {
        seen: Mutex::new(Vec::new()),
        body: Bytes::from_static(br#"{"ok":true}"#),
    });
    let creds = AwsCredentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        session_token: Some("SESSION".into()),
        region: "us-east-1".into(),
    };
    let signing = SigV4Fetch::new(
        leaf.clone(),
        Resolvable::from(creds),
        "bedrock",
        SigV4Signing::Aws4Fetch,
    )
    .with_clock(fixed_time);
    let auth_fetch: FetchFunction = Arc::new(
        SigV4AuthFetch::new(signing, leaf.clone(), HeaderName::from_static("x-api-key"))
            .with_user_agent("5.0.88", "ai-sdk-amazon-bedrock/5.0.155"),
    );
    let decorated: FetchFunction = Arc::new(UserAgentFetch {
        inner: Some(auth_fetch),
        provider_utils: Some("5.0.88"),
        suffix: Some("extra-agent/1.0".into()),
    });
    // Wrapping an already-observed decorator chain must be a no-op.
    let wrapped = observe_fetch(decorated);
    assert!(wrapped.is_observed());

    let observer = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new(
        "call-sigv4",
        vec![observer.clone() as Arc<dyn FetchObserver>],
    );

    let mut req = FetchRequest::new(
        Method::POST,
        "https://bedrock-runtime.us-east-1.amazonaws.com/model/test/converse"
            .parse()
            .unwrap(),
    );
    req.headers.insert(
        http::header::USER_AGENT,
        HeaderValue::from_static("ai-sdk-provider-utils/5.0.87"),
    );
    req.headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    req.body = Bytes::from_static(br#"{"hello":"world"}"#);

    let response = DiagnosticScope::scope(Some(scope), wrapped.fetch(req))
        .await
        .unwrap();
    let _ = response.bytes_stream().collect::<Vec<_>>().await;

    let leaf_requests = leaf.seen.lock().unwrap();
    assert_eq!(leaf_requests.len(), 1);
    let mut leaf_headers: Vec<(String, String)> = leaf_requests[0]
        .headers
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
        .collect();
    leaf_headers.sort();

    let events = observer.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Started { .. }))
            .count(),
        1,
        "observer must fire exactly once even through nested decorators"
    );
    let Event::Started { headers, body, .. } = &events[0] else {
        panic!("expected Started event first, got {events:?}");
    };
    assert_eq!(
        headers, &leaf_headers,
        "observer must see exact signed wire headers"
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "authorization" && v.starts_with("AWS4-HMAC-SHA256"))
    );
    assert!(headers.iter().any(|(k, _)| k == "x-amz-date"));
    assert!(headers.iter().any(|(k, _)| k == "x-amz-security-token"));
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "user-agent" && v.contains("ai-sdk-amazon-bedrock/5.0.155"))
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "content-type" && v == "application/json")
    );
    assert_eq!(body, &Bytes::from_static(br#"{"hello":"world"}"#));
    assert!(matches!(
        events.last(),
        Some(Event::Finished {
            terminal: FetchExchangeTerminal::Eof,
            ..
        })
    ));
}

#[tokio::test]
async fn zero_copy_passthrough_when_scope_absent_or_observers_empty() {
    let payload = Bytes::from_static(b"passthrough-payload");
    let leaf = Arc::new(CaptureLeaf {
        seen: Mutex::new(Vec::new()),
        body: payload.clone(),
    });
    let observed = ObservedFetch::new(leaf.clone());
    let req_body = Bytes::from_static(b"request-bytes");

    for scope in [None, Some(DiagnosticScope::without_observers("call-empty"))] {
        let mut req = FetchRequest::new(Method::POST, "https://example.test/v1".parse().unwrap());
        req.body = req_body.clone();
        let response = DiagnosticScope::scope(scope, observed.fetch(req))
            .await
            .unwrap();
        let chunks: Vec<Bytes> = response.bytes_stream().map(Result::unwrap).collect().await;
        assert_eq!(chunks.len(), 1);
        assert_eq!(
            chunks[0].as_ptr(),
            payload.as_ptr(),
            "response Bytes must pass through without copying"
        );
    }

    let seen = leaf.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].body.as_ptr(), req_body.as_ptr());
    assert_eq!(seen[1].body.as_ptr(), req_body.as_ptr());
}

#[tokio::test]
async fn streaming_response_is_detached_from_poll_time_task_local_scope() {
    struct ChunkedLeaf;

    #[async_trait]
    impl Fetch for ChunkedLeaf {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            let chunks = vec![
                Ok(Bytes::from_static(b"chunk-1")),
                Ok(Bytes::from_static(b"chunk-2")),
            ];
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body: stream::iter(chunks).boxed(),
            })
        }
    }

    let observed = ObservedFetch::new(Arc::new(ChunkedLeaf));
    let original_observer = Arc::new(RecordingObserver::default());
    let unrelated_observer = Arc::new(RecordingObserver::default());

    let original_scope = DiagnosticScope::new(
        "call-original",
        vec![original_observer.clone() as Arc<dyn FetchObserver>],
    );
    let response = DiagnosticScope::scope(
        Some(original_scope),
        observed.fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/stream".parse().unwrap(),
        )),
    )
    .await
    .unwrap();

    // Poll the response body on a different spawned task inside an unrelated scope.
    let unrelated_scope = DiagnosticScope::new(
        "call-unrelated",
        vec![unrelated_observer.clone() as Arc<dyn FetchObserver>],
    );
    let body = response.bytes_stream();
    let collected = tokio::spawn(DiagnosticScope::scope(Some(unrelated_scope), async move {
        body.map(Result::unwrap).collect::<Vec<_>>().await
    }))
    .await
    .unwrap();

    assert_eq!(
        collected,
        vec![
            Bytes::from_static(b"chunk-1"),
            Bytes::from_static(b"chunk-2")
        ]
    );
    assert!(
        unrelated_observer.events().is_empty(),
        "poll-time scope must never hijack an already-opened stream"
    );
    let events = original_observer.events();
    assert_eq!(events.len(), 5);
    assert!(matches!(&events[0], Event::Started { exchange_id, .. } if exchange_id == "0.1.1"));
    assert!(
        matches!(&events[1], Event::Head { exchange_id, status: 200 } if exchange_id == "0.1.1")
    );
    assert!(
        matches!(&events[2], Event::Chunk { data, .. } if data == &Bytes::from_static(b"chunk-1"))
    );
    assert!(
        matches!(&events[3], Event::Chunk { data, .. } if data == &Bytes::from_static(b"chunk-2"))
    );
    assert!(matches!(
        &events[4],
        Event::Finished { exchange_id, terminal: FetchExchangeTerminal::Eof } if exchange_id == "0.1.1"
    ));
}

#[tokio::test]
async fn redirect_hops_increment_exchange_index_independently() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hop1"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/hop2"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/hop2"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/final"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/final"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;

    let observer = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new(
        "call-redirect",
        vec![observer.clone() as Arc<dyn FetchObserver>],
    );

    let result: serde_json::Value = DiagnosticScope::scope(
        Some(scope),
        post_json_to_api(
            HttpRequest {
                url: format!("{}/hop1", server.uri()),
                ..Default::default()
            },
            serde_json::json!({"hello": "redirect"}),
            create_json_response_handler(),
            create_status_code_error_response_handler(),
        ),
    )
    .await
    .unwrap()
    .value;
    assert_eq!(result["ok"], true);

    let events = observer.events();
    let started_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Started { exchange_id, .. } => Some(exchange_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(started_ids, vec!["0.1.1", "0.1.2", "0.1.3"]);

    let finished: Vec<(&str, &FetchExchangeTerminal)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Finished {
                exchange_id,
                terminal,
            } => Some((exchange_id.as_str(), terminal)),
            _ => None,
        })
        .collect();
    assert_eq!(
        finished,
        vec![
            ("0.1.1", &FetchExchangeTerminal::Abandoned),
            ("0.1.2", &FetchExchangeTerminal::Abandoned),
            ("0.1.3", &FetchExchangeTerminal::Eof),
        ]
    );
}

#[tokio::test]
async fn early_drop_stream_error_and_in_flight_cancel_each_finish_exactly_once() {
    // 1. Early drop after first chunk -> Abandoned once.
    struct TwoChunkLeaf;
    #[async_trait]
    impl Fetch for TwoChunkLeaf {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body: stream::iter(vec![
                    Ok(Bytes::from_static(b"first")),
                    Ok(Bytes::from_static(b"second")),
                ])
                .boxed(),
            })
        }
    }

    let obs_drop = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new("c1", vec![obs_drop.clone() as Arc<dyn FetchObserver>]);
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(TwoChunkLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/drop".parse().unwrap(),
        )),
    )
    .await
    .unwrap()
    .bytes_stream();
    assert_eq!(
        body.next().await.unwrap().unwrap(),
        Bytes::from_static(b"first")
    );
    drop(body);

    let finished: Vec<_> = obs_drop
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Finished { .. }))
        .collect();
    assert_eq!(
        finished,
        vec![Event::Finished {
            exchange_id: "0.1.1".into(),
            terminal: FetchExchangeTerminal::Abandoned,
        }]
    );

    // 2. Stream mid-body error -> Error(Io) once, even after drop.
    struct FailingStreamLeaf;
    #[async_trait]
    impl Fetch for FailingStreamLeaf {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body: stream::iter(vec![
                    Ok(Bytes::from_static(b"part")),
                    Err(FetchError::Io(SourceError::from("reset by peer"))),
                ])
                .boxed(),
            })
        }
    }

    let obs_err = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new("c2", vec![obs_err.clone() as Arc<dyn FetchObserver>]);
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(FailingStreamLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/err".parse().unwrap(),
        )),
    )
    .await
    .unwrap()
    .bytes_stream();
    assert!(body.next().await.unwrap().is_ok());
    assert!(body.next().await.unwrap().is_err());
    drop(body);

    let finished: Vec<_> = obs_err
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Finished { .. }))
        .collect();
    assert_eq!(finished.len(), 1);
    assert!(matches!(
        &finished[0],
        Event::Finished {
            terminal: FetchExchangeTerminal::Error {
                kind: FetchErrorKind::Io,
                ..
            },
            ..
        }
    ));

    // 3. Connect failure before response head -> Started + Finished(Connect), no Head.
    struct ConnectFailLeaf;
    #[async_trait]
    impl Fetch for ConnectFailLeaf {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Err(FetchError::Connect(SourceError::from("refused")))
        }
    }

    let obs_conn = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new("c3", vec![obs_conn.clone() as Arc<dyn FetchObserver>]);
    let err = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(ConnectFailLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/conn".parse().unwrap(),
        )),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FetchError::Connect(_)));
    let events = obs_conn.events();
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], Event::Started { .. }));
    assert!(matches!(
        &events[1],
        Event::Finished {
            terminal: FetchExchangeTerminal::Error {
                kind: FetchErrorKind::Connect,
                ..
            },
            ..
        }
    ));

    // 4. In-flight future dropped via AbortSignal -> Error(Aborted) once.
    struct HangingLeaf;
    #[async_trait]
    impl Fetch for HangingLeaf {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    let obs_cancel = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new("c4", vec![obs_cancel.clone() as Arc<dyn FetchObserver>]);
    let signal = AbortSignal::new();
    let mut req = FetchRequest::new(Method::GET, "https://example.test/hang".parse().unwrap());
    req.signal = Some(signal.clone());

    let observed = ObservedFetch::new(Arc::new(HangingLeaf));
    let cancel_signal = signal.clone();
    DiagnosticScope::scope(Some(scope), async move {
        let mut fut = Box::pin(observed.fetch(req));
        tokio::select! {
            _ = &mut fut => panic!("hanging fetch must not complete"),
            () = async {
                tokio::task::yield_now().await;
                cancel_signal.abort();
            } => {}
        }
    })
    .await;

    let events = obs_cancel.events();
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], Event::Started { .. }));
    assert!(matches!(
        &events[1],
        Event::Finished {
            terminal: FetchExchangeTerminal::Error {
                kind: FetchErrorKind::Aborted,
                ..
            },
            ..
        }
    ));

    // 5. Response body stream dropped after AbortSignal fired -> Error(Aborted), not Abandoned.
    let obs_body_abort = Arc::new(RecordingObserver::default());
    let scope = DiagnosticScope::new("c5", vec![obs_body_abort.clone() as Arc<dyn FetchObserver>]);
    let body_signal = AbortSignal::new();
    let mut body_req = FetchRequest::new(
        Method::GET,
        "https://example.test/abort-body".parse().unwrap(),
    );
    body_req.signal = Some(body_signal.clone());
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(TwoChunkLeaf)).fetch(body_req),
    )
    .await
    .unwrap()
    .bytes_stream();
    assert_eq!(
        body.next().await.unwrap().unwrap(),
        Bytes::from_static(b"first")
    );
    body_signal.abort();
    drop(body);

    let finished: Vec<_> = obs_body_abort
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Finished { .. }))
        .collect();
    assert_eq!(finished.len(), 1);
    assert!(matches!(
        &finished[0],
        Event::Finished {
            terminal: FetchExchangeTerminal::Error {
                kind: FetchErrorKind::Aborted,
                ..
            },
            ..
        }
    ));
}

#[tokio::test]
async fn with_on_close_fires_strictly_after_exchange_finished_across_all_terminal_paths() {
    struct LogObserver {
        log: Arc<Mutex<Vec<String>>>,
        panic_on_head: bool,
    }

    impl FetchObserver for LogObserver {
        fn on_response_head(&self, _meta: &ExchangeMeta, _response: ObservedResponseHead<'_>) {
            if self.panic_on_head {
                panic!("simulated observer panic in on_response_head");
            }
        }

        fn on_exchange_finished(
            &self,
            meta: &ExchangeMeta,
            _offset: Duration,
            terminal: &FetchExchangeTerminal,
        ) {
            let kind = match terminal {
                FetchExchangeTerminal::Eof => "eof",
                FetchExchangeTerminal::Abandoned => "abandoned",
                FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::Connect,
                    ..
                } => "connect",
                FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::Io,
                    ..
                } => "io",
                FetchExchangeTerminal::Error {
                    kind: FetchErrorKind::Aborted,
                    ..
                } => "aborted",
                FetchExchangeTerminal::Error { .. } => "other",
            };
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("finished:{}:{kind}", meta.exchange_id()));
        }
    }

    struct TwoChunkLeaf;
    #[async_trait]
    impl Fetch for TwoChunkLeaf {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body: stream::iter(vec![
                    Ok(Bytes::from_static(b"a")),
                    Ok(Bytes::from_static(b"b")),
                ])
                .boxed(),
            })
        }
    }

    struct ConnectFailLeaf;
    #[async_trait]
    impl Fetch for ConnectFailLeaf {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Err(FetchError::Connect(SourceError::from("refused")))
        }
    }

    struct FailingStreamLeaf;
    #[async_trait]
    impl Fetch for FailingStreamLeaf {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body: stream::iter(vec![Err(FetchError::Io(SourceError::from("reset")))]).boxed(),
            })
        }
    }

    struct HangingLeaf;
    #[async_trait]
    impl Fetch for HangingLeaf {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, FetchError> {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    // 1. EOF fires on_close before body stream is dropped when scope already dropped.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: false,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-eof")
        .with_operation_observers(&[obs])
        .with_on_close(move || close_log.lock().unwrap().push("closed:eof".into()));
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(TwoChunkLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/eof".parse().unwrap(),
        )),
    )
    .await
    .unwrap()
    .bytes_stream();
    assert!(
        log.lock().unwrap().is_empty(),
        "open body must hold close guard"
    );
    while body.next().await.is_some() {}
    assert_eq!(
        *log.lock().unwrap(),
        vec!["finished:0.1.1:eof", "closed:eof"],
        "EOF must release close guard without waiting for stream drop"
    );
    drop(body);

    // 2. Connect error.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: false,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-conn")
        .with_operation_observers(&[obs])
        .with_on_close(move || close_log.lock().unwrap().push("closed:connect".into()));
    let _ = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(ConnectFailLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/conn".parse().unwrap(),
        )),
    )
    .await;
    assert_eq!(
        *log.lock().unwrap(),
        vec!["finished:0.1.1:connect", "closed:connect"]
    );

    // 3. Mid-body Io error.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: false,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-io")
        .with_operation_observers(&[obs])
        .with_on_close(move || close_log.lock().unwrap().push("closed:io".into()));
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(FailingStreamLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/io".parse().unwrap(),
        )),
    )
    .await
    .unwrap()
    .bytes_stream();
    assert!(body.next().await.unwrap().is_err());
    assert_eq!(*log.lock().unwrap(), vec!["finished:0.1.1:io", "closed:io"]);

    // 4. In-flight select! cancellation.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: false,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-cancel")
        .with_operation_observers(&[obs])
        .with_on_close(move || close_log.lock().unwrap().push("closed:cancel".into()));
    let signal = AbortSignal::new();
    let mut req = FetchRequest::new(Method::GET, "https://example.test/hang".parse().unwrap());
    req.signal = Some(signal.clone());
    let observed = ObservedFetch::new(Arc::new(HangingLeaf));
    DiagnosticScope::scope(Some(scope), async move {
        let mut fut = Box::pin(observed.fetch(req));
        tokio::select! {
            _ = &mut fut => panic!("hanging fetch must not complete"),
            () = async {
                tokio::task::yield_now().await;
                signal.abort();
            } => {}
        }
    })
    .await;
    assert_eq!(
        *log.lock().unwrap(),
        vec!["finished:0.1.1:aborted", "closed:cancel"]
    );

    // 5. Early body drop.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: false,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-drop")
        .with_operation_observers(&[obs])
        .with_on_close(move || close_log.lock().unwrap().push("closed:drop".into()));
    let mut body = DiagnosticScope::scope(
        Some(scope),
        ObservedFetch::new(Arc::new(TwoChunkLeaf)).fetch(FetchRequest::new(
            Method::GET,
            "https://example.test/drop".parse().unwrap(),
        )),
    )
    .await
    .unwrap()
    .bytes_stream();
    let _ = body.next().await;
    assert!(log.lock().unwrap().is_empty());
    drop(body);
    assert_eq!(
        *log.lock().unwrap(),
        vec!["finished:0.1.1:abandoned", "closed:drop"]
    );

    // 6. Panic in on_response_head still unwinds guard -> on_exchange_finished -> on_close.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs: Arc<dyn FetchObserver> = Arc::new(LogObserver {
        log: log.clone(),
        panic_on_head: true,
    });
    let close_log = log.clone();
    let scope = DiagnosticScope::without_observers("c-panic")
        .with_operation_observers(&[obs])
        .with_on_close(move || {
            close_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push("closed:panic".into());
        });
    let join = tokio::spawn(DiagnosticScope::scope(Some(scope), async move {
        let observed = ObservedFetch::new(Arc::new(TwoChunkLeaf));
        let _ = observed
            .fetch(FetchRequest::new(
                Method::GET,
                "https://example.test/panic".parse().unwrap(),
            ))
            .await;
    }))
    .await;
    assert!(join.is_err());
    assert_eq!(
        *log.lock().unwrap(),
        vec!["finished:0.1.1:abandoned", "closed:panic"]
    );
}
