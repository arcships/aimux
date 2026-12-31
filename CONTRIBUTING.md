# Contributing to aimux

Thanks for your interest in contributing to aimux! This document explains how
to set up a development environment, run the tests, and submit changes.

## Project layout

```
aimux/
├── aimux-provider/        # Provider traits, model types and errors
├── aimux-core/            # Operations, model registry and middleware
├── providers/             # Protocol and domain implementations
├── aimux-providers/       # Feature-selected modules, factories and shared cassettes
├── aimux-provider-utils/  # Complete provider catalog, protocol utilities, HTTP transport and SSE decoding
├── aimux-ffi/             # C ABI (opaque handle + JSON + push callback) for non-native bindings
├── bindings/              # Node, Python, Swift, Kotlin, Flutter, Go, C — share one Rust core
├── rfc/                   # Design docs (RFCs)
├── docs/                  # Public product docs (see docs/README.md)
├── .agents/               # Skills for coding agents (see below)
└── scripts/               # Code-generation and maintenance scripts
```

`docs/internal/` contains historical research and audit notes; it is not part
of the public surface and generally does not need changes.

`.agents/` holds skills for coding agents and their maintainers (porting from
the AI SDK, native-Rust rewrites) and the PROFILE of repository facts they share
(`.agents/native-rust/PROFILE.md`). The skills and profile are written in
Chinese, like the recent RFCs. They hold only what stays true, and change in
the same PR as the code they describe.

## Prerequisites

- **Rust**: stable toolchain (see `rust-toolchain.toml`). The workspace targets
  edition 2024 and MSRV 1.85.
- **Node.js** 20+ (for the Node binding, `bindings/node`).
- **Python** 3.11+ with `maturin` and `pytest` (for the Python binding).
- For C-ABI bindings (Swift/Kotlin/Flutter/C): build `aimux-ffi` first
  (`cargo build -p aimux-ffi --release`), then follow `bindings/README.md`.
  Go links the static archive instead:
  `cargo build -p aimux-ffi --profile staticlib-release`.

## Building

```bash
cargo build --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

For provider changes, run the generator, dependency and feature checks.

```bash
python3 scripts/gen_providers_doc.py --check  # docs/api/providers.md
cargo run -p aimux-codegen -- --check         # generated DTOs, schemas, constants
python3 scripts/check_dto_vectors.py          # language DTO round-trips
python3 scripts/check_crate_deps.py
python3 scripts/check_provider_pruning.py
python3 scripts/check_comment_links.py
bash scripts/check_provider_boundaries.sh     # factory-shape rules for provider packages
```

The Node and Python bindings are separate workspaces: run `cargo fmt` and
`cargo clippy -- -D warnings` inside each, then `npm ci && npm run build &&
npm test` (Node) or `maturin build --release`, `pip install` the wheel and
`python -m pytest tests/` (Python).

## Testing

Tests run entirely on **cassette playback** — no network access and no API keys
are required.

```bash
# Whole workspace
cargo test --workspace

# A single crate
cargo test -p aimux-providers --tests
```

If you add or change a provider's request/response shapes, record a new
cassette rather than mocking inline. See `rfc/0003-test-cassette.md` for the
recording workflow.

## Adding a provider

aimux distinguishes three kinds of providers:

1. **Native protocol** — providers with their own request/response model
   (OpenAI, Anthropic, Google, Bedrock, …). Implement the full `convert`/model
   path and handle provider-specific differences.
2. **OpenAI-compatible preset** — the majority. One row of
   `aimux-provider-utils/src/catalog/provider_registry.json` (base URL, key variable or
   `auth: none`, optional URL variable and template parameters) that
   is embedded and parsed once into a runtime table. Create presets by name
   through `create_provider(name, ...)`. Providers with custom request or
   response handling have dedicated implementations such as `providers/groq/`
   and `providers/deepseek/`.
3. **Modality-specific** — speech, image, video, transcription, etc.

Step-by-step checklists (with the generator and CI rules) live in
[docs/contributing/adding-a-provider.md](docs/contributing/adding-a-provider.md).

Before submitting a provider, read `rfc/0006-provider-development.md` for the
minimum acceptance criteria, core contracts, and required tests.

## Adding a binding

All bindings share the same Rust core via two paths:

- **Native path** (Node, Python): direct mapping of Rust types + async.
- **C ABI path** (Swift, Kotlin, Flutter, Go, C): through `aimux-ffi` using an
  opaque handle + JSON boundary + push callback.

See `rfc/0001-multilang-bindings.md` and `bindings/README.md`.

## Comments

- Prefer code that needs no comment. Use a comment only for what code cannot carry: a stable external reference (`#588`, `RFC-0036 §14`, `@ai-sdk/openai@4.0.143 ...`), a tool or compiler directive (`/// upstream: ...`, `/// partial: ...`), a `// SAFETY:` precondition, a generated-file marker, or a license header.
- Pin behavior with names, types, tests and assertion messages; put design rationale in commit messages and RFCs (`rfc/`), and external context in issues and specifications.
- Do not narrate code or tests, label sections, restate what a test asserts, or leave a TODO without an issue. Update or remove a comment when the fact it carries changes.
- Every `#[allow(...)]` or `#[expect(...)]` attribute must carry `reason = "..."` (`clippy::allow_attributes_without_reason`).
- `///` and `//!` document caller-visible contracts: behavior, preconditions, errors, panics, and examples where useful, not internal implementation.

## Commit messages

This project uses [Conventional Commits](https://www.conventionalcommits.org/):

```
feat: add Mistral image generation
fix: correct Groq streaming usage passthrough
refactor: deduplicate OpenAI-compatible request builders
docs: translate RFC-0004 to English
test: add cassette for DeepSeek tool-call
```

Keep the subject line imperative and ≤ 72 characters.

## Pull requests

1. Fork the repo and create a branch from `master`.
2. Make your change with focused commits.
3. Ensure `cargo fmt`, `cargo clippy -D warnings`, and `cargo test --workspace`
   all pass locally. CI runs the same.
4. If you add a provider or binding, include cassette tests.
5. Update the relevant doc (README, `docs/`, or `rfc/`) if your change affects
   the public surface.
6. Open a PR against `master` and fill in the template.

## RFCs

Non-trivial design changes go through an RFC in `rfc/`. Copy the highest-numbered
existing RFC as a template, increment the number, and open a PR titled
`RFC-NNNN: <title>`. RFCs are discussed in PR review.

## License

By contributing, you agree that your contributions will be licensed under the
MIT License that covers the project.
