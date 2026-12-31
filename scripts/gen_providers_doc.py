#!/usr/bin/env python3
"""Generate docs/api/providers.md — the full provider lookup reference.

Single source of truth:
- aimux-provider-utils/src/catalog/provider_registry.json (OpenAI-compatible presets)
- providers/*/src/<vendor>/mod.rs (implementation modules)
- aimux-providers/src/lib.rs (public exports and categories)

A public module in lib.rs counts as a provider module iff its `pub use` re-exports
a typed surface (`*Provider` / `*Config` / `*Model`). Registry machinery
(`provider`), `replay` and `catalogue` export none of these and are excluded
without a hand-kept list.

The generated page carries the provider totals (registry rows, per-category
typed providers, grand total); other docs reference it instead of repeating
numbers (#177).

Usage:
    python scripts/gen_providers_doc.py           # writes docs/api/providers.md
    python scripts/gen_providers_doc.py --check   # exit 1 if the page is stale
"""

import json
import re
import sys

from provider_paths import PROVIDER_SRC, REGISTRY, ROOT, VENDOR_DIRS

LIB_RS = PROVIDER_SRC / "lib.rs"
OUT = ROOT / "docs" / "api" / "providers.md"

# Registry rows whose text models stay on the OpenAI-compatible preset while
# a native module of the same name supplies the image/video MediaOverlay. The
# single source is each row's `media_overlay` metadata.


def overlay_modules(registry):
    return {e["media_overlay"] for e in registry if e.get("media_overlay")}


def load_registry():
    with open(REGISTRY, encoding="utf-8") as f:
        return json.load(f)


SECTION_ORDER = (
    ("native", "Native protocol providers"),
    ("open-responses", "Generic Responses API wrapper"),
    ("audio", "Audio providers (speech and transcription)"),
    ("media", "Media providers (image and video)"),
    ("search", "Search, reranking, embedding, and decision providers"),
)


def section_key_for_module(mod: str) -> str:
    crate_dir = VENDOR_DIRS[mod].parents[1].name
    if crate_dir in ("audio", "media", "search", "open-responses"):
        return crate_dir
    return "native"


def parse_lib_rs():
    """Return [(section_title, [module, ...]), ...] from lib.rs grouped by domain crate."""
    text = LIB_RS.read_text(encoding="utf-8")
    lines = re.sub(r"^#\[cfg\([^\]]+\)\]\n", "", text, flags=re.M).splitlines()
    module = re.compile(r"^pub (?:mod |use aimux_\w+::)(\w+)(?:;| \{)$")
    seen = set()
    grouped = {key: [] for key, _ in SECTION_ORDER}
    for raw in lines:
        s = raw.strip()
        m = module.match(s)
        if m and m.group(1) in VENDOR_DIRS and m.group(1) not in seen:
            mod = m.group(1)
            seen.add(mod)
            grouped[section_key_for_module(mod)].append(mod)
    return [(title, sorted(grouped[key])) for key, title in SECTION_ORDER if grouped[key]]


def module_exports(module):
    """Return the public type names re-exported for a module, from lib.rs.

    Handles both `pub use module::{A, B, ...};` (possibly spanning lines,
    with nested braces) and `pub use module::Type;`.
    """
    text = LIB_RS.read_text(encoding="utf-8")
    exports = set()
    pos = 0
    while True:
        m = re.search(rf"\bpub use {module}\s*::\s*", text[pos:])
        if not m:
            break
        start = pos + m.end()
        if start < len(text) and text[start] == "{":
            # balanced-brace capture
            depth = 0
            i = start
            while i < len(text):
                if text[i] == "{":
                    depth += 1
                elif text[i] == "}":
                    depth -= 1
                    if depth == 0:
                        break
                i += 1
            body = text[start + 1 : i]
            pos = i + 1
        else:
            j = text.find(";", start)
            body = text[start:j]
            pos = j + 1
        for name in re.findall(r"\b([A-Z][A-Za-z0-9_]+|create_[a-z0-9_]+)", body):
            exports.add(name)
    # The same module may appear in several feature-gated re-export groups.
    return sorted(exports)


def is_provider_module(module):
    """True when the module re-exports a typed provider surface.

    A provider module exposes `*Provider` / `*Config` / `*Model` types.
    Registry machinery (`provider`), `replay` and `catalogue` re-export
    none of these, so they are excluded without a hand-kept deny-list (#177).
    """
    return any(e.endswith(("Provider", "Config", "Model")) for e in module_exports(module))


def display_from_exports(exports):
    """Derive a human name: AnthropicProvider / AnthropicConfig -> Anthropic."""
    for prefix in ("ProviderConfig", "Provider", "Config", "Model"):
        for e in exports:
            if e.endswith(prefix):
                return e[: -len(prefix)]
    return None


def build_page():
    """Return (page_text, totals) without touching the filesystem."""
    registry = load_registry()
    sections = [
        (title, [m for m in mods if is_provider_module(m)])
        for title, mods in parse_lib_rs()
    ]
    sections = [(title, mods) for title, mods in sections if mods]

    registry_names = {e["name"] for e in registry}
    # Overlap sanity check: a module name must not also be a registry entry
    # unless its rows declare `media_overlay` metadata for it.
    overlays = overlay_modules(registry)
    overlaps = sorted(
        {
            m
            for _, mods in sections
            for m in mods
            if m in registry_names and m not in overlays
        }
    )
    if overlaps:
        listed = ", ".join(f"`{m}`" for m in overlaps)
        raise SystemExit(
            f"error: module(s) {listed} also exist in provider_registry.json "
            "without `media_overlay` metadata"
        )

    non_registry = sum(len(mods) for _, mods in sections)
    total = len(registry) + non_registry

    lines = []
    w = lines.append

    w("# aimux providers")
    w("")
    w("> **GENERATED** by `scripts/gen_providers_doc.py` — do not edit by hand.")
    w("> Regenerate with: `python scripts/gen_providers_doc.py`")
    w("> CI verifies with `--check`; the totals below are the one source of")
    w("> truth for provider counts (#177).")
    w("")
    w("## Totals")
    w("")
    w("| category | count |")
    w("|----------|-------|")
    w(f"| Registry-backed OpenAI-compatible (`provider.create` + `provider.model`) | {len(registry)} |")
    for title, mods in sections:
        # First sentence only — some lib.rs section comments run on; the full
        # title stays on the section heading below. The lookahead keeps
        # abbreviations such as "e.g." from ending the "sentence".
        short = re.split(r"(?<=[.!?])\s(?=[A-Z0-9])", title, maxsplit=1)[0].rstrip(".")
        w(f"| Non-registry: {short} | {len(mods)} |")
    w(f"| **Total providers** | **{total}** |")
    w("")
    w(
        f"**{len(registry)} registry-backed OpenAI-compatible providers** "
        f"(create presets by name via `provider.create` + `provider.model`) + "
        f"**{non_registry} non-registry providers** "
        "(construct via the typed factories listed below)."
    )
    w("")
    w(f"## Registry-backed (OpenAI-compatible) — {len(registry)}")
    w("")
    w("| name | display | auth | env var | base_url |")
    w("|------|---------|------|---------|----------|")
    for e in sorted(registry, key=lambda x: x["name"]):
        auth = e.get("auth", "api_key")
        env_var = f"`{e['env_var']}`" if e.get("env_var") else "—"
        base = f"`{e.get('base_url', '')}`"
        notes = []
        if e.get("base_url_env"):
            notes.append(f"URL from `{e['base_url_env']}`")
        params = [p["name"] for p in e.get("params", []) if "derive" not in p]
        if params:
            notes.append("params: " + ", ".join(f"`{p}`" for p in params))
        if notes:
            base += " (" + "; ".join(notes) + ")"
        w(f"| `{e['name']}` | {e.get('display', '')} | {auth} | {env_var} | {base} |")
    w("")
    w("## Typed factories (non-registry)")
    w("")
    w(
        "These providers are **not** name-addressable: `provider(\"anthropic\", ...)` "
        "fails with `NoSuchProvider`. Use the typed entry points below "
        "(Rust type names; per-binding constructors: see "
        "[reference.md](reference.md))."
    )
    w("")
    for title, mods in sections:
        w(f"### {title} — {len(mods)}")
        w("")
        w("| module | typed entry points |")
        w("|--------|--------------------|")
        for mod in mods:
            exports = module_exports(mod)
            entry_points = [
                e
                for e in exports
                if e.endswith(("Config", "ProviderConfig", "ProviderSettings", "Provider"))
                or e.startswith("create_")
            ]
            if entry_points:
                cols = " / ".join(f"`{e}`" for e in entry_points)
            else:
                cols = "`" + "`, `".join(exports) + "`" if exports else "—"
            w(f"| `{mod}` | {cols} |")
        w("")

    page = "\n".join(lines) + "\n"
    totals = {
        "registry": len(registry),
        "non_registry": non_registry,
        "total": total,
    }
    return page, totals


def main() -> int:
    check = "--check" in sys.argv[1:]
    page, totals = build_page()
    if check:
        on_disk = OUT.read_text(encoding="utf-8") if OUT.is_file() else None
        if on_disk != page:
            print(
                f"STALE: {OUT.relative_to(ROOT)} — run "
                "scripts/gen_providers_doc.py and commit the result",
                file=sys.stderr,
            )
            return 1
        print(
            f"{OUT.relative_to(ROOT)} up to date "
            f"(registry={totals['registry']}  non-registry={totals['non_registry']}  "
            f"total={totals['total']})"
        )
        return 0
    OUT.write_text(page, encoding="utf-8")
    print(f"wrote {OUT}")
    print(
        f"registry={totals['registry']}  "
        f"non-registry modules={totals['non_registry']}  "
        f"total={totals['total']}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
