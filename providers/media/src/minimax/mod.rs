//! MiniMax H3 media models: video (`/v2/video_generation`) and image
//! (`/v1/images/generations`).
//!
//! No AI SDK package covers these endpoints; the wire shapes follow the
//! MiniMax documentation:
//!
//! - [video creation](https://platform.minimax.cn/docs/api-reference/video-generation-v2-create)
//!   and [task query](https://platform.minimax.cn/docs/api-reference/video-generation-v2-query):
//!   `MiniMax-H3`, `MiniMax-H3-Highspeed`, `MiniMax-H3-Lite`, `MiniMax-H3-Max`;
//! - [image generation](https://platform.minimax.cn/docs/api-reference/image-generation-h3-generations):
//!   `MiniMax-H3-Image`, `MiniMax-H3-Image-Highspeed`.
//!
//! With the `preset` feature, `aimux-providers` combines the enabled media
//! models with the text presets for `minimax`, `minimax_cn`,
//! `minimax_coding_plan` and `minimax_cn_coding_plan`. Only the listed H3 IDs
//! use native media requests. Other IDs use the compatible provider. Both
//! implementations share the regional base URL, explicit key, extra headers
//! and transport. Request body transforms apply only to the text preset.
//!
//! Both generation requests are billable and not idempotent, so a failed
//! create (video) or generate (image) request is never sent again
//! automatically, except after an HTTP 429, which MiniMax answers before
//! accepting the work. The video status query keeps the usual retryable
//! classification (429, 5xx, transport failures).
//!
//! [`create_minimax`] takes [`MiniMaxProviderSettings`], normalizes and
//! validates the base URL, fixes the provider name and returns a
//! [`MiniMaxProvider`]. The credential is not read there: it is loaded for
//! every request, from the setting or from `MINIMAX_API_KEY`. [`minimax()`] is
//! the default instance; it reads nothing and cannot fail.

mod error;
#[cfg(feature = "minimax-image")]
mod image_model;
#[cfg(feature = "minimax-video")]
mod image_probe;
pub(crate) mod options;
mod provider;
#[cfg(feature = "minimax-video")]
mod video_model;

pub use aimux_provider_utils::catalog::endpoints::minimax::MINIMAX_CN_BASE_URL;
#[cfg(feature = "minimax-image")]
pub use image_model::MiniMaxImageModel;
pub use provider::{MiniMaxProvider, MiniMaxProviderSettings, create_minimax, minimax};
#[cfg(feature = "minimax-video")]
pub use video_model::MiniMaxVideoModel;

#[cfg(feature = "minimax-image")]
/// The image model IDs the native provider serves, and the only image IDs the
/// named MiniMax presets route to it.
pub const IMAGE_MODEL_IDS: [&str; 2] = ["MiniMax-H3-Image", "MiniMax-H3-Image-Highspeed"];

#[cfg(feature = "minimax-video")]
/// The video model IDs the native provider serves, and the only video IDs the
/// named MiniMax presets route to it.
pub const VIDEO_MODEL_IDS: [&str; 4] = [
    "MiniMax-H3",
    "MiniMax-H3-Highspeed",
    "MiniMax-H3-Lite",
    "MiniMax-H3-Max",
];

#[cfg(feature = "minimax-video")]
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use aimux_provider::error::AiMuxError;

#[cfg(feature = "minimax-video")]
/// `encodeURIComponent`'s unreserved set.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

#[cfg(feature = "minimax-video")]
/// A task id as one path segment. Dot segments are normalized by URL
/// parsing, so they are encoded twice.
fn encode_path_segment(value: &str) -> String {
    match utf8_percent_encode(value, URI_COMPONENT)
        .to_string()
        .as_str()
    {
        "." => "%252E".to_owned(),
        ".." => "%252E%252E".to_owned(),
        encoded => encoded.to_owned(),
    }
}

/// The error of a billable request, made safe for Core's retry: retryable
/// only when MiniMax rejected it with HTTP 429 before accepting the work. A
/// transport failure, a local exchange timeout or a 5xx may come after the
/// task was created and billed, so they are not retried.
fn not_retryable_unless_rate_limited(error: AiMuxError) -> AiMuxError {
    match error {
        AiMuxError::ApiCall(mut detail)
            if detail.is_retryable && detail.status_code != Some(429) =>
        {
            detail.is_retryable = false;
            AiMuxError::ApiCall(detail)
        }
        other => other,
    }
}

#[cfg(feature = "minimax-image")]
/// The error of a step that runs after a billable request was accepted: never
/// retryable, because Core's retry would send the billable request again.
fn not_retryable(error: AiMuxError) -> AiMuxError {
    match error {
        AiMuxError::ApiCall(mut detail) => {
            detail.is_retryable = false;
            AiMuxError::ApiCall(detail)
        }
        other => other,
    }
}

/// `base_resp` of MiniMax's older envelope: a 2xx body may still report a
/// failure with a non-zero `status_code`.
#[derive(Debug, serde::Deserialize)]
struct BaseResp {
    #[serde(default)]
    status_code: Option<i64>,
    #[serde(default)]
    status_msg: Option<String>,
}

impl BaseResp {
    /// The failure this envelope reports, if any.
    fn failure(&self) -> Option<(i64, String)> {
        match self.status_code {
            Some(code) if code != 0 => Some((
                code,
                self.status_msg
                    .clone()
                    .unwrap_or_else(|| format!("MiniMax error code: {code}")),
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "minimax-image")]
    use aimux_provider::error::ApiCallError;

    #[cfg(feature = "minimax-image")]
    fn api_error(status: Option<u16>, retryable: bool) -> AiMuxError {
        AiMuxError::ApiCall(Box::new(ApiCallError {
            status_code: status,
            is_retryable: retryable,
            ..ApiCallError::new("x", "http://h", serde_json::json!({}))
        }))
    }

    #[cfg(feature = "minimax-image")]
    #[test]
    fn only_a_rate_limit_keeps_a_billable_request_retryable() {
        assert!(not_retryable_unless_rate_limited(api_error(Some(429), true)).is_retryable());
        assert!(!not_retryable_unless_rate_limited(api_error(Some(500), true)).is_retryable());
        assert!(!not_retryable_unless_rate_limited(api_error(None, true)).is_retryable());
        assert!(!not_retryable(api_error(Some(429), true)).is_retryable());
    }

    #[cfg(feature = "minimax-video")]
    #[test]
    fn a_task_id_is_one_path_segment() {
        assert_eq!(encode_path_segment("424010985738629"), "424010985738629");
        assert_eq!(encode_path_segment("a/b"), "a%2Fb");
        assert_eq!(encode_path_segment(".."), "%252E%252E");
    }
}
