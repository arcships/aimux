use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::exa_ai::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::search_model::ExaAiSearchModel;

const DEFAULT_NAME: &str = "exa_ai";

define_vendor_provider! {
    settings: ExaAiProviderSettings,
    provider: ExaAiProvider,
    create: create_exa_ai,
    singleton: exa_ai,
    display: "Exa AI",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Header("x-api-key"),
    extra_headers: Vec::new(),
    package: None,
}

impl ExaAiProvider {
    /// The search model; `provider()` is `"{name}.search"`.
    #[must_use]
    pub fn search_model(&self) -> ExaAiSearchModel {
        ExaAiSearchModel::from_config(self.model_config("search"))
    }
}

aimux_provider_utils::impl_single_modality_provider!(ExaAiProvider, search_model, |p, _id| p
    .search_model());
