#!/usr/bin/env bash
# local-ci.sh — run the CI-equivalent quality gates locally, in one command.
#
# Mirrors .github/workflows/ci.yml (host jobs only; cross-platform matrix
# targets and Flutter example builds stay in CI):
#   rust      fmt, clippy, provider pruning, rustdoc and workspace tests
#   python    maturin develop --release + pytest (bindings/python venv)
#   node      npm ci + napi build + npm test + tsc typecheck
#   go        go vet + go test (needs local-ci-setup.sh)
#   java      gradle test (needs local-ci-setup.sh; LD_LIBRARY_PATH set)
#   flutter   flutter test + analyze (needs --with-flutter setup)
#   codegen   generated files and manifest digest check
#   dto       DTO vectors for installed language toolchains
#
# Usage:
#   scripts/local-ci.sh                 # everything installed
#   scripts/local-ci.sh --only=rust,python
#   scripts/local-ci.sh --skip=node,flutter
#   scripts/local-ci.sh --quick         # rust only
#
# Exit code 0 = all gates green. Stops at the first failing gate.

set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"

ONLY=""; SKIP=""; QUICK=0
for arg in "$@"; do
  case "$arg" in
    --only=*)   ONLY="${arg#--only=}" ;;
    --skip=*)   SKIP="${arg#--skip=}" ;;
    --quick)    QUICK=1 ;;
    *) echo "unknown arg: $arg" >&2; exit 2 ;;
  esac
done
[ "$QUICK" -eq 1 ] && { ONLY="${ONLY:-rust}"; }

want() { # want <stage>
  local stage="$1"
  if [ -n "$ONLY" ]; then
    case ",$ONLY," in *",$stage,"*) return 0 ;; *) return 1 ;; esac
  fi
  case ",$SKIP," in *",$stage,"*) return 1 ;; *) return 0 ;; esac
}

PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '\033[1;32m✔ %s\033[0m\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '\033[1;31m✘ %s\033[0m\n' "$1"; }

section() { printf '\n\033[1;36m══ %s ══\033[0m\n' "$1"; }
need() { # need <cmd> <hint>
  if ! command -v "$1" >/dev/null 2>&1; then
    fail "$2 (missing $1 — run scripts/local-ci-setup.sh)"
    return 1
  fi
  return 0
}

cd "$REPO"

# ── generated contracts ────────────────────────────────────────────────────
if want codegen; then
  section "codegen: generated files, registry sync & manifest digest"
  if python3 scripts/tests/test_sync_registry.py \
     && python3 scripts/tests/test_probe_registry.py \
     && python3 scripts/sync_registry.py --check --source models-dev --snapshot registry/models_dev_snapshot.json \
     && python3 scripts/gen_providers_doc.py --check \
     && bash scripts/check_provider_boundaries.sh \
     && cargo run -p aimux-codegen -- --check; then
    pass "codegen"
  else
    fail "codegen"
  fi
fi

if want dto; then
  section "dto: installed language toolchains"
  languages=()
  for language in node python go java dart swift; do
    tool="$language"
    [ "$language" = python ] && tool=python3
    if ! command -v "$tool" >/dev/null 2>&1 \
       || { [ "$language" = java ] && ! command -v javac >/dev/null 2>&1; }; then
      printf 'skip dto %s (missing toolchain)\n' "$language"
      continue
    fi
    languages+=("$language")
  done
  dto_ready=1
  case " ${languages[*]} " in
    *" go "*)
      cargo build -p aimux-ffi --release --quiet || dto_ready=0
      export CGO_LDFLAGS="${CGO_LDFLAGS:--L${CARGO_TARGET_DIR:-$REPO/target}/release}"
      ;;
  esac
  if [ "$dto_ready" -eq 1 ] && need python3 "dto" \
     && python3 scripts/check_dto_vectors.py "${languages[@]}"; then
    pass "dto"
  else
    fail "dto"
  fi
fi

# ── rust ───────────────────────────────────────────────────────────────────
if want rust; then
  section "rust: fmt, clippy, provider pruning, rustdoc and workspace tests"
  if cargo fmt --all -- --check \
     && cargo clippy --workspace --all-targets -- -D warnings \
     && cargo clippy -p aimux-providers --no-default-features --features full -- -D warnings \
     && cargo clippy -p aimux-providers --no-default-features -- -D warnings \
     && python3 scripts/check_provider_pruning.py \
     && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps \
     && cargo test --workspace --quiet \
     && cargo test -p aimux-ops --no-default-features --quiet; then
    pass "rust"
  else
    fail "rust"
  fi
fi

# ── python ─────────────────────────────────────────────────────────────────
if want python; then
  section "python: maturin develop + pytest"
  if need maturin "python" \
     && (cd bindings/python && maturin develop --release --quiet \
         && .venv/bin/python -m pytest tests/ -q --tb=short); then
    pass "python"
  else
    fail "python"
  fi
fi

# ── node ───────────────────────────────────────────────────────────────────
if want node; then
  section "node: npm ci + napi build + ava + tsc"
  if need npm "node" \
     && (cd bindings/node && npm ci --no-audit --no-fund --silent \
         && npm run build --silent \
         && npm test 2>&1 | grep -q 'tests passed' \
         && npm run build:typed --silent); then
    pass "node"
  else
    fail "node"
  fi
fi

# ── go ─────────────────────────────────────────────────────────────────────
if want go; then
  section "go: vet + test (CGO_LDFLAGS -> target/staticlib-release)"
  if need go "go" \
     && python3 scripts/tests/test_check_native_artifact.py \
     && cargo build -p aimux-ffi --profile staticlib-release --quiet \
     && python3 scripts/check_native_artifact.py --strip-bitcode "$REPO"/target/staticlib-release/libaimux_ffi.a \
     && python3 scripts/merge_archive.py "$REPO"/target/staticlib-release/libaimux_ffi.a \
     && rm -f "$REPO"/target/staticlib-release/libaimux_ffi.so "$REPO"/target/staticlib-release/libaimux_ffi.dylib \
     && (cd bindings/go && export CGO_LDFLAGS="-L$REPO/target/staticlib-release" \
         && go vet ./... \
         && go test ./...); then
    pass "go"
  else
    fail "go"
  fi
fi

# ── java ───────────────────────────────────────────────────────────────────
if want java; then
  section "java: gradle test (LD_LIBRARY_PATH -> target/release)"
  if need gradle "java" && need java "java" \
     && cargo build -p aimux-ffi --release --quiet \
     && (cd bindings/java && LD_LIBRARY_PATH="$REPO/target/release" gradle test --quiet); then
    pass "java"
  else
    fail "java"
  fi
fi

# ── flutter ────────────────────────────────────────────────────────────────
if want flutter; then
  section "flutter: test + analyze"
  if need flutter "flutter" \
     && cargo build -p aimux-ffi --release --quiet \
     && (cd bindings/flutter && export LD_LIBRARY_PATH="$REPO/target/release" \
         && flutter pub get \
         && flutter test \
         && flutter analyze); then
    pass "flutter"
  else
    fail "flutter"
  fi
fi

# ── summary ────────────────────────────────────────────────────────────────
printf '\n\033[1;36m══════════════════════════════════\033[0m\n'
printf 'local-ci: %s passed, %s failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ] && printf '\033[1;32mALL GATES GREEN\033[0m\n' || exit 1
