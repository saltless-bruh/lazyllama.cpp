#!/usr/bin/env python3
"""preserve_tests.py — G2 row 3: behavior-preserving extraction (REQ-ARCH-007, REQ-TST-007).

Compares the tests and snapshots of a BASE tree with a HEAD tree and fails when a test was
removed or weakened. Written for Phase 2, where almost every test moves between files.

  python3 docs/specs/vnext/tools/preserve_tests.py                  # v0.2.0 vs HEAD (committed)
  python3 docs/specs/vnext/tools/preserve_tests.py v0.2.0 .         # v0.2.0 vs the working tree
  python3 docs/specs/vnext/tools/preserve_tests.py BASE HEAD        # each: a git rev or a directory

Exit 0 = preserved, 1 = a violation, 2 = usage or read error.

Scope: every `#[test]`, `#[tokio::test]` and `proptest!` test in `src/**`, `tests/**` and
`tools/fake-llama-server/**`, and every `**/snapshots/*.snap` file under those directories.

What a test is
  A test is a `fn` carrying an outer attribute whose path is `test` or `<path>::test`
  (`#[test]`, `#[tokio::test(...)]`; the `#[test]` fns inside `proptest! { }` count too).
  Its identity is its bare function name, since nearly every module moves in P2. A name that
  appears twice in one tree is an error.

What must match between BASE and HEAD, per test name
  body        the tokens from the parameter list to the closing brace (plus `async`), after
              the normalization below. An assertion, expected value, literal or call that
              changes, appears or disappears is a difference.
  attributes  every outer attribute except doc comments and lint levels (`allow`, `expect`,
              `warn`, `deny`, `forbid`), compared token for token: `#[ignore]` added,
              `#[should_panic]` changed, `#[test]` -> `#[tokio::test]`, a tokio flavor change.
              The `#![proptest_config(...)]` of an enclosing `proptest!` block counts as an
              attribute of each test in it (a lower `cases` count weakens the test).
  cfg         the set of `cfg(...)` predicates that gate the test: on the fn itself, on every
              enclosing inline `mod`, on every `mod x;` declaration on the path from a crate
              root, and inner `#![cfg]` of those files. `cfg(test)` is dropped (always on under
              test). A test in a file that no crate root reaches is reported as not compiled.

Normalization (what is allowed to change)
  - whitespace, line breaks, and all comments (doc comments included);
  - `use` declarations anywhere (inside or outside a test body) are removed;
  - module paths: in `a::b::Name`, every segment that is a module is dropped, so a path keeps
    only its type/item part. A segment is a module when it is `crate`, `super`, `self`, or an
    identifier starting with a lowercase letter or `_` that is not a primitive type (`u32`,
    `str`, …). `crate::ui::render(x)` -> `render(x)`, `lazyllama::control_api::Oracle::new()`
    -> `Oracle::new()`, `crate::tui::render(x)` -> `render(x)`; `String::new()` stays as is.
    Attributes are not path-normalized (except `proptest_config`, which is).
  - a trailing comma before `)`, `]` or `}`.
  Known blind spots, accepted on purpose: swapping two same-named items from different modules
  (`std::fs::read` <-> `tokio::fs::read`) is invisible; rustfmt's arm-block wrapping
  (`=> x,` <-> `=> { x }`) shows up as a body change.

Snapshots
  Every `snapshots/*.snap` file in BASE must exist at the same path in HEAD with identical
  bytes (insta derives the file name from the test's module path; the names are pinned).
  New snapshot files at HEAD are listed, not failed.

New tests at HEAD are listed, not failed.
"""
from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field

SCOPE_DIRS = ("src", "tests", "tools/fake-llama-server")
SNAPSHOT_RE = re.compile(r"(^|/)snapshots/[^/]+\.snap$")
PRIMITIVES = {
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
    "f32", "f64", "bool", "char", "str",
}
MODULE_KEYWORDS = {"crate", "super", "self"}
LINT_LEVELS = {"allow", "expect", "warn", "deny", "forbid"}
DEFAULT_BASE = "v0.2.0"


# ── tokenizer ────────────────────────────────────────────────────────────────────────────

@dataclass(frozen=True)
class Tok:
    kind: str  # ident | lit | punct | life
    text: str
    line: int


PUNCT3 = ("..=", "...", "<<=", ">>=")
PUNCT2 = ("::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=",
          "%=", "^=", "&=", "|=", "<<", ">>", "..")


class TokenizeError(Exception):
    pass


def tokenize(src: str) -> list[Tok]:
    """Rust tokens without whitespace and comments. Literals keep their exact source text."""
    toks: list[Tok] = []
    i, n, line = 0, len(src), 1

    def raw_string_end(j: int) -> int:  # src[j] is the first '#' or '"' after the r prefix
        hashes = 0
        while j < n and src[j] == "#":
            hashes += 1
            j += 1
        if j >= n or src[j] != '"':
            return -1
        close = '"' + "#" * hashes
        end = src.find(close, j + 1)
        if end < 0:
            raise TokenizeError(f"line {line}: unterminated raw string")
        return end + len(close)

    def quoted_end(j: int, q: str) -> int:  # src[j] is the opening quote
        j += 1
        while j < n:
            c = src[j]
            if c == "\\":
                j += 2
                continue
            if c == q:
                return j + 1
            j += 1
        raise TokenizeError(f"line {line}: unterminated literal")

    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
            continue
        if c.isspace():
            i += 1
            continue
        if src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j
            continue
        if src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            if depth:
                raise TokenizeError(f"line {line}: unterminated block comment")
            line += src.count("\n", i, j)
            i = j
            continue
        start = i
        # string-like literals with prefixes: b"", c"", r"", r#""#, br"", cr""
        m = re.match(r"(br|cr|b|c|r)?(?=[\"#'])", src[i:i + 3])
        prefix = m.group(1) if m else None
        if prefix is not None or c in "\"'":
            p = prefix or ""
            j = i + len(p)
            if p.endswith("r") and j < n and src[j] in '#"':
                end = raw_string_end(j)
                if end > 0:
                    toks.append(Tok("lit", src[i:end], line))
                    line += src.count("\n", i, end)
                    i = end
                    continue
            elif j < n and src[j] == '"':
                end = quoted_end(j, '"')
                toks.append(Tok("lit", src[i:end], line))
                line += src.count("\n", i, end)
                i = end
                continue
            elif j < n and src[j] == "'" and p in ("", "b"):
                # char literal or lifetime/label
                if j + 1 < n and src[j + 1] == "\\":
                    end = quoted_end(j, "'")
                    toks.append(Tok("lit", src[i:end], line))
                    i = end
                    continue
                if j + 2 < n and src[j + 2] == "'":
                    toks.append(Tok("lit", src[i:j + 3], line))
                    i = j + 3
                    continue
                if p == "":
                    k = j + 1
                    while k < n and (src[k].isalnum() or src[k] == "_"):
                        k += 1
                    toks.append(Tok("life", src[i:k], line))
                    i = k
                    continue
            # a bare prefix letter that is really an identifier: fall through
        if c.isalpha() or c == "_" or ord(c) > 127 and c.isidentifier():
            j = i
            if src.startswith("r#", i) and i + 2 < n and (src[i + 2].isalpha() or src[i + 2] == "_"):
                j = i + 2
            j += 1
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            toks.append(Tok("ident", src[i:j], line))
            i = j
            continue
        if c.isdigit():
            j = i + 1
            while j < n:
                d = src[j]
                if d.isalnum() or d == "_":
                    j += 1
                elif d == "." and j + 1 < n and src[j + 1].isdigit():
                    j += 1
                elif d in "+-" and src[j - 1] in "eE" and not src[i:j].startswith(("0x", "0X")):
                    j += 1
                else:
                    break
            toks.append(Tok("lit", src[i:j], line))
            i = j
            continue
        for cand in PUNCT3 + PUNCT2:
            if src.startswith(cand, i):
                toks.append(Tok("punct", cand, line))
                i += len(cand)
                break
        else:
            toks.append(Tok("punct", c, line))
            i += 1
        assert i > start
    return toks


# ── normalization ────────────────────────────────────────────────────────────────────────

def is_module_segment(t: Tok) -> bool:
    if t.kind != "ident":
        return False
    if t.text in MODULE_KEYWORDS:
        return True
    name = t.text[2:] if t.text.startswith("r#") else t.text
    return (name[:1].islower() or name[:1] == "_") and name not in PRIMITIVES


def strip_use(toks: list[Tok]) -> list[Tok]:
    out: list[Tok] = []
    i = 0
    while i < len(toks):
        t = toks[i]
        if t.kind == "ident" and t.text == "use":
            if out and out[-1].kind == "ident" and out[-1].text == "pub":
                out.pop()
            depth = 0
            while i < len(toks):
                x = toks[i].text
                if x in "{([":
                    depth += 1
                elif x in "})]":
                    depth -= 1
                elif x == ";" and depth == 0:
                    break
                i += 1
            i += 1
            continue
        out.append(t)
        i += 1
    return out


def collapse_paths(toks: list[Tok]) -> list[Tok]:
    out: list[Tok] = []
    i = 0
    while i < len(toks):
        t = toks[i]
        nxt = toks[i + 1] if i + 1 < len(toks) else None
        after = toks[i + 2] if i + 2 < len(toks) else None
        if nxt is not None and after is not None and nxt.text == "::" and after.kind == "ident" \
                and is_module_segment(t):
            i += 2
            continue
        # a leading `::` (global path) before an identifier
        if t.text == "::" and after is not None and nxt is not None and nxt.kind == "ident" \
                and not (out and (out[-1].kind == "ident" or out[-1].text == ">")):
            i += 1
            continue
        out.append(t)
        i += 1
    return out


def drop_trailing_commas(toks: list[Tok]) -> list[Tok]:
    return [t for i, t in enumerate(toks)
            if not (t.text == "," and i + 1 < len(toks) and toks[i + 1].text in (")", "]", "}"))]


def normalize(toks: list[Tok]) -> str:
    return " ".join(t.text for t in drop_trailing_commas(collapse_paths(strip_use(toks))))


def plain(toks: list[Tok]) -> str:
    return " ".join(t.text for t in toks)


# ── item scanning ────────────────────────────────────────────────────────────────────────

@dataclass
class Attr:
    toks: list[Tok]  # tokens inside #[ ... ]

    @property
    def path(self) -> str:
        parts = []
        for t in self.toks:
            if t.kind == "ident" or t.text == "::":
                parts.append(t.text)
            else:
                break
        return "".join(parts)


@dataclass
class TestFn:
    name: str
    file: str
    line: int
    body: str
    attrs: list[str]
    cfgs: list[str]  # own + enclosing inline mods (file-level added later)


@dataclass
class ModDecl:
    name: str
    path_attr: str | None
    cfgs: list[str]
    inline_mods: list[str]  # enclosing inline module names inside this file


@dataclass
class FileScan:
    tests: list[TestFn] = field(default_factory=list)
    decls: list[ModDecl] = field(default_factory=list)
    inner_cfgs: list[str] = field(default_factory=list)


def read_attr(toks: list[Tok], i: int) -> tuple[Attr, bool, int] | None:
    """At toks[i] == '#': return (attr, is_inner, index after ']')."""
    j = i + 1
    inner = False
    if j < len(toks) and toks[j].text == "!":
        inner, j = True, j + 1
    if j >= len(toks) or toks[j].text != "[":
        return None
    depth, k = 0, j
    while k < len(toks):
        if toks[k].text in "([{":
            depth += 1
        elif toks[k].text in ")]}":
            depth -= 1
            if depth == 0:
                return Attr(toks[j + 1:k]), inner, k + 1
        k += 1
    return None


def matching(toks: list[Tok], i: int) -> int:
    """Index of the delimiter closing toks[i]."""
    depth = 0
    for k in range(i, len(toks)):
        if toks[k].text in "([{":
            depth += 1
        elif toks[k].text in ")]}":
            depth -= 1
            if depth == 0:
                return k
    raise TokenizeError(f"line {toks[i].line}: unbalanced '{toks[i].text}'")


def cfg_text(a: Attr) -> str | None:
    if a.path == "cfg":
        return plain(a.toks)
    return None


def is_test_attr(a: Attr) -> bool:
    return a.path == "test" or a.path.endswith("::test")


def scan(path: str, src: str) -> FileScan:
    toks = tokenize(src)
    out = FileScan()

    @dataclass
    class Frame:
        kind: str  # mod | proptest | other
        name: str = ""
        cfgs: list[str] = field(default_factory=list)
        extra_attrs: list[str] = field(default_factory=list)

    frames: list[Frame] = []
    pending: list[Attr] = []
    i = 0
    while i < len(toks):
        t = toks[i]
        if t.text == "#":
            got = read_attr(toks, i)
            if got:
                attr, inner, i = got
                if inner:
                    c = cfg_text(attr)
                    if not frames:
                        if c:
                            out.inner_cfgs.append(c)
                    elif frames[-1].kind == "mod" and c:
                        frames[-1].cfgs.append(c)
                    elif frames[-1].kind == "proptest" and attr.path == "proptest_config":
                        frames[-1].extra_attrs.append(normalize(attr.toks))
                else:
                    pending.append(attr)
                continue
        if t.kind == "ident" and t.text == "mod" and i + 1 < len(toks) and toks[i + 1].kind == "ident":
            name = toks[i + 1].text
            cfgs = [c for c in (cfg_text(a) for a in pending) if c]
            nxt = toks[i + 2].text if i + 2 < len(toks) else ""
            if nxt == ";":
                path_attr = None
                for a in pending:
                    if a.path == "path" and len(a.toks) >= 3 and a.toks[2].kind == "lit":
                        path_attr = a.toks[2].text.strip('"')
                inline = [f.name for f in frames if f.kind == "mod"]
                out.decls.append(ModDecl(name, path_attr, cfgs, inline))
                pending, i = [], i + 3
                continue
            if nxt == "{":
                frames.append(Frame("mod", name, cfgs))
                pending, i = [], i + 3
                continue
        if t.kind == "ident" and t.text == "proptest" and i + 2 < len(toks) \
                and toks[i + 1].text == "!" and toks[i + 2].text in "{(":
            frames.append(Frame("proptest"))
            pending, i = [], i + 3
            continue
        if t.kind == "ident" and t.text == "fn" and i + 1 < len(toks) and toks[i + 1].kind == "ident":
            if any(is_test_attr(a) for a in pending):
                name = toks[i + 1].text
                k = i + 2
                while k < len(toks) and toks[k].text not in ("{", ";"):
                    if toks[k].text in "([":
                        k = matching(toks, k)
                    k += 1
                if k >= len(toks) or toks[k].text != "{":
                    raise TokenizeError(f"{path}:{t.line}: test fn {name} has no body")
                end = matching(toks, k)
                is_async = i > 0 and toks[i - 1].text == "async"
                body = ("async " if is_async else "") + normalize(toks[i + 2:end + 1])
                attrs: list[str] = []
                cfgs: list[str] = []
                for a in pending:
                    c = cfg_text(a)
                    if c:
                        cfgs.append(c)
                    elif a.path in LINT_LEVELS or a.path == "doc":
                        continue
                    else:
                        attrs.append(plain(a.toks))
                for f in frames:
                    attrs.extend(f"proptest_config: {x}" for x in f.extra_attrs)
                    cfgs.extend(f.cfgs)
                out.tests.append(TestFn(name, path, t.line, body, sorted(attrs), cfgs))
                pending, i = [], end + 1
                continue
            pending = []
            i += 2
            continue
        if t.text in ("{", "(", "["):
            if t.text == "{":
                frames.append(Frame("other"))
            else:
                frames.append(Frame("other-" + t.text))
            pending = []
        elif t.text in ("}", ")", "]"):
            if frames:
                frames.pop()
            pending = []
        elif t.text == ";":
            pending = []
        i += 1
    return out


# ── trees, crate roots, module resolution ───────────────────────────────────────────────

def in_scope(p: str) -> bool:
    if p.endswith("Cargo.toml"):
        return p in ("Cargo.toml", "tools/fake-llama-server/Cargo.toml")
    if "/target/" in f"/{p}" or "/." in f"/{p}":
        return False
    return any(p == d or p.startswith(d + "/") for d in SCOPE_DIRS) and \
        (p.endswith(".rs") or SNAPSHOT_RE.search(p) is not None)


def load_dir(root: str) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for d in SCOPE_DIRS + ("",):
        base = os.path.join(root, d) if d else root
        if not d:
            for name in ("Cargo.toml",):
                p = os.path.join(root, name)
                if os.path.isfile(p):
                    with open(p, "rb") as fh:
                        files[name] = fh.read()
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = sorted(x for x in dirnames if x != "target" and not x.startswith("."))
            for fn in filenames:
                full = os.path.join(dirpath, fn)
                rel = os.path.relpath(full, root).replace(os.sep, "/")
                if in_scope(rel):
                    with open(full, "rb") as fh:
                        files[rel] = fh.read()
    return files


def load_git(rev: str, cwd: str) -> dict[str, bytes]:
    listing = subprocess.run(
        ["git", "ls-tree", "-r", "-z", "--name-only", rev, "--", *SCOPE_DIRS, "Cargo.toml"],
        cwd=cwd, capture_output=True, check=True).stdout.decode()
    paths = [p for p in listing.split("\0") if p and in_scope(p)]
    if not paths:
        return {}
    req = "".join(f"{rev}:{p}\n" for p in paths).encode()
    raw = subprocess.run(["git", "cat-file", "--batch"], cwd=cwd, input=req,
                         capture_output=True, check=True).stdout
    files: dict[str, bytes] = {}
    pos = 0
    for p in paths:
        nl = raw.index(b"\n", pos)
        header = raw[pos:nl].split()
        if len(header) < 3 or header[1] != b"blob":
            raise RuntimeError(f"git cat-file: unexpected header for {rev}:{p}: {raw[pos:nl]!r}")
        size = int(header[2])
        files[p] = raw[nl + 1:nl + 1 + size]
        pos = nl + 1 + size + 1
    return files


def load_tree(spec: str, cwd: str) -> dict[str, bytes]:
    if os.path.isdir(spec):
        return load_dir(spec)
    return load_git(spec, cwd)


def crate_roots(files: dict[str, bytes]) -> list[str]:
    roots: set[str] = set()
    for manifest in [p for p in files if p.endswith("Cargo.toml")]:
        pkg = os.path.dirname(manifest)
        j = (lambda *xs: "/".join(x for x in (pkg, *xs) if x))
        try:
            data = tomllib.loads(files[manifest].decode())
        except (tomllib.TOMLDecodeError, UnicodeDecodeError):
            data = {}
        for p in files:
            if not p.endswith(".rs"):
                continue
            rel = p[len(pkg) + 1:] if pkg else p
            if pkg and not p.startswith(pkg + "/"):
                continue
            if rel in ("src/lib.rs", "src/main.rs") or \
                    re.fullmatch(r"(src/bin|tests|benches|examples)/[^/]+\.rs", rel) or \
                    re.fullmatch(r"(src/bin|tests|benches|examples)/[^/]+/main\.rs", rel):
                roots.add(p)
        targets = []
        if isinstance(data.get("lib"), dict):
            targets.append(data["lib"])
        for key in ("bin", "test", "bench", "example"):
            targets.extend(t for t in data.get(key, []) if isinstance(t, dict))
        for t in targets:
            if isinstance(t.get("path"), str):
                roots.add(j(t["path"]))
    return sorted(r for r in roots if r in files)


def owns_dir(path: str) -> bool:
    """Files whose `mod x;` resolves next to them (crate roots, mod.rs)."""
    return os.path.basename(path) == "mod.rs"


def resolve(files: dict[str, bytes], scans: dict[str, FileScan], roots: list[str]
            ) -> dict[str, list[str]]:
    """file -> cfg predicates inherited from crate root to that file (reachable files only)."""
    reach: dict[str, list[str]] = {}
    stack = [(r, scans[r].inner_cfgs if r in scans else [], True) for r in roots]
    while stack:
        f, cfgs, is_root = stack.pop()
        if f in reach and len(reach[f]) <= len(cfgs):
            continue
        reach[f] = cfgs
        if f not in scans:
            continue
        base_dir = os.path.dirname(f) if (is_root or owns_dir(f)) else f[:-3]
        for d in scans[f].decls:
            mod_dir = "/".join([base_dir, *d.inline_mods]) if d.inline_mods else base_dir
            if d.path_attr:
                anchor = mod_dir if d.inline_mods else os.path.dirname(f)
                cands = [os.path.normpath(os.path.join(anchor, d.path_attr)).replace(os.sep, "/")]
            else:
                cands = [f"{mod_dir}/{d.name}.rs", f"{mod_dir}/{d.name}/mod.rs"]
            for c in cands:
                c = c.lstrip("/")
                if c in files:
                    child_cfgs = cfgs + d.cfgs + (scans[c].inner_cfgs if c in scans else [])
                    stack.append((c, child_cfgs, False))
                    break
    return reach


@dataclass
class Tree:
    tests: dict[str, list[TestFn]]
    snapshots: dict[str, bytes]
    unreachable: list[TestFn]
    errors: list[str]


def build(files: dict[str, bytes]) -> Tree:
    scans: dict[str, FileScan] = {}
    errors: list[str] = []
    for p, data in sorted(files.items()):
        if p.endswith(".rs"):
            try:
                scans[p] = scan(p, data.decode("utf-8"))
            except (TokenizeError, UnicodeDecodeError) as e:
                errors.append(f"{p}: cannot parse: {e}")
    reach = resolve(files, scans, crate_roots(files))
    tests: dict[str, list[TestFn]] = {}
    unreachable: list[TestFn] = []
    for p, s in scans.items():
        for t in s.tests:
            if p not in reach:
                unreachable.append(t)
                continue
            t.cfgs = sorted({c for c in reach[p] + t.cfgs if c != "cfg ( test )"})
            tests.setdefault(t.name, []).append(t)
    snaps = {p: b for p, b in files.items() if SNAPSHOT_RE.search(p)}
    return Tree(tests, snaps, unreachable, errors)


# ── comparison ──────────────────────────────────────────────────────────────────────────

def first_difference(a: str, b: str, width: int = 70) -> str:
    at, bt = a.split(" "), b.split(" ")
    k = 0
    while k < min(len(at), len(bt)) and at[k] == bt[k]:
        k += 1
    lo = max(0, k - 6)

    def clip(xs: list[str]) -> str:
        s = " ".join(xs[lo:k + 8])
        return s if len(s) <= width else s[:width] + " …"
    return f"base: `{clip(at)}`\n      head: `{clip(bt)}`"


def where(t: TestFn) -> str:
    return f"{t.file}:{t.line}"


def compare(base: Tree, head: Tree) -> tuple[list[str], list[str]]:
    """(failures, notes)."""
    fails: list[str] = []
    notes: list[str] = []
    for label, tree in (("base", base), ("head", head)):
        fails.extend(f"{label}: {e}" for e in tree.errors)
        for name, ts in sorted(tree.tests.items()):
            if len(ts) > 1:
                fails.append(f"duplicate test name at {label}: {name} in "
                             + ", ".join(where(t) for t in ts))
    for t in sorted(head.unreachable, key=where):
        if t.name in base.tests:
            fails.append(f"not compiled at head: {t.name} at {where(t)} "
                         "(its file is not reachable from any crate root)")
    moved = 0
    for name, bts in sorted(base.tests.items()):
        hts = head.tests.get(name)
        if not hts:
            if not any(u.name == name for u in head.unreachable):
                fails.append(f"missing test at head: {name} (was {where(bts[0])})")
            continue
        b, h = bts[0], hts[0]
        if b.file != h.file:
            moved += 1
        if b.body != h.body:
            fails.append(f"body changed: {name} ({where(b)} -> {where(h)})\n      "
                         + first_difference(b.body, h.body))
        if b.attrs != h.attrs:
            fails.append(f"attributes changed: {name} ({where(h)}): base {b.attrs} head {h.attrs}")
        if b.cfgs != h.cfgs:
            fails.append(f"cfg changed: {name} ({where(h)}): base {b.cfgs} head {h.cfgs}")
    for name, hts in sorted(head.tests.items()):
        if name not in base.tests:
            notes.append(f"new test at head: {name} ({where(hts[0])})")
    for p, data in sorted(base.snapshots.items()):
        if p not in head.snapshots:
            fails.append(f"snapshot missing or renamed at head: {p}")
        elif head.snapshots[p] != data:
            fails.append(f"snapshot bytes changed: {p}")
    for p in sorted(set(head.snapshots) - set(base.snapshots)):
        notes.append(f"new snapshot at head: {p}")
    notes.append(f"{moved} test(s) moved to another file")
    return fails, notes


def run(base_spec: str, head_spec: str, cwd: str, out=sys.stdout) -> int:
    try:
        base = build(load_tree(base_spec, cwd))
        head = build(load_tree(head_spec, cwd))
    except (subprocess.CalledProcessError, RuntimeError, OSError) as e:
        detail = getattr(e, "stderr", b"") or b""
        print(f"preserve_tests: cannot read a tree: {e} {detail.decode(errors='replace')}",
              file=sys.stderr)
        return 2
    nb = sum(len(v) for v in base.tests.values())
    nh = sum(len(v) for v in head.tests.values())
    print(f"preserve_tests: base {base_spec} ({nb} tests, {len(base.snapshots)} snapshots) "
          f"vs head {head_spec} ({nh} tests, {len(head.snapshots)} snapshots)", file=out)
    fails, notes = compare(base, head)
    for n in notes:
        print(f"  note  {n}", file=out)
    for f in fails:
        print(f"  FAIL  {f}", file=out)
    print("RESULT: " + ("FAIL" if fails else "PASS — every base test and snapshot is preserved"),
          file=out)
    return 1 if fails else 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("base", nargs="?", default=DEFAULT_BASE, help="git rev or directory (default v0.2.0)")
    ap.add_argument("head", nargs="?", default="HEAD", help="git rev or directory (default HEAD)")
    args = ap.parse_args(argv)
    try:
        cwd = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True,
                             text=True, check=True).stdout.strip()
    except (subprocess.CalledProcessError, OSError):
        cwd = os.getcwd()
    return run(args.base, args.head, cwd)


if __name__ == "__main__":
    sys.exit(main())
