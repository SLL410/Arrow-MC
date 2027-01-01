#!/usr/bin/env python3
"""Arrow v5 Pre-Integration Mechanical Preflight & Auto-Bounce Gate (§10.2).

Runs fast, LLM-free mechanical validation BEFORE multi-patch integration builds:
  1. Verifies patch cleanliness (`git apply --check --whitespace=error`), protected-path
     isolation, and D-028 small-batch size advisory (`> 200 KiB`).
  2. Runs hardened `tools/check_v5_architecture.py --root <worktree>`.
  3. Maps touched files to ONLY the minimal affected Cargo crates and runs:
       - `cargo clippy --locked -p <affected> --all-targets -- -D warnings`
       - Server-free T1 `cargo test --locked -p arrow-game --lib` (when `arrow-game` touched)
       - Optional `--with-tests` targeted `--lib` / `--test <name>` runs for affected crates.
  4. Uses a caller-supplied persistent slot-private `CARGO_TARGET_DIR` (D-029) so incremental
     checks finish in ~10-40s instead of 15-minute cold rebuilds, with zero cross-worker `.d`
     contamination.
  5. Tracks identical bounce signatures in `--state-file` and flags `escalate_coordinator=true`
     after 3 identical consecutive failures (§10.2 3-strike guard). Has ZERO merge authority.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import time

PROTECTED_PREFIXES = (
    "Cargo.toml",
    "Cargo.lock",
    "abi/",
    "tools/",
    "GEMINI.md",
    "docs/",
    ".githooks/",
)
PROTECTED_BASENAMES = ("clippy.toml",)

CRATE_PREFIX_MAP = (
    ("crates/arrow-protocol/", "arrow-protocol"),
    ("crates/arrow-world/", "arrow-world"),
    ("crates/arrow-sdk/", "arrow-sdk"),
    ("crates/arrow-game/", "arrow-game"),
    ("crates/arrow-engine/", "arrow-engine"),
    ("crates/arrow-server/", "arrow-server"),
    ("verify/v5-contracts/", "v5-contracts"),
)

# Downstream crates that must also compile-check when an upstream crate changes.
DOWNSTREAM_MAP = {
    "arrow-protocol": ["arrow-world", "arrow-engine", "v5-contracts"],
    "arrow-world": ["arrow-game", "arrow-engine"],
    "arrow-sdk": ["arrow-engine"],
    "arrow-game": ["arrow-engine"],
    "arrow-engine": ["arrow-server", "v5-contracts"],
    "arrow-server": [],
    "v5-contracts": [],
}

DIFF_PATH_RE = re.compile(r"^\+\+\+ b/(.+)$", re.MULTILINE)
DIFF_DEL_RE = re.compile(r"^--- a/(.+)$", re.MULTILINE)
SMALL_BATCH_BYTES = 200 * 1024


def extract_patch_paths(patch_text: str) -> list[str]:
    paths: set[str] = set()
    for regex in (DIFF_PATH_RE, DIFF_DEL_RE):
        for m in regex.finditer(patch_text):
            p = m.group(1).strip()
            if p and p != "/dev/null":
                paths.add(p)
    return sorted(paths)


def is_protected(path: str) -> bool:
    norm = path.replace("\\", "/")
    if norm.startswith(PROTECTED_PREFIXES) or norm in PROTECTED_PREFIXES:
        return True
    return pathlib.PurePosixPath(norm).name in PROTECTED_BASENAMES


def map_affected_crates(paths: list[str], include_downstream: bool) -> list[str]:
    direct: list[str] = []
    for p in paths:
        norm = p.replace("\\", "/")
        for prefix, crate in CRATE_PREFIX_MAP:
            if norm.startswith(prefix) and crate not in direct:
                direct.append(crate)
    if not include_downstream:
        return direct
    ordered: list[str] = []
    for c in direct:
        if c not in ordered:
            ordered.append(c)
        for ds in DOWNSTREAM_MAP.get(c, ()):
            if ds not in ordered:
                ordered.append(ds)
    return ordered


def run_cmd(
    argv: list[str],
    cwd: pathlib.Path,
    env: dict[str, str],
) -> tuple[int, str, float]:
    t0 = time.monotonic()
    proc = subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    dt = round(time.monotonic() - t0, 2)
    return proc.returncode, proc.stdout, dt


def update_strikes(
    state_file: pathlib.Path | None,
    task_id: str,
    ok: bool,
    error_sig: str,
) -> tuple[int, bool]:
    if state_file is None:
        return (0 if ok else 1, False)
    data: dict[str, dict[str, object]] = {}
    if state_file.is_file():
        try:
            data = json.loads(state_file.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            data = {}
    if ok:
        data.pop(task_id, None)
        strikes = 0
    else:
        prev = data.get(task_id, {})
        if prev.get("sig") == error_sig:
            strikes = int(prev.get("count", 0)) + 1
        else:
            strikes = 1
        data[task_id] = {"sig": error_sig, "count": strikes}
    state_file.parent.mkdir(parents=True, exist_ok=True)
    state_file.write_text(json.dumps(data, indent=2), encoding="utf-8")
    return strikes, strikes >= 3


def main() -> int:
    ap = argparse.ArgumentParser(description="Arrow v5 pre-integration mechanical preflight (§10.2)")
    ap.add_argument("--worktree", default=".", help="Clean isolated git worktree root")
    ap.add_argument("--patch", action="append", default=[], help="Unified diff patch file(s) to check/apply")
    ap.add_argument("--apply-in-worktree", action="store_true", help="Apply patches into --worktree before checks")
    ap.add_argument("--allow-protected", action="store_true", help="Allow protected zone paths (Coordinator only)")
    ap.add_argument("--include-downstream", action="store_true", help="Also Clippy-check direct downstream crates")
    ap.add_argument("--with-tests", action="store_true", help="Also run affected crate --lib / integration test targets")
    ap.add_argument("--skip-cargo", action="store_true", help="Run git/scope/arch checks only (no Cargo)")
    ap.add_argument("--target-dir", default="", help="Dedicated persistent CARGO_TARGET_DIR for warm builds (D-029)")
    ap.add_argument("--task-id", default="preflight", help="Task ID for 3-strike bounce tracking")
    ap.add_argument("--state-file", default="", help="Optional JSON file tracking identical bounce strikes")
    args = ap.parse_args()

    t_start = time.monotonic()
    root = pathlib.Path(args.worktree).resolve()
    env = os.environ.copy()
    if args.target_dir:
        env["CARGO_TARGET_DIR"] = str(pathlib.Path(args.target_dir).resolve())

    stages: list[dict[str, object]] = []
    errors: list[str] = []
    advisories: list[str] = []
    touched_paths: list[str] = []
    total_patch_bytes = 0

    # 1. Patch inspection & git apply --check
    for patch_arg in args.patch:
        pp = pathlib.Path(patch_arg).resolve()
        if not pp.is_file():
            errors.append(f"missing patch file: {pp}")
            continue
        raw = pp.read_bytes()
        total_patch_bytes += len(raw)
        text = raw.decode("utf-8", errors="replace")
        p_paths = extract_patch_paths(text)
        for p in p_paths:
            if p not in touched_paths:
                touched_paths.append(p)
        if not args.allow_protected:
            bad = [p for p in p_paths if is_protected(p)]
            if bad:
                errors.append(f"protected-path violation in {pp.name}: {bad}")
        rc, out, dt = run_cmd(["git", "apply", "--check", "--whitespace=error", str(pp)], root, env)
        stages.append({"stage": f"git_apply_check:{pp.name}", "rc": rc, "sec": dt, "tail": out[-800:]})
        if rc != 0:
            errors.append(f"git apply --check failed for {pp.name}")
        elif args.apply_in_worktree:
            rc2, out2, dt2 = run_cmd(["git", "apply", "--whitespace=error", str(pp)], root, env)
            stages.append({"stage": f"git_apply:{pp.name}", "rc": rc2, "sec": dt2, "tail": out2[-800:]})
            if rc2 != 0:
                errors.append(f"git apply failed for {pp.name}")

    if total_patch_bytes > SMALL_BATCH_BYTES:
        advisories.append(
            f"D-028 small-batch advisory: combined patch size {total_patch_bytes}B exceeds {SMALL_BATCH_BYTES}B"
        )

    # If no --patch provided, inspect modified/untracked files in worktree
    if not args.patch:
        rc, out, dt = run_cmd(["git", "status", "--porcelain"], root, env)
        if rc == 0:
            for ln in out.splitlines():
                if len(ln) >= 4:
                    p = ln[3:].strip().split(" -> ")[-1]
                    if p not in touched_paths:
                        touched_paths.append(p)
        if not args.allow_protected:
            bad = [p for p in touched_paths if is_protected(p)]
            if bad:
                errors.append(f"protected-path violation in worktree: {bad}")

    # 2. Hardened architecture gate
    if not errors:
        gate_script = root / "tools" / "check_v5_architecture.py"
        if gate_script.is_file():
            rc, out, dt = run_cmd([sys.executable, str(gate_script), "--root", str(root)], root, env)
            stages.append({"stage": "check_v5_architecture", "rc": rc, "sec": dt, "tail": out[-1200:]})
            if rc != 0:
                errors.append("check_v5_architecture failed")

    # Enforce canonical formatting even if only a non-crate path changed.
    if not errors and not args.skip_cargo:
        rc, out, dt = run_cmd(["cargo", "fmt", "--all", "--", "--check"], root, env)
        stages.append({"stage": "cargo_fmt", "rc": rc, "sec": dt, "tail": out[-1200:]})
        if rc:
            errors.append("cargo fmt --all -- --check failed")

    # 3. Minimal changed-crate strict Clippy + T1
    affected = map_affected_crates(touched_paths, args.include_downstream)
    if not errors and not args.skip_cargo and affected:
        clippy_cmd = ["cargo", "clippy", "--locked"]
        for c in affected:
            clippy_cmd.extend(["-p", c])
        clippy_cmd.extend(["--all-targets", "--", "-D", "warnings"])
        rc, out, dt = run_cmd(clippy_cmd, root, env)
        stages.append({"stage": "cargo_clippy_affected", "crates": affected, "rc": rc, "sec": dt, "tail": out[-2000:]})
        if rc != 0:
            errors.append(f"cargo clippy failed for {affected}")

        # Always run fast server-free T1 when arrow-game changed
        if not errors and "arrow-game" in affected:
            rc, out, dt = run_cmd(["cargo", "test", "--locked", "-p", "arrow-game", "--lib"], root, env)
            stages.append({"stage": "t1_arrow_game", "rc": rc, "sec": dt, "tail": out[-1500:]})
            if rc != 0:
                errors.append("t1_arrow_game failed")

        # Optional targeted tests for other affected crates
        if not errors and args.with_tests:
            for c in affected:
                if c in ("arrow-game", "arrow-server", "v5-contracts"):
                    continue
                rc, out, dt = run_cmd(["cargo", "test", "--locked", "-p", c, "--lib"], root, env)
                stages.append({"stage": f"lib_test:{c}", "rc": rc, "sec": dt, "tail": out[-1500:]})
                if rc != 0:
                    errors.append(f"lib_test:{c} failed")
            if not errors and "v5-contracts" in affected:
                test_names = sorted({
                    pathlib.PurePosixPath(p).stem
                    for p in touched_paths
                    if p.startswith("verify/v5-contracts/tests/") and p.endswith(".rs")
                })
                for tn in test_names:
                    if tn == "t3_n1_n2_live":
                        continue  # T3 requires full server+probe R-344 build receipt
                    rc, out, dt = run_cmd(["cargo", "test", "--locked", "-p", "v5-contracts", "--test", tn], root, env)
                    stages.append({"stage": f"contract_test:{tn}", "rc": rc, "sec": dt, "tail": out[-1500:]})
                    if rc != 0:
                        errors.append(f"contract_test:{tn} failed")

    ok = len(errors) == 0
    sig_src = json.dumps({"errors": errors, "tails": [s.get("tail", "")[-300:] for s in stages if s.get("rc", 0) != 0]})
    error_sig = hashlib.sha256(sig_src.encode("utf-8")).hexdigest()[:16] if not ok else ""
    state_path = pathlib.Path(args.state_file) if args.state_file else None
    strikes, escalate = update_strikes(state_path, args.task_id, ok, error_sig)

    report = {
        "ok": ok,
        "bounce_needed": not ok,
        "strike_count": strikes,
        "escalate_coordinator": escalate,
        "error_signature": error_sig,
        "touched_paths": touched_paths,
        "affected_crates": affected,
        "advisories": advisories,
        "errors": errors,
        "stages": stages,
        "total_sec": round(time.monotonic() - t_start, 2),
    }
    print(json.dumps(report, indent=2))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
