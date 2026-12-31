use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::firecrawl::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::search_model::FirecrawlSearchModel;

const DEFAULT_NAME: &str = "firecrawl";

define_vendor_provider! {
    settings: FirecrawlProviderSettings,
    provider: FirecrawlProvider,
    create: create_firecrawl,
    singleton: firecrawl,
    display: "Firecrawl",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Bearer,
    extra_headers: Vec::new(),
    package: None,
}

impl FirecrawlProvider {
    /// The search model; `provider()` is `"{name}.search"`.
    #[must_use]
    pub fn search_model(&self) -> FirecrawlSearchModel {
        FirecrawlSearchModel::from_config(self.model_config("search"))
    }
}

aimux_provider_utils::impl_single_modality_provider!(FirecrawlProvider, search_model, |p, _id| p
    .search_model());
