//! Package metadata for the enabled provider implementations.

use aimux_provider::AiMuxError;
use aimux_provider_utils::catalog::{self, endpoints, preset};
use aimux_provider_utils::{ModalityKind, PackageDescriptor, PackageKind};

use crate::default_providers::{media_factory, native_factory};
use crate::shared::NativeMediaModels;

fn native_media(id: &str) -> NativeMediaModels {
    media_factory(preset::lookup(id).and_then(|entry| entry.descriptor.media_overlay))
        .map_or(&[], |factory| factory.models)
}

fn compiled(descriptor: &PackageDescriptor) -> bool {
    let id = descriptor.id.as_str();
    match descriptor.kind {
        PackageKind::Native => native_factory(id).is_some(),
        PackageKind::Protocol => {
            id == endpoints::openai_compatible::PACKAGE_ID
                || (id == endpoints::open_responses::PACKAGE_ID && cfg!(feature = "open-responses"))
        }
        PackageKind::Preset => cfg!(feature = "preset") || !native_media(id).is_empty(),
        PackageKind::Specialized => false,
    }
}

pub(crate) fn compiled_descriptor(id: &str) -> Option<&'static PackageDescriptor> {
    catalog::package_descriptor_exact(catalog::canonical_package_id(id)).filter(|d| compiled(d))
}

pub(crate) fn not_compiled(id: &str) -> AiMuxError {
    let feature = catalog::lookup_package_feature(id).expect("known package");
    AiMuxError::UnsupportedFunctionality(format!(
        "provider '{id}' is not compiled in. Enable Cargo feature '{feature}' on aimux-providers"
    ))
}

type AvailableNames = fn() -> Vec<&'static str>;

pub(crate) fn unknown(id: &str, names: AvailableNames) -> AiMuxError {
    AiMuxError::NoSuchProvider {
        provider_id: id.to_owned(),
        model_id: id.to_owned(),
        model_type: String::new(),
        available_providers: names().into_iter().map(str::to_owned).collect(),
    }
}

pub(crate) fn resolve(
    id: &str,
    names: AvailableNames,
) -> Result<&'static PackageDescriptor, AiMuxError> {
    match catalog::package_descriptor_exact(catalog::canonical_package_id(id)) {
        Some(descriptor) if compiled(descriptor) => Ok(descriptor),
        Some(descriptor) => Err(not_compiled(&descriptor.id)),
        None => Err(unknown(id, names)),
    }
}

pub(crate) fn default_base_url(descriptor: &'static PackageDescriptor) -> Option<&'static str> {
    match descriptor.id.as_str() {
        "parallel_ai" if !cfg!(feature = "parallel-ai-search") => {
            Some(endpoints::parallel_ai::DEFAULT_DECISIONS_BASE_URL)
        }
        "fal" if !cfg!(feature = "fal-image") => Some(endpoints::fal::DEFAULT_QUEUE_BASE_URL),
        "minimax" | "minimax_coding_plan" if !cfg!(feature = "preset") => {
            Some(endpoints::minimax::DEFAULT_BASE_URL)
        }
        "minimax_cn" | "minimax_cn_coding_plan" if !cfg!(feature = "preset") => {
            Some(endpoints::minimax::MINIMAX_CN_BASE_URL)
        }
        _ => descriptor.default_base_url.as_deref(),
    }
}

fn retain_compiled_modalities(descriptor: &mut PackageDescriptor) {
    let enabled: &[ModalityKind] = match descriptor.id.as_str() {
        "cartesia" => &[
            #[cfg(feature = "cartesia-speech")]
            ModalityKind::SpeechModel,
            #[cfg(feature = "cartesia-transcription")]
            ModalityKind::TranscriptionModel,
        ],
        "elevenlabs" => &[
            #[cfg(feature = "elevenlabs-speech")]
            ModalityKind::SpeechModel,
            #[cfg(feature = "elevenlabs-transcription")]
            ModalityKind::TranscriptionModel,
        ],
        "fal" => &[
            #[cfg(feature = "fal-image")]
            ModalityKind::ImageModel,
            #[cfg(feature = "fal-video")]
            ModalityKind::VideoModel,
            #[cfg(feature = "fal-transcription")]
            ModalityKind::TranscriptionModel,
        ],
        "prodia" => &[
            #[cfg(feature = "prodia-image")]
            ModalityKind::ImageModel,
            #[cfg(feature = "prodia-video")]
            ModalityKind::VideoModel,
        ],
        "replicate" => &[
            #[cfg(feature = "replicate-image")]
            ModalityKind::ImageModel,
            #[cfg(feature = "replicate-video")]
            ModalityKind::VideoModel,
        ],
        "voyage" => &[
            #[cfg(feature = "voyage-embedding")]
            ModalityKind::EmbeddingModel,
            #[cfg(feature = "voyage-reranking")]
            ModalityKind::RerankingModel,
        ],
        "parallel_ai" => &[
            #[cfg(feature = "parallel-ai-search")]
            ModalityKind::SearchModel,
            #[cfg(feature = "parallel-ai-decision")]
            ModalityKind::Decision,
        ],
        _ => return,
    };
    descriptor.modalities.retain(|kind| enabled.contains(kind));
}

/// Return the descriptor for an enabled package.
#[must_use]
pub fn package_descriptor(id: &str) -> Option<PackageDescriptor> {
    let source = compiled_descriptor(id)?;
    let mut descriptor = source.clone();
    descriptor.default_base_url = default_base_url(source).map(str::to_owned);
    if descriptor.kind == PackageKind::Preset {
        let media = native_media(&source.id);
        if !cfg!(feature = "preset") {
            descriptor.kind = PackageKind::Native;
            descriptor.modalities = media.iter().map(|(kind, _)| *kind).collect();
            descriptor.language_apis.clear();
            descriptor.supports_discovery = false;
            descriptor.default_method = None;
        } else if media
            .iter()
            .any(|(kind, _)| *kind == ModalityKind::VideoModel)
        {
            descriptor.modalities.push(ModalityKind::VideoModel);
        }
    } else {
        retain_compiled_modalities(&mut descriptor);
    }
    if let [only] = descriptor.modalities.as_slice() {
        descriptor.default_method = Some(*only);
    }
    Some(descriptor)
}

/// Enabled package IDs in ascending order.
#[must_use]
pub fn package_ids() -> Vec<&'static str> {
    let mut ids = catalog::package_ids();
    ids.retain(|id| compiled_descriptor(id).is_some());
    ids
}

/// Descriptors for enabled packages in ascending ID order.
#[must_use]
pub fn package_descriptors() -> Vec<PackageDescriptor> {
    catalog::package_ids()
        .into_iter()
        .filter_map(package_descriptor)
        .collect()
}
