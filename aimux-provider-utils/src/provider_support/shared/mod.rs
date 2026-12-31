//! Helpers the native packages and the presets share.
//!
//! Providers share HTTP configuration, model discovery, polling and media conversions.
//! Each provider resolves its endpoint and selects its error handler.

mod discovery;
mod error_body;
mod exchange;
mod factory;
mod image_size;
mod media;
mod poll;
mod provider_options;
mod results;
mod search;

pub use discovery::{ModelListLimits, get_model_list, list_data_models};
pub use error_body::{
    json_error_code, message_type_error_response_handler, nested_error_response_handler,
};
pub use exchange::{
    BaseUrl, Endpoint, EndpointConfig, EndpointHeaders, Exchange, HttpEndpoint, ResolveEndpoint,
    SupportedUrlsSource,
};
pub use factory::{VendorFactoryConfig, VendorParts, build_vendor_parts, debug_vendor_settings};
pub use image_size::size_to_aspect_ratio;
pub use media::{audio_input_to_base64, audio_input_to_bytes, video_file_to_url_or_base64};
pub use poll::{
    POLL_INTERVAL_MILLIS_KEY, POLL_INTERVAL_MS_KEY, PollStep, is_poll_control_key,
    poll_interval_ms, poll_until, retry_download,
};
pub use provider_options::namespaced_options;
pub use results::{
    image_response, speech_response, task_failed, transcription_response, unsupported,
    video_response,
};
pub use search::{
    SearchOption, get_query_search, get_query_search_with_exchange, post_json_search,
};

use std::sync::Arc;

use serde_json::Value;

use crate::{FetchFunction, UserAgentFetch};

/// A provider-level rewrite of every JSON request body, called once after the
/// body is serialized and before it is sent.
pub type TransformRequestBody = Arc<dyn Fn(Value) -> Value + Send + Sync>;

/// The transport of a pinned package: `fetch` (the process default, resolved
/// per request, when `None`) behind a [`UserAgentFetch`] that names the
/// provider-utils `package` depends on in the `ai-sdk-provider-utils/<v>` part
/// the helper layer adds. Upstream that part comes from the provider-utils the
/// package itself imports (provider-utils post-to-api.ts:100-104,
/// get-from-api.ts:77-81), so it follows the package's `package.json`, not
/// the workspace pin.
#[must_use]
pub fn package_fetch(
    fetch: Option<FetchFunction>,
    package: crate::catalog::pins::Package,
) -> FetchFunction {
    Arc::new(UserAgentFetch {
        inner: fetch,
        provider_utils: Some(package.provider_utils),
        suffix: None,
    })
}
