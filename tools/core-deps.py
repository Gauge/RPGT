#!/usr/bin/env python3
"""Analyze top-level module dependencies and SCCs in crates/core/src.

Usage: python3 -I tools/core-deps.py [crates/core/src]
"""

from collections import defaultdict
from pathlib import Path
import re
import sys

MOD_DECL_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;", re.M)
CRATE_PATH_RE = re.compile(
    r"\bcrate::([A-Za-z_]\w*)((?:::(?:[A-Za-z_]\w*|\*|\{[^;{}]*\}))*)"
)
CRATE_GROUP_RE = re.compile(r"\bcrate::\{")
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
CHAR_LIT_RE = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'")


def blank(src: str, start: int, end: int) -> str:
    return "".join("\n" if ch == "\n" else " " for ch in src[start:end])


def strip_comments_and_strings(src: str) -> str:
    out, i, n = [], 0, len(src)
    while i < n:
        c = src[i]
        if src[i : i + 2] == "//":
            j = src.find("\n", i)
            j = n if j == -1 else j
            out.append(" " * (j - i))
            i = j
        elif src[i : i + 2] == "/*":
            depth, j = 1, i + 2
            while j < n and depth > 0:
                if src[j : j + 2] == "/*":
                    depth, j = depth + 1, j + 2
                elif src[j : j + 2] == "*/":
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            out.append(blank(src, i, j))
            i = j
        elif c == "r" and i + 1 < n and src[i + 1] in '#"':
            j = i + 1
            while j < n and src[j] == "#":
                j += 1
            if j < n and src[j] == '"':
                end_tok = '"' + "#" * (j - i - 1)
                end = src.find(end_tok, j + 1)
                stop = n if end == -1 else end + len(end_tok)
                out.append(blank(src, i, stop))
                i = stop
            else:
                out.append(c)
                i += 1
        elif c == '"':
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                elif src[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(blank(src, i, min(j, n)))
            i = min(j, n)
        elif c == "'" and (cm := CHAR_LIT_RE.match(src, i)):
            out.append(" " * (cm.end() - i))
            i = cm.end()
        else:
            out.append(c)
            i += 1
    return "".join(out)


def strip_cfg_test(src: str) -> str:
    chars, n, pos = list(src), len(src), 0
    while m := CFG_TEST_RE.search(src, pos):
        i = m.end()
        while i < n:
            if src[i].isspace():
                i += 1
            elif src[i : i + 2] == "#[":
                d = 0
                while i < n:
                    d += (src[i] == "[") - (src[i] == "]")
                    i += 1
                    if d == 0:
                        break
            else:
                break
        while i < n and src[i] not in "{;":
            i += 1
        if i < n and src[i] == ";":
            i += 1
        elif i < n and src[i] == "{":
            d = 0
            while i < n:
                d += (src[i] == "{") - (src[i] == "}")
                i += 1
                if d == 0:
                    break
        for k in range(m.start(), i):
            if chars[k] != "\n":
                chars[k] = " "
        pos = i
    return "".join(chars)


def is_test_path(rel: Path) -> bool:
    return rel.name == "tests.rs" or rel.name.endswith("_tests.rs") or "tests" in rel.parts


def extract_refs(src: str, modules: set[str], owner: str) -> list[tuple[str, int, str]]:
    refs: list[tuple[str, int, str]] = []
    for m in CRATE_PATH_RE.finditer(src):
        target = m.group(1)
        if target in modules and target != owner:
            line = src.count("\n", 0, m.start()) + 1
            refs.append((target, line, " ".join(f"crate::{target}{m.group(2)}".split())))
    for m in CRATE_GROUP_RE.finditer(src):
        start, d, i, n = m.end(), 1, m.end(), len(src)
        while i < n and d > 0:
            d += (src[i] == "{") - (src[i] == "}")
            i += 1
        body, item_start, depth = src[start : i - 1], 0, 0
        for idx, ch in enumerate(body + ","):
            if ch in "{}":
                depth += 1 if ch == "{" else -1
            elif ch == "," and depth == 0:
                piece = body[item_start:idx].strip()
                if piece and (tm := re.match(r"([A-Za-z_]\w*)", piece)):
                    target = tm.group(1)
                    if target in modules and target != owner:
                        off = start + item_start + body[item_start:idx].find(target)
                        refs.append((target, src.count("\n", 0, off) + 1, "crate::" + " ".join(piece.split())))
                item_start = idx + 1
    return refs


def tarjan_sccs(nodes: list[str], adj: dict[str, set[str]]) -> list[list[str]]:
    index, stack, on_stack, low, idx_map, sccs = 0, [], set(), {}, {}, []

    def visit(v: str) -> None:
        nonlocal index
        idx_map[v] = low[v] = index
        index += 1
        stack.append(v)
        on_stack.add(v)
        for w in sorted(adj.get(v, ())):
            if w not in idx_map:
                visit(w)
                low[v] = min(low[v], low[w])
            elif w in on_stack:
                low[v] = min(low[v], idx_map[w])
        if low[v] == idx_map[v]:
            comp = []
            while True:
                w = stack.pop()
                on_stack.remove(w)
                comp.append(w)
                if w == v:
                    break
            sccs.append(sorted(comp))

    for v in sorted(nodes):
        if v not in idx_map:
            visit(v)
    return sccs


def main() -> None:
    src_dir = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("crates/core/src")
    modules = set(MOD_DECL_RE.findall(strip_comments_and_strings((src_dir / "lib.rs").read_text("utf-8"))))
    edge_refs: dict[tuple[str, str], list[tuple[str, int, str]]] = defaultdict(list)
    adj: dict[str, set[str]] = defaultdict(set)
    for path in sorted(src_dir.rglob("*.rs")):
        rel = path.relative_to(src_dir)
        if rel == Path("lib.rs") or is_test_path(rel):
            continue
        owner = rel.stem if len(rel.parts) == 1 else rel.parts[0]
        if owner not in modules:
            continue
        cleaned = strip_cfg_test(strip_comments_and_strings(path.read_text("utf-8")))
        for target, line, sym in extract_refs(cleaned, modules, owner):
            adj[owner].add(target)
            edge_refs[(owner, target)].append((str(rel), line, sym))

    sccs = sorted([c for c in tarjan_sccs(sorted(modules), adj) if len(c) > 1], key=lambda c: (-len(c), c[0]))
    print(f"Top-level modules: {len(modules)}\nSCCs (>1 module): {len(sccs)}")
    for idx, comp in enumerate(sccs, 1):
        comp_set = set(comp)
        print(f"\nSCC #{idx} ({len(comp)} modules): {', '.join(comp)}")
        sub_adj = {u: (adj[u] & comp_set) for u in comp}
        bridges = []
        for u in comp:
            for v in sorted(sub_adj[u]):
                sub_adj[u].remove(v)
                if len(tarjan_sccs(comp, sub_adj)) > 1:
                    bridges.append((u, v))
                sub_adj[u].add(v)
        if not bridges:
            print("  (no single edge splits this SCC)")
        for u, v in bridges:
            for rel, line, sym in edge_refs[(u, v)]:
                print(f"  {u} -> {v}  {rel}:{line}  {sym}")


if __name__ == "__main__":
    main()
