//! Match the complete catalog to the provider factories in this build.

use std::sync::OnceLock;

use aimux_provider::AiMuxError;
use aimux_provider_utils::catalog::{self, descriptors, endpoints, preset};
use aimux_provider_utils::{ModalityKind, PackageDescriptor, PackageKind};

use crate::PresetDescriptor;
use crate::default_providers::{MediaFactory, NativeFactory, media_factory, native_factory};

pub(crate) enum Factory {
    Native(NativeFactory),
    #[cfg(feature = "openai-compatible")]
    OpenAICompatible,
    #[cfg(feature = "open-responses")]
    OpenResponses,
    #[cfg(feature = "preset")]
    Preset(&'static PresetDescriptor, Option<MediaFactory>),
    #[cfg(not(feature = "preset"))]
    Media(&'static PresetDescriptor, MediaFactory),
}

pub(crate) struct Package {
    pub descriptor: &'static PackageDescriptor,
    pub factory: Factory,
}

impl Package {
    fn compiled(descriptor: &'static PackageDescriptor) -> Option<Self> {
        let id = descriptor.id.as_str();
        let factory = match descriptor.kind {
            PackageKind::Native => Factory::Native(native_factory(id)?),
            PackageKind::Protocol => match id {
                #[cfg(feature = "openai-compatible")]
                endpoints::openai_compatible::PACKAGE_ID => Factory::OpenAICompatible,
                #[cfg(feature = "open-responses")]
                endpoints::open_responses::PACKAGE_ID => Factory::OpenResponses,
                _ => return None,
            },
            PackageKind::Preset => {
                let preset = preset::lookup(id)?.descriptor;
                let media = media_factory(preset.media_overlay);
                #[cfg(feature = "preset")]
                {
                    Factory::Preset(preset, media)
                }
                #[cfg(not(feature = "preset"))]
                {
                    Factory::Media(preset, media?)
                }
            }
            PackageKind::Specialized => return None,
        };
        Some(Self {
            descriptor,
            factory,
        })
    }

    pub fn id(&self) -> &'static str {
        &self.descriptor.id
    }

    pub fn protocol_base_url<'a>(&self, base_url: Option<&'a str>) -> Result<&'a str, AiMuxError> {
        base_url.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
            AiMuxError::invalid_argument(format!(
                "provider '{}' requires a non-empty `baseUrl` setting",
                self.id()
            ))
        })
    }

    pub fn default_base_url(&self) -> Option<&'static str> {
        match (self.id(), &self.factory) {
            ("parallel_ai", Factory::Native(factory))
                if !factory.modalities.contains(&ModalityKind::SearchModel) =>
            {
                Some(endpoints::parallel_ai::DEFAULT_DECISIONS_BASE_URL)
            }
            ("fal", Factory::Native(factory))
                if !factory.modalities.contains(&ModalityKind::ImageModel) =>
            {
                Some(endpoints::fal::DEFAULT_QUEUE_BASE_URL)
            }
            #[cfg(not(feature = "preset"))]
            ("minimax" | "minimax_coding_plan", Factory::Media(..)) => {
                Some(endpoints::minimax::DEFAULT_BASE_URL)
            }
            #[cfg(not(feature = "preset"))]
            ("minimax_cn" | "minimax_cn_coding_plan", Factory::Media(..)) => {
                Some(endpoints::minimax::MINIMAX_CN_BASE_URL)
            }
            _ => self.descriptor.default_base_url.as_deref(),
        }
    }

    fn describe(&self) -> PackageDescriptor {
        let mut descriptor = self.descriptor.clone();
        let base_url = self.default_base_url();
        if base_url != descriptor.default_base_url.as_deref() {
            descriptor.default_base_url = base_url.map(str::to_owned);
        }
        match &self.factory {
            Factory::Native(factory) => {
                if !factory.modalities.is_empty() {
                    descriptor
                        .modalities
                        .retain(|kind| factory.modalities.contains(kind));
                }
            }
            #[cfg(feature = "preset")]
            Factory::Preset(_, media) => {
                if media.as_ref().is_some_and(|media| {
                    media
                        .models
                        .iter()
                        .any(|(kind, _)| *kind == ModalityKind::VideoModel)
                }) {
                    descriptor.modalities.push(ModalityKind::VideoModel);
                }
            }
            #[cfg(not(feature = "preset"))]
            Factory::Media(_, media) => {
                descriptor.kind = PackageKind::Native;
                descriptor.modalities = media.models.iter().map(|(kind, _)| *kind).collect();
                descriptor.language_apis.clear();
                descriptor.supports_discovery = false;
                descriptor.default_method = None;
            }
            #[cfg(feature = "openai-compatible")]
            Factory::OpenAICompatible => {}
            #[cfg(feature = "open-responses")]
            Factory::OpenResponses => {}
        }
        if let [only] = descriptor.modalities.as_slice() {
            descriptor.default_method = Some(*only);
        }
        descriptor
    }
}

pub(crate) fn compiled_packages() -> &'static [Package] {
    static PACKAGES: OnceLock<Vec<Package>> = OnceLock::new();
    PACKAGES.get_or_init(|| {
        descriptors::descriptors_table()
            .iter()
            .filter_map(Package::compiled)
            .collect()
    })
}

pub(crate) fn lookup(id: &str) -> Option<&'static Package> {
    let id = catalog::canonical_package_id(id);
    let packages = compiled_packages();
    packages
        .binary_search_by(|package| package.id().cmp(id))
        .ok()
        .map(|i| &packages[i])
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

pub(crate) fn resolve(id: &str, names: AvailableNames) -> Result<&'static Package, AiMuxError> {
    if let Some(package) = lookup(id) {
        return Ok(package);
    }
    let id = catalog::canonical_package_id(id);
    match catalog::lookup_package_feature(id) {
        Some(feature) => Err(AiMuxError::UnsupportedFunctionality(format!(
            "provider '{id}' is not compiled in. Enable Cargo feature '{feature}' on aimux-providers"
        ))),
        None => Err(unknown(id, names)),
    }
}

/// Return the descriptor for an enabled package.
#[must_use]
pub fn package_descriptor(id: &str) -> Option<PackageDescriptor> {
    lookup(id).map(Package::describe)
}

/// Enabled package IDs in ascending order.
#[must_use]
pub fn package_ids() -> Vec<&'static str> {
    compiled_packages().iter().map(Package::id).collect()
}

/// Descriptors for enabled packages in ascending ID order.
#[must_use]
pub fn package_descriptors() -> Vec<PackageDescriptor> {
    compiled_packages().iter().map(Package::describe).collect()
}
