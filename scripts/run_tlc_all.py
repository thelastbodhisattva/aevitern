#!/usr/bin/env python3
"""Runs TLC across all aevitern TLA+ specifications (core baseline/expanded + hardened)."""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TLA_DIR = ROOT / "specs" / "tla"


def find_tlc_jar() -> Path:
    env_jar = os.environ.get("TLC_JAR")
    if env_jar:
        p = Path(env_jar)
        if p.exists():
            return p
    candidates = [
        Path.home() / "tools" / "tla2tools.jar",
        Path.home() / ".local" / "tla" / "tla2tools.jar",
    ]
    for cand in candidates:
        if cand.exists():
            return cand
    raise FileNotFoundError(
        "tla2tools.jar not found in TLC_JAR, ~/tools/tla2tools.jar, or ~/.local/tla/tla2tools.jar"
    )


def find_java_bin() -> str:
    env_home = os.environ.get("JAVA_HOME")
    if env_home:
        cand = Path(env_home) / "bin" / ("java.exe" if os.name == "nt" else "java")
        if cand.exists():
            return str(cand)
    if os.name == "nt":
        for root in [
            Path(r"C:\Program Files\Eclipse Adoptium"),
            Path(r"C:\Program Files\Java"),
        ]:
            if root.exists():
                for jdk in sorted(root.glob("jdk*"), reverse=True):
                    cand = jdk / "bin" / "java.exe"
                    if cand.exists():
                        return str(cand)
    return "java"


TLC_JAR = find_tlc_jar()
JAVA_BIN = find_java_bin()

# (spec_name, [(profile, cfg_name, cfg_content), ...])
SPECS = [
    (
        "DurableStepLedger",
        [
            (
                "baseline",
                "DurableStepLedger.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Calls = {c1, c2}\n  MaxReplays = 2\n  MaxWalCommits = 5\nINVARIANTS\n  TypeOK\n  NoDuplicateUnsafeEffect\n  UncertainNeverExecutesAgain\n  CasHeadBoundedByWal\n",
            ),
            (
                "expanded",
                "DurableStepLedger_expanded.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Calls = {c1, c2, c3}\n  MaxReplays = 3\n  MaxWalCommits = 7\nINVARIANTS\n  TypeOK\n  NoDuplicateUnsafeEffect\n  UncertainNeverExecutesAgain\n  CasHeadBoundedByWal\n",
            ),
        ],
    ),
    (
        "SnapshotDreamSwap",
        [
            (
                "baseline",
                "SnapshotDreamSwap.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 3\n  MaxEntries = 3\nINVARIANTS\n  TypeOK\n  ZeroMidWindowPrefixMutations\n  AppendOnlyProvenance\n  FrozenVersionBounded\n  StagedOnlyAfterDream\n",
            ),
            (
                "expanded",
                "SnapshotDreamSwap_expanded.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 5\n  MaxEntries = 6\nINVARIANTS\n  TypeOK\n  ZeroMidWindowPrefixMutations\n  AppendOnlyProvenance\n  FrozenVersionBounded\n  StagedOnlyAfterDream\n",
            ),
        ],
    ),
    (
        "StickyPoolGcd",
        [
            (
                "baseline",
                "StickyPoolGcd.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  SlotCount = 2\n  MaxEpoch = 2\n  MaxSamples = 5\nINVARIANTS\n  TypeOK\n  KeyAnchoredToEpoch\n  NoMidEpochFlapping\n  LockedRequiresSupermajority\n",
            ),
            (
                "expanded",
                "StickyPoolGcd_expanded.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  SlotCount = 4\n  MaxEpoch = 3\n  MaxSamples = 8\nINVARIANTS\n  TypeOK\n  KeyAnchoredToEpoch\n  NoMidEpochFlapping\n  LockedRequiresSupermajority\n",
            ),
        ],
    ),
    (
        "WorkspaceOrchestration",
        [
            (
                "baseline",
                "WorkspaceOrchestration.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Workers = {w1, w2}\n  Files = {f1, f2}\n  MaxHead = 2\nINVARIANTS\n  TypeOK\n  SingleFlightWarmup\n  ReadOnlyOnlyWhenWarm\n  DisjointActiveWriteSets\n",
            ),
            (
                "expanded",
                "WorkspaceOrchestration_expanded.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Workers = {w1, w2, w3}\n  Files = {f1, f2, f3}\n  MaxHead = 3\nINVARIANTS\n  TypeOK\n  SingleFlightWarmup\n  ReadOnlyOnlyWhenWarm\n  DisjointActiveWriteSets\n",
            ),
        ],
    ),
    (
        "TwoStageVerifierAndRoles",
        [
            (
                "baseline",
                "TwoStageVerifierAndRoles.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxDepth = 1\n  MaxAttempts = 2\nINVARIANTS\n  TypeOK\n  ZeroFalseApprovals\n  StageBNeverRunsWithoutStageA\n  StageBNeverUsesBuilderProse\n  StrictDepthOneCap\n  ZeroOrphansOnTermination\n",
            ),
            (
                "expanded",
                "TwoStageVerifierAndRoles_expanded.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxDepth = 1\n  MaxAttempts = 5\nINVARIANTS\n  TypeOK\n  ZeroFalseApprovals\n  StageBNeverRunsWithoutStageA\n  StageBNeverUsesBuilderProse\n  StrictDepthOneCap\n  ZeroOrphansOnTermination\n",
            ),
        ],
    ),
    (
        "DurableStepLedgerHardened",
        [
            (
                "hardened",
                "DurableStepLedgerHardened.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Calls = {c1, c2}\n  MaxReplays = 3\n  MaxWalCommits = 5\nINVARIANTS\n  TypeOK\n  NoDuplicateUnsafeEffect\n  UncertainOnlyForUnsafe\n  PendingHasZeroExecutions\n  CasHeadBoundedByWal\n",
            ),
        ],
    ),
    (
        "PathConfinementAndLayerFs",
        [
            (
                "hardened",
                "PathConfinementAndLayerFs.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  Workers = {w1, w2}\n  CanonFiles = {f1, f2}\n  OutsideFiles = {ext1}\n  Allowlist = {f1}\n  MaxHead = 4\nINVARIANTS\n  TypeOK\n  NoSymlinkEscape\n  NoAllowlistEscape\n  ReadBeforeWriteHeld\n  Tier4CanonicalDisjointness\n",
            ),
        ],
    ),
    (
        "WindowFreezeAndEpochSync",
        [
            (
                "hardened",
                "WindowFreezeAndEpochSync.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 4\n  MaxClock = 6\n  Cooldown = 2\nINVARIANTS\n  TypeOK\n  ZeroMidWindowPrefixMutation\n  EpochLockstep\n  DreamCooldownPreserved\n",
            ),
        ],
    ),
    (
        "SseFramingAndProtocolGuard",
        [
            (
                "hardened",
                "SseFramingAndProtocolGuard.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxFrames = 4\n  MaxTurns = 3\n  Models = {m1, m2}\nINVARIANTS\n  TypeOK\n  NoDroppedFinalFrame\n  NoMultiTurnDuplication\n  NoCrossModelLeak\n  AnthropicBudgetStrictlyLessThanMax\n  NoForbiddenSamplingParams\n",
            ),
        ],
    ),
    (
        "IncrementalPrefixCache",
        [
            (
                "v030",
                "IncrementalPrefixCache.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxBlocks = 4\n  MaxBreakpoints = 4\n  MaxEpoch = 3\nINVARIANTS\n  TypeOK\n  MidstateMatchesFullPrefix\n  BreakpointsStrictlyMonotonic\n  BreakpointsWithinBounds\n  BreakpointsCapped\n  HeaderFrozenInEpoch\n",
            ),
        ],
    ),
    (
        "TuiEpochLockstep",
        [
            (
                "v030",
                "TuiEpochLockstep.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 3\n  MaxLines = 5\n  ViewportHeight = 2\n  MaxVer = 8\nINVARIANTS\n  TypeOK\n  AllEpochsInLockstep\n  ScrollWithinBounds\n  DirtyFlagNeverDropsMutation\n",
            ),
        ],
    ),
    (
        "AtomicTxPatchLifecycle",
        [
            (
                "wave3",
                "AtomicTxPatchLifecycle.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  Files = {"a", "b"}\n  MaxCommits = 3\nINVARIANTS\n  TypeOK\n  DiskCasParity\n',
            ),
        ],
    ),
    (
        "SessionEngineLockstep",
        [
            (
                "wave3",
                "SessionEngineLockstep.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 3\n  Calls = {"c1", "c2"}\nINVARIANTS\n  TypeOK\n  EpochLockstepInv\n  SingleExecUnsafeInv\n',
            ),
        ],
    ),
    (
        "PrefixSafeFoldingAndThinking",
        [
            (
                "wave3",
                "PrefixSafeFoldingAndThinking.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxTurns = 4\n  MaxEpoch = 3\nINVARIANTS\n  TypeOK\n  PrefixInvarianceInv\n  AllReasoningPreservedInv\n",
            ),
        ],
    ),
    (
        "OptChatShadowSawtooth",
        [
            (
                "optchat_v2",
                "OptChatShadowSawtooth.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  SoftWater = 3\n  HighWater = 5\n  KeepRecent = 2\n  MaxTurns = 6\n  MaxEpoch = 3\nINVARIANTS\n  TypeOK\n  PrefixFrozenDuringShadowInv\n  MonotonicEpochSwapInv\n  LosslessArchiveRecallInv\n",
            ),
        ],
    ),
    (
        "VerdictCacheSoundness",
        [
            (
                "baseline",
                "VerdictCacheSoundness.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  TreeHashes = {"h1", "h2"}\n  Cmds = {"c1", "c2"}\n  MaxEntries = 2\nINVARIANTS\n  TypeOK\n  NeverCacheZeroDigest\n  OnlyDeterministicPassCached\n  NoStaleVerdictServed\n  VariantTagSeparation\n  CacheBounded\n',
            ),
            (
                "expanded",
                "VerdictCacheSoundness_expanded.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  TreeHashes = {"h1", "h2", "h3"}\n  Cmds = {"c1", "c2"}\n  MaxEntries = 3\nINVARIANTS\n  TypeOK\n  NeverCacheZeroDigest\n  OnlyDeterministicPassCached\n  NoStaleVerdictServed\n  VariantTagSeparation\n  CacheBounded\n',
            ),
        ],
    ),
    (
        "CasDiskTwoPhaseCommitAndRewind",
        [
            (
                "v120",
                "CasDiskTwoPhaseCommitAndRewind.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  Files = {"a", "b"}\n  Sessions = {"s1", "s2"}\n  MaxCommits = 3\nINVARIANTS\n  TypeOK\n  DiskCasParity\n  SessionScopedRewindContinuity\n  HunkSelectionRespectsDeletes\n',
            ),
        ],
    ),
    (
        "MultiClientSessionAndCancellation",
        [
            (
                "v120",
                "MultiClientSessionAndCancellation.cfg",
                "SPECIFICATION Spec\nCONSTANTS\n  MaxEpoch = 3\n  MaxTurns = 3\nINVARIANTS\n  TypeOK\n  ResumeEpochRealignment\n  NoCompactWhileInFlight\n  CancelPreemptsInFlightPrompt\n  TranscriptToolCallAnswerBijection\n",
            ),
        ],
    ),
    (
        "WireProtocolSecurityAndCacheKeySoundness",
        [
            (
                "v120",
                "WireProtocolSecurityAndCacheKeySoundness.cfg",
                'SPECIFICATION Spec\nCONSTANTS\n  Repos = {"r1", "r2"}\n  Heads = {"c1", "c2"}\n  Cmds = {"t1"}\n  Protocols = {"chat", "resp", "anth", "gem"}\nINVARIANTS\n  TypeOK\n  ZeroUnscrubbedWireLeak\n  NonEmptyCacheControlBlocks\n  NoCrossCommitOrCrossRepoVerdictCollision\n',
            ),
        ],
    ),
]


def run_tlc(spec_name: str, cfg_name: str, cfg_content: str, profile: str) -> dict:
    cfg_path = TLA_DIR / cfg_name
    cfg_path.write_text(cfg_content, encoding="utf-8")
    tla_path = TLA_DIR / f"{spec_name}.tla"
    meta_dir = Path(tempfile.gettempdir()) / f"tlc_meta_{spec_name}_{profile}"
    cmd = [
        JAVA_BIN,
        "-Xmx512m",
        "-XX:+UseSerialGC",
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
    parser = argparse.ArgumentParser(description="Run TLC across all aevitern TLA+ specs.")
    parser.add_argument(
        "--output",
        type=Path,
        default=ROOT / "specs" / "tla" / "tlc-results.json",
        help="Path to write JSON results.",
    )
    args = parser.parse_args()

    records = []
    for name, profiles in SPECS:
        for profile, cfg_name, cfg_content in profiles:
            records.append(run_tlc(name, cfg_name, cfg_content, profile))

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(records, indent=2), encoding="utf-8")
    if args.output.resolve() != (ROOT / "specs" / "tla" / "tlc-results.json").resolve():
        (ROOT / "specs" / "tla" / "tlc-results.json").write_text(
            json.dumps(records, indent=2), encoding="utf-8"
        )
    print(json.dumps(records, indent=2))
    all_ok = all(r["passed"] for r in records)
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
