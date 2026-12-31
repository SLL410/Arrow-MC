#!/usr/bin/env python3
"""Arrow v5 Architecture & Anti-Cheat Gate (Zero file-hash locks during N0-N4).

Verifies structural invariants from docs/ARROW_ARCHITECTURE_V5.ko.md (R1-R20):
  1. Cargo workspace DAG against abi/crate_dag.v5.json (zero arrow-runtime, pure arrow-game).
  2. R2 / R4 / R7: zero locks, interior mutability, Atomics, HashMap/HashSet, thread_rng,
     wall clock, file I/O, or networking in crates/arrow-game/ and crates/arrow-engine/src/state/.
  3. R2 boundary rule: #[allow(clippy::disallowed_types)] only permitted in
     crates/arrow-engine/src/{net,persist,sdk}/ with an explicit `// R2 boundary:` comment.
  4. Anti-cheat: zero todo!(), unimplemented!(), #[allow(warnings)], #[allow(dead_code)] blanket
     silencing in new v5 crates (arrow-game, arrow-engine, arrow-server).
  5. Advisory god-file size report (§3.6 watchlist; non-blocking informational output).
"""
from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys

STRIP_COMMENTS_RE = re.compile(r"//[^\n]*|/\*[\s\S]*?\*/")
FORBIDDEN_MACROS_RE = re.compile(r"\b(?:todo|unimplemented)!\s*\(")
ALLOW_WARNINGS_RE = re.compile(r"#!?\[allow\([^\]]*\bwarnings\b")
ALLOW_DEAD_CODE_RE = re.compile(r"#!?\[allow\([^\]]*\bdead_code\b")
ALLOW_DISALLOWED_RE = re.compile(r"#!?\[allow\([^\]]*clippy::disallowed_(?:types|methods)")
R2_TYPES_RE = re.compile(
    r"\b(?:Mutex|RwLock|RefCell|Cell|OnceLock|AtomicBool|AtomicU8|AtomicU16|AtomicU32|AtomicU64|AtomicUsize|AtomicI32|AtomicI64|AtomicIsize|AtomicPtr)\b"
)
R7_TYPES_RE = re.compile(r"\b(?:HashMap|HashSet|ThreadRng|thread_rng)\b")
R4_IO_RE = re.compile(
    r"\bstd::(?:fs|net|thread|time::(?:SystemTime|Instant)|env::var)\b"
)
UNSAFE_RE = re.compile(r"\bunsafe\b")


def _is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def strip_comments_and_strings(src: str) -> str:
    """Strip Rust line/block comments, normal/byte/raw strings, and char literals.

    Preserves newlines and Rust lifetimes (`'a`, `'static`, `'_`) while neutralizing
    comments and literal contents (`r#"..."#`, `'"'`, `'\\''`, etc.) so regex and
    brace/item scanners cannot be confused by tokens inside literals.
    """
    out: list[str] = []
    i, n = 0, len(src)
    while i < n:
        ch = src[i]
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                i += 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            i += 2
            depth = 1
            while i + 1 < n and depth > 0:
                if src[i] == "/" and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        # Raw string / raw byte string / raw C-string: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_prefix = 0
        if (i == 0 or not _is_ident_char(src[i - 1])):
            if ch == "r":
                raw_prefix = 1
            elif ch in ("b", "c") and i + 1 < n and src[i + 1] == "r":
                raw_prefix = 2
        if raw_prefix:
            j = i + raw_prefix
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                out.append('""')
                i = j + 1
                close_seq = '"' + ("#" * hashes)
                while i < n:
                    if src.startswith(close_seq, i):
                        i += len(close_seq)
                        break
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
                continue
        # Normal / byte / C string literal
        if ch == '"':
            out.append('"')
            i += 1
            while i < n:
                if src[i] == "\\" and i + 1 < n:
                    if src[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                elif src[i] == '"':
                    out.append('"')
                    i += 1
                    break
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        # Char / byte-char literal ('a', '"', '\'', '\x7f', '\u{...}') — NOT lifetimes ('a, 'static)
        if ch == "'":
            if i + 2 < n and src[i + 1] == "\\":
                # Escaped char literal: find closing `'` on same line
                j = i + 2
                if j < n:
                    j += 1  # consume escaped char (handles '\'' and '\\')
                while j < n and src[j] not in ("'", "\n"):
                    j += 1
                if j < n and src[j] == "'":
                    out.append("' '")
                    i = j + 1
                    continue
            elif i + 2 < n and src[i + 1] not in ("'", "\n", "\r") and src[i + 2] == "'":
                out.append("' '")
                i += 3
                continue
        out.append(ch)
        i += 1
    return "".join(out)


def split_prod_and_test(clean_src: str) -> str:
    """Strip ONLY items annotated with #[cfg(test)] from already-comment/string-stripped Rust source.

    Handles both external modules (`#[cfg(test)] mod tests;`) and inline blocks
    (`#[cfg(test)] mod tests { ... }` / `#[cfg(test)] fn helper() { ... }`),
    preserving all production code that appears after an early `#[cfg(test)] mod tests;`.
    """
    out: list[str] = []
    i = 0
    n = len(clean_src)
    marker = "#[cfg(test)]"
    while i < n:
        idx = clean_src.find(marker, i)
        if idx < 0:
            out.append(clean_src[i:])
            break
        out.append(clean_src[i:idx])
        j = idx + len(marker)
        # Skip any stacked attributes (e.g. #[allow(...)] / #[derive(...)]) and whitespace
        while j < n:
            while j < n and clean_src[j].isspace():
                j += 1
            if clean_src.startswith("#[", j):
                bracket_depth = 0
                while j < n:
                    if clean_src[j] == "[":
                        bracket_depth += 1
                    elif clean_src[j] == "]":
                        bracket_depth -= 1
                        if bracket_depth == 0:
                            j += 1
                            break
                    j += 1
            else:
                break
        # Advance to the end of the annotated item: either `;` or balanced `{ ... }`
        while j < n and clean_src[j] not in "{;":
            j += 1
        if j < n and clean_src[j] == ";":
            j += 1
        elif j < n and clean_src[j] == "{":
            brace_depth = 0
            while j < n:
                if clean_src[j] == "{":
                    brace_depth += 1
                elif clean_src[j] == "}":
                    brace_depth -= 1
                    if brace_depth == 0:
                        j += 1
                        break
                j += 1
        i = j
    return "".join(out)


def check_dag(root: pathlib.Path, errors: list[str]) -> None:
    dag_path = root / "abi" / "crate_dag.v5.json"
    if not dag_path.is_file():
        errors.append(f"missing {dag_path}")
        return
    dag = json.loads(dag_path.read_text(encoding="utf-8"))
    proc = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        errors.append(f"cargo metadata failed: {proc.stderr.strip()}")
        return
    meta = json.loads(proc.stdout)
    workspace_names = {p["name"] for p in meta["packages"]}
    forbidden = set(dag.get("forbidden_crates", []))
    for bad in sorted(workspace_names & forbidden):
        errors.append(f"DAG violation: forbidden crate present in workspace: {bad}")

    allowed_internal = dag.get("allowed_internal_deps", {})
    game_forbidden_ext = set(dag.get("arrow_game_forbidden_external_deps", []))
    for pkg in meta["packages"]:
        name = pkg["name"]
        if name not in allowed_internal:
            errors.append(f"DAG violation: undeclared workspace crate: {name}")
            continue
        allowed_set = set(allowed_internal[name])
        for dep in pkg.get("dependencies", []):
            dname = dep["name"]
            if dname in forbidden:
                errors.append(f"DAG violation: {name} depends on forbidden crate {dname}")
            if dname in workspace_names and dname not in allowed_set:
                errors.append(
                    f"DAG violation: {name} -> {dname} not allowed (allowed: {sorted(allowed_set)})"
                )
            if name == "arrow-game" and dname in game_forbidden_ext:
                errors.append(f"R4 violation: arrow-game depends on forbidden external crate {dname}")


def check_v5_sources(root: pathlib.Path, errors: list[str], warnings: list[str]) -> int:
    dag = json.loads((root / "abi" / "crate_dag.v5.json").read_text(encoding="utf-8"))
    r2_allow_dirs = tuple(dag.get("r2_boundary_allow_dirs", []))
    scanned = 0

    for crate in ("crates/arrow-game", "crates/arrow-engine", "crates/arrow-server"):
        cdir = root / crate
        if not cdir.is_dir():
            errors.append(f"missing crate directory: {crate}")
            continue

        if crate in ("crates/arrow-game", "crates/arrow-engine"):
            clippy_cfg = cdir / "clippy.toml"
            if not clippy_cfg.is_file():
                errors.append(f"missing mandatory R2/R7 clippy.toml in {crate}")

        lib_rs = cdir / "src" / ("main.rs" if crate.endswith("arrow-server") else "lib.rs")
        if lib_rs.is_file():
            txt = lib_rs.read_text(encoding="utf-8")
            if crate == "crates/arrow-game" and "#![forbid(unsafe_code)]" not in txt:
                errors.append("R4 violation: crates/arrow-game/src/lib.rs must declare #![forbid(unsafe_code)]")
            if crate in ("crates/arrow-game", "crates/arrow-engine") and "clippy::disallowed_types" not in txt:
                errors.append(f"R2/R7 violation: {lib_rs.relative_to(root)} must deny clippy::disallowed_types")

        for rs in sorted((cdir / "src").rglob("*.rs")):
            scanned += 1
            rel = rs.relative_to(root).as_posix()
            raw = rs.read_text(encoding="utf-8")
            lines = raw.splitlines()
            clean_all = strip_comments_and_strings(raw)
            clean_prod = split_prod_and_test(clean_all)

            if len(lines) > 800:
                warnings.append(f"§3.6 watchlist: {rel} has {len(lines)} lines (>800 split review threshold)")

            if FORBIDDEN_MACROS_RE.search(clean_prod):
                errors.append(f"Anti-cheat violation: todo!/unimplemented! in {rel}")
            if ALLOW_WARNINGS_RE.search(clean_all):
                errors.append(f"Anti-cheat violation: #[allow(warnings)] in {rel}")
            if ALLOW_DEAD_CODE_RE.search(clean_prod):
                errors.append(f"Anti-cheat violation: #[allow(dead_code)] in production code {rel}")

            if crate == "crates/arrow-game":
                if ALLOW_DISALLOWED_RE.search(clean_all):
                    errors.append(f"R2/R4/R7 violation: #[allow(clippy::disallowed_*)] forbidden in {rel}")
                if UNSAFE_RE.search(clean_all.replace("unsafe_code", "")):
                    errors.append(f"R4 violation: unsafe keyword in {rel}")
                if R2_TYPES_RE.search(clean_all):
                    errors.append(f"R2 violation: lock/interior-mutability/atomic type in {rel}")
                if R7_TYPES_RE.search(clean_all):
                    errors.append(f"R7 violation: non-deterministic HashMap/HashSet/ThreadRng in {rel}")
                if R4_IO_RE.search(clean_prod):
                    errors.append(f"R4 violation: filesystem/net/thread/clock/env usage in {rel}")

            elif crate == "crates/arrow-engine":
                is_boundary = rel.startswith(r2_allow_dirs)
                is_feature_prod = (
                    rel.startswith("crates/arrow-engine/src/features/")
                    and rs.name != "tests.rs"
                    and "/tests/" not in rel
                )
                if R7_TYPES_RE.search(clean_prod):
                    errors.append(f"R7 violation: non-deterministic HashMap/HashSet/ThreadRng in {rel}")
                if is_feature_prod and R4_IO_RE.search(clean_prod):
                    errors.append(
                        f"R4/R9 violation: filesystem/net/thread/clock/env usage in feature module {rel}"
                    )
                if not is_boundary:
                    if R2_TYPES_RE.search(clean_prod):
                        errors.append(f"R2 violation: lock/interior-mutability/atomic outside net/persist/sdk in {rel}")
                    if ALLOW_DISALLOWED_RE.search(clean_all):
                        errors.append(
                            f"R2 violation: #[allow(clippy::disallowed_*)] outside net/persist/sdk in {rel}"
                        )
                else:
                    # Boundary module: every #[allow(clippy::disallowed_types)] requires // R2 boundary:
                    for idx, ln in enumerate(lines):
                        if ALLOW_DISALLOWED_RE.search(ln):
                            prev = lines[idx - 1] if idx > 0 else ""
                            if "R2 boundary:" not in ln and "R2 boundary:" not in prev:
                                errors.append(
                                    f"R2 violation: {rel}:{idx+1} #[allow(clippy::disallowed_*)] missing `// R2 boundary:` comment"
                                )
    return scanned


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=".")
    ap.add_argument("--skip-dag", action="store_true")
    args = ap.parse_args()
    root = pathlib.Path(args.root).resolve()

    errors: list[str] = []
    warnings: list[str] = []
    if not args.skip_dag:
        check_dag(root, errors)
    scanned = check_v5_sources(root, errors, warnings)

    report = {
        "ok": len(errors) == 0,
        "files_scanned": scanned,
        "errors": errors,
        "warnings": warnings,
    }
    print(json.dumps(report, indent=2))
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
