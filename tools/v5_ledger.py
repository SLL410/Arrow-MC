#!/usr/bin/env python3
"""Arrow-MC v5 2-Track Numeric Obligation Ledger (D-033).

Reads the Protected Zone catalog (`roadmap/obligations_v5.json`, 1,844 active
obligations: Track 1 [N2-N4] = 866 vanilla + 260 MC 26.3 packets = 1,126;
Track 2 [N5] = 718 SDK v2) and computes domain-level T1/T2/T3 verified_dev
counts strictly from real passing `cargo test` logs and coordinator-owned
or verify/-owned claim mappings.

Rules (D-033):
- Zero manual self-checks: an obligation counts as verified_dev ONLY if every
  test listed in its claim entry appears as `test <name> ... ok` in supplied
  test logs (or in `--verify-claims` mode checks that claimed test functions
  exist in `verify/v5-contracts/tests/` or `crates/`).
- Zero dev-time `compile_error!` locks during N2-N4.
- Official T4 (`verified_live`) is harvested ONCE at N5 source freeze.
"""
from __future__ import annotations

import argparse
import collections
import json
import pathlib
import re
import sys
from typing import Any

PASS_RE = re.compile(r"^test\s+([^\s]+)\s+\.\.\.\s+ok\s*$")
START_RE = re.compile(r"^test\s+([^\s]+)\s+\.\.\.(?:\s+(.*))?$")
TERMINAL_OUTCOME_RE = re.compile(r"^(ok|FAILED|ignored)\s*$")
TIER_ORDER = {"T1": 1, "T2": 2, "T3": 3, "T4": 4}


def load_json(path: pathlib.Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def parse_passing_tests(log_paths: list[pathlib.Path]) -> set[str]:
    """Parse exact passing cargo-test names (single-line and serial `--nocapture` multiline)."""
    passed: set[str] = set()

    def record(full: str) -> None:
        passed.add(full)
        if "::" in full:
            passed.add(full.split("::")[-1])

    for lp in log_paths:
        if not lp.exists():
            raise FileNotFoundError(f"test log not found: {lp}")
        pending_serial: str | None = None
        for raw_line in lp.read_text(encoding="utf-8", errors="replace").splitlines():
            line = raw_line.strip()
            m_pass = PASS_RE.match(line)
            if m_pass:
                record(m_pass.group(1))
                pending_serial = None
                continue
            m_start = START_RE.match(line)
            if m_start:
                tail = (m_start.group(2) or "").strip()
                if tail in ("FAILED", "ignored") or tail.startswith("FAILED"):
                    pending_serial = None
                else:
                    # Serial `--nocapture` header (`test <name> ... <child stdout>`);
                    # wait for standalone `ok` without another test header intervening.
                    pending_serial = m_start.group(1)
                continue
            if line.startswith("test result:"):
                pending_serial = None
                continue
            m_term = TERMINAL_OUTCOME_RE.match(line)
            if m_term and pending_serial is not None:
                if m_term.group(1) == "ok":
                    record(pending_serial)
                pending_serial = None
    return passed


def compute_ledger(
    root: pathlib.Path,
    log_paths: list[pathlib.Path],
    claims_path: pathlib.Path | None = None,
    verify_claims: bool = False,
) -> dict[str, Any]:
    catalog_path = root / "roadmap" / "obligations_v5.json"
    catalog = load_json(catalog_path)
    items: list[dict[str, Any]] = catalog["items"]
    by_id = {item["id"]: item for item in items}

    cpath = claims_path or (root / "roadmap" / "v5_claims.json")
    claims_doc = load_json(cpath) if cpath.exists() else {"claims": []}
    claims = claims_doc.get("claims", [])

    passed_tests = parse_passing_tests(log_paths) if log_paths else set()
    source_cache: dict[str, str | None] = {}

    # Validate claim integrity (coordinator/verify owned only, valid IDs)
    errors: list[str] = []
    verified_tier: dict[str, str] = {}
    claimed_tier: dict[str, str] = {}

    for idx, claim in enumerate(claims):
        oid = claim.get("obligation_id")
        if oid not in by_id:
            errors.append(f"claim[{idx}]: unknown obligation_id '{oid}'")
            continue
        tier = claim.get("tier", "T2")
        if tier not in TIER_ORDER:
            errors.append(f"claim[{idx}]: invalid tier '{tier}' for {oid}")
            continue
        tests = claim.get("tests") or []
        if not isinstance(tests, list) or not tests:
            errors.append(f"claim[{idx}]: empty tests list for {oid}")
            continue
        source_file = claim.get("source", "")
        if not (source_file.startswith("verify/v5-contracts/") or source_file.startswith("crates/arrow-game/") or source_file.startswith("crates/arrow-engine/")):
            errors.append(f"claim[{idx}]: disallowed claim source '{source_file}' for {oid}")
            continue
        if verify_claims:
            if source_file not in source_cache:
                sp = root / source_file
                source_cache[source_file] = sp.read_text(encoding="utf-8") if sp.is_file() else None
            src_text = source_cache[source_file]
            if src_text is None:
                errors.append(f"claim[{idx}]: source file not found '{source_file}' for {oid}")
                continue
            missing_fn = False
            for tname in tests:
                leaf = tname.split("::")[-1]
                if not re.search(rf"\bfn\s+{re.escape(leaf)}\s*\(", src_text):
                    errors.append(f"claim[{idx}]: fn '{leaf}' not found in '{source_file}' for {oid}")
                    missing_fn = True
            if missing_fn:
                continue
        prev_c = claimed_tier.get(oid)
        if prev_c is None or TIER_ORDER[tier] > TIER_ORDER[prev_c]:
            claimed_tier[oid] = tier
        if log_paths and all(t in passed_tests for t in tests):
            prev_v = verified_tier.get(oid)
            if prev_v is None or TIER_ORDER[tier] > TIER_ORDER[prev_v]:
                verified_tier[oid] = tier

    tracks: dict[str, dict[str, Any]] = {
        "track1_vanilla": {"total": 0, "claimed": 0, "verified_dev": 0, "by_tier": collections.Counter(), "domains": {}},
        "track1_packet": {"total": 0, "claimed": 0, "verified_dev": 0, "by_tier": collections.Counter(), "domains": {}},
        "track2_sdk": {"total": 0, "claimed": 0, "verified_dev": 0, "by_tier": collections.Counter(), "domains": {}},
    }

    for item in items:
        tk = item["v5_track"]
        dom = item["domain"]
        oid = item["id"]
        trec = tracks[tk]
        trec["total"] += 1
        drec = trec["domains"].setdefault(dom, {"total": 0, "claimed": 0, "verified_dev": 0, "T1": 0, "T2": 0, "T3": 0})
        drec["total"] += 1
        if oid in claimed_tier:
            trec["claimed"] += 1
            drec["claimed"] += 1
        if oid in verified_tier:
            tier = verified_tier[oid]
            trec["verified_dev"] += 1
            trec["by_tier"][tier] += 1
            drec["verified_dev"] += 1
            if tier in ("T1", "T2", "T3"):
                drec[tier] += 1

    t1_total = tracks["track1_vanilla"]["total"] + tracks["track1_packet"]["total"]
    t1_claimed = tracks["track1_vanilla"]["claimed"] + tracks["track1_packet"]["claimed"]
    t1_verified = tracks["track1_vanilla"]["verified_dev"] + tracks["track1_packet"]["verified_dev"]
    t2_total = tracks["track2_sdk"]["total"]
    t2_claimed = tracks["track2_sdk"]["claimed"]
    t2_verified = tracks["track2_sdk"]["verified_dev"]

    for trec in tracks.values():
        trec["by_tier"] = dict(trec["by_tier"])

    return {
        "schema": "arrow-v5-ledger/v1",
        "protocol": catalog.get("protocol", 777),
        "minecraft": catalog.get("minecraft", "26.3"),
        "logs_supplied": [str(p) for p in log_paths],
        "passed_tests_parsed": len(passed_tests),
        "claim_errors": errors,
        "summary": {
            "total_obligations": len(items),
            "track1_total": t1_total,
            "track1_claimed": t1_claimed,
            "track1_verified_dev": t1_verified,
            "track1_vanilla_total": tracks["track1_vanilla"]["total"],
            "track1_vanilla_verified_dev": tracks["track1_vanilla"]["verified_dev"],
            "track1_packet_total": tracks["track1_packet"]["total"],
            "track1_packet_verified_dev": tracks["track1_packet"]["verified_dev"],
            "track2_sdk_total": t2_total,
            "track2_sdk_claimed": t2_claimed,
            "track2_sdk_verified_dev": t2_verified,
            "verified_live_t4": 0,
        },
        "tracks": tracks,
    }


def print_table(report: dict[str, Any], show_domains: bool) -> None:
    s = report["summary"]
    mode = "VERIFIED_DEV (from logs)" if report["logs_supplied"] else "CATALOG/CLAIMS ONLY (pass --log <file> to score verified_dev)"
    print(f"Arrow-MC v5 2-Track Numeric Obligation Ledger — MC {report['minecraft']} (Proto {report['protocol']})")
    print(f"Mode: {mode}")
    print("-" * 78)
    print(f"  Track 1 (N2-N4 Vanilla + Packets): {s['track1_verified_dev']:4d} / {s['track1_total']:4d} verified_dev  (claimed: {s['track1_claimed']})")
    print(f"    - Vanilla Core                 : {s['track1_vanilla_verified_dev']:4d} / {s['track1_vanilla_total']:4d}")
    print(f"    - MC 26.3 Packets              : {s['track1_packet_verified_dev']:4d} / {s['track1_packet_total']:4d}")
    print(f"  Track 2 (N5 SDK v2 Post-Vanilla) : {s['track2_sdk_verified_dev']:4d} / {s['track2_sdk_total']:4d} verified_dev  (claimed: {s['track2_sdk_claimed']})")
    print(f"  Total Active Obligations         : {s['track1_verified_dev'] + s['track2_sdk_verified_dev']:4d} / {s['total_obligations']:4d}")
    print(f"  Official T4 Release Proof (N5)   : {s['verified_live_t4']:4d} / {s['total_obligations']:4d} (harvested ONCE at N5 freeze)")
    if report["claim_errors"]:
        print(f"  CLAIM ERRORS ({len(report['claim_errors'])}):")
        for err in report["claim_errors"][:20]:
            print(f"    ! {err}")
    if show_domains:
        for tk in ("track1_vanilla", "track1_packet", "track2_sdk"):
            trec = report["tracks"][tk]
            print(f"\n[{tk}] ({trec['verified_dev']}/{trec['total']} verified_dev, {trec['claimed']} claimed)")
            for dom, d in sorted(trec["domains"].items(), key=lambda kv: (-kv[1]["total"], kv[0])):
                print(f"  {dom:28s} total={d['total']:4d}  claimed={d['claimed']:3d}  dev={d['verified_dev']:3d}  (T1={d['T1']} T2={d['T2']} T3={d['T3']})")


def main() -> int:
    ap = argparse.ArgumentParser(description="Arrow-MC v5 2-Track Numeric Obligation Ledger (D-033)")
    ap.add_argument("--root", type=pathlib.Path, default=pathlib.Path(__file__).resolve().parent.parent)
    ap.add_argument("--log", type=pathlib.Path, action="append", default=[], help="cargo test output log(s) for verified_dev scoring")
    ap.add_argument("--claims", type=pathlib.Path, default=None, help="override claims json path")
    ap.add_argument("--domains", action="store_true", help="print per-domain breakdown")
    ap.add_argument("--json", action="store_true", help="emit machine-readable JSON for Agent Bridge dashboard")
    ap.add_argument("--verify-claims", action="store_true", help="verify every claimed source file and fn definition exists")
    ap.add_argument("--strict", action="store_true", help="exit non-zero if any claim errors exist")
    args = ap.parse_args()

    report = compute_ledger(args.root, args.log, args.claims, verify_claims=args.verify_claims)
    if args.json:
        print(json.dumps(report, indent=2, ensure_ascii=False))
    else:
        print_table(report, show_domains=args.domains)
    if args.strict and report["claim_errors"]:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
