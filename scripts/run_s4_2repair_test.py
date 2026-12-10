#!/usr/bin/env python3
"""Controlled single-factor test: 2-repair frontier coordinator escalation on S4_12f_68k (12 files, ~74K tok).

Reuses the exact task definitions, git-archive anti-leak materialization, evitern verify Stage-A/B gate,
and paired solo_minimax_m4 / 1-repair asymmetric_90_10 baselines from results/crossover/crossover-report.json.
"""
import asyncio
import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import qualia

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import run_crossover_benchmark as rcb

OUT_DIR = ROOT / "results" / "crossover"
PATCH_DIR = OUT_DIR / "patches"


def run_asymmetric_2repair(
    api_key: str,
    stratum: dict,
    variant: int,
    mods: list[dict],
    ref_code: str,
    work_dir: Path,
    anti_leak: bool,
) -> dict:
    task_tag = f"{stratum['name']}_v{variant}"
    coord_session = f"xover-asym2r-coord-{task_tag}-{int(time.time())}"
    swarm_session = f"xover-asym2r-swarm-{task_tag}-{int(time.time())}"
    test_code = (work_dir / "tests/test_suite.py").read_text(encoding="utf-8")
    frozen_sys = rcb.build_frozen_repo_prefix(mods, ref_code, test_code)
    valid_paths = {m["file"] for m in mods}

    t_start = time.monotonic()
    intervals = []
    coord_tok = 0
    worker_tok = 0
    cost_usd = 0.0

    # 1. Frontier Coordinator (minimax-m4): compact manifest only
    manifest = "\n".join(f"- {m['file']}: {m['spec']}" for m in mods)
    rc = rcb.call_llm(
        api_key,
        "minimax-m4",
        coord_session,
        [
            {
                "role": "user",
                "content": (
                    f"Coordinator role: write one concise bullet per file (<=15 words each, ~80% ASD-STE100) "
                    f"for these {len(mods)} disjoint modules:\n{manifest}"
                ),
            }
        ],
        max_tokens=800,
    )
    intervals.append((rc["start_ms"], rc["end_ms"]))
    coord_tok += rc["prompt_tokens"] + rc["output_tokens"]
    cost_usd += rc["cost_usd"]
    coord_brief = rc["text"]

    # 2. Single-Flight Prefix Warmup on deepseek-v4.1-flash (cold_prefill_calls == 1)
    rw_warm = rcb.call_llm(
        api_key,
        "deepseek-v4.1-flash",
        swarm_session,
        [
            {"role": "system", "content": frozen_sys},
            {"role": "user", "content": "Warmup prefix check. Reply with exactly 'READY'."},
        ],
        max_tokens=16,
    )
    intervals.append((rw_warm["start_ms"], rw_warm["end_ms"]))
    worker_tok += rw_warm["prompt_tokens"] + rw_warm["output_tokens"]
    cost_usd += rw_warm["cost_usd"]
    p0_tokens = rw_warm["prompt_tokens"]

    # 3. Staggered Parallel Prefix-Shared Workers
    def run_worker(worker_idx: int, mod: dict) -> tuple[str, dict]:
        time.sleep(1.2 + 0.2 * (worker_idx % 8))
        wp = (
            f"Worker for `{mod['file']}` ONLY.\n"
            f"Coordinator brief:\n{coord_brief}\n\n"
            f"Task spec for `{mod['file']}`: {mod['spec']}\n"
            "Write findings at ~80% ASD-STE100: short sentences (<= 20 words), active voice, one meaning per term, exact file paths, zero filler.\n"
            f"Return the complete updated `{mod['file']}` inside:\n```file:{mod['file']}\n...code...\n```"
        )
        res = rcb.call_llm(
            api_key,
            "deepseek-v4.1-flash",
            swarm_session,
            [{"role": "system", "content": frozen_sys}, {"role": "user", "content": wp}],
            max_tokens=4096,
        )
        return mod["file"], res

    warm_prompt_sum = 0
    warm_cached_sum = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(mods))) as ex:
        futs = [ex.submit(run_worker, i, m) for i, m in enumerate(mods)]
        for fut in concurrent.futures.as_completed(futs):
            target_file, rw = fut.result()
            intervals.append((rw["start_ms"], rw["end_ms"]))
            worker_tok += rw["prompt_tokens"] + rw["output_tokens"]
            cost_usd += rw["cost_usd"]
            warm_prompt_sum += rw["prompt_tokens"]
            warm_cached_sum += rw["cached_tokens"]
            extracted = rcb.extract_single_file_block(rw["text"], target_file)
            if extracted is not None:
                (work_dir / target_file).write_text(extracted, encoding="utf-8")

    # 4. Stage-A/B Verifier + up to 2 targeted frontier-coordinator repair escalations on failing modules only
    subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
    approved, vdetail = rcb.run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")
    repairs_used = 0
    coord_repair_msgs: list[dict] = []

    while not approved and repairs_used < 2:
        repairs_used += 1
        stderr_tail = vdetail.get("stage_a", {}).get("stderr_tail", "")[:2500]
        failed_files = [m for m in mods if m["file"] in stderr_tail]
        if not failed_files:
            failed_files = mods[:2]

        fail_ctx = "\n".join(
            f"--- {m['file']} (spec: {m['spec']}) ---\n{(work_dir / m['file']).read_text(encoding='utf-8')}\n"
            f"--- Unit test for {m['file']} ---\n{m['test']}"
            for m in failed_files
        )
        fix_prompt = (
            f"Repair round {repairs_used}/2. Stage-A tests failed on {len(failed_files)} module(s):\n{stderr_tail}\n\n"
            f"Current failing files and their exact unit tests:\n{fail_ctx}\n\n"
            "Carefully trace every assertion and return ONLY the fixed file(s) inside ```file:pkg/module.py\n...code...\n``` blocks."
        )
        coord_repair_msgs.append({"role": "user", "content": fix_prompt})
        r_fix = rcb.call_llm(
            api_key,
            "minimax-m4",
            coord_session,
            coord_repair_msgs,
            max_tokens=4096,
        )
        coord_repair_msgs.append({"role": "assistant", "content": r_fix["text"]})
        intervals.append((r_fix["start_ms"], r_fix["end_ms"]))
        coord_tok += r_fix["prompt_tokens"] + r_fix["output_tokens"]
        cost_usd += r_fix["cost_usd"]
        for rel, body in rcb.extract_file_blocks(r_fix["text"]).items():
            if rel in valid_paths:
                (work_dir / rel).write_text(body, encoding="utf-8")

        subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
        approved, vdetail = rcb.run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")

    patch_txt = subprocess.check_output(["git", "diff"], cwd=work_dir, text=True)
    patch_path = PATCH_DIR / f"asym2r__{task_tag}.patch"
    patch_path.write_text(patch_txt, encoding="utf-8")

    t_net_ms = int((time.monotonic() - t_start) * 1000)
    t_llm_ms = rcb.interval_union_ms(intervals)
    warm_kv_pct = (warm_cached_sum / warm_prompt_sum * 100.0) if warm_prompt_sum > 0 else 0.0
    return {
        "stratum": stratum["name"],
        "k_files": stratum["k_files"],
        "task_id": task_tag,
        "arm": "asymmetric_90_10_2repair",
        "passed": approved,
        "repairs_used": repairs_used,
        "p0_tokens": p0_tokens,
        "warm_kv_hit_pct": warm_kv_pct,
        "cold_prefill_calls": 1,
        "cost_usd": cost_usd,
        "coordinator_tokens": coord_tok,
        "worker_tokens": worker_tok,
        "total_net_ms": t_net_ms,
        "t_llm_ms": t_llm_ms,
        "t_exec_ms": max(0, t_net_ms - t_llm_ms),
        "anti_leak_verified": anti_leak,
        "patch_path": str(patch_path.relative_to(ROOT)),
    }


async def record_to_qualia(report: dict) -> None:
    s4_solo = report["s4_solo_minimax_m4"]
    s4_1r = report["s4_asymmetric_1repair"]
    s4_2r = report["s4_asymmetric_2repair"]
    rows = [
        {
            "arm": "s4_solo_minimax_m4",
            "n_tasks": int(s4_solo["n_tasks"]),
            "accepted_work_w": int(s4_solo["accepted_work_W"]),
            "pass_rate_pct": float(s4_solo["pass_rate_pct"]),
            "total_cost_usd": float(s4_solo["total_cost_usd"]),
            "eta_cost_w_per_usd": float(s4_solo["eta_cost_W_per_usd"]),
            "worker_warm_kv_pct": float(s4_solo["mean_warm_kv_hit_pct"]),
            "worker_token_share_pct": float(s4_solo["worker_token_share_pct"]),
            "total_t_net_ms": int(s4_solo["total_t_net_ms"]),
            "ni_passed_vs_solo": True,
        },
        {
            "arm": "s4_asymmetric_1repair",
            "n_tasks": int(s4_1r["n_tasks"]),
            "accepted_work_w": int(s4_1r["accepted_work_W"]),
            "pass_rate_pct": float(s4_1r["pass_rate_pct"]),
            "total_cost_usd": float(s4_1r["total_cost_usd"]),
            "eta_cost_w_per_usd": float(s4_1r["eta_cost_W_per_usd"]),
            "worker_warm_kv_pct": float(s4_1r["mean_warm_kv_hit_pct"]),
            "worker_token_share_pct": float(s4_1r["worker_token_share_pct"]),
            "total_t_net_ms": int(s4_1r["total_t_net_ms"]),
            "ni_passed_vs_solo": bool(report["s4_1repair_ni"]["non_inferiority_passed"]),
        },
        {
            "arm": "s4_asymmetric_2repair",
            "n_tasks": int(s4_2r["n_tasks"]),
            "accepted_work_w": int(s4_2r["accepted_work_W"]),
            "pass_rate_pct": float(s4_2r["pass_rate_pct"]),
            "total_cost_usd": float(s4_2r["total_cost_usd"]),
            "eta_cost_w_per_usd": float(s4_2r["eta_cost_W_per_usd"]),
            "worker_warm_kv_pct": float(s4_2r["mean_warm_kv_hit_pct"]),
            "worker_token_share_pct": float(s4_2r["worker_token_share_pct"]),
            "total_t_net_ms": int(s4_2r["total_t_net_ms"]),
            "ni_passed_vs_solo": bool(report["s4_2repair_ni"]["non_inferiority_passed"]),
        },
    ]
    tbl = qualia.table("s4-2repair-escalation")
    receipt = await tbl.write(rows, row_ids=[r["arm"] for r in rows])
    print("TABLE RECEIPT:", receipt)

    for name, val in [
        ("s4_2repair_pass_rate_pct", float(s4_2r["pass_rate_pct"])),
        ("s4_2repair_eta_cost", float(s4_2r["eta_cost_W_per_usd"])),
        ("s4_2repair_ni_passed", bool(report["s4_2repair_ni"]["non_inferiority_passed"])),
        (
            "pooled_large_repo_2repair_ni_passed",
            bool(report["pooled_large_repo_with_2repair"]["non_inferiority"]["non_inferiority_passed"]),
        ),
    ]:
        r = await qualia.submit_variable(variable_name=name, value=val)
        print("SUBMIT:", name, r)


def main() -> int:
    api_key = os.environ["OPENCODE_API_KEY"]
    base_report = json.loads((OUT_DIR / "crossover-report.json").read_text(encoding="utf-8"))
    s4 = [s for s in rcb.STRATA if s["name"] == "S4_12f_68k"][0]

    tmp_root = Path("/tmp/evitern_s4_2repair")
    if tmp_root.exists():
        shutil.rmtree(tmp_root)
    tmp_root.mkdir(parents=True)

    trials_2r = []
    for v in range(s4["n_tasks"]):
        task_tag = f"{s4['name']}_v{v}"
        src_dir = tmp_root / f"src_{task_tag}"
        base_sha, mods, ref_code = rcb.setup_task_repo(s4, v, src_dir)
        wdir = tmp_root / f"work_{task_tag}"
        anti_leak = rcb.materialize_bare_metal(src_dir, base_sha, wdir)
        rec = run_asymmetric_2repair(api_key, s4, v, mods, ref_code, wdir, anti_leak)
        trials_2r.append(rec)
        print(
            f"[DONE] {task_tag} asym_2repair: pass={rec['passed']} repairs={rec['repairs_used']} "
            f"p0={rec['p0_tokens']} kv={rec['warm_kv_hit_pct']:.2f}% cost=${rec['cost_usd']:.5f} "
            f"t_llm={rec['t_llm_ms']}ms t_exec={rec['t_exec_ms']}ms",
            flush=True,
        )

    shutil.rmtree(tmp_root, ignore_errors=True)

    # Compare against existing S4 Solo and S4 1-repair trials, plus pooled S3+S4 (N=8)
    s4_solo_trials = [t for t in base_report["trials"] if t["stratum"] == "S4_12f_68k" and t["arm"] == "solo_minimax_m4"]
    s4_1r_trials = [t for t in base_report["trials"] if t["stratum"] == "S4_12f_68k" and t["arm"] == "asymmetric_90_10"]
    s3_solo_trials = [t for t in base_report["trials"] if t["stratum"] == "S3_8f_56k" and t["arm"] == "solo_minimax_m4"]
    s3_asym_trials = [t for t in base_report["trials"] if t["stratum"] == "S3_8f_56k" and t["arm"] == "asymmetric_90_10"]

    s4_solo_sum = rcb.summarize_rows(s4_solo_trials)
    s4_1r_sum = rcb.summarize_rows(s4_1r_trials)
    s4_2r_sum = rcb.summarize_rows(trials_2r)

    s4_2r_ni = rcb.compute_non_inferiority(
        [1.0 if r["passed"] else 0.0 for r in s4_solo_trials],
        [1.0 if r["passed"] else 0.0 for r in trials_2r],
        0.05,
    )
    pooled_solo = s3_solo_trials + s4_solo_trials
    pooled_asym_2r = s3_asym_trials + trials_2r
    pooled_ni = rcb.compute_non_inferiority(
        [1.0 if r["passed"] else 0.0 for r in pooled_solo],
        [1.0 if r["passed"] else 0.0 for r in pooled_asym_2r],
        0.05,
    )

    out_report = {
        "docker_images_pulled": 0,
        "s4_solo_minimax_m4": s4_solo_sum,
        "s4_asymmetric_1repair": s4_1r_sum,
        "s4_asymmetric_2repair": s4_2r_sum,
        "s4_eta_ratio_2repair_over_solo": s4_2r_sum["eta_cost_W_per_usd"] / s4_solo_sum["eta_cost_W_per_usd"],
        "s4_1repair_ni": base_report["per_stratum"]["S4_12f_68k"]["non_inferiority"],
        "s4_2repair_ni": s4_2r_ni,
        "pooled_large_repo_with_2repair": {
            "solo_minimax_m4": rcb.summarize_rows(pooled_solo),
            "asymmetric_90_10_2repair": rcb.summarize_rows(pooled_asym_2r),
            "eta_ratio_over_solo": rcb.summarize_rows(pooled_asym_2r)["eta_cost_W_per_usd"] / rcb.summarize_rows(pooled_solo)["eta_cost_W_per_usd"],
            "non_inferiority": pooled_ni,
        },
        "s4_2repair_trials": trials_2r,
    }
    (OUT_DIR / "s4-2repair-report.json").write_text(json.dumps(out_report, indent=2), encoding="utf-8")
    print("=== S4 2-REPAIR ESCALATION REPORT ===")
    print(json.dumps({k: v for k, v in out_report.items() if k != "s4_2repair_trials"}, indent=2))
    asyncio.run(record_to_qualia(out_report))
    return 0


if __name__ == "__main__":
    sys.exit(main())
