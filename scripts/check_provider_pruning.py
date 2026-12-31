#!/usr/bin/env python3
"""Check provider dependencies, rustc source inputs and linked implementations (RFC-0052)."""

import json
import os
import re
import shutil
import subprocess
from collections import Counter
from pathlib import Path

from provider_paths import PROVIDER_CRATES, ROOT, VENDOR_DIRS

CRATE_NAMES = {path: name.replace("-", "_") for name, path in PROVIDER_CRATES.items()}
SELECTED = {name: VENDOR_DIRS[name].parents[1] for name in ("openai", "deepgram", "tavily")}
EXPECTED = {f"{CRATE_NAMES[path]}::{name}" for name, path in SELECTED.items()}
ACCEPTANCE_MATRIX = (
    "",
    "elevenlabs-speech",
    "minimax-video",
    "preset",
    "preset,minimax-video",
    "vertex",
    "vertex-anthropic",
    "full",
)


def tree(package: str, *options: str) -> set[str]:
    output = subprocess.check_output(
        [
            "cargo", "tree", "-p", package, "--no-default-features", "--edges", "no-dev",
            *options, "--prefix", "none", "--color", "never",
        ],
        cwd=ROOT,
        text=True,
    )
    packages = set(re.findall(r"^(\S+) v\d", output, re.MULTILINE))
    if "-d" not in options and package not in packages:
        raise SystemExit(f"Missing {package} in cargo tree output")
    return packages


def check_dependencies() -> None:
    empty = tree("aimux-providers", "-e", "features")
    forbidden = empty & {*PROVIDER_CRATES, "tokio-tungstenite"}
    if forbidden:
        raise SystemExit(f"aimux-providers without features includes {sorted(forbidden)}")

    full = tree("aimux-providers", "--features", "full")
    missing = PROVIDER_CRATES.keys() - full
    if missing or "tokio-tungstenite" in full:
        raise SystemExit(f"full: missing {sorted(missing)}, WebSocket enabled: {'tokio-tungstenite' in full}")

    # -d only lists duplicates. Check single-version dependencies too.
    google = tree("aimux-google", "-d") | tree("aimux-google")
    direct = tree("aimux-google", "--depth", "1")
    forbidden = google & {"aimux-anthropic", "aimux-openai-compatible", "tokio-tungstenite"}
    forbidden |= direct & {"ring"}
    if forbidden:
        raise SystemExit(f"aimux-google without features includes {sorted(forbidden)}")
    print(f"Non-dev dependencies OK (empty, full, Google, {len(PROVIDER_CRATES)} implementation crates)")


def build() -> tuple[Path, list[Path]]:
    output = subprocess.check_output(
        [
            "cargo", "test", "-p", "aimux-providers", "--no-default-features",
            "--features", ",".join(SELECTED), "--test", "provider_features", "--no-run",
            "--target-dir", "target/provider-pruning", "--message-format=json-render-diagnostics",
        ],
        cwd=ROOT,
        text=True,
        env={
            **os.environ,
            "CARGO_PROFILE_TEST_STRIP": "none",
            "CARGO_PROFILE_TEST_LTO": "false",
            "RUSTFLAGS": f"{os.environ.get('RUSTFLAGS', '')} -D warnings",
        },
    )
    # Only read dep-info for this invocation, even when the target directory is reused.
    dep_files = []
    tests = []
    for artifact in map(json.loads, output.splitlines()):
        if artifact["reason"] != "compiler-artifact":
            continue
        target = artifact["target"]
        if target["name"] == "provider_features":
            tests.append(Path(artifact["executable"]))
        elif target["name"].startswith("aimux_") and "lib" in target["kind"]:
            library = Path(artifact["filenames"][0])
            dep_files.append(library.with_name(library.stem.removeprefix("lib") + ".d"))
    (executable,) = tests
    return executable, dep_files


def source_counts(dep_files: list[Path]) -> Counter[str]:
    inputs = set()
    for file in dep_files:
        inputs.update(re.findall(r"\b(providers/[\w-]+)/src/([\w./-]+\.rs)", file.read_text()))
    counts = Counter()
    for directory, source in inputs:
        crate = ROOT / directory
        if source == "lib.rs" and crate in SELECTED.values():
            continue
        module = source.split("/", 1)[0]
        counts[f"{CRATE_NAMES[crate]}::{module}"] += 1
    return counts


def symbol_counts(executable: Path) -> Counter[str]:
    nm = shutil.which("llvm-nm") or "nm"
    symbols = subprocess.check_output([nm, "-C", "--defined-only", executable], text=True)
    # Match implementation paths, excluding the complete metadata in aimux_provider_utils::catalog.
    path = re.compile(r"\b(aimux_\w+)(?:\[[0-9a-f]+\])?::(\w+)")
    counts = Counter()
    for line in symbols.splitlines():
        for crate, module in set(path.findall(line)):
            if crate in CRATE_NAMES.values():
                counts[f"{crate}::{module}"] += 1
    return counts


def verify(label: str, counts: Counter[str]) -> None:
    print(f"{label}: {dict(sorted(counts.items()))}")
    if set(counts) != EXPECTED:
        raise SystemExit(f"Unexpected {label}, expected only {sorted(EXPECTED)}")


def run_acceptance_matrix() -> None:
    for features in ACCEPTANCE_MATRIX:
        cmd = [
            "cargo",
            "test",
            "-p",
            "aimux-providers",
            "--no-default-features",
            "--test",
            "provider_features",
            "--target-dir",
            "target/provider-pruning",
        ]
        if features:
            cmd.extend(["--features", features])
        subprocess.run(
            cmd,
            cwd=ROOT,
            check=True,
            env={
                **os.environ,
                "RUSTFLAGS": f"{os.environ.get('RUSTFLAGS', '')} -D warnings",
            },
        )
    print(f"Acceptance matrix OK ({len(ACCEPTANCE_MATRIX) + 1} feature configurations)")


def main() -> None:
    check_dependencies()
    executable, dep_files = build()
    subprocess.run([executable], cwd=ROOT, check=True)
    verify("rustc source files", source_counts(dep_files))
    verify("linked symbols", symbol_counts(executable))
    run_acceptance_matrix()
    print(f"Provider pruning OK ({len(VENDOR_DIRS) - len(SELECTED)} modules excluded)")


if __name__ == "__main__":
    main()
