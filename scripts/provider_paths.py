"""Workspace locations shared by provider catalog and layout tools."""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROVIDER_SRC = ROOT / "aimux-providers" / "src"
UTILS_SRC = ROOT / "aimux-provider-utils" / "src"
CATALOG = UTILS_SRC / "catalog"
REGISTRY = CATALOG / "provider_registry.json"
