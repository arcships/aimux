//! LMNT provider factory and configuration.

use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::lmnt::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::speech_model::LMNTSpeechModel;

const DEFAULT_NAME: &str = "lmnt";

define_vendor_provider! {
    settings: LMNTProviderSettings,
    provider: LMNTProvider,
    create: create_lmnt,
    singleton: lmnt,
    display: "LMNT",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Header("x-api-key"),
    extra_headers: Vec::new(),
    package: None,
}

impl LMNTProvider {
    /// A speech (TTS) model (e.g. `"aurora"`); `provider()` is `"{name}.speech"`.
    #[must_use]
    pub fn speech(&self, model_id: &str) -> LMNTSpeechModel {
        LMNTSpeechModel::from_config(model_id.to_string(), self.model_config("speech"))
    }
}

aimux_provider_utils::impl_single_modality_provider!(LMNTProvider, speech_model, |p, id| p
    .speech(id));
