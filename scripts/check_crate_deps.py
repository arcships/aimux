#!/usr/bin/env python3
"""Verify crate layering and dependency-edge invariants (RFC-0044 §8).

Checks (C0 + C2 + C3 + C4 + C7 baseline, extended as later RFC-0044 steps land):
  1. `aimux-provider` has zero dependencies (normal, dev, or build) on any
     workspace / `aimux` / `aimux-*` crate.
  2. `aimux-provider`'s transitive dependency closure does not include
     `reqwest`.
  3. `aimux-provider` and its non-dev transitive dependencies do not enable
     any `tokio` network / I/O / process / multi-threaded runtime features
     (`net`, `io-util`, `io-std`, `process`, `signal`, `fs`, `full`,
     `rt-multi-thread`).
  4. `aimux-provider-utils` depends (normal, dev, build, and transitive
     closure) only on `aimux-provider` — never `aimux` or any higher crate.
  5. `aimux` exists in the workspace, does not depend directly (normal, dev,
     or build) on `aimux-providers` or `reqwest`, and its non-dev `tokio`
     dependency does not enable `"net"` (RFC-0044 C4). No package in the
     workspace or dependency graph is named or depends on `aimux-core`.
  6. L1 no-reexport invariant: `aimux/src` does not re-export
     `aimux_provider` or `aimux_provider_utils` items.
  7. RFC-0044 §8 item 3 invariant: neither `aimux_core` nor `aimux-core`
     appears anywhere outside explicitly allowlisted historical records.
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

AIMUX_CORE_REF_RE = re.compile(r"\baimux[-_]core\b")

# Historical / provenance records and this gate's own implementation/tests that
# legitimately mention the pre-C7 crate name.
AIMUX_CORE_ALLOWLIST_FILES = frozenset(
    {
        "CHANGELOG.md",
        "contract-tests/dto/sources.json",
        "docs/upgrading-to-0.7.md",
        "scripts/check_crate_deps.py",
        "scripts/tests/test_check_crate_deps.py",
    }
)

AIMUX_CORE_ALLOWLIST_PREFIXES = (
    "rfc/",
    "docs/quality-audit/",
    "docs/internal/",
    "docs/plan/",
    "reference/",
)

_WALK_SKIP_DIRS = frozenset(
    {
        ".git",
        "target",
        "node_modules",
        ".dart_tool",
        "__pycache__",
        "dist",
    }
)


def _is_internal_crate(name: str, workspace_names: set[str]) -> bool:
    return name in workspace_names or name == "aimux" or name.startswith("aimux-")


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

    # Guard against `aimux-core` re-entering the workspace or dependency graph (RFC-0044 C7).
    if "aimux-core" in workspace_by_name:
        errors.append("retired workspace member `aimux-core` must not exist (renamed to `aimux`)")
    for pkg in metadata.get("packages", []):
        if pkg.get("name") == "aimux-core":
            errors.append("retired crate `aimux-core` must not appear in dependency metadata")
        for dep in pkg.get("dependencies", []):
            if dep.get("name") == "aimux-core":
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"crate `{pkg.get('name')}` must not depend on retired crate `aimux-core` ({kind} dependency)"
                )

    if "aimux-provider" not in workspace_by_name:
        errors.append("workspace member `aimux-provider` not found in cargo metadata")
        return errors

    provider_id = workspace_by_name["aimux-provider"]
    provider_pkg = pkg_by_id[provider_id]

    # 1. aimux-provider has zero aimux / aimux-* / workspace dependencies (normal, dev, build)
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

    # 4. aimux-provider-utils may only depend on aimux-provider, never on
    #    aimux or higher workspace crates.
    if "aimux-provider-utils" not in workspace_by_name:
        errors.append("workspace member `aimux-provider-utils` not found in cargo metadata")
    else:
        utils_id = workspace_by_name["aimux-provider-utils"]
        utils_pkg = pkg_by_id[utils_id]
        for dep in utils_pkg.get("dependencies", []):
            dep_name = dep["name"]
            if _is_internal_crate(dep_name, workspace_names) and (
                dep_name not in ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS
            ):
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux-provider-utils must not depend on internal crate `{dep_name}` ({kind} dependency)"
                )
        utils_closure = _transitive_closure(utils_id, node_by_id, include_dev=True)
        for pid in sorted(utils_closure):
            name = pkg_by_id[pid]["name"]
            if _is_internal_crate(name, workspace_names) and (
                name not in ALLOWED_PROVIDER_UTILS_INTERNAL_DEPS
            ):
                errors.append(
                    f"aimux-provider-utils transitive dependency graph includes forbidden internal crate `{name}`"
                )

    # 5. aimux must exist and must not depend directly (normal, dev, or build) on
    #    aimux-providers or reqwest, and must not enable tokio's `net` feature
    #    in non-dev dependencies (RFC-0044 C4 + C7).
    if "aimux" not in workspace_by_name:
        errors.append("workspace member `aimux` not found in cargo metadata")
    else:
        aimux_pkg = pkg_by_id[workspace_by_name["aimux"]]
        for dep in aimux_pkg.get("dependencies", []):
            dep_name = dep["name"]
            if dep_name == "aimux-providers":
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux must not depend on `aimux-providers` ({kind} dependency)"
                )
            if dep_name == "reqwest":
                kind = dep.get("kind") or "normal"
                errors.append(
                    f"aimux must not depend directly on `reqwest` ({kind} dependency)"
                )
            if dep_name == "tokio" and dep.get("kind") != "dev":
                feats = set(dep.get("features") or [])
                if "net" in feats:
                    errors.append(
                        "aimux non-dev `tokio` dependency must not enable feature `net`"
                    )

    return errors


def check_no_aimux_reexports(repo_root: Path) -> list[str]:
    aimux_src = repo_root / "aimux" / "src"
    if not aimux_src.exists():
        return [f"missing {aimux_src}"]
    errors: list[str] = []
    reexport_re = re.compile(r"\bpub\s+use\s+(::)?(aimux_provider|aimux_provider_utils)\b")
    for path in sorted(aimux_src.rglob("*.rs")):
        if "tests" in path.relative_to(aimux_src).parts:
            continue
        rel = path.relative_to(repo_root)
        raw_lines = path.read_text(encoding="utf-8").splitlines()
        stripped = "\n".join(line.split("//", 1)[0] for line in raw_lines)
        for match in reexport_re.finditer(stripped):
            lineno = stripped.count("\n", 0, match.start()) + 1
            errors.append(
                f"{rel}:{lineno}: L1 violation: compatibility re-export of lower crate ({raw_lines[lineno - 1].strip()})"
            )
    return errors


def _is_allowlisted_aimux_core_path(rel_posix: str) -> bool:
    if rel_posix in AIMUX_CORE_ALLOWLIST_FILES:
        return True
    return any(rel_posix.startswith(prefix) for prefix in AIMUX_CORE_ALLOWLIST_PREFIXES)


def _iter_repo_files(repo_root: Path) -> list[Path]:
    git_dir = repo_root / ".git"
    if git_dir.exists():
        result = subprocess.run(
            ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            cwd=repo_root,
            capture_output=True,
            check=False,
        )
        if result.returncode == 0:
            files = []
            for entry in result.stdout.split(b"\0"):
                if not entry:
                    continue
                path = repo_root / entry.decode("utf-8", errors="surrogateescape")
                if path.is_file() and not path.is_symlink():
                    files.append(path)
            return sorted(files)

    files = []
    for path in sorted(repo_root.rglob("*")):
        if any(part in _WALK_SKIP_DIRS for part in path.relative_to(repo_root).parts):
            continue
        if path.is_file() and not path.is_symlink():
            files.append(path)
    return files


def check_no_aimux_core_refs(repo_root: Path) -> list[str]:
    """Reject any `aimux_core` or `aimux-core` reference outside allowlisted history (RFC-0044 §8.3)."""
    errors: list[str] = []
    for path in _iter_repo_files(repo_root):
        rel_posix = path.relative_to(repo_root).as_posix()
        if _is_allowlisted_aimux_core_path(rel_posix):
            continue
        try:
            raw = path.read_bytes()
        except OSError:
            continue
        if b"\0" in raw:
            continue
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            if AIMUX_CORE_REF_RE.search(line):
                errors.append(
                    f"{rel_posix}:{lineno}: RFC-0044 §8.3 violation: stale `aimux-core` / `aimux_core` reference ({line.strip()})"
                )
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    args = parser.parse_args(argv)

    metadata = load_cargo_metadata(args.repo_root)
    errors = (
        check_metadata(metadata)
        + check_no_aimux_reexports(args.repo_root)
        + check_no_aimux_core_refs(args.repo_root)
    )
    if errors:
        for err in errors:
            print(f"crate dependency violation: {err}", file=sys.stderr)
        return 1
    print("crate dependency boundaries: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
