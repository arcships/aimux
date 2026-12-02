#!/usr/bin/env python3
"""Unit tests for scripts/check_crate_deps.py."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_crate_deps  # noqa: E402


def _make_metadata(
    *,
    provider_deps: list[dict] | None = None,
    provider_resolve_deps: list[dict] | None = None,
    utils_deps: list[dict] | None = None,
    utils_resolve_deps: list[dict] | None = None,
    extra_packages: list[dict] | None = None,
    extra_nodes: list[dict] | None = None,
    aimux_deps: list[dict] | None = None,
) -> dict:
    packages = [
        {
            "id": "aimux-provider 0.7.0",
            "name": "aimux-provider",
            "dependencies": provider_deps or [],
        },
        {
            "id": "aimux-provider-utils 0.7.0",
            "name": "aimux-provider-utils",
            "dependencies": (
                utils_deps
                if utils_deps is not None
                else [{"name": "aimux-provider", "kind": None, "features": []}]
            ),
        },
        {
            "id": "aimux 0.7.0",
            "name": "aimux",
            "dependencies": aimux_deps
            or [
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-provider-utils", "kind": None, "features": []},
            ],
        },
        {
            "id": "aimux-providers 0.7.0",
            "name": "aimux-providers",
            "dependencies": [{"name": "aimux-provider", "kind": None, "features": []}],
        },
    ] + (extra_packages or [])
    nodes = [
        {
            "id": "aimux-provider 0.7.0",
            "deps": provider_resolve_deps or [],
        },
        {
            "id": "aimux-provider-utils 0.7.0",
            "deps": (
                utils_resolve_deps
                if utils_resolve_deps is not None
                else [{"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]}]
            ),
        },
        {
            "id": "aimux 0.7.0",
            "deps": [
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
            ],
        },
        {
            "id": "aimux-providers 0.7.0",
            "deps": [{"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]}],
        },
    ] + (extra_nodes or [])
    return {
        "workspace_members": [
            "aimux-provider 0.7.0",
            "aimux-provider-utils 0.7.0",
            "aimux 0.7.0",
            "aimux-providers 0.7.0",
        ],
        "packages": packages,
        "resolve": {"nodes": nodes},
    }


class CheckCrateDepsTests(unittest.TestCase):
    def test_clean_provider_passes(self) -> None:
        meta = _make_metadata(
            provider_deps=[{"name": "tokio-util", "kind": None, "features": []}],
            provider_resolve_deps=[{"pkg": "tokio-util 0.7.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[
                {
                    "id": "tokio-util 0.7.0",
                    "name": "tokio-util",
                    "dependencies": [{"name": "tokio", "kind": None, "features": ["sync"]}],
                },
                {"id": "tokio 1.0.0", "name": "tokio", "dependencies": []},
            ],
            extra_nodes=[
                {
                    "id": "tokio-util 0.7.0",
                    "deps": [{"pkg": "tokio 1.0.0", "dep_kinds": [{"kind": None}]}],
                },
                {"id": "tokio 1.0.0", "deps": []},
            ],
        )
        self.assertEqual(check_crate_deps.check_metadata(meta), [])

    def test_rejects_internal_dep_in_aimux_provider(self) -> None:
        meta = _make_metadata(
            provider_deps=[{"name": "aimux", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider" in e and "`aimux`" in e for e in errors), errors)

    def test_rejects_transitive_reqwest(self) -> None:
        meta = _make_metadata(
            provider_deps=[{"name": "helper", "kind": None, "features": []}],
            provider_resolve_deps=[{"pkg": "helper 1.0.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[
                {"id": "helper 1.0.0", "name": "helper", "dependencies": []},
                {"id": "reqwest 0.12.0", "name": "reqwest", "dependencies": []},
            ],
            extra_nodes=[
                {
                    "id": "helper 1.0.0",
                    "deps": [{"pkg": "reqwest 0.12.0", "dep_kinds": [{"kind": None}]}],
                },
                {"id": "reqwest 0.12.0", "deps": []},
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("reqwest" in e for e in errors), errors)

    def test_rejects_tokio_net_feature(self) -> None:
        meta = _make_metadata(
            provider_deps=[{"name": "tokio", "kind": None, "features": ["sync", "net"]}],
            provider_resolve_deps=[{"pkg": "tokio 1.0.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[{"id": "tokio 1.0.0", "name": "tokio", "dependencies": []}],
            extra_nodes=[{"id": "tokio 1.0.0", "deps": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("net" in e for e in errors), errors)

    def test_rejects_aimux_depending_on_providers(self) -> None:
        meta = _make_metadata(
            aimux_deps=[{"name": "aimux-providers", "kind": "dev", "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-providers" in e for e in errors), errors)

    def test_rejects_aimux_depending_on_reqwest(self) -> None:
        meta = _make_metadata(
            aimux_deps=[{"name": "reqwest", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux" in e and "reqwest" in e for e in errors), errors)

    def test_rejects_aimux_enabling_tokio_net(self) -> None:
        meta = _make_metadata(
            aimux_deps=[{"name": "tokio", "kind": None, "features": ["sync", "net"]}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux" in e and "net" in e for e in errors), errors)

    def test_rejects_retired_aimux_core_in_metadata(self) -> None:
        meta = _make_metadata(
            extra_packages=[
                {
                    "id": "aimux-core 0.7.0",
                    "name": "aimux-core",
                    "dependencies": [],
                }
            ],
            extra_nodes=[{"id": "aimux-core 0.7.0", "deps": []}],
        )
        meta["workspace_members"].append("aimux-core 0.7.0")
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-core" in e for e in errors), errors)

    def test_rejects_dependency_on_retired_aimux_core(self) -> None:
        meta = _make_metadata(
            aimux_deps=[{"name": "aimux-core", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-core" in e for e in errors), errors)

    def test_rejects_l1_reexport_in_aimux_lib_rs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lib = Path(tmp) / "aimux" / "src" / "lib.rs"
            lib.parent.mkdir(parents=True)
            lib.write_text(
                "pub use aimux_provider::error;\n"
                "pub use ::aimux_provider::types;\n"
                "pub use\n"
                "    aimux_provider_utils::message;\n",
                encoding="utf-8",
            )
            errors = check_crate_deps.check_no_aimux_reexports(Path(tmp))
            self.assertEqual(len(errors), 3)

    def test_rejects_provider_utils_depending_on_aimux(self) -> None:
        meta = _make_metadata(
            utils_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux", "kind": "dev", "features": []},
            ],
            utils_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": "dev"}]},
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider-utils" in e and "`aimux`" in e for e in errors), errors)

    def test_rejects_provider_utils_transitive_aimux(self) -> None:
        meta = _make_metadata(
            utils_deps=[{"name": "helper", "kind": None, "features": []}],
            utils_resolve_deps=[{"pkg": "helper 1.0.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[{"id": "helper 1.0.0", "name": "helper", "dependencies": []}],
            extra_nodes=[
                {
                    "id": "helper 1.0.0",
                    "deps": [{"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": None}]}],
                }
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(
            any("aimux-provider-utils transitive" in e and "`aimux`" in e for e in errors),
            errors,
        )

    def test_rejects_missing_aimux_provider_utils_member(self) -> None:
        meta = _make_metadata()
        meta["workspace_members"] = [
            "aimux-provider 0.7.0",
            "aimux 0.7.0",
            "aimux-providers 0.7.0",
        ]
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider-utils" in e for e in errors), errors)

    def test_rejects_missing_aimux_provider_member(self) -> None:
        meta = _make_metadata()
        meta["workspace_members"] = [
            "aimux-provider-utils 0.7.0",
            "aimux 0.7.0",
            "aimux-providers 0.7.0",
        ]
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider" in e for e in errors), errors)

    def test_rejects_missing_aimux_member(self) -> None:
        meta = _make_metadata()
        meta["workspace_members"] = [
            "aimux-provider 0.7.0",
            "aimux-provider-utils 0.7.0",
            "aimux-providers 0.7.0",
        ]
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("`aimux`" in e for e in errors), errors)

    def test_ignores_dev_only_edges_for_tokio_feature_check(self) -> None:
        meta = _make_metadata(
            provider_deps=[{"name": "dev-helper", "kind": "dev", "features": []}],
            provider_resolve_deps=[
                {"pkg": "dev-helper 1.0.0", "dep_kinds": [{"kind": "dev"}]}
            ],
            extra_packages=[
                {
                    "id": "dev-helper 1.0.0",
                    "name": "dev-helper",
                    "dependencies": [{"name": "tokio", "kind": None, "features": ["net"]}],
                },
                {"id": "tokio 1.0.0", "name": "tokio", "dependencies": []},
            ],
            extra_nodes=[
                {
                    "id": "dev-helper 1.0.0",
                    "deps": [{"pkg": "tokio 1.0.0", "dep_kinds": [{"kind": None}]}],
                },
                {"id": "tokio 1.0.0", "deps": []},
            ],
        )
        self.assertEqual(check_crate_deps.check_metadata(meta), [])

    def test_no_aimux_core_refs_rejects_code_config_and_active_docs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            samples = {
                "aimux-ops/src/lib.rs": "use aimux_core::generate;\n",
                "Cargo.toml": 'aimux-core = { path = "aimux-core" }\n',
                ".github/workflows/release.yml": "CRATES=(aimux-core)\n",
                "docs/api/rust.md": "use aimux_core::prelude::*;\n",
                "rfc_extra/note.md": "stale aimux-core mention\n",
            }
            for rel, content in samples.items():
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(content, encoding="utf-8")

            errors = check_crate_deps.check_no_aimux_core_refs(root)
            self.assertEqual(len(errors), len(samples), errors)
            for rel in samples:
                self.assertTrue(any(e.startswith(f"{rel}:1:") for e in errors), errors)

    def test_no_aimux_core_refs_allows_historical_allowlist_and_skips_binary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            allowed = {
                "CHANGELOG.md": "- Renamed `aimux-core` (`aimux_core`) to `aimux`.\n",
                "docs/upgrading-to-0.7.md": "`aimux_core::Timestamp`\n",
                "rfc/0044-crate-layering-and-dependency-inversion.md": "aimux-core -> aimux\n",
                "contract-tests/dto/sources.json": '{"source": "aimux-core/src/model_catalogue.rs"}\n',
                "docs/quality-audit/SUMMARY.md": "aimux-core\n",
                "docs/internal/handoff/HANDOFF.md": "aimux-core\n",
                "docs/plan/rfc0023-recording.md": "aimux-core\n",
                "scripts/check_crate_deps.py": "# aimux-core / aimux_core\n",
                "scripts/tests/test_check_crate_deps.py": "# aimux-core / aimux_core\n",
            }
            for rel, content in allowed.items():
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(content, encoding="utf-8")
            binary = root / "aimux-ops/src/manifest.json.zlib"
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(b"\x00aimux_core\xff")

            errors = check_crate_deps.check_no_aimux_core_refs(root)
            self.assertEqual(errors, [])


if __name__ == "__main__":
    unittest.main()
