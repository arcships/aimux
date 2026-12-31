# Adding a provider

Choose the implementation by its API. [RFC-0052](../../rfc/0052-provider-crate-split.md)
describes how the Rust crates and Cargo features fit together.

| API | Where to add it | Example |
|---|---|---|
| OpenAI-compatible Chat Completions with settings the registry supports | `aimux-provider-utils/src/catalog/provider_registry.json` | `deepinfra` |
| Independent protocol or custom request and response conversion | `providers/<crate>/src/<vendor>/` | `providers/deepseek/src/deepseek/` |
| Hosted variant of a protocol | Feature on the protocol crate | `providers/openai/src/azure/` |
| Speech or transcription | `providers/audio/src/<vendor>/` | `deepgram` |
| Image or video | `providers/media/src/<vendor>/` | `replicate` |
| Search, embedding, reranking or decision | `providers/search/src/<vendor>/` | `tavily` |

## Add an OpenAI-compatible preset

Add a row in name order to
[`provider_registry.json`](../../aimux-provider-utils/src/catalog/provider_registry.json).

```json
{
  "name": "example",
  "display": "Example",
  "env_var": "EXAMPLE_API_KEY",
  "base_url": "https://api.example.com/v1",
  "profile": {}
}
```

`aimux-provider-utils/build.rs` minifies the registry and alias files.
[`catalog/preset.rs`](../../aimux-provider-utils/src/catalog/preset.rs) parses
the embedded registry and validates each row.

- `auth: "none"` permits requests without a key. An optional key variable
  supplies authorization only when set and nonempty.
- `base_url_env` lets callers configure a local endpoint. Use `params` for
  URL templates, with `env`, `default` or `derive` on individual parameters.
- `profile.max_tokens_key` selects `max_tokens` or `max_completion_tokens`.
- `profile.structured_output_models` accepts exact IDs or prefixes ending in
  `*`. Omitting the list enables JSON Schema output for all models. An
  empty list selects JSON object output for every model.
- `profile.convert_usage` selects a `PresetUsageProfile`. Implement conversion
  in [the preset factory](../../providers/openai-compatible/src/preset/mod.rs).
  `profile.user_agent` defaults to `openai-compatible`.

With the `preset` feature, `aimux_providers::create_provider` and
`aimux_providers::preset::create` both accept the new name. A registry-only
change needs no Rust factory registration. Continue with [verification](#verification).

## Implement a protocol or domain provider

1. Create `providers/<crate>/src/<vendor>/`. Declare the module in the
   implementation crate's `src/lib.rs`. A single-protocol crate also
   re-exports the protocol's public items at its root. For a hosted variant
   or domain provider, declare the Cargo feature in that crate and apply
   `#[cfg(feature = "...")]` to the module.
2. In `<vendor>/mod.rs`, declare private implementation modules and export
   the provider, settings, constructors and models. In `provider.rs`,
   implement `create_<vendor>(settings)` and the `Provider` methods. Validate
   explicit base URLs at construction. Load environment credentials at
   request time. Implement `ProviderDiscovery` for model listing when supported.
3. For standard settings (`base_url`, `api_key`, `headers`, `name`, `fetch`),
   use `aimux_provider_utils::define_vendor_provider!`. See
   [Deepgram](../../providers/audio/src/deepgram/provider.rs) for
   `impl_single_modality_provider!` and
   [Replicate](../../providers/media/src/replicate/provider.rs) for
   `impl_modality_provider!`. Both macros come from `aimux_provider_utils`.
4. For multiple modalities, give each one a feature such as
   `replicate-image` or `replicate-video`. Apply the same condition to the
   model module, imports, exports, configuration and method. The vendor
   feature enables both. Each modality group enables only its own methods.
5. Reuse HTTP, polling, response and option handling from
   `aimux_provider_utils::provider_support::shared`. Declare option namespaces
   in `options.rs` or a `NAMESPACE` constant. Keep provider-specific behavior
   in the vendor module. Shared protocols must not branch on provider names.
   Pass call settings to `HttpRequest::new`. Operation retries belong to
   `aimux-core`.

Implementation crates depend on `aimux-provider` and `aimux-provider-utils`.
This also applies to development and build dependencies. The two optional
cross-crate protocols in `aimux-google` use the public APIs of
`aimux-anthropic` and `aimux-openai-compatible`. Keep `internal` modules
crate-private for variants in the same crate.

For a new crate, add the workspace member and a versioned path dependency
with `default-features = false` in the root `Cargo.toml`. Follow the
[DeepSeek manifest](../../providers/deepseek/Cargo.toml) for packaging
exclusions. Update both crate lists and the publish dependencies in
[`release.yml`](../../.github/workflows/release.yml).

## Register the catalog and facade

The complete catalog lives in [`aimux-provider-utils/src/catalog/`](../../aimux-provider-utils/src/catalog/).
It remains available when a provider is disabled.

1. Define endpoint and environment constants in `endpoints.rs`. Register
   native package settings, modalities, default method and discovery support
   in `descriptors.rs` under `NATIVE_SPECS`. Update `lookup_package_feature`
   when the package ID differs from its Cargo feature. Put upstream version
   pins in `pins.rs`, external ID aliases in `provider_aliases.json`, and
   recording names and redaction rules in `exchange_policy.rs`.
2. In [`aimux-providers/Cargo.toml`](../../aimux-providers/Cargo.toml), make
   the implementation dependency optional with default features disabled.
   Forward each local feature to its implementation. For example,
   `deepgram = ["aimux-audio/deepgram"]` is included in `transcription`,
   which is included in `full`. Forward optional WebSocket support with
   `aimux-audio?/realtime` so enabling realtime alone selects no vendors.
3. In [`aimux-providers/src/lib.rs`](../../aimux-providers/src/lib.rs),
   re-export the module under its local feature and category. For example,
   `#[cfg(feature = "deepgram")]` precedes `pub use aimux_audio::deepgram;`.
   Keep new types and constructors in their vendor module. Existing root
   exports are retained for compatibility.
4. Register the package ID, local features, modalities and constructor in
   `native_factory` in [`default_providers.rs`](../../aimux-providers/src/default_providers.rs).
   The compiled package table in `packages.rs` supplies descriptors, by-name
   creation, configuration and offline construction. For a preset with
   native media models, see `media_factory` and `shared/media_overlay.rs`.

## Layout and end-to-end tests

For upstream packages, match upstream file names in snake case without
the vendor prefix. For example, `mistral-chat-language-model.ts` maps to
`providers/mistral/src/mistral/chat_language_model.rs`. Keep
`rust = "mistral/chat_language_model.rs"` in
[`aimux-providers/layout.toml`](../../aimux-providers/layout.toml).
[`scripts/provider_paths.py`](../../scripts/provider_paths.py) resolves
the crate from its vendor module. Record missing files with
`status = "missing"` and an `issue`. Record aimux-specific files with
`status = "aimux"` and a `reason`. See
[RFC-0046](../../rfc/0046-provider-protocol-abstraction.md) and
[RFC-0045](../../rfc/0045-upstream-test-parity.md) for mapping and test markers.

Keep upstream file mappings under `providers/<crate>/src/<vendor>/tests/`.
Put single-provider integration tests in `providers/<crate>/tests/` with
`required-features` in that crate's manifest. Tests using
`aimux_providers::create_provider`, configuration or multiple crates belong
in `aimux-providers/tests/`. Reuse recorded exchanges from
`aimux-providers/tests/cassettes/<vendor>/` as described in
[RFC-0003](../../rfc/0003-test-cassette.md). For a preset that uses the
OpenAI Chat Completions format unchanged, the
[cassette generator](../../scripts/generate_thin_wrapper_cassettes.py)
adapts existing recordings using the endpoint and model in `PROVIDERS`.

## Verification

Regenerate [the provider reference](../api/providers.md) with
`python3 scripts/gen_providers_doc.py` and commit any changes. Link to that
page for provider counts. Check a single feature independently before
running the full workspace. The pruning check requires `llvm-nm` or `nm`
with Rust demangling support.

```sh
cargo check -p aimux-audio --no-default-features --features deepgram
python3 scripts/check_crate_deps.py
bash scripts/check_provider_boundaries.sh
python3 scripts/check_layout.py
node scripts/aisdk-tests/check.mjs
python3 scripts/gen_providers_doc.py --check
python3 scripts/check_provider_pruning.py
cargo run -p aimux-codegen -- --check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace
cargo test -p aimux-ops --no-default-features
```
