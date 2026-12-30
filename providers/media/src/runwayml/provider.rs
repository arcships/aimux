//! RunwayML provider factory and configuration.

use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::runwayml::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::video_model::RunwaymlVideoModel;

const RUNWAY_VERSION: &str = "2024-11-06";

const DEFAULT_NAME: &str = "runwayml";

define_vendor_provider! {
    settings: RunwaymlProviderSettings,
    provider: RunwaymlProvider,
    create: create_runwayml,
    singleton: runwayml,
    display: "RunwayML",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Bearer,
    extra_headers: vec![("X-Runway-Version".to_string(), RUNWAY_VERSION.to_string())],
    package: None,
}

impl RunwaymlProvider {
    /// A video model (e.g. `"gen4_turbo"`); `provider()` is `"{name}.video"`.
    #[must_use]
    pub fn video(&self, model_id: &str) -> RunwaymlVideoModel {
        RunwaymlVideoModel::from_config(model_id.to_string(), self.model_config("video"))
    }
}

aimux_provider_utils::impl_single_modality_provider!(RunwaymlProvider, video_model, |p, id| p
    .video(id));
