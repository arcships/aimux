//! Shared HTTP exchange replay helper for `aimux-ops` integration tests
//! (temporary Schema 3 wiremock bridge; replaced by `ReplaySession` in Step 4).

use aimux_devtools::recording::{Captured, Exchange, Recording};
use base64::Engine;
use serde_json::Value;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Replay the ordered HTTP exchanges of a Schema 3 `Recording`.
/// Request paths, methods, and JSON bodies must match; omitted headers are ignored.
pub async fn mount_recording(server: &MockServer, recording: &Recording) {
    struct RecordedExchanges {
        exchanges: Vec<Exchange>,
        next: std::sync::atomic::AtomicUsize,
    }
    impl Respond for RecordedExchanges {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            use std::sync::atomic::Ordering;
            let index = self.next.load(Ordering::SeqCst);
            let Some(exchange) = self.exchanges.get(index) else {
                return ResponseTemplate::new(409);
            };
            let url = url::Url::parse(&exchange.request.url).unwrap();
            let body_matches = match &exchange.request.body {
                Captured::Captured { value: encoded } => {
                    let expected_bytes = base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .unwrap();
                    let expected: Value = serde_json::from_slice(&expected_bytes).unwrap();
                    serde_json::from_slice::<Value>(&request.body).ok().as_ref() == Some(&expected)
                }
                Captured::NotApplicable => request.body.is_empty(),
                Captured::Forbidden { .. } | Captured::Missing { .. } => false,
            };
            if request.method.as_str() != exchange.request.method
                || request.url.path() != url.path()
                || request.url.query() != url.query()
                || !body_matches
            {
                return ResponseTemplate::new(400);
            }
            self.next.fetch_add(1, Ordering::SeqCst);
            let response = exchange
                .response
                .as_ref()
                .expect("HTTP responses checked at mount");
            let mut body_bytes = Vec::new();
            if let Captured::Captured { value: chunks } = &exchange.chunks {
                for chunk in chunks {
                    body_bytes.extend_from_slice(
                        &base64::engine::general_purpose::STANDARD
                            .decode(&chunk.data)
                            .unwrap(),
                    );
                }
            }
            let content_type = response
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-type"))
                .and_then(|header| header.value.as_deref())
                .unwrap_or("application/json");
            let mut template =
                ResponseTemplate::new(response.status).set_body_raw(body_bytes, content_type);
            for header in &response.headers {
                if let Some(value) = &header.value
                    && !header.name.eq_ignore_ascii_case("content-type")
                    && !header.name.eq_ignore_ascii_case("content-length")
                    && !header.name.eq_ignore_ascii_case("connection")
                {
                    template = template.insert_header(header.name.as_str(), value.as_str());
                }
            }
            template
        }
    }
    assert!(recording.complete, "cannot replay an incomplete recording");
    assert!(
        recording.exchanges.iter().all(|e| e.response.is_some()),
        "wire replay requires HTTP responses; replay transport failures through the normalized result/error"
    );
    Mock::given(wiremock::matchers::any())
        .respond_with(RecordedExchanges {
            exchanges: recording.exchanges.clone(),
            next: std::sync::atomic::AtomicUsize::new(0),
        })
        .mount(server)
        .await;
}
