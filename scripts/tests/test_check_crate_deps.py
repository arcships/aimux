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
    aimux_resolve_deps: list[dict] | None = None,
    devtools_deps: list[dict] | None = None,
    devtools_resolve_deps: list[dict] | None = None,
    providers_deps: list[dict] | None = None,
    providers_resolve_deps: list[dict] | None = None,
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
            "name": "aimux-core",
            "dependencies": aimux_deps
            or [
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-provider-utils", "kind": None, "features": []},
            ],
        },
        {
            "id": "aimux-devtools 0.7.0",
            "name": "aimux-devtools",
            "dependencies": (
                devtools_deps
                if devtools_deps is not None
                else [
                    {"name": "aimux-provider", "kind": None, "features": []},
                    {"name": "aimux-provider-utils", "kind": None, "features": []},
                    {"name": "aimux-core", "kind": None, "features": []},
                ]
            ),
        },
        {
            "id": "aimux-providers 0.7.0",
            "name": "aimux-providers",
            "dependencies": (
                providers_deps
                if providers_deps is not None
                else [
                    {"name": "aimux-provider", "kind": None, "features": []},
                    {"name": "aimux-provider-utils", "kind": None, "features": []},
                ]
            ),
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
            "deps": (
                aimux_resolve_deps
                if aimux_resolve_deps is not None
                else [
                    {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                ]
            ),
        },
        {
            "id": "aimux-devtools 0.7.0",
            "deps": (
                devtools_resolve_deps
                if devtools_resolve_deps is not None
                else [
                    {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": None}]},
                ]
            ),
        },
        {
            "id": "aimux-providers 0.7.0",
            "deps": (
                providers_resolve_deps
                if providers_resolve_deps is not None
                else [
                    {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                ]
            ),
        },
    ] + (extra_nodes or [])
    return {
        "workspace_members": [
            "aimux-provider 0.7.0",
            "aimux-provider-utils 0.7.0",
            "aimux 0.7.0",
            "aimux-devtools 0.7.0",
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
            provider_deps=[{"name": "aimux-core", "kind": None, "features": []}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider" in e and "`aimux-core`" in e for e in errors), errors)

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
        self.assertTrue(any("aimux-core" in e and "reqwest" in e for e in errors), errors)

    def test_rejects_aimux_enabling_tokio_net(self) -> None:
        meta = _make_metadata(
            aimux_deps=[{"name": "tokio", "kind": None, "features": ["sync", "net"]}],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-core" in e and "net" in e for e in errors), errors)

    def test_rejects_l1_reexport_in_aimux_lib_rs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for d in ("aimux-core/src", "aimux-devtools/src", "aimux-providers/src"):
                (root / d).mkdir(parents=True)
            (root / "aimux-core/src/lib.rs").write_text(
                "pub use aimux_provider::error;\n"
                "pub use ::aimux_provider::types;\n"
                "pub use\n"
                "    aimux_provider_utils::message;\n"
                "pub use aimux_devtools::devtools;\n"
                "pub use {aimux_provider::options};\n"
                "pub use self::aimux_provider_utils as pu;\n",
                encoding="utf-8",
            )
            (root / "aimux-devtools/src/lib.rs").write_text(
                "pub use aimux_core::generate;\n"
                "pub use aimux_provider::error;\n"
                "pub use aimux_provider_utils::redaction;\n",
                encoding="utf-8",
            )
            (root / "aimux-providers/src/lib.rs").write_text(
                "pub use aimux_provider_utils::logging::init_logging;\n"
                "pub use aimux_devtools::replay::rebuild_provider;\n",
                encoding="utf-8",
            )
            errors = check_crate_deps.check_no_core_reexports(root)
            self.assertEqual(len(errors), 11, errors)

    def test_rejects_provider_utils_depending_on_aimux(self) -> None:
        meta = _make_metadata(
            utils_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-core", "kind": "dev", "features": []},
            ],
            utils_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": "dev"}]},
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(any("aimux-provider-utils" in e and "`aimux-core`" in e for e in errors), errors)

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
            any("aimux-provider-utils transitive" in e and "`aimux-core`" in e for e in errors),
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
        self.assertTrue(any("`aimux-core`" in e for e in errors), errors)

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
                "aimux-devtools/src/session.rs": (
                    "static SESSION_STORE: usize = 0;\n"
                    "static SESSION_INFERER: usize = 0;\n"
                    "static INFER_ENV_CHECKED: usize = 0;\n"
                    'let _ = std::env::var("AIMUX_SESSION_INFER");\n'
                ),
                "aimux-devtools/src/trace/layer.rs": "pub struct TraceLayer;\n",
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
            for d in ("aimux-core/src", "aimux-devtools/src", "aimux-provider/src"):
                (root / d).mkdir(parents=True)
            (root / "aimux-core" / "src" / "lib.rs").write_text("pub mod observation;\n", encoding="utf-8")
            (root / "aimux-devtools" / "src" / "devtools.rs").write_text(
                "// Comments mentioning RECORDER or wrap_model are ignored.\npub struct Devtools;\n",
                encoding="utf-8",
            )
            (root / "aimux-provider" / "src" / "language_model_middleware.rs").write_text(
                "pub trait LanguageModelMiddleware {}\n",
                encoding="utf-8",
            )
            errors = check_crate_deps.check_no_devtools_globals_or_wrap_model(root)
            self.assertEqual(errors, [])

    def test_rule7_rejects_aimux_depending_on_devtools_direct_or_transitive(self) -> None:
        direct = _make_metadata(
            aimux_deps=[{"name": "aimux-devtools", "kind": "dev", "features": []}],
        )
        errors = check_crate_deps.check_metadata(direct)
        self.assertTrue(any("aimux-core" in e and "`aimux-devtools`" in e for e in errors), errors)

        transitive = _make_metadata(
            aimux_resolve_deps=[{"pkg": "helper 1.0.0", "dep_kinds": [{"kind": "dev"}]}],
            extra_packages=[{"id": "helper 1.0.0", "name": "helper", "dependencies": []}],
            extra_nodes=[
                {
                    "id": "helper 1.0.0",
                    "deps": [{"pkg": "aimux-devtools 0.7.0", "dep_kinds": [{"kind": None}]}],
                }
            ],
        )
        errors = check_crate_deps.check_metadata(transitive)
        self.assertTrue(
            any("aimux-core transitive" in e and "`aimux-devtools`" in e for e in errors),
            errors,
        )

    def test_rule8_restricts_aimux_devtools_internal_deps(self) -> None:
        meta = _make_metadata(
            devtools_deps=[{"name": "aimux-providers", "kind": "dev", "features": []}],
            devtools_resolve_deps=[
                {"pkg": "aimux-providers 0.7.0", "dep_kinds": [{"kind": "dev"}]}
            ],
        )
        errors = check_crate_deps.check_metadata(meta)
        self.assertTrue(
            any("aimux-devtools" in e and "`aimux-providers`" in e for e in errors),
            errors,
        )

        missing = _make_metadata()
        missing["workspace_members"].remove("aimux-devtools 0.7.0")
        errors = check_crate_deps.check_metadata(missing)
        self.assertTrue(any("`aimux-devtools`" in e for e in errors), errors)

    def test_rule9_restricts_aimux_providers_internal_deps(self) -> None:
        self.assertFalse(hasattr(check_crate_deps, "ALLOW_PROVIDERS_DEV_DEP_ON_CORE"))

        clean_with_self_dev = _make_metadata(
            providers_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-provider-utils", "kind": None, "features": []},
                {"name": "aimux-providers", "kind": "dev", "features": ["test-support"]},
            ],
            providers_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-providers 0.7.0", "dep_kinds": [{"kind": "dev"}]},
            ],
        )
        self.assertEqual(check_crate_deps.check_metadata(clean_with_self_dev), [])

        self_build_dep = _make_metadata(
            providers_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-provider-utils", "kind": None, "features": []},
                {"name": "aimux-providers", "kind": "build", "features": []},
            ],
            providers_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-providers 0.7.0", "dep_kinds": [{"kind": "build"}]},
            ],
        )
        errors = check_crate_deps.check_metadata(self_build_dep)
        self.assertTrue(
            any("aimux-providers" in e and "build dependency" in e for e in errors),
            errors,
        )

        self_dev_plus_aimux_closure = _make_metadata(
            providers_deps=[
                {"name": "aimux-provider", "kind": None, "features": []},
                {"name": "aimux-provider-utils", "kind": None, "features": []},
                {"name": "aimux-providers", "kind": "dev", "features": ["test-support"]},
            ],
            providers_resolve_deps=[
                {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                {"pkg": "aimux-providers 0.7.0", "dep_kinds": [{"kind": "dev"}]},
                {"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": None}]},
            ],
        )
        errors = check_crate_deps.check_metadata(self_dev_plus_aimux_closure)
        self.assertTrue(
            any("aimux-providers transitive" in e and "`aimux-core`" in e for e in errors),
            errors,
        )

        for kind, expected_label in [
            (None, "normal dependency"),
            ("dev", "dev dependency"),
            ("build", "build dependency"),
        ]:
            meta = _make_metadata(
                providers_deps=[
                    {"name": "aimux-providers", "kind": "dev", "features": ["test-support"]},
                    {"name": "aimux-core", "kind": kind, "features": []},
                ],
                providers_resolve_deps=[{"pkg": "aimux 0.7.0", "dep_kinds": [{"kind": kind}]}],
            )
            errors = check_crate_deps.check_metadata(meta)
            self.assertTrue(
                any("aimux-providers" in e and "`aimux-core`" in e and expected_label in e for e in errors),
                errors,
            )

        for forbidden_dep, kind in [("aimux-devtools", "dev"), ("aimux-devtools", "build")]:
            meta = _make_metadata(
                providers_deps=[{"name": forbidden_dep, "kind": kind, "features": []}],
                providers_resolve_deps=[
                    {"pkg": f"{forbidden_dep} 0.7.0", "dep_kinds": [{"kind": kind}]}
                ],
            )
            errors = check_crate_deps.check_metadata(meta)
            self.assertTrue(
                any("aimux-providers" in e and f"`{forbidden_dep}`" in e for e in errors),
                errors,
            )

        for target_id, target_name, edge_kind in [
            ("aimux 0.7.0", "aimux-core", "dev"),
            ("aimux 0.7.0", "aimux-core", "build"),
            ("aimux-devtools 0.7.0", "aimux-devtools", None),
        ]:
            transitive = _make_metadata(
                providers_deps=[
                    {"name": "aimux-provider", "kind": None, "features": []},
                    {"name": "aimux-provider-utils", "kind": None, "features": []},
                    {"name": "helper", "kind": edge_kind, "features": []},
                ],
                providers_resolve_deps=[
                    {"pkg": "aimux-provider 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "aimux-provider-utils 0.7.0", "dep_kinds": [{"kind": None}]},
                    {"pkg": "helper 1.0.0", "dep_kinds": [{"kind": edge_kind}]},
                ],
                extra_packages=[{"id": "helper 1.0.0", "name": "helper", "dependencies": []}],
                extra_nodes=[
                    {
                        "id": "helper 1.0.0",
                        "deps": [{"pkg": target_id, "dep_kinds": [{"kind": None}]}],
                    }
                ],
            )
            errors = check_crate_deps.check_metadata(transitive)
            self.assertTrue(
                any("aimux-providers transitive" in e and f"`{target_name}`" in e for e in errors),
                errors,
            )

        ops_dep = _make_metadata(
            providers_deps=[{"name": "aimux-ops", "kind": None, "features": []}],
            providers_resolve_deps=[{"pkg": "aimux-ops 0.7.0", "dep_kinds": [{"kind": None}]}],
            extra_packages=[{"id": "aimux-ops 0.7.0", "name": "aimux-ops", "dependencies": []}],
            extra_nodes=[{"id": "aimux-ops 0.7.0", "deps": []}],
        )
        ops_dep["workspace_members"].append("aimux-ops 0.7.0")
        errors = check_crate_deps.check_metadata(ops_dep)
        self.assertTrue(
            any("aimux-providers" in e and "`aimux-ops`" in e for e in errors),
            errors,
        )

        missing = _make_metadata()
        missing["workspace_members"].remove("aimux-providers 0.7.0")
        errors = check_crate_deps.check_metadata(missing)
        self.assertTrue(any("`aimux-providers`" in e for e in errors), errors)

    def test_load_cargo_metadata_enables_all_features(self) -> None:
        from unittest import mock

        completed = mock.Mock(returncode=0, stdout='{"packages":[]}', stderr="")
        with mock.patch.object(
            check_crate_deps.subprocess, "run", return_value=completed
        ) as run_mock:
            check_crate_deps.load_cargo_metadata(Path("/tmp"))
        cmd = run_mock.call_args.args[0]
        self.assertIn("--all-features", cmd)
        self.assertIn("--locked", cmd)

    def test_rule10_rejects_tracing_subscriber_in_all_four_core_crates(self) -> None:
        ts_pkg = {"id": "tracing-subscriber 0.3.0", "name": "tracing-subscriber", "dependencies": []}
        ts_node = {"id": "tracing-subscriber 0.3.0", "deps": []}
        for field_deps, field_resolve, crate_name in [
            ("provider_deps", "provider_resolve_deps", "aimux-provider"),
            ("utils_deps", "utils_resolve_deps", "aimux-provider-utils"),
            ("aimux_deps", "aimux_resolve_deps", "aimux-core"),
            ("providers_deps", "providers_resolve_deps", "aimux-providers"),
        ]:
            meta = _make_metadata(
                **{
                    field_deps: [{"name": "tracing-subscriber", "kind": "dev", "features": []}],
                    field_resolve: [
                        {"pkg": "tracing-subscriber 0.3.0", "dep_kinds": [{"kind": "dev"}]}
                    ],
                },
                extra_packages=[ts_pkg],
                extra_nodes=[ts_node],
            )
            errors = check_crate_deps.check_metadata(meta)
            self.assertTrue(
                any(crate_name in e and "`tracing-subscriber`" in e for e in errors),
                f"{crate_name}: {errors}",
            )


if __name__ == "__main__":
    unittest.main()
