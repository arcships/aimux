#!/usr/bin/env python3
"""Verify crate layering and dependency-edge invariants (RFC-0044 §8).

Checks (C2 + C3 + C4 baseline, extended as later RFC-0044 steps land):
  1. `aimux-provider` has zero dependencies (normal, dev, or build) on any
     workspace / `aimux-*` crate.
  2. `aimux-provider`'s transitive dependency closure does not include
     `reqwest`.
  3. `aimux-provider` and its non-dev transitive dependencies do not enable
     any `tokio` network / I/O / process / multi-threaded runtime features
     (`net`, `io-util`, `io-std`, `process`, `signal`, `fs`, `full`,
     `rt-multi-thread`).
  4. `aimux-provider-utils` depends (normal, dev, build, and transitive
     closure) only on `aimux-provider` — never `aimux-core` or any higher crate.
  5. `aimux-core` does not depend directly (normal, dev, or build) on
     `aimux-providers` or `reqwest`, and its non-dev `tokio` dependency does
     not enable `"net"` (RFC-0044 C4).
  6. L1 no-reexport invariant: `aimux-core/src` does not re-export
     `aimux_provider` or `aimux_provider_utils` items.
  7. RFC-0051 C5b invariant: `aimux-core/src` contains no process-global devtools
     state (`RECORDER`, `SESSION_STORE`, `SESSION_INFERER`,
     `INFER_ENV_CHECKED`, `AIMUX_SESSION_INFER`, `struct TraceLayer`), and
     `aimux-provider/src` contains no `fn wrap_model` hook.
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

REPO_ROOT = Path(__file__).resolve().parents[1]

FORBIDDEN_TOKIO_FEATURES = frozenset(
    {
        "net",
        "io-util",
        "io-std",
        "process",
        "signal",
        "fs",
        "full",
        "rt-multi-thread",
    }
)

ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS = frozenset({"aimux-provider"})

DEVTOOLS_GLOBAL_RE = re.compile(
    r"\b(RECORDER|SESSION_STORE|SESSION_INFERER|INFER_ENV_CHECKED|AIMUX_SESSION_INFER)\b"
    r"|\bstruct\s+TraceLayer\b"
)
WRAP_MODEL_RE = re.compile(r"\bfn\s+wrap_model\b")

def load_cargo_metadata(repo_root: Path) -> dict[str, Any]:
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        # Fallback without --locked if lockfile is being updated locally
        result = subprocess.run(
            ["cargo", "metadata", "--format-version", "1"],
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
                # Keep edge only if at least one dep_kind is normal (None) or build ("build")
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
    """Inspect declared non-dev dependency specs on `tokio` in `start_id`'s closure.

    Reading per-package dependency declarations avoids false positives from
    Cargo workspace feature unification (other workspace members enable
    `tokio/net`, which appears on the resolved `tokio` node in `resolve.nodes`
    even when `aimux-provider` itself never requests it).
    """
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


def check_metadata(metadata: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    pkg_by_id, node_by_id, workspace_by_name = _index_metadata(metadata)
    workspace_names = set(workspace_by_name.keys())

    if "aimux-provider" not in workspace_by_name:
        errors.append("workspace member `aimux-provider` not found in cargo metadata")
        return errors

    provider_id = workspace_by_name["aimux-provider"]
    provider_pkg = pkg_by_id[provider_id]

    # 1. aimux-provider has zero aimux-* / workspace dependencies (normal, dev, build)
    for dep in provider_pkg.get("dependencies", []):
        dep_name = dep["name"]
        if dep_name in workspace_names or dep_name.startswith("aimux-"):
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
        if name in workspace_names or name.startswith("aimux-"):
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

    # 4. aimux-provider-utils may only depend on aimux-provider, never on
    #    aimux-core or higher workspace crates.
    if "aimux-provider-utils" not in workspace_by_name:
        errors.append("workspace member `aimux-provider-utils` not found in cargo metadata")
    else:
        utils_id = workspace_by_name["aimux-provider-utils"]
        utils_pkg = pkg_by_id[utils_id]
        for dep in utils_pkg.get("dependencies", []):
            dep_name = dep["name"]
            if (dep_name in workspace_names or dep_name.startswith("aimux-")) and (
                dep_name not in ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS
            ):
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux-provider-utils must not depend on internal crate `{dep_name}` ({kind} dependency)"
                )
        utils_closure = _transitive_closure(utils_id, node_by_id, include_dev=True)
        for pid in sorted(utils_closure):
            name = pkg_by_id[pid]["name"]
            if (name in workspace_names or name.startswith("aimux-")) and (
                name not in ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS
            ):
                errors.append(
                    f"aimux-provider-utils transitive dependency graph includes forbidden internal crate `{name}`"
                )

    # 5. aimux-core must not depend directly (normal, dev, or build) on
    #    aimux-providers or reqwest, and must not enable tokio's `net` feature
    #    in non-dev dependencies (RFC-0044 C4: HTTP transport lives in aimux-provider-utils).
    if "aimux-core" in workspace_by_name:
        core_pkg = pkg_by_id[workspace_by_name["aimux-core"]]
        for dep in core_pkg.get("dependencies", []):
            dep_name = dep["name"]
            if dep_name == "aimux-providers":
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux-core must not depend on `aimux-providers` ({kind} dependency)"
                )
            if dep_name == "reqwest":
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux-core must not depend directly on `reqwest` ({kind} dependency)"
                )
            if dep_name == "tokio" and dep.get("kind") != "dev":
                feats = set(dep.get("features") or [])
                if "net" in feats:
                    errors.append(
                        "aimux-core non-dev `tokio` dependency must not enable feature `net`"
                    )

    return errors


def check_no_core_reexports(repo_root: Path) -> list[str]:
    core_src = repo_root / "aimux-core" / "src"
    if not core_src.exists():
        return [f"missing {core_src}"]
    errors: list[str] = []
    for path in sorted(core_src.rglob("*.rs")):
        if "tests" in path.relative_to(core_src).parts:
            continue
        rel = path.relative_to(repo_root)
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            code = line.split("//", 1)[0]
            if re.search(r"\bpub\s+use\s+(::)?(aimux_provider|aimux_provider_utils)\b", code):
                errors.append(
                    f"{rel}:{lineno}: L1 violation: compatibility re-export of lower crate ({line.strip()})"
                )
    return errors


def check_no_devtools_globals_or_wrap_model(repo_root: Path) -> list[str]:
    """Reject retired devtools globals / TraceLayer in `aimux-core/src` and `wrap_model` in `aimux-provider/src` (RFC-0051 C5b)."""
    errors: list[str] = []

    core_src = repo_root / "aimux-core" / "src"
    if not core_src.exists():
        errors.append(f"missing {core_src}")
    else:
        for path in sorted(core_src.rglob("*.rs")):
            if "tests" in path.relative_to(core_src).parts:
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
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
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
