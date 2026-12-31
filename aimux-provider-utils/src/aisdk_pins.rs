//! The `ai-sdk-provider-utils/<v>` part the request helpers append to every
//! request's user-agent, as the AI SDK's `postToApi` / `getFromApi` do.
//!
//! Upstream, `<v>` is the provider-utils that the calling package depends on.
//! With the current pins every package depends on 5.0.88, so the part no
//! longer differs between them; it stays a constant because a package outside
//! the pins need not agree. Pinned packages use `catalog::pins` and
//! `provider_support::shared::package_fetch`. Other requests use this value. It is deliberately not the `@ai-sdk/provider-utils` pin of
//! `fixtures/aisdk/VERSIONS.json`, which is the version this crate's port
//! follows and may move without changing any user-agent.

pub(crate) const PROVIDER_UTILS: &str = "5.0.88";
