#!/usr/bin/env python3
"""Live Audited SHA-256 Wire-Traced SWE-Bench Pareto Benchmark for aevitern v0.7.0.

Invokes ONLY the compiled Rust binary `target/release/evitern.exe solve` against
`subq-savant-1.4-free` on the exact N=12 pre-flighted external ByteDance-Seed/Multi-SWE-bench
pure-Go tasks (`results/v040/final/exp2_task_manifest.json`, where archived v0.4.0 scored 0/12).

Paired Arms:
  - arm1_v070_single:     v0.7.0 single-trajectory (DSML + anchored tx_patch + LSP + SQLite call-graph + Stage-A non-empty-diff guard)
  - arm2_v070_treesearch: v0.7.0 shared-KV mid-trajectory tree search (--branches 3: shared recon trunk + K=3 orthogonal branches + 1 adversarial repro + KxM matrix + 1-turn warm Crossover Merge)

All API keys are read strictly from os.environ["AEVITERN_LIVE_API_KEY"] and NEVER written to disk.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import math
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
MANIFEST_PATH = ROOT / "results" / "v040" / "final" / "exp2_task_manifest.json"
OUT_DIR = ROOT / "results" / "v070" / "swe_pareto"
OUT_JSON = OUT_DIR / "live_v070_subq_swe_pareto.json"
TRACES_DIR = OUT_DIR / "traces"
PATCHES_DIR = OUT_DIR / "patches"
EVITERN_BIN = ROOT / "target" / "release" / ("evitern.exe" if os.name == "nt" else "evitern")

MODEL = "subq-savant-1.4-free"
BASE_URL = "https://opencode.ai/inference/go/v1"

# Counterfactual rate cards (USD per 1M tokens)
RATE_CARDS = {
    "open_weights_10x": {"uncached_in": 0.50, "cached_in": 0.05, "output": 2.00},
    "frontier_10x": {"uncached_in": 3.00, "cached_in": 0.30, "output": 15.00},
    "anthropic_1_25x_write": {"uncached_in": 3.75, "cached_in": 0.30, "output": 15.00},
}

PRINT_LOCK = threading.Lock()
SAVE_LOCK = threading.Lock()


def log(msg: str) -> None:
    with PRINT_LOCK:
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sanitize_text(text: str, api_key: str) -> str:
    out = text.replace(api_key, "[REDACTED]") if api_key else text
    return re.sub(r"oc_sk_[A-Za-z0-9_\-]+", "[REDACTED_KEY]", out)


def calc_card_usd(uncached: int, cached: int, output: int, card: dict[str, float]) -> float:
    return (
        uncached * card["uncached_in"]
        + cached * card["cached_in"]
        + output * card["output"]
    ) / 1_000_000.0


def create_clean_worktree(mirror_path: str, base_commit: str, tag: str) -> Path:
    tmp_dir = Path(tempfile.mkdtemp(prefix=f"v070_{tag}_"))
    p1 = subprocess.Popen(
        ["git", "--git-dir", mirror_path, "archive", "--format=tar", base_commit],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    p2 = subprocess.Popen(
        ["tar", "-xf", "-", "-C", str(tmp_dir)],
        stdin=p1.stdout,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert p1.stdout is not None
    p1.stdout.close()
    _, err2 = p2.communicate(timeout=120)
    p1.wait(timeout=120)
    err1 = p1.stderr.read() if p1.stderr else b""
    if p1.returncode != 0 or p2.returncode != 0:
        shutil.rmtree(tmp_dir, ignore_errors=True)
        raise RuntimeError(f"git archive failed: p1={p1.returncode} {err1!r} p2={p2.returncode} {err2!r}")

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
    subprocess.run(
        ["git", "add", "-N", "--", ".", ":(exclude).evitern"],
        cwd=worktree,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    r = subprocess.run(
        ["git", "diff", "--no-color", "--", ".", ":(exclude).evitern"],
        cwd=worktree,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    return r.stdout


def parse_patch_files(patch_text: str) -> list[str]:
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
    passed: set[str] = set()
    failed: set[str] = set()
    for line in output.splitlines():
        mp = re.match(r"^\s*--- PASS:\s+(\S+)\s+\(", line)
        if mp:
            passed.add(mp.group(1))
            continue
        mf = re.match(r"^\s*--- FAIL:\s+(\S+)\s+\(", line)
        if mf:
            failed.add(mf.group(1))
    explicit_f2p = [t for t in f2p_tests if not t.startswith("<")]
    f2p_pass = [t for t in explicit_f2p if t in passed]
    f2p_fail = [t for t in explicit_f2p if t not in passed]
    f2p_set = set(explicit_f2p)
    p2p_pass = sorted(t for t in passed if t not in f2p_set)
    p2p_fail = sorted(t for t in failed if t not in f2p_set)
    return {
        "f2p_passed_count": len(f2p_pass),
        "f2p_total_count": len(explicit_f2p),
        "f2p_failed": f2p_fail,
        "p2p_passed_count": len(p2p_pass),
        "p2p_failed_count": len(p2p_fail),
    }


def grade_patch_hidden_oracle(task: dict[str, Any], patch_path: Path, tag: str) -> dict[str, Any]:
    patch_text = patch_path.read_text(encoding="utf-8", errors="replace") if patch_path.exists() else ""
    if not patch_text.strip():
        return {"oracle_pass": False, "oracle_reason": "empty_patch", "oracle_rc": -1}

    hidden_patch = Path(task["hidden_test_patch_path"])
    test_files = parse_patch_files(hidden_patch.read_text(encoding="utf-8", errors="replace"))
    wt = create_clean_worktree(task["mirror_path"], task["base_commit"], f"grade_{tag}")
    try:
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
                "oracle_reason": f"patch_apply_failed: {(r1.stderr or r1.stdout)[:300]}",
                "oracle_rc": r1.returncode,
            }

        # Reset any files touched by hidden_test_patch back to HEAD (Multi-SWE-bench protocol)
        for tf in test_files:
            if (wt / tf).exists():
                chk = subprocess.run(["git", "checkout", "HEAD", "--", tf], cwd=wt, capture_output=True, text=True, timeout=30)
                if chk.returncode != 0:
                    try:
                        (wt / tf).unlink()
                    except OSError:
                        pass

        r2 = subprocess.run(
            ["git", "apply", "--ignore-whitespace", "--whitespace=nowarn", str(hidden_patch.resolve())],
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
                "oracle_reason": f"hidden_test_apply_failed: {(r2.stderr or r2.stdout)[:300]}",
                "oracle_rc": r2.returncode,
            }

        rt = subprocess.run(
            task["oracle_test_cmd"],
            cwd=wt,
            shell=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=240,
        )
        comb = (rt.stdout or "") + "\n" + (rt.stderr or "")
        parsed = parse_go_test_verbose(comb, task.get("f2p_tests", []))
        ok = rt.returncode == 0 and len(parsed["f2p_failed"]) == 0 and parsed["p2p_failed_count"] == 0
        return {
            "oracle_pass": ok,
            "oracle_reason": "pass" if ok else f"go_test_rc_{rt.returncode}",
            "oracle_rc": rt.returncode,
            **parsed,
        }
    except subprocess.TimeoutExpired:
        return {"oracle_pass": False, "oracle_reason": "oracle_timeout", "oracle_rc": -2}
    finally:
        shutil.rmtree(wt, ignore_errors=True)


def write_ephemeral_config(cfg_path: Path, effort: str) -> None:
    toml_text = f"""[providers.opencode]
protocol = "open_ai_compatible"
base_url = "{BASE_URL}"
auth_mode = "api_key"
api_key_env = "AEVITERN_LIVE_API_KEY"
session_header = "x-opencode-session"

[roles.coordinator]
provider = "opencode"
model = "{MODEL}"
effort = "{effort}"
forbids_sampling_params = true

[roles.worker]
provider = "opencode"
model = "{MODEL}"
effort = "{effort}"
forbids_sampling_params = true
"""
    cfg_path.write_text(toml_text, encoding="utf-8")


def parse_trace(trace_path: Path) -> dict[str, Any]:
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
    prompt_tok = 0
    cached_tok = 0
    uncached_tok = 0
    output_tok = 0
    warm_prompt_tok = 0
    warm_cached_tok = 0
    spills = 0
    user_agents: list[str] = []
    tool_counts: dict[str, int] = {}
    effort_stepdowns = 0
    adv_repro_accepted = False
    crossover_tried = False
    crossover_won = False
    stop_reason = None
    stage_a_passed = False
    resp_digests_count = 0

    for ev in events:
        kind = str(ev.get("event") or "")
        ua = ev.get("user_agent")
        if isinstance(ua, str) and ua and ua not in user_agents:
            user_agents.append(ua)

        if kind == "turn":
            u = ev.get("usage") or {}
            pt = int(u.get("prompt_tokens") or u.get("input_tokens") or 0)
            ct = int(u.get("output_tokens") or u.get("completion_tokens") or 0)
            cached = int(u.get("cached_tokens") or u.get("cache_read_input_tokens") or 0)
            uncached = max(0, pt - cached)
            prompt_tok += pt
            cached_tok += cached
            uncached_tok += uncached
            output_tok += ct
            turns += 1
            if turns >= 2:
                warm_prompt_tok += pt
                warm_cached_tok += cached
            if "spills" in ev:
                spills = max(spills, int(ev["spills"]))
            if ev.get("resp_sha256"):
                resp_digests_count += 1
            tcs = ev.get("tool_calls")
            if isinstance(tcs, list):
                for name in tcs:
                    s = str(name)
                    tool_counts[s] = tool_counts.get(s, 0) + 1
        elif kind == "effort_stepdown":
            effort_stepdowns += 1
        elif kind == "adversarial_repro":
            if ev.get("accepted"):
                adv_repro_accepted = True
        elif kind == "crossover_merge":
            crossover_tried = True
            if ev.get("won"):
                crossover_won = True
        elif kind == "summary":
            if ev.get("stop_reason"):
                stop_reason = str(ev["stop_reason"])
            if "spills" in ev:
                spills = max(spills, int(ev["spills"]))
            sa = ev.get("stage_a")
            if isinstance(sa, dict):
                stage_a_passed = bool(sa.get("passed"))
            elif "passed" in ev:
                stage_a_passed = bool(ev["passed"])

    cards_usd = {
        k: round(calc_card_usd(uncached_tok, cached_tok, output_tok, card), 6)
        for k, card in RATE_CARDS.items()
    }
    return {
        "turns": turns,
        "spills": spills,
        "prompt_tokens": prompt_tok,
        "cached_input": cached_tok,
        "uncached_input": uncached_tok,
        "output": output_tok,
        "warm_prompt_tokens": warm_prompt_tok,
        "warm_cached_tokens": warm_cached_tok,
        "warm_kv_hit_pct": round((warm_cached_tok / warm_prompt_tok) * 100.0, 2) if warm_prompt_tok > 0 else 0.0,
        "overall_kv_hit_pct": round((cached_tok / prompt_tok) * 100.0, 2) if prompt_tok > 0 else 0.0,
        "actual_usd": 0.0,
        "counterfactual_usd": cards_usd,
        "user_agents": user_agents,
        "tool_calls_by_name": tool_counts,
        "resp_digests_count": resp_digests_count,
        "effort_stepdowns": effort_stepdowns,
        "adv_repro_accepted": adv_repro_accepted,
        "crossover_tried": crossover_tried,
        "crossover_won": crossover_won,
        "stop_reason": stop_reason,
        "stage_a_passed": stage_a_passed,
        "trace_events_count": len(events),
    }


def run_arm(task: dict[str, Any], arm: str, api_key: str) -> dict[str, Any]:
    iid = task["instance_id"]
    run_tag = f"{iid}_{arm}"
    nonce = uuid.uuid4().hex[:12]
    t0 = time.perf_counter()

    wt = create_clean_worktree(task["mirror_path"], task["base_commit"], run_tag)
    aux_dir = Path(tempfile.mkdtemp(prefix=f"v070_aux_{run_tag}_"))
    TRACES_DIR.mkdir(parents=True, exist_ok=True)
    PATCHES_DIR.mkdir(parents=True, exist_ok=True)

    trace_path = TRACES_DIR / f"{run_tag}.jsonl"
    patch_path = PATCHES_DIR / f"{run_tag}.patch"
    cfg_path = aux_dir / "evitern.toml"
    db_path = aux_dir / "ledger.sqlite"

    try:
        write_ephemeral_config(cfg_path, effort="medium")
        prompt = (
            f"[trial_nonce:{nonce} arm:{arm}]\n"
            f"Repository: {task['repo']}\n"
            f"Instance: {iid}\n"
            f"Local test command: `{task['local_test_cmd']}`\n\n"
            f"Fix the following GitHub issue cleanly in idiomatic Go. "
            f"Run `{task['local_test_cmd']}` to verify your changes before finishing.\n"
            f"Use `codemode` JS or native tools: `tools.repo_map()`, `tools.grep_batch({{queries}})`, "
            f"`tools.read_file({{path, anchored: true}})`, `lsp.definition`/`lsp.references`/`lsp.hover_type`/`lsp.diagnostics`, "
            f"`tools.tx_patch({{edits}})` or `tools.edit_anchored(...)` or `tools.edit_block(...)`, and `tools.run_cmd({{cmd}})`.\n\n"
            f"Problem Statement:\n{task['problem_statement']}"
        )

        is_tree = arm == "arm2_v070_treesearch"
        timeout_s = 600 if is_tree else 360
        max_turns = 10 if is_tree else 20

        cmd = [
            str(EVITERN_BIN),
            "--config", str(cfg_path),
            "solve",
            "--repo", str(wt),
            "--db", str(db_path),
            "--json",
            "--max-turns", str(max_turns),
            "--timeout-s", str(timeout_s),
            "--verify-reserve-s", "60",
            "--test-cmd", task["local_test_cmd"],
            "--trace-jsonl", str(trace_path),
            "--reasoning-effort", "medium",
            "--frontier-model", MODEL,
        ]
        if is_tree:
            cmd.extend(["--branches", "3"])
        cmd.append(prompt)

        env = os.environ.copy()
        env["AEVITERN_LIVE_API_KEY"] = api_key
        go_bin = str(Path.home() / "go" / "bin")
        if Path(go_bin).exists() and go_bin not in env.get("PATH", ""):
            env["PATH"] = go_bin + os.pathsep + env.get("PATH", "")

        proc = subprocess.run(
            cmd,
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_s + 120,
        )

        diff = capture_worktree_patch(wt)
        patch_bytes_raw = diff.encode("utf-8")
        patch_path.write_bytes(patch_bytes_raw)

        # Sanitize trace on disk just in case
        if trace_path.exists():
            raw_tr = trace_path.read_text(encoding="utf-8", errors="replace")
            clean_tr = sanitize_text(raw_tr, api_key)
            if clean_tr != raw_tr:
                trace_path.write_text(clean_tr, encoding="utf-8")

        parsed = parse_trace(trace_path)
        errors: list[str] = []
        if proc.returncode != 0:
            err_tail = sanitize_text((proc.stderr or proc.stdout or "")[-400:], api_key)
            errors.append(f"evitern_rc_{proc.returncode}: {err_tail}")

        oracle = grade_patch_hidden_oracle(task, patch_path, run_tag)
        wall_s = round(time.perf_counter() - t0, 2)
        trace_sha = sha256_bytes(trace_path.read_bytes()) if trace_path.exists() else ""

        log(
            f"{iid} [{arm}] oracle={oracle['oracle_pass']} ({oracle['oracle_reason']}) "
            f"patch={len(patch_bytes_raw)}B turns={parsed['turns']} "
            f"warm_kv={parsed['warm_kv_hit_pct']}% spills={parsed['spills']} wall={wall_s}s"
        )
        return {
            "instance_id": iid,
            "repo": task["repo"],
            "arm": arm,
            "nonce": nonce,
            "wall_s": wall_s,
            "evitern_rc": proc.returncode,
            "patch_bytes": len(patch_bytes_raw),
            "patch_sha256": sha256_bytes(patch_bytes_raw),
            "patch_path": str(patch_path.relative_to(ROOT).as_posix()),
            "trace_sha256": trace_sha,
            "trace_path": str(trace_path.relative_to(ROOT).as_posix()),
            "errors": errors,
            **parsed,
            **oracle,
        }
    except subprocess.TimeoutExpired:
        wall_s = round(time.perf_counter() - t0, 2)
        log(f"{iid} [{arm}] TIMEOUT after {wall_s}s")
        return {
            "instance_id": iid,
            "repo": task["repo"],
            "arm": arm,
            "nonce": nonce,
            "wall_s": wall_s,
            "evitern_rc": -2,
            "patch_bytes": 0,
            "oracle_pass": False,
            "oracle_reason": "subprocess_timeout",
            "errors": ["subprocess_timeout"],
            **parse_trace(trace_path),
        }
    finally:
        shutil.rmtree(wt, ignore_errors=True)
        shutil.rmtree(aux_dir, ignore_errors=True)


def exact_mcnemar_p(b: int, c: int) -> float:
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(k + 1)) / (2 ** n)
    return min(1.0, 2.0 * tail)


def paired_bootstrap_ci(a_vals: list[float], b_vals: list[float], draws: int = 10_000, seed: int = 42) -> list[float]:
    n = len(a_vals)
    if n == 0:
        return [0.0, 0.0]
    rng = random.Random(seed)
    diffs = [b - a for a, b in zip(a_vals, b_vals)]
    boots = []
    for _ in range(draws):
        s = sum(diffs[rng.randrange(n)] for _ in range(n)) / n
        boots.append(s)
    boots.sort()
    return [round(boots[int(draws * 0.025)], 4), round(boots[int(draws * 0.975)], 4)]


def summarize_arm(runs: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(runs)
    resolved = sum(1 for r in runs if r.get("oracle_pass"))
    nonempty = sum(1 for r in runs if int(r.get("patch_bytes", 0)) > 0)
    tot_uncached = sum(int(r.get("uncached_input", 0)) for r in runs)
    tot_cached = sum(int(r.get("cached_input", 0)) for r in runs)
    tot_out = sum(int(r.get("output", 0)) for r in runs)
    tot_prompt = tot_uncached + tot_cached
    warm_p = sum(int(r.get("warm_prompt_tokens", 0)) for r in runs)
    warm_c = sum(int(r.get("warm_cached_tokens", 0)) for r in runs)
    tot_turns = sum(int(r.get("turns", 0)) for r in runs)
    tot_spills = sum(int(r.get("spills", 0)) for r in runs)
    tot_wall = round(sum(float(r.get("wall_s", 0.0)) for r in runs), 2)

    cards_summary = {}
    for k, card in RATE_CARDS.items():
        tot_usd = calc_card_usd(tot_uncached, tot_cached, tot_out, card)
        cards_summary[k] = {
            "total_usd": round(tot_usd, 4),
            "usd_per_task": round(tot_usd / n, 4) if n else 0.0,
            "usd_per_resolved": round(tot_usd / resolved, 4) if resolved else None,
        }

    return {
        "n_tasks": n,
        "resolved": resolved,
        "resolve_rate_pct": round((resolved / n) * 100.0, 2) if n else 0.0,
        "nonempty_patches": nonempty,
        "total_turns": tot_turns,
        "mean_turns": round(tot_turns / n, 2) if n else 0.0,
        "total_spills": tot_spills,
        "total_wall_s": tot_wall,
        "mean_wall_s": round(tot_wall / n, 2) if n else 0.0,
        "raw_tokens": {
            "uncached_input": tot_uncached,
            "cached_input": tot_cached,
            "output": tot_out,
            "total_prompt": tot_prompt,
        },
        "overall_kv_hit_pct": round((tot_cached / tot_prompt) * 100.0, 2) if tot_prompt else 0.0,
        "warm_kv_hit_pct": round((warm_c / warm_p) * 100.0, 2) if warm_p else 0.0,
        "actual_usd": 0.0,
        "counterfactual_cards": cards_summary,
        "adv_repro_accepted_count": sum(1 for r in runs if r.get("adv_repro_accepted")),
        "crossover_tried_count": sum(1 for r in runs if r.get("crossover_tried")),
        "crossover_won_count": sum(1 for r in runs if r.get("crossover_won")),
    }


def save_checkpoint(data: dict[str, Any]) -> None:
    with SAVE_LOCK:
        OUT_DIR.mkdir(parents=True, exist_ok=True)
        # Recompute summaries & stats
        a1 = [r for r in data["runs"] if r["arm"] == "arm1_v070_single"]
        a2 = [r for r in data["runs"] if r["arm"] == "arm2_v070_treesearch"]
        data["summary"] = {
            "arm0_v040_archived": {
                "n_tasks": 12,
                "resolved": 0,
                "resolve_rate_pct": 0.0,
                "source": "results/v040/final/live_exp2_swe_patching.json",
            },
            "arm1_v070_single": summarize_arm(a1),
            "arm2_v070_treesearch": summarize_arm(a2),
        }
        # Paired stats across tasks present in both arms
        m1 = {r["instance_id"]: r for r in a1}
        m2 = {r["instance_id"]: r for r in a2}
        common = sorted(set(m1) & set(m2))
        if common:
            b_2only = sum(1 for k in common if m2[k].get("oracle_pass") and not m1[k].get("oracle_pass"))
            c_1only = sum(1 for k in common if m1[k].get("oracle_pass") and not m2[k].get("oracle_pass"))
            both_p = sum(1 for k in common if m1[k].get("oracle_pass") and m2[k].get("oracle_pass"))
            both_f = len(common) - b_2only - c_1only - both_p
            v1 = [1.0 if m1[k].get("oracle_pass") else 0.0 for k in common]
            v2 = [1.0 if m2[k].get("oracle_pass") else 0.0 for k in common]
            data["paired_stats_arm2_vs_arm1"] = {
                "paired_n": len(common),
                "contingency": {"both_pass": both_p, "arm2_only": b_2only, "arm1_only": c_1only, "both_fail": both_f},
                "mcnemar_exact_p": round(exact_mcnemar_p(b_2only, c_1only), 6),
                "bootstrap_95ci_delta_resolve": paired_bootstrap_ci(v1, v2),
            }
        # vs archived v0.4.0 (0/12)
        for label, runs in [("arm1_vs_v040", a1), ("arm2_vs_v040", a2)]:
            if runs:
                b_only = sum(1 for r in runs if r.get("oracle_pass"))
                data[f"paired_stats_{label}"] = {
                    "paired_n": len(runs),
                    "new_resolved": b_only,
                    "mcnemar_exact_p": round(exact_mcnemar_p(b_only, 0), 6),
                }
        OUT_JSON.write_text(json.dumps(data, indent=2), encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", default="", help="Comma-separated instance_ids to run (default: all 12)")
    ap.add_argument("--resume", action="store_true", help="Skip (instance_id, arm) pairs already in checkpoint")
    ap.add_argument("--arm1-workers", type=int, default=2, help="Concurrency for Arm 1 (default 2)")
    ap.add_argument("--arms", default="arm1_v070_single,arm2_v070_treesearch")
    args = ap.parse_args()

    api_key = os.environ.get("AEVITERN_LIVE_API_KEY", "").strip()
    if not api_key:
        print("ERROR: AEVITERN_LIVE_API_KEY env var is required", file=sys.stderr)
        return 2
    if not EVITERN_BIN.exists():
        print(f"ERROR: compiled binary not found: {EVITERN_BIN}", file=sys.stderr)
        return 2

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    tasks = manifest["tasks"]
    if args.tasks:
        want = {x.strip() for x in args.tasks.split(",") if x.strip()}
        tasks = [t for t in tasks if t["instance_id"] in want]
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]

    gopls_path = shutil.which("gopls") or (
        str(Path.home() / "go" / "bin" / "gopls.exe")
        if (Path.home() / "go" / "bin" / "gopls.exe").exists()
        else None
    )

    if args.resume and OUT_JSON.exists():
        data = json.loads(OUT_JSON.read_text(encoding="utf-8"))
    else:
        data = {
            "benchmark": "ByteDance-Seed/Multi-SWE-bench (pure-Go, N=12)",
            "model": MODEL,
            "base_url": BASE_URL,
            "evitern_bin": str(EVITERN_BIN.relative_to(ROOT).as_posix()),
            "evitern_bin_bytes": EVITERN_BIN.stat().st_size,
            "gopls_available": bool(gopls_path),
            "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "runs": [],
        }

    done_keys = {(r["instance_id"], r["arm"]) for r in data["runs"]}

    # Run Arm 1 first (safe concurrency <= 2)
    if "arm1_v070_single" in arms:
        todo1 = [t for t in tasks if (t["instance_id"], "arm1_v070_single") not in done_keys]
        log(f"=== Arm 1 (v0.7.0 Single-Traj): {len(todo1)} tasks (workers={args.arm1_workers}) ===")
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.arm1_workers)) as ex:
            futs = [ex.submit(run_arm, t, "arm1_v070_single", api_key) for t in todo1]
            for f in concurrent.futures.as_completed(futs):
                res = f.result()
                data["runs"].append(res)
                save_checkpoint(data)

    # Run Arm 2 sequentially (1 task at a time since --branches 3 spawns 3 concurrent streams)
    if "arm2_v070_treesearch" in arms:
        todo2 = [t for t in tasks if (t["instance_id"], "arm2_v070_treesearch") not in done_keys]
        log(f"=== Arm 2 (v0.7.0 Shared-KV Tree Search --branches 3): {len(todo2)} tasks (sequential) ===")
        for t in todo2:
            res = run_arm(t, "arm2_v070_treesearch", api_key)
            data["runs"].append(res)
            save_checkpoint(data)

    data["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    save_checkpoint(data)
    log(f"DONE. Saved audited results to {OUT_JSON}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
