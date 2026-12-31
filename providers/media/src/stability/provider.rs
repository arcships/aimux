//! Stability provider factory and configuration.

use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::stability::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::image_model::StabilityImageModel;

const DEFAULT_NAME: &str = "stability";

define_vendor_provider! {
    settings: StabilityProviderSettings,
    provider: StabilityProvider,
    create: create_stability,
    singleton: stability,
    display: "Stability",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Bearer,
    extra_headers: vec![("Accept".to_string(), "image/*".to_string())],
    package: None,
}

impl StabilityProvider {
    /// An image model (e.g. `"stable-image-core"`); `provider()` is `"{name}.image"`.
    #[must_use]
    pub fn image(&self, model_id: &str) -> StabilityImageModel {
        StabilityImageModel::from_config(model_id.to_string(), self.model_config("image"))
    }
}

aimux_provider_utils::impl_single_modality_provider!(StabilityProvider, image_model, |p, id| p
    .image(id));
