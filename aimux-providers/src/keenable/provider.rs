use aimux_provider_utils::AuthScheme;

use crate::shared::define_vendor_provider;

use super::search_model::KeenableSearchModel;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.keenable.ai";
pub(crate) const API_KEY_ENV_VAR: &str = "KEENABLE_API_KEY";
const DEFAULT_NAME: &str = "keenable";

define_vendor_provider! {
    settings: KeenableProviderSettings,
    provider: KeenableProvider,
    create: create_keenable,
    singleton: keenable,
    display: "Keenable",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Header("X-API-Key"),
    extra_headers: Vec::new(),
    package: None,
}

impl KeenableProvider {
    /// The search model; `provider()` is `"{name}.search"`.
    #[must_use]
    pub fn search_model(&self) -> KeenableSearchModel {
        KeenableSearchModel::from_config(self.model_config("search"))
    }
}

crate::impl_single_modality_provider!(KeenableProvider, search_model, |p, _id| p.search_model());
