#!/usr/bin/env python3
"""Verify relative Markdown links in Rust comments that target `docs/` or `rfc/`.

Fails when a comment in any first-party `.rs` file links a document under
`docs/` or `rfc/` that does not exist relative to the source file's directory,
or specifies a `#heading` anchor that does not match any GitHub heading slug in
that document. Comments are scanned outside Rust string and character literals,
and Markdown code spans are masked so documented link syntax is ignored.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys
from typing import Optional

REPO_ROOT = Path(__file__).resolve().parents[1]
SKIPPED_DIRS = frozenset(
    {
        "target",
        ".git",
        "node_modules",
        "vendor",
        "fixtures",
        "recordings",
        "contract-tests",
        ".agents",
    }
)


def rust_sources(root: Path) -> list[Path]:
    files: list[Path] = []
    for path in sorted(root.rglob("*.rs")):
        rel = path.relative_to(root)
        if any(part in SKIPPED_DIRS for part in rel.parts):
            continue
        files.append(path)
    return files


def _quoted_len(text: str, start: int, quote: str) -> int:
    i = start
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "\\":
            i += 2
            continue
        if ch == quote:
            return (i + 1) - start
        i += 1
    return n - start


def _char_literal_len(text: str, start: int) -> Optional[int]:
    if start >= len(text):
        return None
    if text[start] == "\\":
        return _quoted_len(text, start, "'")
    if start + 1 < len(text) and text[start + 1] == "'":
        return 2
    return None


def _literal_len(text: str, pos: int) -> Optional[int]:
    n = len(text)
    i = pos
    if i < n and text[i] == "b":
        if i + 1 < n and text[i + 1] in ('"', "'", "r"):
            i += 1
    if i < n and text[i] == '"':
        return (i - pos) + 1 + _quoted_len(text, i + 1, '"')
    if i < n and text[i] == "'":
        clen = _char_literal_len(text, i + 1)
        return ((i - pos) + 1 + clen) if clen is not None else None
    if i < n and text[i] == "r":
        j = i + 1
        while j < n and text[j] == "#":
            j += 1
        hashes = j - (i + 1)
        if j < n and text[j] == '"':
            term = '"' + ("#" * hashes)
            end = text.find(term, j + 1)
            if end == -1:
                return n - pos
            return (end + len(term)) - pos
    return None


def _block_comment(text: str, start: int) -> tuple[int, int]:
    depth = 1
    i = start
    n = len(text)
    while i < n:
        if text.startswith("/*", i):
            depth += 1
            i += 2
        elif text.startswith("*/", i):
            depth -= 1
            if depth == 0:
                return i - start, (i + 2) - start
            i += 2
        else:
            i += 1
    return n - start, n - start


def extract_comments(text: str) -> list[tuple[int, str]]:
    found: list[tuple[int, str]] = []
    pos = 0
    line = 1
    n = len(text)
    while pos < n:
        if text.startswith("//", pos):
            nl = text.find("\n", pos + 2)
            end = n if nl == -1 else nl
            found.append((line, text[pos + 2 : end]))
            skipped = end - pos
        elif text.startswith("/*", pos):
            body_len, consumed = _block_comment(text, pos + 2)
            found.append((line, text[pos + 2 : pos + 2 + body_len]))
            skipped = 2 + consumed
        else:
            lit = _literal_len(text, pos)
            skipped = lit if lit is not None else 1
        line += text.count("\n", pos, pos + skipped)
        pos += skipped
    return found


def without_code_spans(comment: str) -> str:
    chars = list(comment)
    n = len(comment)
    i = 0
    while i < n:
        open_idx = comment.find("`", i)
        if open_idx == -1:
            break
        j = open_idx
        while j < n and comment[j] == "`":
            j += 1
        run = j - open_idx
        search = j
        close_idx = -1
        while search < n:
            cand = comment.find("`", search)
            if cand == -1:
                break
            k = cand
            while k < n and comment[k] == "`":
                k += 1
            if k - cand == run:
                close_idx = cand
                break
            search = k
        if close_idx == -1:
            i = j
            continue
        for m in range(open_idx, close_idx + run):
            if chars[m] != "\n":
                chars[m] = " "
        i = close_idx + run
    return "".join(chars)


def _push_target(raw: str, line_offset: int, out: list[tuple[int, str]]) -> None:
    target = raw.strip()
    if target.startswith("<"):
        gt = target.find(">")
        target = target[1:gt] if gt != -1 else target[1:]
    else:
        parts = target.split()
        target = parts[0] if parts else ""
    if target:
        out.append((line_offset, target))


def link_targets(comment: str) -> list[tuple[int, str]]:
    targets: list[tuple[int, str]] = []
    pos = 0
    while True:
        open_idx = comment.find("](", pos)
        if open_idx == -1:
            break
        close_idx = comment.find(")", open_idx + 2)
        if close_idx == -1:
            break
        _push_target(
            comment[open_idx + 2 : close_idx],
            comment.count("\n", 0, open_idx),
            targets,
        )
        pos = close_idx + 1

    for idx, raw_line in enumerate(comment.splitlines()):
        stripped = raw_line.lstrip(" \t*/!")
        if stripped.startswith("[") and "]:" in stripped:
            _, rest = stripped[1:].split("]:", 1)
            _push_target(rest, idx, targets)
    return targets


def resolve_doc_target(source: Path, target: str) -> Optional[tuple[Path, Optional[str]]]:
    if "#" in target:
        path_part, anchor = target.split("#", 1)
    else:
        path_part, anchor = target, None
    if (
        not path_part
        or ("docs/" not in path_part and "rfc/" not in path_part)
        or path_part.startswith(("/", "http://", "https://", "mailto:"))
        or "::" in path_part
    ):
        return None
    resolved = source.parent / path_part
    parts: list[str] = []
    for part in resolved.parts:
        if part == "..":
            if parts:
                parts.pop()
        elif part != ".":
            parts.append(part)
    return Path(*parts), anchor


def github_slug(heading: str) -> str:
    text = heading.lower()
    while True:
        open_idx = text.find("](")
        if open_idx == -1:
            break
        close_idx = text.find(")", open_idx)
        if close_idx == -1:
            break
        text = text[:open_idx] + text[close_idx + 1 :]
    for drop in ("`", "[", "]", "<", ">", "*", "!"):
        text = text.replace(drop, "")
    kept = [ch for ch in text if ch.isalnum() or ch in ("-", " ", "_")]
    return "".join(kept).strip().replace(" ", "-")


def _fence_marker(body: str) -> Optional[str]:
    if not body or body[0] not in ("`", "~"):
        return None
    marker = body[0]
    run = 0
    for ch in body:
        if ch == marker:
            run += 1
        else:
            break
    return marker if run >= 3 else None


def markdown_headings(text: str) -> set[str]:
    slugs: set[str] = set()
    seen: dict[str, int] = {}
    fence: Optional[str] = None
    paragraph: Optional[str] = None

    def add_heading(title: str) -> None:
        base = github_slug(title)
        count = seen.get(base, 0)
        slugs.add(base if count == 0 else f"{base}-{count}")
        seen[base] = count + 1

    for line in text.splitlines():
        body = line.lstrip(" ")
        indented = (len(line) - len(body)) <= 3
        if fence is not None:
            if indented and _fence_marker(body) == fence and not body.strip(fence).strip():
                fence = None
            continue
        if indented:
            fm = _fence_marker(body)
            if fm is not None:
                fence = fm
                paragraph = None
                continue
        if not body.strip():
            paragraph = None
            continue
        hashes = len(body) - len(body.lstrip("#"))
        if 1 <= hashes <= 6 and len(body) > hashes and body[hashes] in (" ", "\t"):
            title = body[hashes + 1 :].strip()
            if title:
                add_heading(title)
                paragraph = None
                continue
        underline = body.strip()
        if paragraph is not None and underline and (
            all(ch == "=" for ch in underline) or all(ch == "-" for ch in underline)
        ):
            add_heading(paragraph)
            paragraph = None
            continue
        paragraph = body.strip()
    return slugs


def check_repo(root: Path) -> tuple[int, list[str]]:
    errors: list[str] = []
    checked = 0
    heading_cache: dict[Path, set[str]] = {}
    for source in rust_sources(root):
        text = source.read_text(encoding="utf-8", errors="replace")
        for base_line, comment in extract_comments(text):
            masked = without_code_spans(comment)
            for offset, target in link_targets(masked):
                resolved = resolve_doc_target(source, target)
                if resolved is None:
                    continue
                checked += 1
                doc_path, anchor = resolved
                rel_src = source.relative_to(root).as_posix()
                line_no = base_line + offset
                if not doc_path.exists():
                    errors.append(f"{rel_src}:{line_no}: `{target}`: no such file")
                    continue
                if doc_path.is_dir():
                    errors.append(f"{rel_src}:{line_no}: `{target}`: is a directory, not a document")
                    continue
                try:
                    doc_text = doc_path.read_text(encoding="utf-8")
                except OSError as exc:
                    errors.append(f"{rel_src}:{line_no}: `{target}`: cannot be read: {exc}")
                    continue
                except UnicodeDecodeError as exc:
                    errors.append(f"{rel_src}:{line_no}: `{target}`: cannot be read: {exc}")
                    continue
                if anchor is not None:
                    if doc_path not in heading_cache:
                        heading_cache[doc_path] = markdown_headings(doc_text)
                    if anchor not in heading_cache[doc_path]:
                        errors.append(
                            f"{rel_src}:{line_no}: `{target}`: no heading `#{anchor}` in the document"
                        )
    return checked, errors


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    args = parser.parse_args(argv)
    checked, errors = check_repo(args.repo_root.resolve())
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    print(f"comment links: ok ({checked} links into docs/rfc)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
