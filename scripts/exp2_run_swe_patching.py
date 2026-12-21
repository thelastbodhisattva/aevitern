#!/usr/bin/env python3
"""Experiment 2: Real External Autonomous Multi-File Patching Benchmark (N=12 paired tasks).

Strictly unconfounded paired evaluation invoking the compiled Rust binary
`target/release/evitern.exe solve`:
  - Arm A (v0.3.0 Cached Frontier): Frozen KV + local Stage-A + clean-context Stage-B
  - Arm B (v0.4.0 Routed Stack): jev-1.14 SystemOne -> deepseek-v4.1-flash FastPath +
                    local Stage-A/B -> FrontierEscalation strictly on Complex or local failure

Python ONLY prepares anti-leak git worktrees, invokes `target/release/evitern.exe solve`,
captures raw patches (including untracked files via `git add -N` before `git diff --no-color`),
parses the Rust per-turn JSONL trace, and runs the offline Go oracle.

All credentials are read strictly from os.environ (AEVITERN_LIVE_API_KEY).
"""
from __future__ import annotations

import argparse
import concurrent.futures
import itertools
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
MANIFEST_PATH = ROOT / "results" / "v040" / "final" / "exp2_task_manifest.json"
OUT_JSON_PATH = ROOT / "results" / "v040" / "final" / "live_exp2_swe_patching.json"
SANITY_OUT_JSON_PATH = ROOT / "results" / "v040" / "final" / "exp2_sanity_cli9938.json"
PATCHES_DIR = ROOT / "results" / "v040" / "final" / "exp2_patches"
TRACES_DIR = ROOT / "results" / "v040" / "final" / "exp2_traces"
EVITERN_BIN = ROOT / "target" / "release" / ("evitern.exe" if os.name == "nt" else "evitern")

FLASH_MODEL = "deepseek-v4.1-flash"
S1_MODEL = "jev-1.14"

# Counterfactual pricing (USD per 1M tokens)
FLASH_PRICE = {"input": 0.10, "cached_input": 0.01, "output": 0.30}
S1_PRICE = {"input": 0.05, "cached_input": 0.005, "output": 0.10}
SENSITIVITY_RATIOS = [5.0, 2.0, 12.0, 16.7]

MAX_TURNS = 48
TIMEOUT_S = 600.0
VERIFY_RESERVE_S = 90.0

PRINT_LOCK = threading.Lock()
CHECKPOINT_LOCK = threading.Lock()


def log(msg: str) -> None:
    with PRINT_LOCK:
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def sanitize_text(text: str, api_key: str) -> str:
    out = text
    if api_key:
        out = out.replace(api_key, "[REDACTED]")
    out = re.sub(r"oc_sk_[A-Za-z0-9_\-]+", "[REDACTED_KEY]", out)
    return out


def compute_counterfactual_usd(role: str, usage: dict[str, int], frontier_ratio: float = 5.0) -> float:
    if role == "s1":
        p = S1_PRICE
    elif role == "flash":
        p = FLASH_PRICE
    else:
        p = {
            "input": FLASH_PRICE["input"] * frontier_ratio,
            "cached_input": FLASH_PRICE["cached_input"] * frontier_ratio,
            "output": FLASH_PRICE["output"] * frontier_ratio,
        }
    prompt_tok = int(usage.get("prompt_tokens", 0))
    cached = int(usage.get("cached_tokens", 0))
    uncached = int(usage.get("uncached_tokens", max(0, prompt_tok - cached)))
    out_tok = int(usage.get("completion_tokens", 0))
    return (uncached * p["input"] + cached * p["cached_input"] + out_tok * p["output"]) / 1_000_000.0


# ---------------------------------------------------------------------------
# Anti-Leak Git Worktree Management & Raw Patch Capture
# ---------------------------------------------------------------------------

def create_clean_worktree(mirror_path: str, base_commit: str, tag: str) -> Path:
    tmp_dir = Path(tempfile.mkdtemp(prefix=f"exp2_{tag}_"))
    archive_cmd = ["git", "--git-dir", mirror_path, "archive", "--format=tar", base_commit]
    p1 = subprocess.Popen(archive_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    p2 = subprocess.Popen(
        ["tar", "-xf", "-", "-C", str(tmp_dir)],
        stdin=p1.stdout,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert p1.stdout is not None
    p1.stdout.close()
    _, err2 = p2.communicate(timeout=120)
    _, err1 = p1.communicate(timeout=120)
    if p1.returncode != 0 or p2.returncode != 0:
        shutil.rmtree(tmp_dir, ignore_errors=True)
        raise RuntimeError(
            f"git archive failed: p1={p1.returncode} {err1.decode(errors='replace')} "
            f"p2={p2.returncode} {err2.decode(errors='replace')}"
        )

    for cmd in [
        ["git", "init", "-q"],
        ["git", "config", "user.email", "bench@aevitern.local"],
        ["git", "config", "user.name", "bench"],
        ["git", "config", "core.autocrlf", "false"],
        ["git", "add", "-A"],
        ["git", "commit", "-q", "-m", "base"],
    ]:
        r = subprocess.run(cmd, cwd=tmp_dir, capture_output=True, text=True, timeout=60)
        if r.returncode != 0:
            shutil.rmtree(tmp_dir, ignore_errors=True)
            raise RuntimeError(f"git init step {cmd} failed: {r.stderr}")
    return tmp_dir


def capture_worktree_patch(worktree: Path) -> str:
    """Capture full patch including newly created untracked files via `git add -N`."""
    subprocess.run(
        ["git", "add", "-N", "."],
        cwd=worktree,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    r = subprocess.run(
        ["git", "diff", "--no-color"],
        cwd=worktree,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    return r.stdout


# ---------------------------------------------------------------------------
# Rust Binary Invocation & Per-Turn JSONL Trace Parsing
# ---------------------------------------------------------------------------

def parse_rust_trace(trace_path: Path) -> dict[str, Any]:
    """Parse per-turn JSONL trace emitted by `evitern solve --trace-jsonl`."""
    events: list[dict[str, Any]] = []
    if trace_path.exists():
        for line in trace_path.read_text(encoding="utf-8", errors="replace").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                continue

    turns = 0
    spills = 0
    prompt_tokens = 0
    cached_tokens = 0
    uncached_tokens = 0
    completion_tokens = 0
    warm_prompt_tokens = 0
    warm_cached_tokens = 0
    wire_bytes = 0
    user_agents: list[str] = []
    errors: list[str] = []

    final_route: str | None = None
    stop_reason: str | None = None
    escalated = False
    escalation_reason = "none"
    flash_passed_local = False
    stage_a_passed = False
    stage_a_reason = "not_run"
    stage_b_called = False
    stage_b_approved = False
    stage_b_verdict = "not_run"

    role_usages: list[tuple[str, dict[str, int]]] = []
    turn_idx_by_route: dict[str, int] = {}

    for ev in events:
        kind = str(ev.get("event") or "")
        ua = ev.get("user_agent")
        if isinstance(ua, str) and ua and ua not in user_agents:
            user_agents.append(ua)

        if kind == "turn":
            route = str(ev.get("route") or "Frontier")
            role = "flash" if route == "FlashFastPath" else "frontier"
            u = ev.get("usage") or {}
            pt = int(u.get("prompt_tokens") or u.get("input_tokens") or 0)
            ct = int(u.get("output_tokens") or u.get("completion_tokens") or 0)
            cached = int(u.get("cached_tokens") or u.get("cache_read_input_tokens") or 0)
            uncached = max(0, pt - cached)

            prompt_tokens += pt
            cached_tokens += cached
            uncached_tokens += uncached
            completion_tokens += ct
            turns += 1
            if "spills" in ev:
                spills = max(spills, int(ev["spills"]))

            turn_idx_by_route[route] = turn_idx_by_route.get(route, 0) + 1
            if turn_idx_by_route[route] >= 2:
                warm_prompt_tokens += pt
                warm_cached_tokens += cached

            role_usages.append((
                role,
                {
                    "prompt_tokens": pt,
                    "cached_tokens": cached,
                    "uncached_tokens": uncached,
                    "completion_tokens": ct,
                },
            ))
            if route == "FrontierEscalation":
                escalated = True

        elif kind == "summary":
            if "turns" in ev:
                turns = int(ev["turns"])
            if "spills" in ev:
                spills = int(ev["spills"])
            if ev.get("route"):
                final_route = str(ev["route"])
                if final_route == "FrontierEscalation":
                    escalated = True
            if ev.get("stop_reason"):
                stop_reason = str(ev["stop_reason"])

            sa = ev.get("stage_a")
            if isinstance(sa, dict):
                stage_a_passed = bool(sa.get("passed"))
                stage_a_reason = str(sa.get("reason") or ("ok" if stage_a_passed else "failed"))

            sb = ev.get("stage_b")
            if isinstance(sb, dict):
                stage_b_called = bool(sb.get("called"))
                stage_b_approved = bool(sb.get("approved"))
                stage_b_verdict = str(sb.get("state") or sb.get("verdict") or ("approved" if stage_b_approved else "rejected"))

            if final_route == "FlashFastPath" and stage_a_passed and (not stage_b_called or stage_b_approved):
                flash_passed_local = True

    costs: dict[str, float] = {}
    for ratio in SENSITIVITY_RATIOS:
        key = f"ratio_{ratio:g}x"
        costs[key] = round(
            sum(compute_counterfactual_usd(role, u, ratio) for role, u in role_usages),
            6,
        )

    return {
        "turns": turns,
        "spills": spills,
        "uncached_input": uncached_tokens,
        "cached_input": cached_tokens,
        "prompt_tokens": prompt_tokens,
        "output": completion_tokens,
        "warm_prompt_tokens": warm_prompt_tokens,
        "warm_cached_tokens": warm_cached_tokens,
        "warm_kv_hit_pct": round((warm_cached_tokens / warm_prompt_tokens) * 100.0, 2) if warm_prompt_tokens > 0 else 0.0,
        "kv_efficiency_pct": round((cached_tokens / prompt_tokens) * 100.0, 2) if prompt_tokens > 0 else 0.0,
        "wire_bytes": wire_bytes,
        "wire_kib": round(wire_bytes / 1024.0, 2),
        "actual_usd": 0.0,
        "counterfactual_usd_5x": costs["ratio_5x"],
        "counterfactual_usd_sensitivity": costs,
        "user_agents": user_agents,
        "route": final_route,
        "stop_reason": stop_reason,
        "escalated": escalated,
        "escalation_reason": escalation_reason,
        "flash_passed_local": flash_passed_local,
        "stage_a_passed": stage_a_passed,
        "stage_a_reason": stage_a_reason,
        "stage_b_called": stage_b_called,
        "stage_b_approved": stage_b_approved,
        "stage_b_verdict": stage_b_verdict,
        "errors": errors,
        "trace_events_count": len(events),
    }


def write_ephemeral_config(
    cfg_path: Path,
    frontier_model: str,
    reasoning_effort: str,
    flash_model: str = FLASH_MODEL,
) -> None:
    """Write an ephemeral TOML config referencing AEVITERN_LIVE_API_KEY by env var name only."""
    coord_forbids = "\nforbids_sampling_params = true" if "subq" in frontier_model.lower() else ""
    rev_forbids = "\nforbids_sampling_params = true" if "subq" in frontier_model.lower() else ""
    worker_forbids = "\nforbids_sampling_params = true" if "subq" in flash_model.lower() else ""
    s1_forbids = "\nforbids_sampling_params = true" if "subq" in S1_MODEL.lower() else ""

    toml_text = f"""[providers.opencode]
protocol = "open_ai_compatible"
base_url = "https://opencode.ai/inference/go/v1"
auth_mode = "api_key"
api_key_env = "AEVITERN_LIVE_API_KEY"
session_header = "x-opencode-session"

[providers.systemone]
protocol = "system_one"
base_url = "https://opencode.ai/inference/go/systemone/v1/systemone"
auth_mode = "api_key"
api_key_env = "AEVITERN_LIVE_API_KEY"
session_header = "x-opencode-session"

[roles.coordinator]
provider = "opencode"
model = "{frontier_model}"
effort = "{reasoning_effort}"{coord_forbids}

[roles.reviewer]
provider = "opencode"
model = "{frontier_model}"{rev_forbids}

[roles.worker]
provider = "opencode"
model = "{flash_model}"{worker_forbids}

[roles.system1]
provider = "systemone"
model = "{S1_MODEL}"{s1_forbids}
"""
    cfg_path.write_text(toml_text, encoding="utf-8")


def invoke_rust_solver(
    *,
    arm: str,
    frontier_model: str,
    task: dict[str, Any],
    api_key: str,
    run_tag: str,
    reasoning_effort: str = "high",
    flash_model: str = FLASH_MODEL,
) -> dict[str, Any]:
    """Prepare anti-leak worktree, invoke `evitern.exe solve`, capture patch, parse trace."""
    if not EVITERN_BIN.exists():
        raise FileNotFoundError(f"Compiled Rust binary not found: {EVITERN_BIN}")

    t0 = time.perf_counter()
    iid = task["instance_id"]
    worktree = create_clean_worktree(task["mirror_path"], task["base_commit"], run_tag)
    aux_dir = Path(tempfile.mkdtemp(prefix=f"exp2_aux_{run_tag}_"))
    TRACES_DIR.mkdir(parents=True, exist_ok=True)
    PATCHES_DIR.mkdir(parents=True, exist_ok=True)

    trace_path = TRACES_DIR / f"{run_tag}.jsonl"
    patch_path = PATCHES_DIR / f"{run_tag}.patch"
    cfg_path = aux_dir / "evitern.toml"
    db_path = aux_dir / "ledger.sqlite"

    try:
        write_ephemeral_config(cfg_path, frontier_model, reasoning_effort, flash_model=flash_model)
        prompt = (
            f"Repository: {task['repo']}\n"
            f"Instance: {iid}\n"
            f"Local test command: `{task['local_test_cmd']}`\n\n"
            f"Fix the following GitHub issue cleanly in idiomatic Go. "
            f"Run `{task['local_test_cmd']}` to verify your changes before finishing.\n"
            f"To inspect, edit, or test files, emit a ```codemode``` JavaScript block using: "
            f"tools.read_file({{path}}), tools.read_files_batch({{paths}}), "
            f"tools.write_file({{path, content}}), tools.run_cmd({{command, timeout_s}}), "
            f"and console.log(...).\n\n"
            f"Problem Statement:\n{task['problem_statement']}"
        )

        cmd = [
            str(EVITERN_BIN),
            "--config", str(cfg_path),
            "solve",
            "--repo", str(worktree),
            "--db", str(db_path),
            "--json",
            "--max-turns", str(MAX_TURNS),
            "--timeout-s", str(int(TIMEOUT_S)),
            "--verify-reserve-s", str(int(VERIFY_RESERVE_S)),
            "--test-cmd", task["local_test_cmd"],
            "--stage-b",
            "--trace-jsonl", str(trace_path),
            "--reasoning-effort", reasoning_effort,
            "--frontier-model", frontier_model,
            "--flash-model", flash_model,
        ]
        if arm == "arm_b":
            cmd.append("--route-v040")
        cmd.append(prompt)

        env = os.environ.copy()
        env["AEVITERN_LIVE_API_KEY"] = api_key

        proc = subprocess.run(
            cmd,
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=int(TIMEOUT_S) + 120,
        )

        diff = capture_worktree_patch(worktree)
        patch_path.write_text(diff, encoding="utf-8")

        parsed = parse_rust_trace(trace_path)
        if proc.returncode != 0:
            err_tail = sanitize_text((proc.stderr or proc.stdout or "")[-500:], api_key)
            parsed["errors"].append(f"evitern_rc_{proc.returncode}: {err_tail}")

        arm_label = "v0.3.0 Cached Frontier" if arm == "arm_a" else "v0.4.0 Routed Stack"
        return {
            "arm": arm,
            "arm_label": arm_label,
            "model": frontier_model,
            "reasoning_effort": reasoning_effort,
            "wall_s": round(time.perf_counter() - t0, 2),
            "evitern_rc": proc.returncode,
            "patch_bytes": len(diff.encode("utf-8")),
            "patch_path": str(patch_path.relative_to(ROOT).as_posix()),
            "trace_path": str(trace_path.relative_to(ROOT).as_posix()),
            **parsed,
        }
    finally:
        shutil.rmtree(worktree, ignore_errors=True)
        shutil.rmtree(aux_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# Offline Go Oracle (with pre-apply test file reset to HEAD)
# ---------------------------------------------------------------------------

def parse_patch_files(patch_text: str) -> list[str]:
    """Extract all relative file paths touched by a unified git diff."""
    files: list[str] = []
    seen: set[str] = set()
    for line in patch_text.splitlines():
        if line.startswith("diff --git "):
            m = re.match(r'^diff --git "?a/(.+?)"? "?b/(.+?)"?$', line)
            if m:
                for p in (m.group(1), m.group(2)):
                    if p and p not in seen:
                        seen.add(p)
                        files.append(p)
        elif line.startswith("+++ b/") or line.startswith("--- a/"):
            p = line[6:].strip().strip('"')
            if p and p != "/dev/null" and p not in seen:
                seen.add(p)
                files.append(p)
    return files


def parse_go_test_verbose(output: str, f2p_tests: list[str]) -> dict[str, Any]:
    """Parse `go test -v` output for exact F2P and P2P pass/fail counts."""
    passed_tests: set[str] = set()
    failed_tests: set[str] = set()
    for line in output.splitlines():
        m_pass = re.match(r"^\s*--- PASS:\s+(\S+)\s+\(", line)
        if m_pass:
            passed_tests.add(m_pass.group(1))
            continue
        m_fail = re.match(r"^\s*--- FAIL:\s+(\S+)\s+\(", line)
        if m_fail:
            failed_tests.add(m_fail.group(1))

    explicit_f2p = [t for t in f2p_tests if not t.startswith("<")]
    f2p_passed = [t for t in explicit_f2p if t in passed_tests]
    f2p_failed = [t for t in explicit_f2p if t not in passed_tests]

    explicit_f2p_set = set(explicit_f2p)
    p2p_passed = sorted(t for t in passed_tests if t not in explicit_f2p_set)
    p2p_failed = sorted(t for t in failed_tests if t not in explicit_f2p_set)

    return {
        "f2p_expected": explicit_f2p,
        "f2p_passed_count": len(f2p_passed),
        "f2p_total_count": len(explicit_f2p),
        "f2p_failed": f2p_failed,
        "p2p_passed_count": len(p2p_passed),
        "p2p_failed_count": len(p2p_failed),
        "p2p_failed": p2p_failed[:20],
    }


def grade_patch_hidden_oracle(task: dict[str, Any], patch_path: Path, tag: str) -> dict[str, Any]:
    patch_text = patch_path.read_text(encoding="utf-8", errors="replace") if patch_path.exists() else ""
    if not patch_text.strip():
        return {"oracle_pass": False, "oracle_reason": "empty_patch", "oracle_rc": -1}

    hidden_test_patch = Path(task["hidden_test_patch_path"])
    test_patch_text = hidden_test_patch.read_text(encoding="utf-8", errors="replace")
    test_files = parse_patch_files(test_patch_text)

    wt = create_clean_worktree(task["mirror_path"], task["base_commit"], f"grade_{tag}")
    try:
        # 1. Apply agent patch
        r1 = subprocess.run(
            ["git", "apply", "--ignore-whitespace", "--whitespace=nowarn", str(patch_path.resolve())],
            cwd=wt,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        if r1.returncode != 0:
            return {
                "oracle_pass": False,
                "oracle_reason": f"agent_patch_apply_failed: {r1.stderr[:200]}",
                "oracle_rc": r1.returncode,
            }

        # 2. Reset all files touched by hidden test_patch to HEAD before applying hidden tests
        #    so agent edits to test files never collide with hidden tests.
        reset_files: list[str] = []
        for rel in test_files:
            r_chk = subprocess.run(
                ["git", "checkout", "HEAD", "--", rel],
                cwd=wt,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
            )
            if r_chk.returncode == 0:
                reset_files.append(rel)
            else:
                # File did not exist at HEAD (new test file added by test_patch): remove if agent created it
                p = wt / rel
                if p.exists():
                    p.unlink()
                    reset_files.append(rel)

        # 3. Apply hidden test patch
        r2 = subprocess.run(
            ["git", "apply", "--ignore-whitespace", "--whitespace=nowarn", str(hidden_test_patch.resolve())],
            cwd=wt,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        if r2.returncode != 0:
            return {
                "oracle_pass": False,
                "oracle_reason": f"hidden_test_patch_apply_failed: {r2.stderr[:200]}",
                "oracle_rc": r2.returncode,
                "reset_test_files": reset_files,
            }

        # 4. Run oracle_test_cmd
        r3 = subprocess.run(
            task["oracle_test_cmd"],
            cwd=wt,
            shell=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=180,
        )
        combined_out = (r3.stdout or "") + "\n" + (r3.stderr or "")
        parsed_tests = parse_go_test_verbose(combined_out, task.get("f2p_tests") or [])
        return {
            "oracle_pass": r3.returncode == 0,
            "oracle_reason": "pass" if r3.returncode == 0 else f"test_failed_rc_{r3.returncode}",
            "oracle_rc": r3.returncode,
            "reset_test_files": reset_files,
            **parsed_tests,
        }
    except subprocess.TimeoutExpired:
        return {"oracle_pass": False, "oracle_reason": "oracle_timeout", "oracle_rc": -2}
    finally:
        shutil.rmtree(wt, ignore_errors=True)


# ---------------------------------------------------------------------------
# Exact Statistics: Paired Bootstrap (10,000 draws) & Exact Sign-Flip p-value
# ---------------------------------------------------------------------------

def paired_bootstrap_ci(
    vals_a: list[float],
    vals_b: list[float],
    stat_fn: Any,
    n_draws: int = 10000,
    seed: int = 42,
) -> dict[str, float]:
    rng = random.Random(seed)
    n = len(vals_a)
    if n == 0:
        return {"point": 0.0, "ci95_low": 0.0, "ci95_high": 0.0}
    point = float(stat_fn(vals_a, vals_b))
    samples: list[float] = []
    for _ in range(n_draws):
        idxs = [rng.randrange(n) for _ in range(n)]
        sa = [vals_a[i] for i in idxs]
        sb = [vals_b[i] for i in idxs]
        samples.append(float(stat_fn(sa, sb)))
    samples.sort()
    lo = samples[int(0.025 * n_draws)]
    hi = samples[int(0.975 * n_draws)]
    return {"point": round(point, 6), "ci95_low": round(lo, 6), "ci95_high": round(hi, 6)}


def exact_sign_flip_pvalue(diffs: list[float]) -> float:
    n = len(diffs)
    if n == 0:
        return 1.0
    obs = abs(sum(diffs) / n)
    if obs == 0.0:
        return 1.0
    if n <= 16:
        total = 1 << n
        ge = 0
        for signs in itertools.product((-1.0, 1.0), repeat=n):
            val = abs(sum(s * d for s, d in zip(signs, diffs)) / n)
            if val >= obs - 1e-12:
                ge += 1
        return round(ge / total, 6)
    rng = random.Random(42)
    draws = 10000
    ge = 0
    for _ in range(draws):
        val = abs(sum((1.0 if rng.random() < 0.5 else -1.0) * d for d in diffs) / n)
        if val >= obs - 1e-12:
            ge += 1
    return round((ge + 1) / (draws + 1), 6)


def compute_summary_stats(task_rows: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(task_rows)
    if n == 0:
        return {}

    def pool_arm(arm_key: str) -> dict[str, Any]:
        arms = [r[arm_key] for r in task_rows]
        passes = sum(1 for a in arms if a.get("oracle_pass"))
        turns = sum(a["turns"] for a in arms)
        wall_s = sum(a["wall_s"] for a in arms)
        uncached = sum(a["uncached_input"] for a in arms)
        cached = sum(a["cached_input"] for a in arms)
        prompt = sum(a["prompt_tokens"] for a in arms)
        output = sum(a["output"] for a in arms)
        warm_p = sum(a["warm_prompt_tokens"] for a in arms)
        warm_c = sum(a["warm_cached_tokens"] for a in arms)
        spills = sum(a["spills"] for a in arms)
        wire = sum(a["wire_bytes"] for a in arms)
        cost_5x = sum(a["counterfactual_usd_5x"] for a in arms)
        sens: dict[str, float] = {}
        eta_sens: dict[str, float] = {}
        for ratio in SENSITIVITY_RATIOS:
            k = f"ratio_{ratio:g}x"
            c_tot = sum(a["counterfactual_usd_sensitivity"][k] for a in arms)
            sens[k] = round(c_tot, 6)
            eta_sens[k] = round(passes / c_tot, 4) if c_tot > 0 else 0.0
        return {
            "arm_label": "v0.3.0 Cached Frontier" if arm_key == "arm_a" else "v0.4.0 Routed Stack",
            "n_tasks": n,
            "oracle_passes": passes,
            "oracle_pass_rate": round(passes / n, 4),
            "total_turns": turns,
            "mean_turns": round(turns / n, 2),
            "total_wall_s": round(wall_s, 2),
            "mean_wall_s": round(wall_s / n, 2),
            "uncached_input": uncached,
            "cached_input": cached,
            "prompt_tokens": prompt,
            "output": output,
            "warm_kv_hit_pct": round((warm_c / warm_p) * 100.0, 2) if warm_p > 0 else 0.0,
            "kv_efficiency_pct": round((cached / prompt) * 100.0, 2) if prompt > 0 else 0.0,
            "spills": spills,
            "wire_bytes": wire,
            "wire_kib": round(wire / 1024.0, 2),
            "actual_usd": 0.0,
            "counterfactual_usd_5x": round(cost_5x, 6),
            "eta_cost_5x": round(passes / cost_5x, 4) if cost_5x > 0 else 0.0,
            "counterfactual_usd_sensitivity": sens,
            "eta_cost_sensitivity": eta_sens,
        }

    p_a = pool_arm("arm_a")
    p_b = pool_arm("arm_b")

    s1_simple = sum(1 for r in task_rows if r["arm_b"].get("S1_route") == "Simple")
    s1_complex = sum(1 for r in task_rows if r["arm_b"].get("S1_route") == "Complex")
    escalated_cnt = sum(1 for r in task_rows if r["arm_b"].get("escalated"))
    fp_fastpath = sum(
        1
        for r in task_rows
        if r["arm_b"].get("flash_passed_local") and not r["arm_b"].get("escalated") and not r["arm_b"].get("oracle_pass")
    )
    p_b["s1_simple_count"] = s1_simple
    p_b["s1_complex_count"] = s1_complex
    p_b["escalated_count"] = escalated_cnt
    p_b["false_positive_fastpath_count"] = fp_fastpath

    pass_a = [1.0 if r["arm_a"].get("oracle_pass") else 0.0 for r in task_rows]
    pass_b = [1.0 if r["arm_b"].get("oracle_pass") else 0.0 for r in task_rows]
    cost_a = [float(r["arm_a"]["counterfactual_usd_5x"]) for r in task_rows]
    cost_b = [float(r["arm_b"]["counterfactual_usd_5x"]) for r in task_rows]
    wire_a = [float(r["arm_a"]["wire_bytes"]) for r in task_rows]
    wire_b = [float(r["arm_b"]["wire_bytes"]) for r in task_rows]

    pass_delta_ci = paired_bootstrap_ci(pass_a, pass_b, lambda a, b: (sum(b) - sum(a)) / len(a))
    cost_delta_ci = paired_bootstrap_ci(cost_a, cost_b, lambda a, b: sum(b) - sum(a))
    cost_ratio_ci = paired_bootstrap_ci(cost_a, cost_b, lambda a, b: (sum(b) / sum(a)) if sum(a) > 0 else 0.0)
    wire_ratio_ci = paired_bootstrap_ci(wire_a, wire_b, lambda a, b: (sum(b) / sum(a)) if sum(a) > 0 else 0.0)

    rng = random.Random(42)
    eta_ratios: list[float] = []
    for _ in range(10000):
        idxs = [rng.randrange(n) for _ in range(n)]
        wa = sum(pass_a[i] for i in idxs)
        wb = sum(pass_b[i] for i in idxs)
        ca = sum(cost_a[i] for i in idxs)
        cb = sum(cost_b[i] for i in idxs)
        ea = (wa / ca) if ca > 0 else 0.0
        eb = (wb / cb) if cb > 0 else 0.0
        eta_ratios.append((eb / ea) if ea > 0 else 0.0)
    eta_ratios.sort()
    eta_ratio_pt = (p_b["eta_cost_5x"] / p_a["eta_cost_5x"]) if p_a["eta_cost_5x"] > 0 else 0.0

    stats = {
        "pass_rate_delta_b_minus_a": pass_delta_ci,
        "pass_rate_sign_flip_p": exact_sign_flip_pvalue([b - a for a, b in zip(pass_a, pass_b)]),
        "cost_5x_delta_b_minus_a": cost_delta_ci,
        "cost_5x_ratio_b_over_a": cost_ratio_ci,
        "cost_5x_sign_flip_p": exact_sign_flip_pvalue([b - a for a, b in zip(cost_a, cost_b)]),
        "wire_bytes_ratio_b_over_a": wire_ratio_ci,
        "eta_cost_5x_ratio_b_over_a": {
            "point": round(eta_ratio_pt, 4),
            "ci95_low": round(eta_ratios[250], 4),
            "ci95_high": round(eta_ratios[9750], 4),
        },
    }

    return {"arm_a": p_a, "arm_b": p_b, "paired_stats": stats}


def save_checkpoint(frontier_model: str, task_rows: list[dict[str, Any]]) -> None:
    OUT_JSON_PATH.parent.mkdir(parents=True, exist_ok=True)
    ordered = sorted(task_rows, key=lambda r: r["task_index"])
    payload = {
        "experiment": "Exp2 Real External Autonomous Multi-File Patching Benchmark",
        "benchmark": "ByteDance-Seed/Multi-SWE-bench (pure-Go)",
        "arm_a_label": "v0.3.0 Cached Frontier",
        "arm_b_label": "v0.4.0 Routed Stack",
        "n_tasks_completed": len(ordered),
        "budgets": {
            "max_turns": MAX_TURNS,
            "timeout_s": TIMEOUT_S,
            "verify_reserve_s": VERIFY_RESERVE_S,
        },
        "models": {
            "frontier_locked": frontier_model,
            "flash": FLASH_MODEL,
            "systemone": S1_MODEL,
        },
        "summary": compute_summary_stats(ordered),
        "tasks": ordered,
    }
    with CHECKPOINT_LOCK:
        OUT_JSON_PATH.write_text(json.dumps(payload, indent=2), encoding="utf-8")


# ---------------------------------------------------------------------------
# Sanity Gate Mode (--sanity-only cli__cli-9938)
# ---------------------------------------------------------------------------

def run_sanity_only(
    instance_id: str,
    api_key: str,
    two_model_only: bool = False,
    skip_muse: bool = False,
) -> int:
    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    tasks = [t for t in manifest["tasks"] if t["instance_id"] == instance_id]
    if not tasks:
        print(f"ERROR: instance_id {instance_id} not found in manifest.", file=sys.stderr)
        return 2
    task = tasks[0]
    flash_model = "subq-savant-1.4-free" if two_model_only else FLASH_MODEL

    log(f"=== Exp2 Single-Task Live Sanity Gate: {instance_id} (two_model_only={two_model_only}, skip_muse={skip_muse}, flash={flash_model}) ===")

    # Run 1: Arm A (v0.3.0 Cached Frontier) with muse-ember-1.1 (reasoning_effort="high")
    if skip_muse:
        log("[Run 1/3] SKIPPED muse-ember-1.1 (--skip-muse: confirmed HTTP 429 weekly limit #231)")
        r1: dict[str, Any] = {
            "arm": "arm_a",
            "arm_label": "v0.3.0 Cached Frontier",
            "model": "muse-ember-1.1",
            "skipped": True,
            "skip_reason": "confirmed HTTP 429 weekly limit (#231)",
            "oracle_pass": False,
            "patch_bytes": 0,
            "wall_s": 0.0,
        }
    else:
        log(f"[Run 1/3] Arm A (v0.3.0 Cached Frontier) | muse-ember-1.1 | reasoning_effort=high")
        r1 = invoke_rust_solver(
            arm="arm_a",
            frontier_model="muse-ember-1.1",
            task=task,
            api_key=api_key,
            run_tag=f"sanity_{instance_id}_armA_muse",
            reasoning_effort="high",
            flash_model=flash_model,
        )
        r1.update(grade_patch_hidden_oracle(task, ROOT / r1["patch_path"], f"sanity_{instance_id}_muse"))
        log(f"  Run 1 done: oracle_pass={r1['oracle_pass']} ({r1['oracle_reason']}) patch={r1['patch_bytes']}B turns={r1['turns']} spills={r1['spills']} wall={r1['wall_s']}s")

    # Run 2: Arm A (v0.3.0 Cached Frontier) with subq-savant-1.4-free (reasoning_effort="high")
    log(f"[Run 2/3] Arm A (v0.3.0 Cached Frontier) | subq-savant-1.4-free | reasoning_effort=high")
    r2 = invoke_rust_solver(
        arm="arm_a",
        frontier_model="subq-savant-1.4-free",
        task=task,
        api_key=api_key,
        run_tag=f"sanity_{instance_id}_armA_subq",
        reasoning_effort="high",
        flash_model=flash_model,
    )
    r2.update(grade_patch_hidden_oracle(task, ROOT / r2["patch_path"], f"sanity_{instance_id}_subq"))
    log(f"  Run 2 done: oracle_pass={r2['oracle_pass']} ({r2['oracle_reason']}) patch={r2['patch_bytes']}B turns={r2['turns']} spills={r2['spills']} wall={r2['wall_s']}s")

    # Pick winning Frontier from Runs 1-2
    if skip_muse:
        winner = "subq-savant-1.4-free"
    elif r1["oracle_pass"] and not r2["oracle_pass"]:
        winner = "muse-ember-1.1"
    elif r2["oracle_pass"] and not r1["oracle_pass"]:
        winner = "subq-savant-1.4-free"
    elif r1["oracle_pass"] and r2["oracle_pass"]:
        winner = "muse-ember-1.1" if r1["wall_s"] <= r2["wall_s"] else "subq-savant-1.4-free"
    else:
        winner = "muse-ember-1.1" if r1["patch_bytes"] >= r2["patch_bytes"] else "subq-savant-1.4-free"
    log(f"  Winning Frontier from Runs 1-2: {winner}")

    # Run 3: Arm B (v0.4.0 Routed Stack) with winning Frontier
    log(f"[Run 3/3] Arm B (v0.4.0 Routed Stack) | {S1_MODEL} + {flash_model} + {winner}")
    r3 = invoke_rust_solver(
        arm="arm_b",
        frontier_model=winner,
        task=task,
        api_key=api_key,
        run_tag=f"sanity_{instance_id}_armB",
        reasoning_effort="high",
        flash_model=flash_model,
    )
    r3.update(grade_patch_hidden_oracle(task, ROOT / r3["patch_path"], f"sanity_{instance_id}_armB"))
    log(f"  Run 3 done: oracle_pass={r3['oracle_pass']} ({r3['oracle_reason']}) patch={r3['patch_bytes']}B turns={r3['turns']} spills={r3['spills']} wall={r3['wall_s']}s")

    out = {
        "gate": "exp2_single_task_sanity",
        "instance_id": instance_id,
        "repo": task["repo"],
        "base_commit": task["base_commit"],
        "two_model_only": two_model_only,
        "skip_muse": skip_muse,
        "flash_model": flash_model,
        "winning_frontier_model": winner,
        "runs": {
            "run1_arm_a_muse_ember_1_1": r1,
            "run2_arm_a_subq_savant_1_4_free": r2,
            "run3_arm_b_routed_stack": r3,
        },
    }
    SANITY_OUT_JSON_PATH.parent.mkdir(parents=True, exist_ok=True)
    SANITY_OUT_JSON_PATH.write_text(json.dumps(out, indent=2), encoding="utf-8")
    log(f"Sanity gate results written to {SANITY_OUT_JSON_PATH}")
    return 0


def run_paired_task(
    idx: int,
    task: dict[str, Any],
    api_key: str,
    frontier_model: str,
    flash_model: str = FLASH_MODEL,
) -> dict[str, Any]:
    iid = task["instance_id"]
    log(f"[{idx+1}/12] Starting paired task {iid} ({task['repo']})...")

    res_a = invoke_rust_solver(
        arm="arm_a",
        frontier_model=frontier_model,
        task=task,
        api_key=api_key,
        run_tag=f"{iid}_arm_a",
        reasoning_effort="high",
        flash_model=flash_model,
    )
    log(f"  [{iid}] Arm A (v0.3.0 Cached Frontier) done: turns={res_a['turns']} wall={res_a['wall_s']}s stageA={res_a['stage_a_passed']} stageB={res_a['stage_b_approved']}")

    res_b = invoke_rust_solver(
        arm="arm_b",
        frontier_model=frontier_model,
        task=task,
        api_key=api_key,
        run_tag=f"{iid}_arm_b",
        reasoning_effort="high",
        flash_model=flash_model,
    )
    log(f"  [{iid}] Arm B (v0.4.0 Routed Stack) done: S1={res_b['S1_route']} esc={res_b['escalated']}({res_b['escalation_reason']}) turns={res_b['turns']} wall={res_b['wall_s']}s")

    grade_a = grade_patch_hidden_oracle(task, ROOT / res_a["patch_path"], f"{iid}_a")
    grade_b = grade_patch_hidden_oracle(task, ROOT / res_b["patch_path"], f"{iid}_b")
    res_a.update(grade_a)
    res_b.update(grade_b)

    log(f"  [{iid}] ORACLE: Arm A={res_a['oracle_pass']} ({res_a['oracle_reason']}) | Arm B={res_b['oracle_pass']} ({res_b['oracle_reason']})")

    return {
        "task_index": idx,
        "instance_id": iid,
        "repo": task["repo"],
        "base_commit": task["base_commit"],
        "arm_a": res_a,
        "arm_b": res_b,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--regrade-patch", nargs=2, metavar=("INSTANCE_ID", "PATCH_PATH"), help="Offline $0.00 re-grade of an existing patch")
    parser.add_argument("--sanity-only", metavar="INSTANCE_ID", help="Run 3-run single-task live sanity gate on one instance_id")
    parser.add_argument("--frontier-model", default="muse-ember-1.1", help="Locked Frontier model for full sweep")
    parser.add_argument("--concurrency", type=int, default=2, help="Number of tasks to run concurrently (default 2)")
    parser.add_argument("--resume", action="store_true", help="Resume from existing checkpoint if present")
    parser.add_argument("--two-model-only", action="store_true", help="Default flash_model to subq-savant-1.4-free so zero deepseek-v4.1-flash calls are made")
    parser.add_argument("--skip-muse", action="store_true", help="Skip muse-ember-1.1 run due to confirmed HTTP 429 weekly limit (#231)")
    args = parser.parse_args()

    if args.regrade_patch:
        iid, patch_str = args.regrade_patch
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        tasks = [t for t in manifest["tasks"] if t["instance_id"] == iid]
        if not tasks:
            print(f"ERROR: instance_id {iid} not found in manifest.", file=sys.stderr)
            return 2
        res = grade_patch_hidden_oracle(tasks[0], Path(patch_str), f"regrade_{iid}")
        print(json.dumps(res, indent=2))
        return 0

    api_key = os.environ.get("AEVITERN_LIVE_API_KEY", "").strip()
    if not api_key:
        print("ERROR: AEVITERN_LIVE_API_KEY environment variable is required.", file=sys.stderr)
        return 2

    if args.sanity_only:
        return run_sanity_only(
            args.sanity_only,
            api_key,
            two_model_only=args.two_model_only,
            skip_muse=args.skip_muse,
        )

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    tasks: list[dict[str, Any]] = manifest["tasks"]
    frontier_model = args.frontier_model
    flash_model = "subq-savant-1.4-free" if args.two_model_only else FLASH_MODEL

    completed_rows: list[dict[str, Any]] = []
    completed_ids: set[str] = set()
    if args.resume and OUT_JSON_PATH.exists():
        prev = json.loads(OUT_JSON_PATH.read_text(encoding="utf-8"))
        for row in prev.get("tasks", []):
            completed_rows.append(row)
            completed_ids.add(row["instance_id"])
        log(f"Resuming: {len(completed_ids)} tasks already completed.")

    pending = [(i, t) for i, t in enumerate(tasks) if t["instance_id"] not in completed_ids]
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.concurrency)) as pool:
        futs = {
            pool.submit(run_paired_task, idx, task, api_key, frontier_model, flash_model): task["instance_id"]
            for idx, task in pending
        }
        for fut in concurrent.futures.as_completed(futs):
            row = fut.result()
            completed_rows.append(row)
            save_checkpoint(frontier_model, completed_rows)

    save_checkpoint(frontier_model, completed_rows)
    log(f"Done. Wrote {OUT_JSON_PATH}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
