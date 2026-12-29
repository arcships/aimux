#!/usr/bin/env bash
# Provider boundary grep gates (RFC-0036, AI SDK architecture alignment).
#
# Keeps the provider layer on the same side of the line as the AI SDK:
#   1. Providers never read call-level plumbing (retry budget, timeouts,
#      session / call ids) from `CallOptions`. Core owns retry and recording;
#      a provider hands the options to `HttpRequest::new(url, headers, options)`
#      and lets the transport read what it needs.
#   2. Names removed by the provider-factory rewrite stay removed.
#   3. The OpenAI package keeps no builder-era `OpenAIConfig` reads.
#   4. The shared protocol packages never compare a provider name: vendor
#      behavior is injected (flags, hooks, a dialect), not branched on.
#   5. The builder-era compat types and the placeholder key stay removed.
#   6. The Anthropic family (anthropic, anthropic_aws, anthropic on Vertex)
#      keeps no builder-era config state, and the canonical
#      providerOptions key is spelled once, in
#      `anthropic/language_model_options.rs`.
#   7. Google, Vertex and Bedrock keep no builder-era config state, the SigV4
#      shim stays deleted, and their providerOptions / providerMetadata keys
#      are spelled once, in `google/options.rs` and `bedrock/options.rs`.
#   8. Azure, xAI, Mistral, Cohere, Hugging Face, Codex, Open Responses, Voyage
#      and ElevenLabs keep no builder-era config state (and `StaticBearerConfig`
#      stays deleted), and their providerOptions / providerMetadata keys are
#      spelled once, in each package's `options.rs` or `NAMESPACE` constant.
#
#   9. No provider code calls the operation-level retry: `prepare_retries` and
#      `aimux_core::retry` are not used anywhere in aimux-providers/src (the
#      exception list is empty). A provider's own stages (poll, download) are
#      bounded by package constants through `shared::poll`; the call-level
#      retry belongs to Core.
#  10. The single-modality vendor packages (search, speech, transcription,
#      image, video, reranking) keep no builder-era config state, and their
#      providerOptions namespace keys are spelled once, in each package's
#      `options.rs` or `NAMESPACE` constant.
#  11. Vendor packages never reach into another vendor package except through
#      the four upstream internal surfaces (`openai::internal`,
#      `anthropic::internal`, `google::internal`,
#      `openai_compatible::internal`), only from the packages that wrap them,
#      and never through crate-root vendor re-exports.
#
#  12. Workspace crate dependency edges (RFC-0044 §8): `aimux-provider` has
#      zero `aimux-*` dependencies, no `reqwest`, and no `tokio` network
#      features; `aimux-core` does not depend on `aimux-providers` and keeps
#      no `pub use aimux_provider` compatibility re-export facade (L1).
#
# Usage: bash scripts/check_provider_boundaries.sh   (exit 1 on any violation)

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

status=0

# violation <rule> <grep output>: print and remember a failure when the grep
# output is non-empty.
violation() {
    local rule="$1" hits="$2"
    if [[ -n "$hits" ]]; then
        printf 'provider boundary violation: %s\n%s\n\n' "$rule" "$hits" >&2
        status=1
    fi
}

# require_paths <path>...: fail when a searched or exempted path is missing so
# a moved or deleted file is never silently skipped by `|| true`.
require_paths() {
    local path
    for path in "$@"; do
        if [[ ! -e "$path" ]]; then
            violation "searched path does not exist: $path" "$path"
        fi
    done
}

# ── Rule 1: no call-level reads inside aimux-providers/src ───────────────────
#
# Allowed: lines that build `HttpRequest::new(`.
# WebSocket realtime sessions are the one transport that the provider itself
# opens, so they carry `options.timeout` into `WebSocketRequest` (no core
# operation owns that timeout); the two sites are listed explicitly.
require_paths \
    aimux-providers/src \
    aimux-providers/src/elevenlabs/transcription_model.rs \
    aimux-providers/src/openai/transcription/transcription_model.rs
rule1_pattern='options\.(max_retries|timeout|session_id|call_id)\b'
rule1_hits="$(
    { grep -rnE "$rule1_pattern" aimux-providers/src --include='*.rs' || true; } |
        grep -v 'HttpRequest::new(' |
        grep -vE '^aimux-providers/src/(elevenlabs/transcription_model\.rs|openai/transcription/transcription_model\.rs):[0-9]+: *timeout: options\.timeout,$' ||
        true
)"
violation 'aimux-providers/src reads options.max_retries / timeout / session_id / call_id' "$rule1_hits"

# ── Rule 2: removed names stay removed (whole repository) ────────────────────
#
# Source files only; docs/, rfc/, fixtures/, build output and vendored
# node_modules are history or data, not code.
search_removed() {
    local pattern="$1"
    grep -rnE "$pattern" . \
        --include='*.rs' --include='*.py' --include='*.pyi' --include='*.ts' \
        --include='*.js' --include='*.go' --include='*.java' --include='*.kt' \
        --include='*.swift' --include='*.dart' --include='*.c' --include='*.h' \
        --exclude-dir=target --exclude-dir=docs --exclude-dir=rfc \
        --exclude-dir=fixtures --exclude-dir=node_modules --exclude-dir=.git ||
        true
}

for pattern in \
    'fn config_snapshot' \
    'fn retry_config' \
    'RetryConfig' \
    'Provider::name' \
    'StaticBearerConfig' \
    'api_key_source' \
    'body_merge|apply_body_overrides|deep_merge_json'; do
    violation "removed name \`$pattern\` is back" "$(search_removed "$pattern")"
done

# `shared_client()` lives only in the injectable transport.
require_paths aimux-provider-utils/src/fetch.rs
shared_client_hits="$(
    search_removed 'shared_client\(\)' |
        grep -v '^\./aimux-provider-utils/src/fetch\.rs:' ||
        true
)"
violation 'shared_client() used outside aimux-provider-utils/src/fetch.rs' "$shared_client_hits"

# ── Rule 3: the OpenAI package reads its settings only through the model config ─
#
# `openai/` has no `OpenAIConfig` field reads, builder-era names or `from_env`:
# the credential is loaded in the request headers, the URL comes from the
# config's `url` closure and provider-level body rewrites are
# `transform_request_body`.
require_paths aimux-providers/src/openai
rule3_hits="$(
    grep -rnE 'config\.api_key\b|config\.base_url\b|body_overrides|api_key_source|from_env' \
        aimux-providers/src/openai --include='*.rs' || true
)"
violation 'aimux-providers/src/openai reads builder-era OpenAIConfig state' "$rule3_hits"

# ── Rule 4: no provider-name comparisons in the shared protocol packages ─────
#
# `openai/`, `openai_compatible/`, `anthropic/`, `google/`, `bedrock/` and
# `cohere/` implement a protocol for every vendor that speaks it. Which vendor
# is in play is data the caller injects (`ChatDialect`, hooks, settings), so a
# `== "groq"` / `!= "openai"` comparison in there is the branch the factory
# rewrite removed. The names checked are every registry row plus the native
# packages; comparisons against media types, tool names and wire tags are fine.
# (Unit tests live next to the code and compare no provider names.)
require_paths \
    aimux-providers/src/provider_registry.json \
    aimux-providers/src/openai \
    aimux-providers/src/openai_compatible \
    aimux-providers/src/anthropic \
    aimux-providers/src/google \
    aimux-providers/src/bedrock \
    aimux-providers/src/cohere
rule4_names="$(
    python3 - <<'PY'
import json

with open("aimux-providers/src/provider_registry.json", encoding="utf-8") as f:
    names = {row["name"] for row in json.load(f)}
names |= {
    "openai", "anthropic", "google", "vertex", "bedrock", "cohere", "mistral", "xai",
    "azure", "groq", "deepseek", "codex", "huggingface", "openai_compatible",
}
print("|".join(sorted(names, key=lambda n: (-len(n), n))))
PY
)"
rule4_hits="$(
    grep -rnE "(==|!=)[[:space:]]*\"($rule4_names)\"" \
        aimux-providers/src/openai aimux-providers/src/openai_compatible \
        aimux-providers/src/anthropic aimux-providers/src/google \
        aimux-providers/src/bedrock aimux-providers/src/cohere --include='*.rs' || true
)"
violation 'provider-name comparison in a shared protocol package (aimux-providers/src/{openai,openai_compatible,anthropic,google,bedrock,cohere})' "$rule4_hits"

# `"groq"` / `"deepseek"` literals belong to their own packages and the registry.
# Two vendor test files may name them: the OpenAI evaluation test checks that
# another preset has no decision model, and the openai-compatible fixtures were
# recorded with a provider named `groq`.
require_paths \
    aimux-providers/src/openai/tests/evaluation.rs \
    aimux-providers/src/openai_compatible/tests/provider.rs
rule4b_hits="$(
    { grep -rnE '"(groq|deepseek)"' \
        aimux-providers/src/openai aimux-providers/src/openai_compatible --include='*.rs' || true; } |
        grep -vE '^aimux-providers/src/(openai/tests/evaluation|openai_compatible/tests/provider)\.rs:' ||
        true
)"
violation 'groq / deepseek literal in the shared OpenAI or compatible package' "$rule4b_hits"

# `shared/` and `openai_compatible/` never reach into a vendor package: a
# vendor's endpoint, base URL, headers or usage accounting is its own data
# behind a trait or hook of the shared layer. Their code (doc links aside)
# names only the shared layers (including `stream`) and the decision layer
# (`decision`); the in-crate tests also name
# `test_support`.
require_paths aimux-providers/src/shared aimux-providers/src/openai_compatible
rule4c_hits="$(
    grep -rnE 'crate::[a-z_]+' aimux-providers/src/shared \
        aimux-providers/src/openai_compatible --include='*.rs' |
        awk '{ code = $0; sub(/^[^:]*:[0-9]+:/, "", code) }
             code ~ /^[[:space:]]*\/\// { next }
             { gsub(/crate::(shared|stream|openai_compatible|decision|test_support)([^a-z_]|$)/, "", code) }
             code ~ /crate::[a-z_]/' || true
)"
violation 'shared or openai_compatible names a vendor package (implement its trait in the vendor module)' "$rule4c_hits"

# ── Rule 5: the builder-era compat names stay removed in the providers crate ──
require_paths aimux-providers/src aimux-providers/tests
rule5_hits="$(
    grep -rnE 'OpenAIConfig\b|OpenAIConfigProvider|OpenAICompatProfile|PLACEHOLDER_API_KEY|openai_legacy' \
        aimux-providers/src aimux-providers/tests --include='*.rs' || true
)"
violation 'OpenAIConfig / OpenAIConfigProvider / OpenAICompatProfile / PLACEHOLDER_API_KEY / openai_legacy is back in aimux-providers' "$rule5_hits"

# ── Rule 6: the Anthropic family reads its settings only through the model config ─
#
# No `body_overrides` / `api_key_source` / `from_env` (the builder-era
# config; `AnthropicConfig` is the RFC-0046 §3.5 model config now), and
# the providerOptions namespace goes through
# `language_model_options::anthropic_options` /
# `CANONICAL`: a `"anthropic"` literal anywhere else would read or write a key
# that ignores the provider's custom name.
anthropic_family='aimux-providers/src/anthropic aimux-providers/src/anthropic_aws aimux-providers/src/vertex/anthropic'
# shellcheck disable=SC2086
require_paths \
    $anthropic_family \
    aimux-providers/src/anthropic/language_model_options.rs \
    aimux-providers/src/anthropic_aws/tests/provider.rs \
    aimux-providers/src/anthropic/tests/provider.rs
rule6_hits="$(
    # shellcheck disable=SC2086
    { grep -rnE 'body_overrides|api_key_source|from_env' \
        $anthropic_family --include='*.rs' || true; } |
        # The upstream workspace-id test value, data rather than a `from_env` call.
        grep -v '^aimux-providers/src/anthropic_aws/tests/provider\.rs:.*"wrkspc_from_env"' |
        # A test name, not a `from_env` call.
        grep -v '^aimux-providers/src/anthropic/tests/provider\.rs:.*fn normalizes_bare_anthropic_url_from_env' || true
)"
violation 'Anthropic family reads builder-era config state' "$rule6_hits"
rule6b_hits="$(
    # shellcheck disable=SC2086
    { grep -rnE '"anthropic"' $anthropic_family --include='*.rs' --exclude-dir=tests || true; } |
        grep -v '^aimux-providers/src/anthropic/language_model_options\.rs:' |
        # Comments may quote it (upstream test names do).
        grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' ||
        true
)"
violation '"anthropic" literal outside aimux-providers/src/anthropic/language_model_options.rs (use language_model_options::CANONICAL / anthropic_options)' "$rule6b_hits"

# ── Rule 7: Google, Vertex and Bedrock read their settings through the model config ─
#
# No `GoogleConfig` / `VertexProviderConfig` / `BedrockProviderConfig` /
# `body_overrides` / `api_key_source` / `from_env` (a test named
# `provider_from_env_*` is not it); `bedrock::sigv4` is gone (signing is the
# `SigV4Fetch` decorator; `bedrock::sigv4_fetch` is the port of
# amazon-bedrock-sigv4-fetch.ts); and the canonical namespace keys
# (`google`, `googleVertex`, `amazonBedrock`) are quoted only in the two
# `options.rs` helpers (comments, unit tests and the SigV4 service name
# aside). The historical `vertex` / `bedrock` aliases are not ported at all, so
# they are flagged too: no model may read or write them.
gvb_family='aimux-providers/src/google aimux-providers/src/vertex aimux-providers/src/bedrock'
# shellcheck disable=SC2086
require_paths \
    $gvb_family \
    aimux-providers/src/google/options.rs \
    aimux-providers/src/bedrock/options.rs
rule7_hits="$(
    # shellcheck disable=SC2086
    grep -rnE 'GoogleConfig\b|VertexProviderConfig|BedrockProviderConfig|VertexAuth\b|BedrockAuth\b|api_key_source|\bfrom_env\b|body_overrides' \
        $gvb_family --include='*.rs' || true
)"
violation 'Google / Vertex / Bedrock reads builder-era config state' "$rule7_hits"
rule7b_hits="$(
    search_removed 'bedrock(::|/)sigv4\b' | grep -v '^\./scripts/check_provider_boundaries\.sh:' || true
)"
violation 'bedrock::sigv4 is back (use SigV4Fetch)' "$rule7b_hits"
rule7c_hits="$(
    # Non-test, non-comment lines of every file but the two helpers.
    find $gvb_family -name '*.rs' ! -name options.rs ! -path '*/tests/*' -print0 |
        xargs -0 awk '
            FNR == 1 { in_tests = 0 }
            /^#\[cfg\(test\)\]/ { in_tests = 1 }
            in_tests { next }
            /^[[:space:]]*\/\// { next }
            /"(google|googleVertex|vertex|amazonBedrock|bedrock)"/ && !/SIGV4_SERVICE/ {
                printf "%s:%d:%s\n", FILENAME, FNR, $0
            }
        ' || true
)"
violation 'providerOptions namespace key spelled outside google/options.rs or bedrock/options.rs' "$rule7c_hits"

# ── Rule 8: the vendor packages read their settings through the model config ──
#
# No `XxxConfig` / `AzureAuth` / `TokenProvider` / `StaticBearerConfig` /
# `body_overrides` / `api_key_source` / `from_env`, and the namespace keys
# (`azure`, `xai`, `mistral`, `cohere`, `huggingface`, `voyage`, `elevenlabs`)
# are quoted only in the package's `options.rs`, its
# `*_language_model_options.rs` once the package follows the upstream file
# layout (RFC-0046 §4.2), or its `NAMESPACE` constant when the package reads
# its options through `shared::namespaced_options` (RFC-0046 §3.6; comments,
# unit tests and the `DEFAULT_NAME` provider-name constants aside). Codex reads the OpenAI
# Responses namespace through the shared model, and Open Responses derives its
# key from the provider name, so neither spells a key.
vendor_family='aimux-providers/src/azure aimux-providers/src/xai aimux-providers/src/mistral aimux-providers/src/cohere aimux-providers/src/voyage aimux-providers/src/huggingface aimux-providers/src/codex aimux-providers/src/open_responses aimux-providers/src/elevenlabs'
# shellcheck disable=SC2086
require_paths $vendor_family
rule8_hits="$(
    # shellcheck disable=SC2086
    grep -rnE '\b(AzureConfig|AzureAuth|TokenProvider|XAIConfig|MistralConfig|CohereConfig|VoyageConfig|HuggingFaceConfig|CodexConfig|OpenResponsesConfig|ElevenLabsConfig|StaticBearerConfig)\b|body_overrides|api_key_source|from_env' \
        $vendor_family --include='*.rs' || true
)"
violation 'Azure / xAI / Mistral / Cohere / Hugging Face / Codex / Open Responses / Voyage / ElevenLabs reads builder-era config state' "$rule8_hits"
rule8b_hits="$(
    # Non-test, non-comment lines of every file but the options helpers.
    find $vendor_family -name '*.rs' ! -name options.rs ! -name '*_language_model_options.rs' ! -path '*/tests/*' -print0 |
        xargs -0 awk '
            FNR == 1 { in_tests = 0 }
            /^#\[cfg\(test\)\]/ { in_tests = 1 }
            in_tests { next }
            /^[[:space:]]*\/\// { next }
            /"(azure|xai|mistral|cohere|huggingface|voyage|elevenlabs)"/ && !/DEFAULT_NAME/ && !/const NAMESPACE: &str = / {
                printf "%s:%d:%s\n", FILENAME, FNR, $0
            }
        ' || true
)"
violation 'vendor providerOptions namespace key spelled outside the package options.rs / *_language_model_options.rs / NAMESPACE constant' "$rule8b_hits"

check_single_namespace_const() {
    local ns_pattern="$1"
    shift
    local dir hits count
    for dir in "$@"; do
        hits="$(
            find "$dir" -name '*.rs' ! -path '*/tests/*' -print0 |
                xargs -0 awk -v pat="$ns_pattern" '
                    FNR == 1 { in_tests = 0 }
                    /^#\[cfg\(test\)\]/ { in_tests = 1 }
                    in_tests { next }
                    /^[[:space:]]*\/\// { next }
                    $0 ~ ("const NAMESPACE: &str = \"" pat "\"") {
                        printf "%s:%d:%s\n", FILENAME, FNR, $0
                    }
                ' || true
        )"
        if [[ -n "$hits" ]]; then
            count="$(printf '%s\n' "$hits" | wc -l | tr -d ' ')"
            if (( count > 1 )); then
                printf '%s\n' "$hits"
            fi
        fi
    done
}

# shellcheck disable=SC2086
rule8c_hits="$(check_single_namespace_const '(azure|xai|mistral|cohere|huggingface|voyage|elevenlabs)' $vendor_family)"
violation 'multiple const NAMESPACE declarations in one vendor package' "$rule8c_hits"

# ── Rule 9: no operation-level retry inside aimux-providers/src ──────────────
#
# Core owns `prepare_retries`. Providers run their poll / download stages with
# the bounded helpers of `shared::poll`, and never re-submit a job.
require_paths aimux-providers/src
rule9_hits="$(
    grep -rnE 'prepare_retries|aimux_core::(util::)?retry|use aimux_core::(util::)?\{[^}]*\bretry\b' \
        aimux-providers/src --include='*.rs' || true
)"
violation 'prepare_retries / aimux_core::retry used in aimux-providers/src (exceptions: none)' "$rule9_hits"

# ── Rule 10: the single-modality vendor packages read their settings through the model config ─
#
# No `XxxConfig` / `api_key_source` / `from_env` / `with_base_url` / `body_overrides`,
# and the namespace keys (`lmnt`, `hume`, `deepgram`, `cartesia`, `stability`,
# `aws_polly`, `prodia`, `luma`, `klingai`, `replicate`, `fal`, `recraft`,
# `gladia`, `blackForestLabs`, `assemblyai`, `revai`, `linkup`, `jina`,
# `google_pse`) are quoted only in the package's `options.rs`, or its
# `NAMESPACE` constant when the package reads its options through
# `shared::namespaced_options` (RFC-0046 §3.6; comments, unit tests and the
# `DEFAULT_NAME` provider-name constants aside).
single_family='serper prodia deepgram you_com luma lmnt klingai dataforseo replicate fal recraft aws_polly jina_ai gladia tavily linkup tinyfish black_forest_labs assemblyai revai hume cartesia searxng parallel_ai firecrawl runwayml exa_ai stability google_pse'
single_paths=''
for name in $single_family; do
    # A moved package is a directory with a mod.rs, not a `<name>.rs`.
    [[ -f "aimux-providers/src/$name.rs" ]] && single_paths="$single_paths aimux-providers/src/$name.rs"
    [[ -d "aimux-providers/src/$name" ]] && single_paths="$single_paths aimux-providers/src/$name"
done
# shellcheck disable=SC2086
require_paths $single_paths
rule10_hits="$(
    # shellcheck disable=SC2086
    grep -rnE '\b(SerperConfig|ProdiaConfig|DeepgramConfig|YouComConfig|LumaConfig|LMNTConfig|KlingAIConfig|DataforseoConfig|ReplicateConfig|FalConfig|RecraftConfig|AwsPollyConfig|JinaAiConfig|GladiaConfig|TavilyConfig|LinkupConfig|TinyfishConfig|BlackForestLabsConfig|AssemblyAIConfig|RevaiConfig|HumeConfig|CartesiaConfig|SearxngConfig|ParallelAiConfig|FirecrawlConfig|RunwaymlConfig|ExaAiConfig|StabilityConfig|GooglePseConfig)\b|body_overrides|api_key_source|from_env|with_base_url' \
        $single_paths --include='*.rs' || true
)"
violation 'single-modality vendor packages read builder-era config state' "$rule10_hits"
rule10b_hits="$(
    # Non-test, non-comment lines of every file but the options helpers.
    # shellcheck disable=SC2086
    find $single_paths -name '*.rs' ! -name options.rs ! -path '*/tests/*' -print0 |
        xargs -0 awk '
            FNR == 1 { in_tests = 0 }
            /^#\[cfg\(test\)\]/ { in_tests = 1 }
            in_tests { next }
            /^[[:space:]]*\/\// { next }
            /"(lmnt|hume|deepgram|cartesia|stability|aws_polly|prodia|luma|klingai|replicate|fal|recraft|gladia|blackForestLabs|assemblyai|revai|linkup|jina|google_pse)"/ && !/DEFAULT_NAME/ && !/const NAMESPACE: &str = / {
                printf "%s:%d:%s\n", FILENAME, FNR, $0
            }
        ' || true
)"
violation 'single-modality providerOptions namespace key spelled outside the package options.rs / NAMESPACE constant' "$rule10b_hits"
# shellcheck disable=SC2086
rule10c_hits="$(check_single_namespace_const '(lmnt|hume|deepgram|cartesia|stability|aws_polly|prodia|luma|klingai|replicate|fal|recraft|gladia|blackForestLabs|assemblyai|revai|linkup|jina|google_pse)' $single_paths)"
violation 'multiple const NAMESPACE declarations in one single-modality vendor package' "$rule10c_hits"

# ── Rule 11: cross-vendor references go only through <vendor>::internal ──────
#
# In the AI SDK only four packages have an `/internal` surface (`openai`,
# `anthropic`, `google`, `openai-compatible`), and only their hosted variants
# import from it:
#   azure, codex, huggingface -> crate::openai::internal
#   anthropic_aws, bedrock    -> crate::anthropic::internal
#   vertex                    -> crate::{google,anthropic,openai_compatible}::internal
#   preset                    -> crate::openai_compatible::internal
#   decision                  -> crate::jev::internal (SystemOne wire codec)
# No other vendor module (or test) reaches into another vendor module or uses a
# crate-root vendor re-export (`crate::OpenAI*`, `use crate::{...}`).
# `stream/chat_tool_calls_tests.rs` is the sole cross-vendor test file until it
# moves to `aimux-providers/tests/`.
require_paths \
    aimux-providers/src/openai/internal/mod.rs \
    aimux-providers/src/anthropic/internal/mod.rs \
    aimux-providers/src/google/internal/mod.rs \
    aimux-providers/src/openai_compatible/internal/mod.rs \
    aimux-providers/src/jev/internal/mod.rs \
    aimux-providers/src/stream/chat_tool_calls_tests.rs
rule11_hits="$(
    python3 - <<'PY'
import glob, re

root = "aimux-providers/src"
shared_items = {
    "shared", "stream", "test_support", "decision",
    "catalogue", "default_providers", "offline",
    "AuthMode", "PresetDescriptor", "PresetEntry", "PresetSettings",
    "create_provider", "default_providers", "provider_api_key_env",
    "provider_default_base_url", "provider_names",
    "get_model_specs", "Catalogue",
    "__unsupported_required_model", "__optional_model",
    "impl_single_modality_provider", "impl_modality_provider",
}
allowed_internal = {
    "azure": {"openai"},
    "codex": {"openai"},
    "huggingface": {"openai"},
    "anthropic_aws": {"anthropic"},
    "bedrock": {"anthropic"},
    "vertex": {"google", "anthropic", "openai_compatible"},
    "preset": {"openai_compatible"},
    "decision": {"jev"},
}

for path in sorted(glob.glob(f"{root}/**/*.rs", recursive=True)):
    rel = path[len(root) + 1:]
    if rel in ("lib.rs", "default_providers.rs", "descriptors.rs", "config_loader.rs", "catalogue.rs", "offline.rs", "stream/chat_tool_calls_tests.rs"):
        continue
    pkg = rel.split("/")[0].removesuffix(".rs")
    with open(path, encoding="utf-8") as f:
        for lineno, line in enumerate(f, 1):
            code = line.split("//", 1)[0]
            if not code.strip():
                continue
            if re.search(r"\bcrate::\{", code):
                print(f"{path}:{lineno}:{line.rstrip()}")
                continue
            for m in re.finditer(r"\bcrate::([A-Za-z0-9_]+)(?:::([A-Za-z0-9_]+))?", code):
                first, second = m.group(1), m.group(2)
                if first == pkg or first in shared_items:
                    continue
                if first in allowed_internal.get(pkg, set()) and second == "internal":
                    continue
                print(f"{path}:{lineno}:{line.rstrip()}")
                break
PY
)"
violation 'cross-vendor reference outside crate::<vendor>::internal (or via crate-root re-export)' "$rule11_hits"

# ── Rule 12: workspace crate dependency-edge and L1 invariants (RFC-0044 §8) ─
require_paths scripts/check_crate_deps.py
if ! python3 scripts/check_crate_deps.py; then
    status=1
fi

# ── Rule 13: usage converters deny unchecked arithmetic and truncating casts ──
rule13_hits="$(
    python3 - <<'PY'
import glob

required = "#![deny(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]"
for path in sorted(glob.glob("aimux-providers/src/**/convert*usage*.rs", recursive=True)):
    if "/tests/" in path:
        continue
    with open(path, encoding="utf-8") as f:
        text = f.read()
    if required not in text:
        print(f"{path}: missing `{required}`")
PY
)"
violation 'usage converter module must deny clippy::arithmetic_side_effects and clippy::cast_possible_truncation' "$rule13_hits"

if [[ "$status" -eq 0 ]]; then
    echo 'provider boundaries: ok'
fi
exit "$status"
