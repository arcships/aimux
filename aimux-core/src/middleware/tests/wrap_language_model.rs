use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use regex::Regex;

use super::super::wrap_language_model;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::{LanguageModel, SupportedUrls};
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};

fn urls(media_type: &str, pattern: &str) -> SupportedUrls {
    SupportedUrls(HashMap::from([(
        media_type.to_string(),
        vec![Regex::new(pattern).unwrap()],
    )]))
}

fn keys(urls: &SupportedUrls) -> Vec<&str> {
    let mut keys: Vec<&str> = urls.0.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

struct Model;

#[async_trait]
impl LanguageModel for Model {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_id(&self) -> &str {
        "mock-model"
    }

    async fn supported_urls(&self) -> SupportedUrls {
        tokio::task::yield_now().await;
        urls("image/*", "^https://")
    }

    async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        unreachable!("not called")
    }

    async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> {
        unreachable!("not called")
    }
}

struct Override(Option<SupportedUrls>, AtomicUsize);

#[async_trait]
impl LanguageModelMiddleware for Override {
    async fn override_supported_urls(&self, model: &dyn LanguageModel) -> Option<SupportedUrls> {
        self.1.fetch_add(1, Ordering::SeqCst);
        assert_eq!(model.model_id(), "mock-model");
        tokio::task::yield_now().await;
        self.0.clone()
    }
}

/// `overrideSupportedUrls?.({ model }) ?? model.supportedUrls`
/// (ai@7.0.127 `wrap-language-model.ts:79`): an override wins, its
/// absence forwards the wrapped model's value, and both may be async.
#[tokio::test]
async fn supported_urls_come_from_the_override_else_the_model() {
    let overriding = Arc::new(Override(
        Some(urls("application/pdf", "^https://docs/")),
        AtomicUsize::new(0),
    ));
    let middleware: Arc<dyn LanguageModelMiddleware> = overriding.clone();
    let wrapped = wrap_language_model(Arc::new(Model), &[middleware], None, None);
    assert_eq!(keys(&wrapped.supported_urls().await), ["application/pdf"]);
    assert_eq!(overriding.1.load(Ordering::SeqCst), 1);

    let passing: Arc<dyn LanguageModelMiddleware> = Arc::new(Override(None, AtomicUsize::new(0)));
    let wrapped = wrap_language_model(Arc::new(Model), &[passing], None, None);
    assert_eq!(keys(&wrapped.supported_urls().await), ["image/*"]);

    // The first middleware is the outermost: its override wins.
    let inner: Arc<dyn LanguageModelMiddleware> =
        Arc::new(Override(Some(urls("audio/*", ".*")), AtomicUsize::new(0)));
    let wrapped = wrap_language_model(
        Arc::new(Model),
        &[
            overriding.clone() as Arc<dyn LanguageModelMiddleware>,
            inner,
        ],
        None,
        None,
    );
    assert_eq!(keys(&wrapped.supported_urls().await), ["application/pdf"]);
}
