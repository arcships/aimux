//! The providerOptions and providerMetadata namespaces of the Gemini family.
//!
//! `@ai-sdk/google` reads `providerOptions.google` and writes response
//! metadata under `google`; the Vertex package reuses the same models and
//! reads `googleVertex`, then legacy `vertex`, then `google`, and writes
//! metadata under both Vertex keys. Part metadata additionally supports the
//! cross-provider namespace fallback used by the upstream message converter.

use aimux_provider::shared::{JsonObject, SharedProviderOptions, provider_namespace};
use aimux_provider::types::ProviderMetadata;
use serde_json::Value;

/// The Gemini API namespace.
pub(crate) const GOOGLE: &str = "google";

/// The Vertex AI namespace.
pub(crate) const GOOGLE_VERTEX: &str = "googleVertex";
/// The legacy / Vertex Anthropic namespace.
pub(crate) const VERTEX: &str = "vertex";
/// Keys the Vertex video model writes its metadata under: the current
/// namespace plus the two legacy keys upstream keeps for compatibility.
#[cfg(feature = "vertex")]
pub(crate) const VERTEX_VIDEO_METADATA_KEYS: [&str; 3] = [GOOGLE_VERTEX, "google-vertex", VERTEX];

/// Which provider's namespaces a model reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Namespace {
    /// The public Gemini API: reads and writes `google`.
    #[default]
    Google,
    /// Vertex AI: reads `googleVertex`, `vertex`, then `google`; writes both Vertex keys.
    #[cfg(any(feature = "vertex", test))]
    Vertex,
}

impl Namespace {
    pub(crate) fn is_vertex(self) -> bool {
        match self {
            Self::Google => false,
            #[cfg(any(feature = "vertex", test))]
            Self::Vertex => true,
        }
    }

    /// The keys to read, in order of precedence.
    pub(crate) fn read_keys(self) -> &'static [&'static str] {
        match self {
            Self::Google => &[GOOGLE],
            #[cfg(any(feature = "vertex", test))]
            Self::Vertex => &[GOOGLE_VERTEX, VERTEX, GOOGLE],
        }
    }

    /// `parseProviderOptions` for each of [`read_keys`](Self::read_keys) in
    /// turn: the first namespace present, which must match `T`.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` when that namespace does not match `T`.
    pub(crate) fn parse<T: serde::de::DeserializeOwned>(
        self,
        provider_options: Option<&SharedProviderOptions>,
    ) -> Result<Option<T>, aimux_provider::AiMuxError> {
        let resolved = aimux_provider_utils::resolve_provider_options(
            provider_options,
            self.read_keys(),
            aimux_provider_utils::ProviderOptionsResolution::First,
        )?;
        Ok(resolved.options)
    }

    /// The keys response metadata is written under.
    pub(crate) fn write_keys(self) -> &'static [&'static str] {
        match self {
            Self::Google => &[GOOGLE],
            #[cfg(any(feature = "vertex", test))]
            Self::Vertex => &[GOOGLE_VERTEX, VERTEX],
        }
    }

    /// The first present options object among the read keys.
    pub(crate) fn read(
        self,
        provider_options: Option<&SharedProviderOptions>,
    ) -> Option<&JsonObject> {
        let provider_options = provider_options?;
        self.read_keys()
            .iter()
            .find_map(|key| provider_options.get(*key))
    }

    pub(crate) fn read_part(self, options: Option<&SharedProviderOptions>) -> Option<&JsonObject> {
        let options = options?;
        let keys: &[&str] = match self {
            Self::Google => &[GOOGLE, GOOGLE_VERTEX, VERTEX],
            #[cfg(any(feature = "vertex", test))]
            Self::Vertex => &[GOOGLE_VERTEX, VERTEX, GOOGLE],
        };
        keys.iter().find_map(|key| options.get(*key))
    }

    /// [`read`](Self::read) for `CallOptions::provider_options`.
    pub(crate) fn read_in(
        self,
        provider_options: Option<&SharedProviderOptions>,
    ) -> Option<&JsonObject> {
        self.read(provider_options)
    }

    /// Wrap `payload` as response metadata under every write key.
    pub(crate) fn metadata(self, payload: Value) -> ProviderMetadata {
        let mut metadata = provider_namespace(self.write_keys()[0], payload.clone())
            .expect("provider metadata must be an object");
        for key in &self.write_keys()[1..] {
            metadata.extend(
                provider_namespace(key, payload.clone())
                    .expect("provider metadata must be an object"),
            );
        }
        metadata
    }
}

/// `{ "google": payload }`.
pub(crate) fn google_metadata(payload: Value) -> ProviderMetadata {
    Namespace::Google.metadata(payload)
}
