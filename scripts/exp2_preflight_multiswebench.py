#!/usr/bin/env python3
"""
Exp2 Bare-Metal Oracle Pre-Flight for Multi-SWE-bench (Pure-Go).
Zero LLM API calls ($0.00 spend). Zero Docker images pulled (docker_images_pulled = 0).

Reads downloaded Multi-SWE-bench Go JSONL datasets from scratch, filters for genuine
multi-file Go issues (>= 2 non-test .go files in fix_patch, >= 1 _test.go in test_patch),
and runs strict bare-metal Oracle Pre-Flight using local Go toolchain:
  1. Anti-leak worktree via `git archive <base_commit>` + fresh `git init` (HEAD count == 1).
  2. Clean base_commit passes `go test <target_pkgs>`.
  3. Base + hidden test_patch FAILS `go test <target_pkgs>` (captures failing F2P test names).
  4. Base + gold fix_patch + hidden test_patch PASSES 100% `go test <target_pkgs>`.

Writes verified N=12 manifest to results/v040/final/exp2_task_manifest.json.
"""

from __future__ import annotations

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import time
from pathlib import Path
from typing import Any

SCRATCH_ROOT = Path(
    r"C:\Users\Samael\.gemini\antigravity-cli\brain\f834e32c-0c96-4260-b831-22c85a57914d\scratch\multiswebench"
)
MIRRORS_DIR = SCRATCH_ROOT / "mirrors"
PATCHES_DIR = SCRATCH_ROOT / "patches"
WORKTREES_DIR = SCRATCH_ROOT / "preflight_worktrees"
MANIFEST_PATH = Path(r"D:\aevitern\results\v040\final\exp2_task_manifest.json")
GO_BIN = r"C:\Program Files\Go\bin\go.exe"

TARGET_N = 12
PER_REPO_CAP = {
    "grpc/grpc-go": 4,
    "zeromicro/go-zero": 4,
    "cli/cli": 12,
}
DATASETS = [
    ("grpc/grpc-go", SCRATCH_ROOT / "grpc__grpc-go_dataset.jsonl"),
    ("zeromicro/go-zero", SCRATCH_ROOT / "zeromicro__go-zero_dataset.jsonl"),
    ("cli/cli", SCRATCH_ROOT / "cli__cli_dataset.jsonl"),
]

DIFF_FILE_RE = re.compile(r"^diff --git a/(.+?) b/(.+?)$", re.M)
FAIL_TEST_RE = re.compile(r"^--- FAIL:\s+(\S+)", re.M)


def run_cmd(
    args: list[str],
    cwd: Path | None = None,
    timeout: int = 180,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        env=env,
    )


def extract_diff_files(patch: str) -> list[str]:
    return sorted({b for _, b in DIFF_FILE_RE.findall(patch)})


def build_problem_statement(obj: dict[str, Any]) -> str:
    issues = obj.get("resolved_issues") or []
    parts: list[str] = []
    for iss in issues:
        t = (iss.get("title") or "").strip()
        b = (iss.get("body") or "").strip()
        if t:
            parts.append(f"# {t}")
        if b:
            parts.append(b)
    if not parts:
        t = (obj.get("title") or "").strip()
        b = (obj.get("body") or "").strip()
        if t:
            parts.append(f"# {t}")
        if b:
            parts.append(b)
    text = "\n\n".join(parts).strip()
    if len(text) > 6000:
        text = text[:6000] + "\n...[truncated]"
    return text


def target_packages_from_tests(test_files: list[str]) -> list[str]:
    pkgs = set()
    for tf in test_files:
        if not tf.endswith("_test.go"):
            continue
        d = os.path.dirname(tf).replace("\\", "/")
        pkgs.add("." if not d else f"./{d}")
    return sorted(pkgs)


def materialize_anti_leak_worktree(mirror: Path, base_commit: str, dest: Path) -> bool:
    if dest.exists():
        shutil.rmtree(dest, ignore_errors=True)
    dest.mkdir(parents=True, exist_ok=True)

    # Verify commit exists in bare mirror
    chk = run_cmd(["git", "--git-dir", str(mirror), "cat-file", "-e", f"{base_commit}^{{commit}}"])
    if chk.returncode != 0:
        return False

    # Export clean tree via git archive (no .git history!)
    proc = subprocess.run(
        ["git", "--git-dir", str(mirror), "archive", "--format=tar", base_commit],
        capture_output=True,
        timeout=120,
    )
    if proc.returncode != 0:
        return False

    with tarfile.open(fileobj=io.BytesIO(proc.stdout), mode="r:") as tf:
        tf.extractall(path=dest)

    # Initialize fresh single-commit git repo
    for cmd in [
        ["git", "init", "-q"],
        ["git", "config", "user.email", "preflight@aevitern.local"],
        ["git", "config", "user.name", "Aevitern Preflight"],
        ["git", "config", "core.autocrlf", "false"],
        ["git", "add", "-A"],
        ["git", "commit", "-q", "-m", "base"],
    ]:
        r = run_cmd(cmd, cwd=dest, timeout=120)
        if r.returncode != 0:
            return False

    rev = run_cmd(["git", "rev-list", "--count", "HEAD"], cwd=dest)
    return rev.returncode == 0 and rev.stdout.strip() == "1"


def preflight_candidate(
    repo_name: str,
    mirror: Path,
    obj: dict[str, Any],
) -> dict[str, Any] | None:
    instance_id = obj["instance_id"]
    base_commit = obj.get("base", {}).get("sha", "")
    fix_patch = obj.get("fix_patch", "")
    test_patch = obj.get("test_patch", "")

    if not base_commit or not fix_patch or not test_patch:
        return None

    fix_files = extract_diff_files(fix_patch)
    non_test_go = [f for f in fix_files if f.endswith(".go") and not f.endswith("_test.go")]
    if len(non_test_go) < 2 or len(non_test_go) > 8:
        return None

    # Skip if fix_patch modifies go.mod/go.sum (keeps dependency graph fixed)
    if any(f in ("go.mod", "go.sum") for f in fix_files):
        return None

    test_files = extract_diff_files(test_patch)
    target_pkgs = target_packages_from_tests(test_files)
    if not target_pkgs or len(target_pkgs) > 4:
        return None

    print(f"\n[preflight] Testing {instance_id} ({repo_name}, {len(non_test_go)} go files, pkgs={target_pkgs})...", flush=True)

    # Save hidden patches outside workspace
    inst_patch_dir = PATCHES_DIR / instance_id
    inst_patch_dir.mkdir(parents=True, exist_ok=True)
    hidden_test_path = inst_patch_dir / "hidden_test.patch"
    gold_fix_path = inst_patch_dir / "gold_fix.patch"
    hidden_test_path.write_text(test_patch, encoding="utf-8", newline="\n")
    gold_fix_path.write_text(fix_patch, encoding="utf-8", newline="\n")

    worktree = WORKTREES_DIR / instance_id
    t0 = time.time()
    if not materialize_anti_leak_worktree(mirror, base_commit, worktree):
        print(f"  [skip] failed to materialize anti-leak worktree for {instance_id}", flush=True)
        return None

    env = os.environ.copy()
    env["CGO_ENABLED"] = "0"

    try:
        # 1. Clean base_commit must compile and pass target_pkgs
        r_base = run_cmd([GO_BIN, "test", "-count=1", *target_pkgs], cwd=worktree, timeout=120, env=env)
        if r_base.returncode != 0:
            print(f"  [skip] clean base failed (rc={r_base.returncode}): {(r_base.stdout + r_base.stderr)[-300:].strip()}", flush=True)
            return None

        # 2. Apply hidden test_patch -> must FAIL
        r_apply_test = run_cmd(["git", "apply", "--ignore-whitespace", "--whitespace=nowarn", str(hidden_test_path)], cwd=worktree)
        if r_apply_test.returncode != 0:
            print(f"  [skip] test_patch failed to apply: {r_apply_test.stderr.strip()[:200]}", flush=True)
            return None

        r_f2p = run_cmd([GO_BIN, "test", "-v", "-count=1", *target_pkgs], cwd=worktree, timeout=120, env=env)
        if r_f2p.returncode == 0:
            print(f"  [skip] base + test_patch unexpectedly PASSED", flush=True)
            return None

        f2p_tests = sorted(set(FAIL_TEST_RE.findall(r_f2p.stdout + "\n" + r_f2p.stderr)))
        if not f2p_tests:
            # Compile-time failure on base+test_patch (e.g., new symbol introduced by fix_patch)
            f2p_tests = ["<compile_fail_on_base_with_test_patch>"]

        # 3. Apply gold fix_patch -> must PASS 100%
        r_apply_fix = run_cmd(["git", "apply", "--ignore-whitespace", "--whitespace=nowarn", str(gold_fix_path)], cwd=worktree)
        if r_apply_fix.returncode != 0:
            print(f"  [skip] fix_patch failed to apply: {r_apply_fix.stderr.strip()[:200]}", flush=True)
            return None

        r_gold = run_cmd([GO_BIN, "test", "-count=1", *target_pkgs], cwd=worktree, timeout=120, env=env)
        if r_gold.returncode != 0:
            print(f"  [skip] gold fix + test_patch FAILED (rc={r_gold.returncode}): {(r_gold.stdout + r_gold.stderr)[-300:].strip()}", flush=True)
            return None

        elapsed = round(time.time() - t0, 1)
        print(f"  [PASS] {instance_id} verified in {elapsed}s! F2P={f2p_tests[:4]}", flush=True)

        pkg_str = " ".join(target_pkgs)
        return {
            "instance_id": instance_id,
            "repo": repo_name,
            "base_commit": base_commit,
            "problem_statement": build_problem_statement(obj),
            "gold_files_touched": non_test_go,
            "local_test_cmd": f"go test -count=1 {pkg_str}",
            "oracle_test_cmd": f"go test -v -count=1 {pkg_str}",
            "f2p_tests": f2p_tests,
            "anti_leak_verified": True,
            "base_clean_pass_verified": True,
            "base_f2p_verified": True,
            "gold_pass_verified": True,
            "mirror_path": str(mirror),
            "hidden_test_patch_path": str(hidden_test_path),
            "gold_patch_path": str(gold_fix_path),
        }
    except subprocess.TimeoutExpired:
        print(f"  [skip] timeout on {instance_id}", flush=True)
        return None
    finally:
        shutil.rmtree(worktree, ignore_errors=True)


def main() -> int:
    go_ver = run_cmd([GO_BIN, "version"]).stdout.strip()
    print(f"Go toolchain: {go_ver}", flush=True)

    verified: list[dict[str, Any]] = []
    per_repo_counts: dict[str, int] = {}

    for repo_name, jsonl_path in DATASETS:
        if len(verified) >= TARGET_N:
            break
        if not jsonl_path.exists():
            print(f"[warn] missing dataset: {jsonl_path}", flush=True)
            continue

        mirror = MIRRORS_DIR / f"{repo_name.replace('/', '__')}.git"
        if not mirror.exists():
            print(f"[warn] missing mirror: {mirror}", flush=True)
            continue

        cap = PER_REPO_CAP.get(repo_name, TARGET_N)
        rows: list[dict[str, Any]] = []
        with jsonl_path.open("r", encoding="utf-8") as f:
            for line in f:
                if not line.strip():
                    continue
                rows.append(json.loads(line))

        # Sort newest PRs first for best Go 1.26 compatibility
        rows.sort(key=lambda r: int(r.get("number") or 0), reverse=True)

        for obj in rows:
            if len(verified) >= TARGET_N or per_repo_counts.get(repo_name, 0) >= cap:
                break
            res = preflight_candidate(repo_name, mirror, obj)
            if res is not None:
                verified.append(res)
                per_repo_counts[repo_name] = per_repo_counts.get(repo_name, 0) + 1

    if len(verified) < TARGET_N:
        print(f"[ERROR] Only verified {len(verified)}/{TARGET_N} tasks.", file=sys.stderr)
        return 1

    manifest = {
        "benchmark": "ByteDance-Seed/Multi-SWE-bench (pure-Go)",
        "docker_images_pulled": 0,
        "go_version": go_ver,
        "n_tasks": len(verified),
        "per_repo_counts": per_repo_counts,
        "tasks": verified[:TARGET_N],
    }

    MANIFEST_PATH.parent.mkdir(parents=True, exist_ok=True)
    MANIFEST_PATH.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"\n[DONE] Wrote {len(verified)} verified tasks to {MANIFEST_PATH}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
