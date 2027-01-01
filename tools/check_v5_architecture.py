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
GAME_ACTIONS = (
    "mining",
    "combat",
    "flight",
    "movement",
    "drops",
    "container",
    "inventory",
    "command",
)
GAME_CROSS_ACTION_RE = re.compile(r"\bcrate::(" + "|".join(GAME_ACTIONS) + r")\b")
DISALLOWED_THREAD_RE = re.compile(
    r"\b(?:ThreadPoolBuilder|std::thread::(?:spawn|Builder)|thread::Builder)\b"
)
APPROVED_THREAD_OWNERS = frozenset({
    "crates/arrow-engine/src/engine.rs",
    "crates/arrow-engine/src/engine/world_wire.rs",
    "crates/arrow-engine/src/persist/worker.rs",
})
UNBOUNDED_RE = re.compile(r"\b(?:unbounded|unbounded_channel)\s*\(")
UNWRAP_RE = re.compile(r"\.unwrap\s*\(")
EXPECT_STR_RE = re.compile(r'\.expect\s*\(\s*"')
RESULT_STRING_RE = re.compile(r"Result\s*<[^;>{}]*,\s*String\s*>")
TOP_PUB_ITEM_RE = re.compile(
    r"^\s*pub(?:\([^)]*\))?\s+(?:async\s+)?(?:fn|struct|enum|trait|const|type)\s+([A-Za-z_][A-Za-z0-9_]*)"
)
USE_STMT_RE = re.compile(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+[^;]+;")
IDENT_RE = re.compile(r"\b[A-Za-z_][A-Za-z0-9_]*\b")

# Shrinking legacy baseline allowlists (ANY new site or count increase is a HARD ERROR).
LEGACY_RESULT_STRING_MAX: dict[str, int] = {
    "crates/arrow-engine/src/config_packets.rs": 1,
    "crates/arrow-engine/src/net/codec.rs": 2,
    "crates/arrow-engine/src/sdk/host.rs": 1,
}
LEGACY_EXPECT_STR_MAX: dict[str, int] = {
    "crates/arrow-engine/src/config.rs": 1,
    "crates/arrow-engine/src/engine/delivery/outbound.rs": 1,
    "crates/arrow-engine/src/engine/persistence/queue.rs": 3,
    "crates/arrow-engine/src/flow/post_commit.rs": 4,
    "crates/arrow-engine/src/net/inbox.rs": 2,
    "crates/arrow-engine/src/net/listener.rs": 1,
    "crates/arrow-engine/src/net/outbound_budget.rs": 3,
    "crates/arrow-engine/src/state/entity/store.rs": 2,
    "crates/arrow-engine/src/state/player.rs": 5,
    "crates/arrow-engine/src/state/world/background.rs": 5,
    "crates/arrow-engine/src/state/world/stager.rs": 3,
    "crates/arrow-engine/src/state/world/store.rs": 1,
    "crates/arrow-engine/src/tick/metrics.rs": 3,
    "crates/arrow-engine/src/tick/schedule.rs": 1,
    "crates/arrow-game/src/types/id.rs": 1,
    "crates/arrow-game/src/types/views.rs": 1,
}
# D-037 shrinking N3 wiring backlog: MUST shrink to 0 before N3 seal / N4 entry.
# Any NEW unwired production module NOT in this map is an immediate HARD ERROR.
N3_WIRING_BACKLOG: dict[str, str] = {}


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



# Per-file ceilings prevent new fatal conversions hiding behind unrelated
# deletions. Include constructors, pattern references and the ledger helper
# regardless of wrapping, whitespace, format! or to_string.
FAULT_SITE = re.compile(r"\b(?:InvariantFault|invariant)\s*\(")
LINE_EXEMPTION = re.compile(
    r"\b(?:allow|expect)\s*\([^)]*?\bclippy\s*::\s*too_many_lines\b", re.S
)
REVIEWED_LIMITS = {
    "crates/arrow-engine/src/engine/connections/admission.rs": (9, 0),
    "crates/arrow-engine/src/engine/container_tick.rs": (15, 0),
    "crates/arrow-engine/src/engine/delivery/container.rs": (1, 0),
    "crates/arrow-engine/src/engine/delivery/initial.rs": (0, 1),
    "crates/arrow-engine/src/engine/fault.rs": (3, 0),
    "crates/arrow-engine/src/engine/ingress/lifecycle.rs": (11, 0),
    "crates/arrow-engine/src/engine/ingress/play.rs": (2, 0),
    "crates/arrow-engine/src/engine/packets/actions.rs": (8, 0),
    "crates/arrow-engine/src/engine/packets/container.rs": (1, 1),
    "crates/arrow-engine/src/engine/packets/movement.rs": (1, 0),
    "crates/arrow-engine/src/engine/persistence/shutdown.rs": (6, 0),
    "crates/arrow-engine/src/engine/sdk.rs": (2, 0),
    "crates/arrow-engine/src/engine/tick/receipt_sink.rs": (13, 0),
    "crates/arrow-engine/src/engine/tick.rs": (16, 0),
    "crates/arrow-engine/src/engine.rs": (25, 0),
    "crates/arrow-engine/src/features/container/furnace.rs": (0, 1),
    "crates/arrow-engine/src/features/drops/tests.rs": (0, 1),
    "crates/arrow-engine/src/features/flight/tests.rs": (0, 1),
    "crates/arrow-engine/src/features/inventory/tests.rs": (0, 1),
    "crates/arrow-engine/src/features/mining/tests.rs": (0, 2),
    "crates/arrow-engine/src/features/movement/tests.rs": (0, 1),
    "crates/arrow-engine/src/flow/tests.rs": (0, 1),
    "crates/arrow-engine/src/net/tests.rs": (0, 1),
    "crates/arrow-engine/src/persist/region_store.rs": (0, 1),
    "crates/arrow-engine/src/state/player.rs": (0, 1),
    "crates/arrow-game/src/change/ops.rs": (0, 1),
    "crates/arrow-game/src/change/tests.rs": (0, 1),
    "crates/arrow-game/src/mining/tool_transform.rs": (0, 1),
    "crates/arrow-game/src/test_support/transaction.rs": (0, 1),
}


def check_readability(rel: str, clean: str, errors: list[str]) -> None:
    faults, exemptions = REVIEWED_LIMITS.get(rel, (0, 0))
    for name, pattern, ceiling in (
        ("InvariantFault", FAULT_SITE, faults),
        ("too_many_lines exemption", LINE_EXEMPTION, exemptions),
    ):
        count = len(pattern.findall(clean))
        if count > ceiling:
            errors.append(f"{rel}: {name} ratchet exceeded ({count} > {ceiling})")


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

            check_readability(rel, clean_all, errors)
            # Advisory thresholds reflect rustfmt's expanded signatures and
            # match arms. Clippy separately enforces the function budget.
            if len(lines) > 1200:
                warnings.append(f"§3.6 watchlist: {rel} has {len(lines)} lines (>1200 split review threshold)")
            is_test_only_file = (
                rs.name in ("tests.rs", "contract_tests.rs")
                or "/tests/" in rel
                or "/test_support/" in rel
            )
            if rs.name == "mod.rs" and len(lines) > 300:
                warnings.append(f"§3.6.5 watchlist: {rel} has {len(lines)} lines (mod.rs >300 threshold)")
            if (
                not is_test_only_file
                and len(lines) > 750
                and (
                    rel.startswith("crates/arrow-engine/src/flow/")
                    or rel.startswith("crates/arrow-engine/src/tick/")
                    or rel == "crates/arrow-game/src/change/transaction.rs"
                )
            ):
                warnings.append(f"§3.6.5 watchlist: {rel} has {len(lines)} lines (core runner >750 threshold)")

            if FORBIDDEN_MACROS_RE.search(clean_prod):
                errors.append(f"Anti-cheat violation: todo!/unimplemented! in {rel}")
            if ALLOW_WARNINGS_RE.search(clean_all):
                errors.append(f"Anti-cheat violation: #[allow(warnings)] in {rel}")
            if ALLOW_DEAD_CODE_RE.search(clean_prod):
                errors.append(f"Anti-cheat violation: #[allow(dead_code)] in production code {rel}")

            if not is_test_only_file:
                # §9.1 / §9.1.1 / D-032: zero production .unwrap(), unbounded channels (except // R9 lifecycle:),
                # and zero NEW bare Result<_, String> or .expect("...") sites.
                if UNWRAP_RE.search(clean_prod):
                    errors.append(f"§9.1.1/D-032 violation: production .unwrap() forbidden in {rel}")
                if UNBOUNDED_RE.search(clean_prod):
                    for idx, ln in enumerate(lines):
                        if UNBOUNDED_RE.search(strip_comments_and_strings(ln)):
                            prev = lines[idx - 1] if idx > 0 else ""
                            if "R9 lifecycle:" not in ln and "R9 lifecycle:" not in prev:
                                errors.append(
                                    f"§9.1/R9 violation: {rel}:{idx+1} unbounded channel without `// R9 lifecycle:`"
                                )
                res_str_count = len(RESULT_STRING_RE.findall(clean_prod))
                if res_str_count > LEGACY_RESULT_STRING_MAX.get(rel, 0):
                    errors.append(
                        f"§9.1.1 violation: bare Result<_, String> ({res_str_count} > allowed {LEGACY_RESULT_STRING_MAX.get(rel, 0)}) in {rel}"
                    )
                expect_str_count = len(EXPECT_STR_RE.findall(clean_prod))
                if expect_str_count > LEGACY_EXPECT_STR_MAX.get(rel, 0):
                    errors.append(
                        f"D-032 violation: production .expect(\"...\") ({expect_str_count} > allowed {LEGACY_EXPECT_STR_MAX.get(rel, 0)}) in {rel}"
                    )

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
                if not is_test_only_file:
                    parts = rel.split("/")
                    if len(parts) >= 4 and parts[3] in GAME_ACTIONS:
                        own_action = parts[3]
                        for m in GAME_CROSS_ACTION_RE.finditer(clean_prod):
                            if m.group(1) != own_action:
                                errors.append(
                                    f"§2.2 violation: arrow-game cross-action import crate::{m.group(1)} in {rel}"
                                )
                                break

            elif crate == "crates/arrow-engine":
                if not is_test_only_file and rel not in APPROVED_THREAD_OWNERS and DISALLOWED_THREAD_RE.search(clean_prod):
                    errors.append(
                        f"§9.2 violation: disallowed thread/pool creation outside approved owners in {rel}"
                    )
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


def _top_level_pub_symbols(clean_prod: str) -> set[str]:
    syms: set[str] = set()
    depth = 0
    for ln in clean_prod.splitlines():
        if depth == 0:
            m = TOP_PUB_ITEM_RE.match(ln)
            if m:
                syms.add(m.group(1))
        depth += ln.count("{") - ln.count("}")
    return syms


def check_production_reachability(root: pathlib.Path, errors: list[str]) -> dict[str, str]:
    """D-037 Production Reachability Gate from engine.rs + engine/**.

    Ensures every production module in arrow-engine/{features,persist,official}/ and
    arrow-game action/neighbor domains is transitively reachable in production code
    from engine/ (blocking pub-visibility dead-code bypass). Skipped on synthetic
    fixtures that do not contain crates/arrow-engine/src/engine.rs.
    """
    engine_entry = root / "crates/arrow-engine/src/engine.rs"
    if not engine_entry.is_file():
        return {}

    mods: dict[str, tuple[str, set[str], set[str]]] = {}
    for crate_name, base in (
        ("arrow_engine", root / "crates/arrow-engine/src"),
        ("arrow_game", root / "crates/arrow-game/src"),
    ):
        if not base.is_dir():
            continue
        for rs in sorted(base.rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            if rs.name in ("tests.rs", "contract_tests.rs") or "/tests/" in rel or "/test_support/" in rel:
                continue
            clean_prod = split_prod_and_test(strip_comments_and_strings(rs.read_text(encoding="utf-8")))
            syms = _top_level_pub_symbols(clean_prod)
            body_idents = set(IDENT_RE.findall(USE_STMT_RE.sub("", clean_prod))) - syms
            mods[rel] = (crate_name, syms, body_idents)

    reachable = {
        rel for rel in mods
        if rel == "crates/arrow-engine/src/engine.rs"
        or rel.startswith("crates/arrow-engine/src/engine/")
    }
    changed = True
    while changed:
        changed = False
        eng_used: set[str] = set()
        game_used: set[str] = set()
        for r in reachable:
            c_name, _, idents = mods[r]
            if c_name == "arrow_engine":
                eng_used |= idents
            else:
                game_used |= idents
        for rel, (c_name, syms, _) in mods.items():
            if rel in reachable or rel.endswith("/lib.rs") or not syms:
                continue
            # Respect crate DAG: arrow_engine targets can only be reached from arrow_engine;
            # arrow_game targets can be reached from arrow_engine OR arrow_game.
            callers = eng_used if c_name == "arrow_engine" else (eng_used | game_used)
            if syms & callers:
                reachable.add(rel)
                changed = True

    target_prefixes = (
        "crates/arrow-engine/src/features/",
        "crates/arrow-engine/src/persist/",
        "crates/arrow-engine/src/official/",
        "crates/arrow-game/src/container/",
        "crates/arrow-game/src/drops/",
        "crates/arrow-game/src/neighbor/",
        "crates/arrow-game/src/mining/",
        "crates/arrow-game/src/movement/",
        "crates/arrow-game/src/flight/",
        "crates/arrow-game/src/command/",
        "crates/arrow-game/src/inventory/",
        "crates/arrow-game/src/effects/",
    )
    active_backlog: dict[str, str] = {}
    for rel in sorted(mods):
        _, syms, _ = mods[rel]
        if not syms or not rel.startswith(target_prefixes):
            continue
        if rel not in reachable:
            if rel in N3_WIRING_BACKLOG:
                active_backlog[rel] = N3_WIRING_BACKLOG[rel]
            else:
                errors.append(
                    f"D-037 violation: unwired production module (0 reachable callers from engine/) in {rel}"
                )

    # Also track explicit entrypoint wiring hooks whose parent module is reachable via legacy paths
    # (so barrel modules like persist/worker.rs or official/loader.rs cannot hide unwired N3 entrypoints).
    eng_body_all: set[str] = set()
    for rel in reachable:
        if mods[rel][0] == "arrow_engine":
            eng_body_all |= mods[rel][2]
    # Note: crates/arrow-game/src/neighbor/mod.rs::expand_neighbors (MC-N3-58) is explicitly
    # deferred to N4 redstone flat neighbor pump per R-491; all N3 entrypoints are wired.
    entrypoint_hooks = (
        ("crates/arrow-engine/src/persist/region_store.rs::open_or_bootstrap_arw_v2", "open_or_bootstrap_arw_v2", "MC-N3-55D"),
        ("crates/arrow-engine/src/official/furnace.rs::OfficialSmeltingRecipe", "OfficialSmeltingRecipe", "MC-N3-56B"),
    )
    for key, sym, owner_task in entrypoint_hooks:
        if sym not in eng_body_all:
            active_backlog[key] = owner_task
    return active_backlog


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
    backlog = check_production_reachability(root, errors)

    report = {
        "ok": len(errors) == 0,
        "files_scanned": scanned,
        "errors": errors,
        "warnings": warnings,
        "n3_wiring_backlog_count": len(backlog),
        "n3_wiring_backlog": backlog,
    }
    print(json.dumps(report, indent=2))
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
