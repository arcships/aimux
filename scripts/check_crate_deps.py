#!/usr/bin/env python3
"""Verify crate layering and dependency-edge invariants (RFC-0044 §8, RFC-0051 §9.1).

Checks:
  1. `aimux-provider` has zero internal dependencies (normal, dev, or build).
  2. `aimux-provider` transitive closure excludes `reqwest` and internal crates.
  3. `aimux-provider` non-dev transitive closure enables no forbidden `tokio` features.
  4. `aimux-provider-utils` internal deps are restricted to `aimux-provider`.
  5. `aimux-core` excludes direct `aimux-providers`/`reqwest`, and non-dev `tokio/net`.
  6. L1 no-reexport invariant (extended by Rule 11 below).
  7. `aimux-core` direct and transitive deps (normal/dev/build) exclude `aimux-devtools`.
  8. `aimux-devtools` internal deps (direct & transitive, normal/dev/build) are
     restricted to `aimux-provider`, `aimux-provider-utils`, and `aimux-core`.
  9. Provider implementations depend internally only on provider and provider-utils.
     aimux-providers enables each implementation via an optional dependency without defaults.
 10. Core libraries and provider implementations exclude tracing-subscriber for all dep kinds.
 11. L1 no-reexport includes every provider crate.
 Plus C5b (devtools globals / `TraceLayer` / `wrap_model`).
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import deque
from pathlib import Path
from typing import Any

from provider_paths import ROOT, provider_crates

FORBIDDEN_TOKIO_FEATURES = frozenset(
    {"net", "io-util", "io-std", "process", "signal", "fs", "full", "rt-multi-thread"}
)
ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS = frozenset({"aimux-provider"})
ALLOWED_DEVTOOLS_INTERNAL_DEPS = frozenset({"aimux-provider", "aimux-provider-utils", "aimux-core"})
PROVIDER_BASE_DEPS = frozenset({"aimux-provider", "aimux-provider-utils"})
CORE_LIBRARY_CRATES = ("aimux-provider", "aimux-provider-utils", "aimux-core", "aimux-providers")
PUB_USE_STMT_RE = re.compile(r"\bpub\s+use\s+([^;]+);")
PROVIDER_REEXPORTS = ("aimux_provider", "aimux_provider_utils", "aimux_core", "aimux_devtools")
L1_FORBIDDEN_REEXPORTS = (
    ("aimux-core", ("aimux_provider", "aimux_provider_utils", "aimux_devtools")),
    ("aimux-devtools", ("aimux_provider", "aimux_provider_utils", "aimux_core")),
    ("aimux-providers", PROVIDER_REEXPORTS),
)

# Public paths retained when provider support and catalog data moved to utils.
TRANSFORM_REQUEST_BODY = "provider_support::shared::TransformRequestBody"
PROVIDER_UTILS_EXPORTS = {
    "aimux-providers/src/lib.rs": {
        "impl_modality_provider", "impl_single_modality_provider", "test_support",
        "provider_support::decision::DecisionProbabilitySource",
        "catalog::preset::AuthMode", "catalog::preset::MediaOverlayKind",
        "catalog::preset::PresetDescriptor", "catalog::preset::PresetEntry", "catalog::preset::PresetSettings",
        "catalog::exchange_policy::exchange_policy", "catalog::exchange_policy::offline_provider_name",
    },
    "aimux-providers/src/catalogue.rs": {"catalog::normalize_provider_name"},
    "aimux-providers/src/preset/mod.rs": {
        f"catalog::preset::{name}" for name in (
            "AuthMode", "DeriveSpec", "MediaOverlayKind", "ParamSpec", "PresetDescriptor",
            "PresetEntry", "PresetSettings", "PresetUsageProfile", "entries", "lookup", "names",
        )
    },
    "aimux-providers/src/anthropic/mod.rs": {"provider_support::anthropic_tools::sanitize_json_schema"},
    "providers/media/src/minimax/mod.rs": {"catalog::endpoints::minimax::MINIMAX_CN_BASE_URL"},
    "aimux-providers/src/codex/mod.rs": {
        TRANSFORM_REQUEST_BODY,
        "catalog::endpoints::codex::CODEX_API_BASE_URL",
        "catalog::endpoints::codex::CODEX_API_KEY_ENV_VAR",
        "catalog::endpoints::codex::CODEX_OAUTH_TOKEN_URL",
        "catalog::endpoints::codex::CODEX_SUBSCRIPTION_BASE_URL",
    },
    "aimux-providers/src/anthropic_aws/mod.rs": {TRANSFORM_REQUEST_BODY},
    "providers/huggingface/src/huggingface/mod.rs": {TRANSFORM_REQUEST_BODY},
    "aimux-providers/src/openai/config.rs": {TRANSFORM_REQUEST_BODY},
    "aimux-providers/src/openai_compatible/mod.rs": {TRANSFORM_REQUEST_BODY},
    "providers/search/src/voyage/mod.rs": {TRANSFORM_REQUEST_BODY},
}


def _provider_utils_export(path: str, statement: str) -> bool:
    allowed = PROVIDER_UTILS_EXPORTS.get(path)
    if not allowed or not statement.startswith("aimux_provider_utils::"):
        return False
    target = statement.removeprefix("aimux_provider_utils::").strip()
    prefix, group, names = target.partition("{")
    if not group:
        return target in allowed
    if not names.endswith("}"):
        return False
    items = names[:-1].strip().removesuffix(",").split(",")
    return all(prefix + name.strip() in allowed for name in items)


DEVTOOLS_GLOBAL_RE = re.compile(
    r"\b(RECORDER|SESSION_STORE|SESSION_INFERER|INFER_ENV_CHECKED|AIMUX_SESSION_INFER)\b"
    r"|\bstruct\s+TraceLayer\b"
)
WRAP_MODEL_RE = re.compile(r"\bfn\s+wrap_model\b")


def _is_internal_crate(name: str, workspace_names: set[str]) -> bool:
    return name in workspace_names or name == "aimux" or name.startswith("aimux-")


def load_cargo_metadata(repo_root: Path) -> dict[str, Any]:
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        result = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--all-features"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
    if result.returncode != 0:
        raise RuntimeError(f"cargo metadata failed:\n{result.stderr.strip()}")
    return json.loads(result.stdout)


def _index_metadata(
    metadata: dict[str, Any],
) -> tuple[dict[str, dict[str, Any]], dict[str, dict[str, Any]], dict[str, str]]:
    pkg_by_id = {pkg["id"]: pkg for pkg in metadata["packages"]}
    node_by_id = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    workspace_ids = set(metadata.get("workspace_members", []))
    workspace_by_name = {
        pkg_by_id[pid]["name"]: pid for pid in workspace_ids if pid in pkg_by_id
    }
    return pkg_by_id, node_by_id, workspace_by_name


def _transitive_closure(
    start_id: str,
    node_by_id: dict[str, dict[str, Any]],
    *,
    include_dev: bool,
) -> set[str]:
    visited: set[str] = set()
    queue: deque[str] = deque([start_id])
    while queue:
        current = queue.popleft()
        if current in visited:
            continue
        visited.add(current)
        node = node_by_id.get(current, {})
        for dep in node.get("deps", []):
            dep_id = dep["pkg"]
            kinds = dep.get("dep_kinds") or []
            if not include_dev and kinds:
                if all(k.get("kind") == "dev" for k in kinds):
                    continue
            if dep_id not in visited:
                queue.append(dep_id)
    visited.discard(start_id)
    return visited


def _requested_tokio_features(
    closure_ids: set[str],
    start_id: str,
    pkg_by_id: dict[str, dict[str, Any]],
) -> dict[str, list[str]]:
    hits: dict[str, list[str]] = {}
    for pid in {start_id} | closure_ids:
        pkg = pkg_by_id.get(pid)
        if not pkg:
            continue
        for dep in pkg.get("dependencies", []):
            if dep.get("name") != "tokio":
                continue
            if dep.get("kind") == "dev":
                continue
            feats = set(dep.get("features") or [])
            bad = sorted(feats & FORBIDDEN_TOKIO_FEATURES)
            if bad:
                hits[pkg["name"]] = bad
    return hits


def _check_internal_dep_allowlist(
    crate_name: str,
    allowed: frozenset[str],
    workspace_by_name: dict[str, str],
    workspace_names: set[str],
    pkg_by_id: dict[str, dict[str, Any]],
    node_by_id: dict[str, dict[str, Any]],
) -> list[str]:
    if crate_name not in workspace_by_name:
        return [f"workspace member `{crate_name}` not found in cargo metadata"]
    crate_id = workspace_by_name[crate_name]
    errors: list[str] = []
    for dep in pkg_by_id[crate_id].get("dependencies", []):
        dep_name, kind = dep["name"], dep.get("kind") or "normal"
        if dep_name == crate_name and kind == "dev":
            continue
        if _is_internal_crate(dep_name, workspace_names) and dep_name not in allowed:
            errors.append(f"{crate_name} must not depend on internal crate `{dep_name}` ({kind} dependency)")
    for pid in sorted(_transitive_closure(crate_id, node_by_id, include_dev=True)):
        name = pkg_by_id[pid]["name"]
        if _is_internal_crate(name, workspace_names) and name not in allowed:
            errors.append(f"{crate_name} transitive dependency graph includes forbidden internal crate `{name}`")
    return errors


def check_metadata(metadata: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    pkg_by_id, node_by_id, workspace_by_name = _index_metadata(metadata)
    workspace_names = set(workspace_by_name.keys())

    if "aimux-provider" not in workspace_by_name:
        errors.append("workspace member `aimux-provider` not found in cargo metadata")
        return errors

    provider_id = workspace_by_name["aimux-provider"]
    provider_pkg = pkg_by_id[provider_id]

    # 1. aimux-provider has zero internal dependencies (normal, dev, build)
    for dep in provider_pkg.get("dependencies", []):
        dep_name = dep["name"]
        if _is_internal_crate(dep_name, workspace_names):
            kind = dep.get("kind") or "normal"
            errors.append(
                f"aimux-provider must not depend on internal crate `{dep_name}` ({kind} dependency)"
            )

    # 2. aimux-provider transitive closure (including dev) must not contain reqwest or workspace crates
    all_closure = _transitive_closure(provider_id, node_by_id, include_dev=True)
    for pid in sorted(all_closure):
        name = pkg_by_id[pid]["name"]
        if name == "reqwest":
            errors.append("aimux-provider transitive dependency graph includes `reqwest`")
        if _is_internal_crate(name, workspace_names):
            errors.append(
                f"aimux-provider transitive dependency graph includes internal crate `{name}`"
            )

    # 3. aimux-provider non-dev transitive closure must not enable forbidden tokio features
    normal_closure = _transitive_closure(provider_id, node_by_id, include_dev=False)
    bad_tokio = _requested_tokio_features(normal_closure, provider_id, pkg_by_id)
    for requester, feats in sorted(bad_tokio.items()):
        errors.append(
            f"aimux-provider dependency `{requester}` enables forbidden tokio features: {', '.join(feats)}"
        )

    # 4. aimux-provider-utils: internal deps restricted to ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS.
    errors.extend(
        _check_internal_dep_allowlist(
            "aimux-provider-utils",
            ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS,
            workspace_by_name,
            workspace_names,
            pkg_by_id,
            node_by_id,
        )
    )

    utils_id = workspace_by_name.get("aimux-provider-utils")
    if utils_id and any(dep["name"] == "regex" for dep in pkg_by_id[utils_id]["dependencies"]):
        errors.append("aimux-provider-utils must not directly depend on `regex`")

    # 5 & 7. aimux-core: no direct aimux-providers/reqwest, no non-dev tokio/net, no aimux-devtools.
    if "aimux-core" not in workspace_by_name:
        errors.append("workspace member `aimux-core` not found in cargo metadata")
    else:
        core_id = workspace_by_name["aimux-core"]
        for dep in pkg_by_id[core_id].get("dependencies", []):
            dep_name = dep["name"]
            if dep_name in ("aimux-providers", "reqwest", "aimux-devtools"):
                kind = dep.get("kind") or "normal"
                errors.append(f"aimux-core must not depend on `{dep_name}` ({kind} dependency)")
            if dep_name == "tokio" and dep.get("kind") != "dev" and "net" in (dep.get("features") or []):
                errors.append("aimux-core non-dev `tokio` dependency must not enable feature `net`")
        for pid in sorted(_transitive_closure(core_id, node_by_id, include_dev=True)):
            if pkg_by_id[pid]["name"] == "aimux-devtools":
                errors.append("aimux-core transitive dependency graph must not include `aimux-devtools`")

    # 8. aimux-devtools: internal deps restricted to ALLOWED_DEVTOOLS_INTERNAL_DEPS.
    errors.extend(
        _check_internal_dep_allowlist(
            "aimux-devtools",
            ALLOWED_DEVTOOLS_INTERNAL_DEPS,
            workspace_by_name,
            workspace_names,
            pkg_by_id,
            node_by_id,
        )
    )

    # 9. Include dev/build and transitive edges, including implementation tests.
    root = metadata.get("workspace_root")
    implementations = frozenset(provider_crates(Path(root))) if root else frozenset()
    for name in ("aimux-providers", *sorted(implementations)):
        allowed = PROVIDER_BASE_DEPS
        if name == "aimux-providers":
            allowed |= implementations
        errors.extend(
            _check_internal_dep_allowlist(
                name, allowed, workspace_by_name, workspace_names, pkg_by_id, node_by_id,
            )
        )
    facade = pkg_by_id.get(workspace_by_name.get("aimux-providers"), {})
    dependencies = facade.get("dependencies", [])
    for name in sorted(implementations - {dep["name"] for dep in dependencies}):
        errors.append(f"aimux-providers must declare an optional dependency on {name}")
    for dep in dependencies:
        if dep["name"] in implementations and (
            not dep["optional"] or dep["uses_default_features"] or dep["kind"] is not None
        ):
            errors.append(
                f"aimux-providers dependency on {dep['name']} must be optional, normal and disable default features"
            )

    # 10. Exclude tracing-subscriber across all dependency kinds.
    for crate_name in (*CORE_LIBRARY_CRATES, *sorted(implementations)):
        crate_id = workspace_by_name.get(crate_name)
        if not crate_id:
            continue
        for dep in pkg_by_id[crate_id].get("dependencies", []):
            if dep["name"] == "tracing-subscriber":
                kind = dep.get("kind") or "normal"
                errors.append(f"{crate_name} must not depend on `tracing-subscriber` ({kind} dependency)")
        for pid in sorted(_transitive_closure(crate_id, node_by_id, include_dev=True)):
            if pkg_by_id[pid]["name"] == "tracing-subscriber":
                errors.append(f"{crate_name} transitive dependency graph must not include `tracing-subscriber`")

    return errors


def check_no_core_reexports(repo_root: Path) -> list[str]:
    """Check public re-exports in the core, devtools and provider crates."""
    errors: list[str] = []
    implementations = (
        (path.relative_to(repo_root), PROVIDER_REEXPORTS)
        for path in provider_crates(repo_root).values()
    )
    for crate_dir, forbidden_crates in (*L1_FORBIDDEN_REEXPORTS, *implementations):
        src_dir = repo_root / crate_dir / "src"
        if not src_dir.exists():
            errors.append(f"missing {src_dir}")
            continue
        crate_alt = "|".join(re.escape(c) for c in forbidden_crates)
        target_re = re.compile(rf"(?:^|[\s,{{])(?:::|self::)?({crate_alt})(?::|\s+as\b|\s*[,}}]|$)")
        for path in sorted(src_dir.rglob("*.rs")):
            if "tests" in path.relative_to(src_dir).parts:
                continue
            rel = path.relative_to(repo_root).as_posix()
            raw_lines = path.read_text(encoding="utf-8").splitlines()
            stripped = "\n".join(line.split("//", 1)[0] for line in raw_lines)
            for stmt in PUB_USE_STMT_RE.finditer(stripped):
                if _provider_utils_export(rel, stmt.group(1)):
                    continue
                if target_re.search(stmt.group(1)):
                    lineno = stripped.count("\n", 0, stmt.start()) + 1
                    errors.append(
                        f"{rel}:{lineno}: L1 violation: compatibility re-export of another crate ({raw_lines[lineno - 1].strip()})"
                    )
    return errors


def check_no_devtools_globals_or_wrap_model(repo_root: Path) -> list[str]:
    """Reject retired devtools globals / TraceLayer in `aimux-core/src` and `aimux-devtools/src`, and `wrap_model` in `aimux-provider/src` (RFC-0051 C5b+C6a)."""
    errors: list[str] = []

    for crate_dir in ("aimux-core", "aimux-devtools"):
        src_dir = repo_root / crate_dir / "src"
        if not src_dir.exists():
            errors.append(f"missing {src_dir}")
            continue
        for path in sorted(src_dir.rglob("*.rs")):
            if "tests" in path.relative_to(src_dir).parts:
                continue
            rel = path.relative_to(repo_root).as_posix()
            raw_lines = path.read_text(encoding="utf-8").splitlines()
            for lineno, raw_line in enumerate(raw_lines, 1):
                code = raw_line.split("//", 1)[0]
                match = DEVTOOLS_GLOBAL_RE.search(code)
                if match:
                    errors.append(
                        f"{rel}:{lineno}: RFC-0051 C5b violation: forbidden devtools global or TraceLayer `{match.group(0)}` ({raw_line.strip()})"
                    )

    provider_src = repo_root / "aimux-provider" / "src"
    if not provider_src.exists():
        errors.append(f"missing {provider_src}")
    else:
        for path in sorted(provider_src.rglob("*.rs")):
            if "tests" in path.relative_to(provider_src).parts:
                continue
            rel = path.relative_to(repo_root).as_posix()
            raw_lines = path.read_text(encoding="utf-8").splitlines()
            for lineno, raw_line in enumerate(raw_lines, 1):
                code = raw_line.split("//", 1)[0]
                match = WRAP_MODEL_RE.search(code)
                if match:
                    errors.append(
                        f"{rel}:{lineno}: RFC-0051 C5b violation: forbidden `wrap_model` hook ({raw_line.strip()})"
                    )

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    args = parser.parse_args(argv)

    metadata = load_cargo_metadata(args.repo_root)
    errors = (
        check_metadata(metadata)
        + check_no_core_reexports(args.repo_root)
        + check_no_devtools_globals_or_wrap_model(args.repo_root)
    )
    if errors:
        for err in errors:
            print(f"crate dependency violation: {err}", file=sys.stderr)
        return 1
    print("crate dependency boundaries: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
