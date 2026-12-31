"""Resolve provider modules for the catalog, layout and source checks."""

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROVIDER_SRC = ROOT / "aimux-providers" / "src"
UTILS_SRC = ROOT / "aimux-provider-utils" / "src"
CATALOG = UTILS_SRC / "catalog"
REGISTRY = CATALOG / "provider_registry.json"
ALIASES = CATALOG / "provider_aliases.json"
DESCRIPTORS = CATALOG / "descriptors.rs"
RECONCILE = ROOT / "registry" / "reconcile.json"


def provider_crates(root: Path) -> dict[str, Path]:
    return {
        "aimux-" + manifest.parent.name: manifest.parent
        for manifest in sorted((root / "providers").glob("*/Cargo.toml"))
    }


PROVIDER_CRATES = provider_crates(ROOT)
IMPLEMENTATION_SOURCES = tuple(crate / "src" for crate in PROVIDER_CRATES.values())
PROVIDER_SOURCES = (PROVIDER_SRC, *IMPLEMENTATION_SOURCES)


def _vendor_dirs() -> dict[str, Path]:
    vendors = {}
    for src in IMPLEMENTATION_SOURCES:
        for module in sorted(src.glob("*/mod.rs")):
            name = module.parent.name
            if name in vendors:
                raise ValueError(f"duplicate provider module {name}: {vendors[name]} and {module.parent}")
            vendors[name] = module.parent
    return vendors


VENDOR_DIRS = _vendor_dirs()


if __name__ == "__main__":
    if sys.argv[1:]:
        print(*(VENDOR_DIRS[name].relative_to(ROOT) for name in sys.argv[1:]))
    else:
        print(json.dumps({
            name: path.parents[1].relative_to(ROOT).as_posix() for name, path in VENDOR_DIRS.items()
        }))
