#!/usr/bin/env python3
"""Generate docs/api/providers.md — the full provider lookup reference.

Single source of truth:
- aimux-providers/src/provider_registry.json  (registry of OpenAI-compatible presets:
                                               name, display, base_url, env_var, auth,
                                               base_url_env, params, profile, media_overlay)
- aimux-providers/src/lib.rs                   (non-registry modules + categories)

A `pub mod` in lib.rs counts as a provider module iff its `pub use` re-exports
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
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
REGISTRY = ROOT / "aimux-providers" / "src" / "provider_registry.json"
LIB_RS = ROOT / "aimux-providers" / "src" / "lib.rs"
OUT = ROOT / "docs" / "api" / "providers.md"

# Registry rows whose text models stay on the OpenAI-compatible preset while
# a native module of the same name supplies the image/video MediaOverlay. The
# single source is each row's `media_overlay` metadata.


def overlay_modules(registry):
    return {e["media_overlay"] for e in registry if e.get("media_overlay")}


def load_registry():
    with open(REGISTRY, encoding="utf-8") as f:
        return json.load(f)


def parse_lib_rs():
    """Return [(section_title, [module, ...]), ...] from lib.rs.

    A section header is a run of `//` comment lines (not `//!`) directly
    followed by `pub mod x;` lines. The leading group without a header gets
    the default title "Native protocol providers".
    """
    lines = LIB_RS.read_text(encoding="utf-8").splitlines()
    sections = []
    current = None
    pending = []
    i = 0
    while i < len(lines):
        s = lines[i].strip()
        if s == "" or s.startswith("//!"):
            i += 1
            continue
        if s.startswith("//"):
            # collect the whole comment block
            j = i
            block = []
            while j < len(lines) and lines[j].strip().startswith("//") and not lines[j].strip().startswith("//!"):
                block.append(lines[j].strip().lstrip("/").strip())
                j += 1
            # the next non-blank line must be `pub mod` to count as a header
            k = j
            while k < len(lines) and lines[k].strip() == "":
                k += 1
            if k < len(lines) and lines[k].strip().startswith("pub mod "):
                # registry machinery (provider) has its own doc comment
                # block — never treat it as a section header
                first_mod = lines[k].strip().split()[2].rstrip(";")
                if first_mod == "provider":
                    i = j
                    continue
                if pending:
                    sections.append((current or "Native protocol providers", pending))
                    pending = []
                current = " ".join(block).rstrip(".")
                i = k
                continue
            i = j
            continue
        m = re.match(r"pub mod (\w+);", s)
        if m:
            pending.append(m.group(1))
            i += 1
            continue
        i += 1
    if pending:
        sections.append((current or "Native protocol providers", pending))
    return sections


def module_exports(module):
    """Return the public type names re-exported for a module, from lib.rs.

    Handles both `pub use module::{A, B, ...};` (possibly spanning lines,
    with nested braces) and `pub use module::Type;`.
    """
    text = LIB_RS.read_text(encoding="utf-8")
    exports = []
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
            if name not in exports:
                exports.append(name)
    return exports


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
