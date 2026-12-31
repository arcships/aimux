# AGENTS.md

This repository is `aimux`: a unified LLM and multimodal provider access layer written in Rust, with generated bindings for Node, Python, Swift, Kotlin, Flutter, Go, Java and C. See [README](README.md), [CONTRIBUTING](CONTRIBUTING.md) and [.agents/native-rust/PROFILE.md](.agents/native-rust/PROFILE.md).

## Comments

- Prefer code that needs no comment. A comment is only for what code cannot carry: a stable external reference (`#588`, `RFC-0036 §14`, `@ai-sdk/openai@4.0.143 src/responses/openai-responses-language-model.ts:120`), a tool or compiler directive (`/// upstream: ...`, `/// partial: ...`), a `// SAFETY:` precondition, a generated-file marker (`@generated`), or a license header.
- Pin behavior with names, types, tests and assertion messages; put design rationale in commit messages and RFCs (`rfc/`), and external context in issues and specifications.
- Do not narrate code or tests, label sections (`// ─── ... ───`), restate what a test asserts, or leave a TODO without an issue. Update or remove a comment when the fact it carries changes.
- Every `#[allow(...)]` or `#[expect(...)]` attribute must carry `reason = "..."` (`clippy::allow_attributes_without_reason`); do not pair lint suppressions with explanatory inline comments.
- `///` and `//!` document caller-visible contracts: behavior, preconditions, errors, panics, and examples where useful, not internal implementation.
- Relative Markdown links in Rust comments that target `docs/` or `rfc/` (including `#heading` anchors) are verified by `python3 scripts/check_comment_links.py`.
