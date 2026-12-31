//! Agent skills (`src/skills/`).

#[allow(
    clippy::module_inception,
    reason = "the module path matches upstream skills/anthropic-skills.ts"
)]
mod skills;
mod skills_api;

pub use skills::AnthropicSkills;
