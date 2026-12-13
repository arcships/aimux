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
    core_deps: list[dict] | None = None,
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
            "id": "aimux-core 0.7.0",
            "name": "aimux-core",
            "dependencies": core_deps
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
            "id": "aimux-core 0.7.0",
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
            "aimux-core 0.7.0",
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
            provider_deps=[{"name": "aimux-stream", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-stream" in e for e in errors), errors)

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

    def test_rejects_core_depending_on_providers(self) -> None:
        meta = _make_metadata(
            core_deps=[{"name": "aimux-providers", "kind": "dev", "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-providers" in e for e in errors), errors)

    def test_rejects_core_depending_on_reqwest(self) -> None:
        meta = _make_metadata(
            core_deps=[{"name": "reqwest", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-core" in e and "reqwest" in e for e in errors), errors)

    def test_rejects_core_enabling_tokio_net(self) -> None:
        meta = _make_metadata(
            core_deps=[{"name": "tokio", "kind": None, "features": ["sync", "net"]}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-core" in e and "net" in e for e in errors), errors)

    def test_rejects_l1_reexport_in_core_lib_rs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lib = Path(tmp) / "aimux-core" / "src" / "lib.rs"
            lib.parent.mkdir(parents=True)
            lib.write_text(
                "pub use aimux_provider::error;\n"
                "pub use ::aimux_provider::types;\n"
                "pub use aimux_provider_utils::message;\n",
                encoding="utf-8",
            )
            errors = check_crate_deps.check_no_core_reexports(Path(tmp))
            self.assertEqual(len(errors), 3)

    def test_rejects_provider_utils_depending_on_aimux_stream(self) -> None:
        meta = _make_metadata(
            utils_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-stream", "kind": None, "features": []},
            ],
            utils_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-stream 0.7.0", "dep_kinds": [{"kind": None}]},
            ],
            extra_packages=[{"id": "aimux-stream 0.7.0", "name": "aimux-stream", "dependencies": []}],
            extra_nodes=[{"id": "aimux-stream 0.7.0", "deps": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(
            any("aimux-provider-utils" in e and "aimux-stream" in e for e in errors),
            errors,
        )

    def test_rejects_provider_utils_depending_on_core(self) -> None:
        meta = _make_metadata(
            utils_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-core", "kind": "dev", "features": []},
            ],
            utils_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-core 0.7.0", "dep_kinds": [{"kind": "dev"}]},
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider-utils" in e and "aimux-core" in e for e in errors), errors)

    def test_rejects_provider_utils_transitive_core(self) -> None:
        meta = _make_metadata(
            utils_deps=[{"name": "helper", "kind": None, "features": []}],
            utils_resolve_deps=[{"pkg": "helper 1.0.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[{"id": "helper 1.0.0", "name": "helper", "dependencies": []}],
            extra_nodes=[
                {
                    "id": "helper 1.0.0",
                    "deps": [{"pkg": "aimux-core 0.7.0", "dep_kinds": [{"kind": None}]}],
                }
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(
            any("aimux-provider-utils transitive" in e and "aimux-core" in e for e in errors),
            errors,
        )

    def test_rejects_missing_aimux_provider_utils_member(self) -> None:
        meta = _make_metadata()
        meta["workspace_members"] = [
            "aimux-provider 0.7.0",
            "aimux-core 0.7.0",
            "aimux-providers 0.7.0",
        ]
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider-utils" in e for e in errors), errors)

    def test_rejects_missing_aimux_provider_member(self) -> None:
        meta = _make_metadata()
        meta["workspace_members"] = [
            "aimux-provider-utils 0.7.0",
            "aimux-core 0.7.0",
            "aimux-providers 0.7.0",
        ]
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider" in e for e in errors), errors)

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

    def test_rejects_devtools_globals_trace_layer_and_wrap_model(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            samples = {
                "aimux-core/src/recording.rs": "static RECORDER: usize = 0;\n",
                "aimux-core/src/session.rs": (
                    "static SESSION_STORE: usize = 0;\n"
                    "static SESSION_INFERER: usize = 0;\n"
                    "static INFER_ENV_CHECKED: usize = 0;\n"
                    'let _ = std::env::var("AIMUX_SESSION_INFER");\n'
                ),
                "aimux-core/src/trace/layer.rs": "pub struct TraceLayer;\n",
                "aimux-provider/src/language_model_middleware.rs": "fn wrap_model(&self) {}\n",
            }
            for rel, content in samples.items():
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(content, encoding="utf-8")

            errors = check_crate_deps.check_no_devtools_globals_or_wrap_model(root)
            self.assertEqual(len(errors), 7, errors)

    def test_allows_clean_devtools_and_provider_sources(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "aimux-core" / "src").mkdir(parents=True)
            (root / "aimux-core" / "src" / "devtools.rs").write_text(
                "// Comments mentioning RECORDER or wrap_model are ignored.\npub struct Devtools;\n",
                encoding="utf-8",
            )
            (root / "aimux-provider" / "src").mkdir(parents=True)
            (root / "aimux-provider" / "src" / "language_model_middleware.rs").write_text(
                "pub trait LanguageModelMiddleware {}\n",
                encoding="utf-8",
            )
            errors = check_crate_deps.check_no_devtools_globals_or_wrap_model(root)
            self.assertEqual(errors, [])

if __name__ == "__main__":
    unittest.main()
