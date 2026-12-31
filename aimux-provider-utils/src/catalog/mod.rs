//! Static provider metadata for all known packages and presets.

mod aliases;
pub mod descriptors;
pub mod endpoints;
pub mod exchange_policy;
pub mod pins;
pub mod preset;

pub use aliases::{normalize_provider_name, provider_name_exact};
pub use descriptors::{
    canonical_package_id, lookup_package_feature, package_descriptor, package_descriptor_exact,
    package_descriptors, package_ids,
};
pub use exchange_policy::{exchange_policy, offline_provider_name};
