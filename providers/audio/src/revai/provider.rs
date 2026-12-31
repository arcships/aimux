//! Rev.ai provider factory and configuration.

use aimux_provider_utils::AuthScheme;
use aimux_provider_utils::catalog::endpoints::revai::{API_KEY_ENV_VAR, DEFAULT_BASE_URL};

use aimux_provider_utils::define_vendor_provider;

use super::transcription_model::RevaiTranscriptionModel;

const DEFAULT_NAME: &str = "revai";

define_vendor_provider! {
    settings: RevaiProviderSettings,
    provider: RevaiProvider,
    create: create_revai,
    singleton: revai,
    display: "Rev.ai",
    default_base_url: DEFAULT_BASE_URL,
    api_key_env_var: API_KEY_ENV_VAR,
    default_name: DEFAULT_NAME,
    auth: AuthScheme::Bearer,
    extra_headers: Vec::new(),
    package: None,
}

impl RevaiProvider {
    /// A transcription (STT) model (e.g. `"machine"`); `provider()` is `"{name}.transcription"`.
    #[must_use]
    pub fn transcription(&self, model_id: &str) -> RevaiTranscriptionModel {
        RevaiTranscriptionModel::from_config(
            model_id.to_string(),
            self.model_config("transcription"),
        )
    }
}

aimux_provider_utils::impl_single_modality_provider!(
    RevaiProvider,
    transcription_model,
    |p, id| p.transcription(id)
);
