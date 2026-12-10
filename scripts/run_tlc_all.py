#!/usr/bin/env python3
"""Runs TLC across all 6 aevitern TLA+ specifications at baseline and expanded finite bounds."""
import asyncio
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TLA_DIR = ROOT / "specs" / "tla"
TLC_JAR = Path.home() / "tools" / "tla2tools.jar"

SPECS = [
    (
        "DurableStepLedger",
        "SPECIFICATION Spec\nCONSTANTS\n  Calls = {c1, c2}\n  MaxReplays = 2\n  MaxWalCommits = 5\nINVARIANTS\n  TypeOK\n  NoDuplicateUnsafeEffect\n  UncertainNeverExecutesAgain\n  CasHeadBoundedByWal\n",
        "SPECIFICATION Spec\nCONSTANTS\n  Calls = {c1, c2, c3}\n  MaxReplays = 3\n  MaxWalCommits = 7\nINVARIANTS\n  TypeOK\n  NoDuplicateUnsafeEffect\n  UncertainNeverExecutesAgain\n  CasHeadBoundedByWal\n",
    ),
    (
        "OptChatSawtoothCache",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxTurns = 4\n  SoftWater = 2\n  HighWater = 4\n  LowWater = 2\n  LedgerCap = 2\nINVARIANTS\n  TypeOK\n  WorkingLedgerNeverLost\n  ZeroBlockingStalls\n  SawtoothBounded\n  EpochMonotonic\n",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxTurns = 7\n  SoftWater = 3\n  HighWater = 6\n  LowWater = 3\n  LedgerCap = 3\nINVARIANTS\n  TypeOK\n  WorkingLedgerNeverLost\n  ZeroBlockingStalls\n  SawtoothBounded\n  EpochMonotonic\n",
    ),
    (
        "SnapshotDreamSwap",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 3\n  MaxEntries = 3\nINVARIANTS\n  TypeOK\n  ZeroMidWindowPrefixMutations\n  AppendOnlyProvenance\n  FrozenVersionBounded\n  StagedOnlyAfterDream\n",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 5\n  MaxEntries = 6\nINVARIANTS\n  TypeOK\n  ZeroMidWindowPrefixMutations\n  AppendOnlyProvenance\n  FrozenVersionBounded\n  StagedOnlyAfterDream\n",
    ),
    (
        "StickyPoolGcd",
        "SPECIFICATION Spec\nCONSTANTS\n  SlotCount = 2\n  MaxEpoch = 2\n  MaxSamples = 5\nINVARIANTS\n  TypeOK\n  KeyAnchoredToEpoch\n  NoMidEpochFlapping\n  LockedRequiresSupermajority\n",
        "SPECIFICATION Spec\nCONSTANTS\n  SlotCount = 4\n  MaxEpoch = 3\n  MaxSamples = 8\nINVARIANTS\n  TypeOK\n  KeyAnchoredToEpoch\n  NoMidEpochFlapping\n  LockedRequiresSupermajority\n",
    ),
    (
        "WorkspaceOrchestration",
        "SPECIFICATION Spec\nCONSTANTS\n  Workers = {w1, w2}\n  Files = {f1, f2}\n  MaxHead = 2\nINVARIANTS\n  TypeOK\n  SingleFlightWarmup\n  ReadOnlyOnlyWhenWarm\n  DisjointActiveWriteSets\n",
        "SPECIFICATION Spec\nCONSTANTS\n  Workers = {w1, w2, w3}\n  Files = {f1, f2, f3}\n  MaxHead = 3\nINVARIANTS\n  TypeOK\n  SingleFlightWarmup\n  ReadOnlyOnlyWhenWarm\n  DisjointActiveWriteSets\n",
    ),
    (
        "TwoStageVerifierAndRoles",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxDepth = 1\n  MaxAttempts = 2\nINVARIANTS\n  TypeOK\n  ZeroFalseApprovals\n  StageBNeverRunsWithoutStageA\n  StageBNeverUsesBuilderProse\n  StrictDepthOneCap\n  ZeroOrphansOnTermination\n",
        "SPECIFICATION Spec\nCONSTANTS\n  MaxDepth = 1\n  MaxAttempts = 5\nINVARIANTS\n  TypeOK\n  ZeroFalseApprovals\n  StageBNeverRunsWithoutStageA\n  StageBNeverUsesBuilderProse\n  StrictDepthOneCap\n  ZeroOrphansOnTermination\n",
    ),
]


def run_tlc(spec_name: str, cfg_name: str, cfg_content: str, profile: str) -> dict:
    cfg_path = TLA_DIR / cfg_name
    cfg_path.write_text(cfg_content, encoding="utf-8")
    tla_path = TLA_DIR / f"{spec_name}.tla"
    meta_dir = Path("/tmp") / f"tlc_meta_{spec_name}_{profile}"
    cmd = [
        "java",
        "-XX:+UseParallelGC",
        "-cp",
        str(TLC_JAR),
        "tlc2.TLC",
        "-deadlock",
        "-workers",
        "auto",
        "-metadir",
        str(meta_dir),
        "-config",
        str(cfg_path),
        str(tla_path),
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, cwd=str(TLA_DIR))
    out = proc.stdout + "\n" + proc.stderr
    m_states = re.search(r"(\d+)\s+states generated,\s+(\d+)\s+distinct states found", out)
    m_depth = re.search(r"The depth of the complete state graph search is\s+(\d+)", out)
    no_error = "Model checking completed. No error has been found." in out
    generated = int(m_states.group(1)) if m_states else 0
    distinct = int(m_states.group(2)) if m_states else 0
    depth = int(m_depth.group(1)) if m_depth else 0
    # Extract compact bounds string
    bounds_lines = []
    in_const = False
    for line in cfg_content.splitlines():
        s = line.strip()
        if s == "CONSTANTS":
            in_const = True
            continue
        if s == "INVARIANTS":
            break
        if in_const and s:
            bounds_lines.append(s)
    return {
        "spec": spec_name,
        "profile": profile,
        "bounds": "; ".join(bounds_lines),
        "generated_states": generated,
        "distinct_states": distinct,
        "search_depth": depth,
        "violations": 0 if (proc.returncode == 0 and no_error) else 1,
        "passed": bool(proc.returncode == 0 and no_error),
        "raw_tail": "\n".join(out.splitlines()[-12:]) if not no_error else "OK",
    }


def main() -> int:
    records = []
    for name, base_cfg, exp_cfg in SPECS:
        records.append(run_tlc(name, f"{name}.cfg", base_cfg, "baseline"))
        records.append(run_tlc(name, f"{name}_expanded.cfg", exp_cfg, "expanded"))

    out_path = ROOT / "specs" / "tla" / "tlc-results.json"
    out_path.write_text(json.dumps(records, indent=2), encoding="utf-8")
    print(json.dumps(records, indent=2))
    all_ok = all(r["passed"] for r in records)
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
