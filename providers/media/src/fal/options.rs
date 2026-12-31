//! The providerOptions namespace of Fal.
//!
//! Fal reads `providerOptions.fal`, whatever the provider is named. This
//! module is the one place that spells the key.

use aimux_provider::shared::{JsonObject, SharedProviderOptions};
#[cfg(any(feature = "fal-image", feature = "fal-video"))]
use serde::Deserialize;

/// The providerOptions key.
pub(crate) const NAMESPACE: &str = "fal";

/// The Fal options in a providerOptions map.
pub(crate) fn fal_options(provider_options: Option<&SharedProviderOptions>) -> Option<&JsonObject> {
    provider_options?.get(NAMESPACE)
}

#[cfg(any(feature = "fal-image", feature = "fal-video"))]
/// A nullish number within `min..=max`.
pub(super) fn number_in<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    min: f64,
    max: f64,
) -> Result<Option<f64>, D::Error> {
    match Option::<f64>::deserialize(deserializer)? {
        Some(value) if !(min..=max).contains(&value) => Err(serde::de::Error::custom(format!(
            "expected a number from {min} to {max}"
        ))),
        value => Ok(value),
    }
}
