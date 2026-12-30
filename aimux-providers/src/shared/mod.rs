use aimux_provider_utils::ModalityKind;

#[cfg(feature = "preset")]
pub(crate) mod media_overlay;

pub(crate) type NativeMediaModels = &'static [(ModalityKind, fn(&str) -> bool)];
