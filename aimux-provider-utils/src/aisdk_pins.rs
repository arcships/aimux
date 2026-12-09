//! The `ai-sdk-provider-utils/<v>` part the request helpers append to every
//! request's user-agent, as the AI SDK's `postToApi` / `getFromApi` do.
//!
//! Upstream, `<v>` is the provider-utils that the calling package depends on.
//! With the current pins every package depends on 5.0.88, so the part no
//! longer differs between them; it stays a constant because a package outside
//! the pins need not agree. The pinned packages in `aimux-providers` name their
//! own version through their transport (`shared::aisdk_pins` and
//! `shared::package_fetch` there); this value is what a request of any other
//! package carries. It is deliberately not the `@ai-sdk/provider-utils` pin of
//! `fixtures/aisdk/VERSIONS.json`, which is the version this crate's port
//! follows and may move without changing any user-agent.

pub(crate) const PROVIDER_UTILS: &str = "5.0.88";
