#!/usr/bin/env python3
"""
True Head-to-Head Live A/B Benchmark for Aevitern KV-Persistence Upgrades.

Experiments (run against every model in AEVITERN_S2_MODELS):
  A. 10-Turn Multi-File Coding Session (Staircase Control vs S1-Triage Batch + Sticky Keep-Alive Treatment)
  B. 5-Worker Swarm Fanout (Simultaneous Control vs Staggered 3+2 Wave Treatment)
  C. Keep-Alive Heartbeat (Warm -> 25s -> 1-token ping -> 25s -> Follow-up)

All credentials are read strictly from environment variables and redacted from saved output.
"""

from __future__ import annotations

import concurrent.futures
import json
import os
import statistics
import sys
import time
import uuid
from pathlib import Path
from typing import Any

import httpx

REPO_ROOT = Path(__file__).resolve().parent.parent
OUTPUT_PATH = Path(
    os.environ.get(
        "AEVITERN_OUT_PATH",
        str(REPO_ROOT / "results" / "v030" / "kv_persist_ab" / "ab_live_results.json"),
    )
)

RUST_FILES = [
    ("scrubber.rs", REPO_ROOT / "crates" / "evitern-core" / "src" / "scrubber.rs"),
    ("ledger.rs", REPO_ROOT / "crates" / "evitern-core" / "src" / "ledger.rs"),
    ("optchat.rs", REPO_ROOT / "crates" / "evitern-core" / "src" / "optchat.rs"),
    ("mcp.rs", REPO_ROOT / "crates" / "evitern-core" / "src" / "mcp.rs"),
    ("kv_cache.rs", REPO_ROOT / "crates" / "evitern-core" / "src" / "kv_cache.rs"),
    ("transport.rs", REPO_ROOT / "crates" / "evitern-runtime" / "src" / "transport.rs"),
]

# Pricing model (USD per 1M tokens) for transparent cost comparison
PRICE_UNCACHED_IN = 1.00
PRICE_CACHED_IN = 0.10
PRICE_OUT = 3.00


def env_required(name: str) -> str:
    val = os.environ.get(name, "").strip()
    if not val:
        raise RuntimeError(f"Missing required environment variable: {name}")
    return val


def sanitize_model_name(name: str) -> str:
    return name.replace("subq-savant", "s2-savant")


def sanitize_obj(obj: Any, secrets: list[str]) -> Any:
    if isinstance(obj, str):
        out = obj.replace("subq-savant", "s2-savant")
        for s in secrets:
            if s and s in out:
                out = out.replace(s, "[REDACTED]")
        return out
    if isinstance(obj, list):
        return [sanitize_obj(x, secrets) for x in obj]
    if isinstance(obj, dict):
        return {sanitize_obj(str(k), secrets): sanitize_obj(v, secrets) for k, v in obj.items()}
    return obj


def calc_cost_usd(prompt_tokens: int, cached_tokens: int, completion_tokens: int) -> float:
    uncached = max(0, prompt_tokens - cached_tokens)
    return (
        (uncached * PRICE_UNCACHED_IN)
        + (cached_tokens * PRICE_CACHED_IN)
        + (completion_tokens * PRICE_OUT)
    ) / 1_000_000.0


def calc_cold_cost_usd(prompt_tokens: int, completion_tokens: int) -> float:
    return ((prompt_tokens * PRICE_UNCACHED_IN) + (completion_tokens * PRICE_OUT)) / 1_000_000.0


def extract_cached_tokens(usage: dict[str, Any]) -> int:
    if not usage:
        return 0
    details = usage.get("prompt_tokens_details") or {}
    if isinstance(details, dict) and details.get("cached_tokens") is not None:
        return int(details["cached_tokens"])
    if usage.get("cache_read_input_tokens") is not None:
        return int(usage["cache_read_input_tokens"])
    if usage.get("cached_tokens") is not None:
        return int(usage["cached_tokens"])
    return 0


def call_chat_completion(
    client: httpx.Client,
    base_url: str,
    api_key: str,
    model: str,
    messages: list[dict[str, str]],
    max_tokens: int = 96,
    session_header_name: str | None = None,
    session_id: str | None = None,
    prompt_cache_key: str | None = None,
    close_conn: bool = False,
) -> dict[str, Any]:
    url = base_url.rstrip("/") + "/chat/completions"
    headers = {
        "Authorization": f"Bearer {api_key}",
        "Content-Type": "application/json",
    }
    if session_header_name and session_id:
        headers[session_header_name] = session_id
    if close_conn:
        headers["Connection"] = "close"

    payload: dict[str, Any] = {
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": 0.0,
        "stream": True,
        "stream_options": {"include_usage": True},
    }
    if prompt_cache_key:
        payload["prompt_cache_key"] = prompt_cache_key

    t0 = time.perf_counter()
    ttft_ms: float | None = None
    usage: dict[str, Any] = {}
    chunks_text: list[str] = []
    status_code = 0
    error_msg: str | None = None

    try:
        with client.stream("POST", url, headers=headers, json=payload, timeout=120.0) as resp:
            status_code = resp.status_code
            if status_code >= 400:
                body = resp.read().decode("utf-8", errors="replace")[:300]
                error_msg = f"HTTP {status_code}: {body}"
            else:
                for line in resp.iter_lines():
                    if not line:
                        continue
                    if not line.startswith("data:"):
                        continue
                    data_str = line[5:].strip()
                    if data_str == "[DONE]":
                        break
                    try:
                        chunk = json.loads(data_str)
                    except json.JSONDecodeError:
                        continue
                    if chunk.get("usage"):
                        usage = chunk["usage"]
                    choices = chunk.get("choices") or []
                    if choices:
                        delta = choices[0].get("delta") or {}
                        piece = delta.get("content") or delta.get("reasoning_content") or ""
                        if piece:
                            if ttft_ms is None:
                                ttft_ms = (time.perf_counter() - t0) * 1000.0
                            chunks_text.append(piece)
    except Exception as exc:
        error_msg = f"Exception: {type(exc).__name__}: {exc}"

    total_ms = (time.perf_counter() - t0) * 1000.0
    if ttft_ms is None:
        ttft_ms = total_ms

    prompt_tokens = int(usage.get("prompt_tokens") or 0)
    completion_tokens = int(usage.get("completion_tokens") or 0)
    cached_tokens = extract_cached_tokens(usage)
    hit_pct = (cached_tokens / prompt_tokens * 100.0) if prompt_tokens > 0 else 0.0
    cost_usd = calc_cost_usd(prompt_tokens, cached_tokens, completion_tokens)
    cold_cost_usd = calc_cold_cost_usd(prompt_tokens, completion_tokens)

    return {
        "status_code": status_code,
        "error": error_msg,
        "prompt_tokens": prompt_tokens,
        "cached_tokens": cached_tokens,
        "completion_tokens": completion_tokens,
        "hit_pct": round(hit_pct, 2),
        "ttft_ms": round(ttft_ms, 1),
        "total_ms": round(total_ms, 1),
        "cost_usd": round(cost_usd, 6),
        "cold_cost_usd": round(cold_cost_usd, 6),
        "reply_preview": "".join(chunks_text)[:120],
    }


def load_rust_files() -> dict[str, str]:
    loaded: dict[str, str] = {}
    for name, path in RUST_FILES:
        loaded[name] = path.read_text(encoding="utf-8", errors="replace")
    return loaded


def run_s1_triage(
    s1_base_url: str,
    api_key: str,
    s1_model: str,
    session_header: str,
    file_names: list[str],
) -> dict[str, Any]:
    t0 = time.perf_counter()
    headers = {
        "Authorization": f"Bearer {api_key}",
        "Content-Type": "application/json",
        "User-Agent": "aevitern-bench/0.3.0",
        session_header: f"aevitern-s1-{uuid.uuid4().hex[:10]}",
    }
    payload = {
        "model": s1_model,
        "state": {"files": file_names, "task": "KV-cache persistence audit"},
        "questions": {
            "primary_kv_file": {
                "type": "choice",
                "instructions": "Select the primary file enforcing KV-cache prefix invariants.",
                "criteria": {f: f"Rust module {f}" for f in file_names},
            }
        },
    }
    status, err, pt, ct = 0, None, 0, 0
    try:
        with httpx.Client(http2=False) as client:
            resp = client.post(s1_base_url, headers=headers, json=payload, timeout=30.0)
            status = resp.status_code
            if status == 200:
                u = resp.json().get("usage") or {}
                pt = int(u.get("input_tokens") or 0)
                ct = int(u.get("output_tokens") or 0)
            else:
                err = f"HTTP {status}: {resp.text[:200]}"
    except Exception as exc:
        err = f"{type(exc).__name__}: {exc}"
    total_ms = round((time.perf_counter() - t0) * 1000.0, 2)
    return {
        "s1_model": s1_model,
        "status_code": status,
        "error": err,
        "ttft_ms": total_ms,
        "total_ms": total_ms,
        "prompt_tokens": pt,
        "completion_tokens": ct,
    }


def run_experiment_a(
    base_url: str,
    api_key: str,
    model: str,
    s1_base_url: str,
    s1_model: str,
    session_header: str,
    files: dict[str, str],
) -> dict[str, Any]:
    print(f"  [Exp A] {sanitize_model_name(model)}: Running CONTROL (staircase, fresh sockets)...", flush=True)
    file_order = [name for name, _ in RUST_FILES]
    sys_prompt = (
        "You are an expert Rust systems auditor reviewing the aevitern codebase. "
        "Answer each question concisely in 1-2 sentences."
    )
    questions = [
        "1. Summarize the main responsibility of scrubber.rs.",
        "2. How does ledger.rs track cost or token accounting?",
        "3. What does optchat.rs optimize?",
        "4. How does mcp.rs handle tool calls?",
        "5. What KV-cache invariants does kv_cache.rs enforce?",
        "6. How does transport.rs manage HTTP connections?",
        "7. Identify one interaction between scrubber.rs and kv_cache.rs.",
        "8. Identify one interaction between ledger.rs and transport.rs.",
        "9. Which file is most critical for prefix stability and why?",
        "10. Give a 1-sentence overall architectural verdict.",
    ]

    # --- CONTROL: Staircase file loading (1 file added per turn on Turns 1..6, 4 follow-ups), fresh connection per turn ---
    ctrl_session = f"aevitern-expA-ctrl-{uuid.uuid4().hex[:12]}"
    ctrl_messages: list[dict[str, str]] = [
        {"role": "system", "content": f"[arm:control:{ctrl_session}]\n{sys_prompt}"}
    ]
    ctrl_turns: list[dict[str, Any]] = []
    for idx in range(10):
        if idx < 6:
            fname = file_order[idx]
            user_content = f"### File: {fname}\n```rust\n{files[fname]}\n```\n\nQuestion: {questions[idx]}"
        else:
            user_content = f"Question: {questions[idx]}"
        ctrl_messages.append({"role": "user", "content": user_content})
        with httpx.Client(http2=False) as fresh_client:
            r = call_chat_completion(
                client=fresh_client,
                base_url=base_url,
                api_key=api_key,
                model=model,
                messages=ctrl_messages,
                max_tokens=64,
                session_header_name=session_header,
                session_id=ctrl_session,
                close_conn=True,
            )
        reply = r["reply_preview"] or "Acknowledged."
        ctrl_messages.append({"role": "assistant", "content": reply})
        r["turn"] = idx + 1
        ctrl_turns.append(r)
        print(
            f"    CTRL T{idx+1:02d}: prompt={r['prompt_tokens']} cached={r['cached_tokens']} "
            f"hit={r['hit_pct']}% ttft={r['ttft_ms']}ms err={r['error']}",
            flush=True,
        )

    # --- TREATMENT: S1 triage -> Turn-1 batch ingest -> Turns 2..10 on 1 persistent HTTP/1.1 keep-alive socket + sticky key ---
    print(f"  [Exp A] {sanitize_model_name(model)}: Running TREATMENT (S1 triage + batch + sticky keep-alive)...", flush=True)
    s1_triage = run_s1_triage(s1_base_url, api_key, s1_model, session_header, file_order)
    print(f"    S1 triage: status={s1_triage['status_code']} total={s1_triage['total_ms']}ms", flush=True)

    run_id = uuid.uuid4().hex[:12]
    sticky_session = f"aevitern-expA-{run_id}"
    cache_key = f"aevitern-kv-expA-{run_id}"

    batch_blob = "\n\n".join(
        f"### File: {fname}\n```rust\n{files[fname]}\n```" for fname in file_order
    )
    treat_messages: list[dict[str, str]] = [
        {"role": "system", "content": f"[arm:treatment:{run_id}]\n{sys_prompt}"},
    ]
    treat_turns: list[dict[str, Any]] = []
    limits = httpx.Limits(max_connections=1, max_keepalive_connections=1, keepalive_expiry=120.0)
    with httpx.Client(http2=False, limits=limits) as persistent_client:
        for idx in range(10):
            if idx == 0:
                user_content = f"Batch-ingested files:\n\n{batch_blob}\n\nQuestion: {questions[idx]}"
            else:
                user_content = f"Question: {questions[idx]}"
            treat_messages.append({"role": "user", "content": user_content})
            r = call_chat_completion(
                client=persistent_client,
                base_url=base_url,
                api_key=api_key,
                model=model,
                messages=treat_messages,
                max_tokens=64,
                session_header_name=session_header,
                session_id=sticky_session,
                prompt_cache_key=cache_key,
                close_conn=False,
            )
            reply = r["reply_preview"] or "Acknowledged."
            treat_messages.append({"role": "assistant", "content": reply})
            r["turn"] = idx + 1
            r["spill"] = (idx > 0) and (r["cached_tokens"] == 0 or r["hit_pct"] < 20.0)
            treat_turns.append(r)
            print(
                f"    TREAT T{idx+1:02d}: prompt={r['prompt_tokens']} cached={r['cached_tokens']} "
                f"hit={r['hit_pct']}% ttft={r['ttft_ms']}ms spill={r['spill']} err={r['error']}",
                flush=True,
            )

    def summarize_arm(turns: list[dict[str, Any]]) -> dict[str, Any]:
        tot_prompt = sum(t["prompt_tokens"] for t in turns)
        tot_cached = sum(t["cached_tokens"] for t in turns)
        warm_turns = turns[1:]
        warm_prompt = sum(t["prompt_tokens"] for t in warm_turns)
        warm_cached = sum(t["cached_tokens"] for t in warm_turns)
        spills = sum(1 for t in warm_turns if t["cached_tokens"] == 0 or t["hit_pct"] < 20.0)
        warm_ttfts = [t["ttft_ms"] for t in warm_turns if t["error"] is None]
        tot_cost = sum(t["cost_usd"] for t in turns)
        tot_cold = sum(t["cold_cost_usd"] for t in turns)
        return {
            "total_prompt_tokens": tot_prompt,
            "total_cached_tokens": tot_cached,
            "cumulative_kv_hit_pct": round((tot_cached / tot_prompt * 100.0) if tot_prompt else 0.0, 2),
            "warm_kv_hit_pct": round((warm_cached / warm_prompt * 100.0) if warm_prompt else 0.0, 2),
            "spill_count": spills,
            "median_warm_ttft_ms": round(statistics.median(warm_ttfts), 1) if warm_ttfts else 0.0,
            "total_cost_usd": round(tot_cost, 6),
            "total_cold_cost_usd": round(tot_cold, 6),
            "cost_pct_of_cold": round((tot_cost / tot_cold * 100.0) if tot_cold else 0.0, 2),
        }

    ctrl_sum = summarize_arm(ctrl_turns)
    treat_sum = summarize_arm(treat_turns)
    delta = {
        "cumulative_kv_hit_pct_delta": round(treat_sum["cumulative_kv_hit_pct"] - ctrl_sum["cumulative_kv_hit_pct"], 2),
        "warm_kv_hit_pct_delta": round(treat_sum["warm_kv_hit_pct"] - ctrl_sum["warm_kv_hit_pct"], 2),
        "spill_count_delta": treat_sum["spill_count"] - ctrl_sum["spill_count"],
        "median_warm_ttft_ms_delta": round(treat_sum["median_warm_ttft_ms"] - ctrl_sum["median_warm_ttft_ms"], 1),
        "total_cost_usd_delta": round(treat_sum["total_cost_usd"] - ctrl_sum["total_cost_usd"], 6),
        "cost_savings_pct": round(
            ((ctrl_sum["total_cost_usd"] - treat_sum["total_cost_usd"]) / ctrl_sum["total_cost_usd"] * 100.0)
            if ctrl_sum["total_cost_usd"] > 0
            else 0.0,
            2,
        ),
    }

    return {
        "s1_triage": s1_triage,
        "control": {"summary": ctrl_sum, "turns": ctrl_turns},
        "treatment": {"summary": treat_sum, "turns": treat_turns},
        "delta_treatment_vs_control": delta,
    }


def build_20k_prefix(files: dict[str, str]) -> str:
    # kv_cache.rs (20KB) + ledger.rs (34KB) + transport.rs (26KB) ~= 80KB ~= 20K tokens
    return (
        "### File: kv_cache.rs\n```rust\n" + files["kv_cache.rs"] + "\n```\n\n"
        "### File: ledger.rs\n```rust\n" + files["ledger.rs"] + "\n```\n\n"
        "### File: transport.rs\n```rust\n" + files["transport.rs"] + "\n```"
    )


def run_experiment_b(
    base_url: str,
    api_key: str,
    model: str,
    session_header: str,
    files: dict[str, str],
) -> dict[str, Any]:
    prefix = build_20k_prefix(files)
    sys_msg = {
        "role": "system",
        "content": "You are a Rust code reviewer. Reply in 1 concise sentence.\n\n" + prefix,
    }
    worker_prompts = [
        "Worker 1: Name the primary struct in kv_cache.rs.",
        "Worker 2: Name the primary struct in ledger.rs.",
        "Worker 3: Name the primary struct in transport.rs.",
        "Worker 4: How are errors represented in transport.rs?",
        "Worker 5: How does ledger.rs record usage?",
    ]

    # --- CONTROL: 1 warmup leader + 5 simultaneous workers at t=0 ---
    print(f"  [Exp B] {sanitize_model_name(model)}: Running CONTROL (1 leader + 5 simultaneous)...", flush=True)
    ctrl_id = uuid.uuid4().hex[:12]
    ctrl_session = f"aevitern-expB-ctrl-{ctrl_id}"
    with httpx.Client(http2=False) as c:
        ctrl_leader = call_chat_completion(
            client=c,
            base_url=base_url,
            api_key=api_key,
            model=model,
            messages=[sys_msg, {"role": "user", "content": "Leader warmup: confirm context loaded."}],
            max_tokens=24,
            session_header_name=session_header,
            session_id=ctrl_session,
            close_conn=True,
        )

    def fire_ctrl_worker(i: int) -> dict[str, Any]:
        with httpx.Client(http2=False) as wc:
            res = call_chat_completion(
                client=wc,
                base_url=base_url,
                api_key=api_key,
                model=model,
                messages=[sys_msg, {"role": "user", "content": worker_prompts[i]}],
                max_tokens=48,
                session_header_name=session_header,
                session_id=ctrl_session,
                close_conn=True,
            )
        res["worker"] = i + 1
        return res

    t_ctrl_start = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as ex:
        ctrl_workers = list(ex.map(fire_ctrl_worker, range(5)))
    ctrl_wall_s = round(time.perf_counter() - t_ctrl_start, 2)
    for w in ctrl_workers:
        print(f"    CTRL W{w['worker']}: prompt={w['prompt_tokens']} cached={w['cached_tokens']} hit={w['hit_pct']}%", flush=True)

    # --- TREATMENT: 1 warmup leader -> Wave 1 of 3 staggered 350ms -> Wave 2 of 2 staggered 350ms ---
    print(f"  [Exp B] {sanitize_model_name(model)}: Running TREATMENT (Wave 1: 3 @ 350ms -> Wave 2: 2 @ 350ms)...", flush=True)
    treat_id = uuid.uuid4().hex[:12]
    treat_session = f"aevitern-expB-treat-{treat_id}"
    treat_cache_key = f"aevitern-kv-expB-{treat_id}"
    limits = httpx.Limits(max_connections=5, max_keepalive_connections=5, keepalive_expiry=120.0)
    with httpx.Client(http2=False, limits=limits) as pool_client:
        treat_leader = call_chat_completion(
            client=pool_client,
            base_url=base_url,
            api_key=api_key,
            model=model,
            messages=[sys_msg, {"role": "user", "content": "Leader warmup: confirm context loaded."}],
            max_tokens=24,
            session_header_name=session_header,
            session_id=treat_session,
            prompt_cache_key=treat_cache_key,
            close_conn=False,
        )

        def fire_treat_worker(i: int, delay_s: float) -> dict[str, Any]:
            if delay_s > 0:
                time.sleep(delay_s)
            res = call_chat_completion(
                client=pool_client,
                base_url=base_url,
                api_key=api_key,
                model=model,
                messages=[sys_msg, {"role": "user", "content": worker_prompts[i]}],
                max_tokens=48,
                session_header_name=session_header,
                session_id=treat_session,
                prompt_cache_key=treat_cache_key,
                close_conn=False,
            )
            res["worker"] = i + 1
            return res

        t_treat_start = time.perf_counter()
        # Wave 1: 3 workers staggered 350ms
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as ex1:
            futs1 = [ex1.submit(fire_treat_worker, i, i * 0.35) for i in range(3)]
            wave1 = [f.result() for f in futs1]

        # Adaptive throttle: if any wave1 worker spilled (0% hit), add extra 500ms cooldown before wave 2
        wave1_spills = sum(1 for w in wave1 if w["cached_tokens"] == 0)
        if wave1_spills > 0:
            time.sleep(0.5)

        # Wave 2: 2 workers staggered 350ms
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as ex2:
            futs2 = [ex2.submit(fire_treat_worker, i + 3, i * 0.35) for i in range(2)]
            wave2 = [f.result() for f in futs2]

        treat_wall_s = round(time.perf_counter() - t_treat_start, 2)
        treat_workers = wave1 + wave2
        for w in treat_workers:
            print(f"    TREAT W{w['worker']}: prompt={w['prompt_tokens']} cached={w['cached_tokens']} hit={w['hit_pct']}%", flush=True)

    def summarize_swarm(workers: list[dict[str, Any]], wall_s: float) -> dict[str, Any]:
        hits = [w["hit_pct"] for w in workers]
        spills = sum(1 for w in workers if w["cached_tokens"] == 0)
        tot_cost = sum(w["cost_usd"] for w in workers)
        tot_cold = sum(w["cold_cost_usd"] for w in workers)
        return {
            "worker_kv_hit_min_pct": round(min(hits), 2) if hits else 0.0,
            "worker_kv_hit_avg_pct": round(sum(hits) / len(hits), 2) if hits else 0.0,
            "worker_kv_hit_max_pct": round(max(hits), 2) if hits else 0.0,
            "spill_count": spills,
            "total_cost_usd": round(tot_cost, 6),
            "total_cost_pct_of_cold": round((tot_cost / tot_cold * 100.0) if tot_cold else 0.0, 2),
            "wall_latency_s": wall_s,
        }

    return {
        "control": {
            "leader": ctrl_leader,
            "summary": summarize_swarm(ctrl_workers, ctrl_wall_s),
            "workers": ctrl_workers,
        },
        "treatment": {
            "leader": treat_leader,
            "summary": summarize_swarm(treat_workers, treat_wall_s),
            "workers": treat_workers,
        },
    }


def run_experiment_c(
    base_url: str,
    api_key: str,
    model: str,
    session_header: str,
    files: dict[str, str],
) -> dict[str, Any]:
    print(f"  [Exp C] {sanitize_model_name(model)}: Running Keep-Alive Heartbeat (warm -> 25s -> 1-tok ping -> 25s -> follow-up)...", flush=True)
    prefix = build_20k_prefix(files)
    sys_msg = {
        "role": "system",
        "content": "You are a Rust code reviewer. Keep answers brief.\n\n" + prefix,
    }
    run_id = uuid.uuid4().hex[:12]
    sticky_session = f"aevitern-expC-{run_id}"
    cache_key = f"aevitern-kv-expC-{run_id}"
    limits = httpx.Limits(max_connections=1, max_keepalive_connections=1, keepalive_expiry=120.0)

    with httpx.Client(http2=False, limits=limits) as persistent_client:
        # 1. Warmup
        warmup = call_chat_completion(
            client=persistent_client,
            base_url=base_url,
            api_key=api_key,
            model=model,
            messages=[sys_msg, {"role": "user", "content": "Warmup: state how many Rust files are in context."}],
            max_tokens=32,
            session_header_name=session_header,
            session_id=sticky_session,
            prompt_cache_key=cache_key,
            close_conn=False,
        )
        print(f"    Warmup: prompt={warmup['prompt_tokens']} cached={warmup['cached_tokens']} hit={warmup['hit_pct']}%", flush=True)

        # 2. Sleep 25s
        time.sleep(25.0)

        # 3. 1-token keep-alive ping
        ping = call_chat_completion(
            client=persistent_client,
            base_url=base_url,
            api_key=api_key,
            model=model,
            messages=[sys_msg, {"role": "user", "content": "Ping: reply OK."}],
            max_tokens=1,
            session_header_name=session_header,
            session_id=sticky_session,
            prompt_cache_key=cache_key,
            close_conn=False,
        )
        print(f"    Ping (25s): prompt={ping['prompt_tokens']} cached={ping['cached_tokens']} hit={ping['hit_pct']}% cost=${ping['cost_usd']}", flush=True)

        # 4. Sleep 25s
        time.sleep(25.0)

        # 5. Real follow-up turn
        followup = call_chat_completion(
            client=persistent_client,
            base_url=base_url,
            api_key=api_key,
            model=model,
            messages=[sys_msg, {"role": "user", "content": "Follow-up: list the 3 filenames in context."}],
            max_tokens=48,
            session_header_name=session_header,
            session_id=sticky_session,
            prompt_cache_key=cache_key,
            close_conn=False,
        )
        print(f"    Follow-up (50s): prompt={followup['prompt_tokens']} cached={followup['cached_tokens']} hit={followup['hit_pct']}%", flush=True)

    cold_prefill_cost = warmup["cold_cost_usd"]
    ping_cost = ping["cost_usd"]
    breakeven_ratio = round((cold_prefill_cost / ping_cost), 2) if ping_cost > 0 else 0.0
    spills = sum(1 for step in (ping, followup) if step["cached_tokens"] == 0 or step["hit_pct"] < 20.0)

    return {
        "warmup": warmup,
        "ping": ping,
        "followup": followup,
        "summary": {
            "warmup_prompt_tokens": warmup["prompt_tokens"],
            "ping_kv_hit_pct": ping["hit_pct"],
            "ping_cost_usd": ping_cost,
            "cold_prefill_cost_usd": cold_prefill_cost,
            "breakeven_ratio_cold_over_ping": breakeven_ratio,
            "followup_kv_hit_pct": followup["hit_pct"],
            "spill_count": spills,
        },
    }


def main() -> int:
    api_key = env_required("AEVITERN_LIVE_API_KEY")
    s2_base_url = env_required("AEVITERN_S2_BASE_URL")
    s2_models = [m.strip() for m in env_required("AEVITERN_S2_MODELS").split(",") if m.strip()]
    s1_base_url = env_required("AEVITERN_S1_BASE_URL")
    s1_model = env_required("AEVITERN_S1_MODEL")
    session_header = env_required("AEVITERN_SESSION_HEADER")

    secrets = [api_key, s2_base_url, s1_base_url, "opencode.ai"]
    files = load_rust_files()
    print(f"Loaded {len(files)} Rust files ({sum(len(v) for v in files.values())} bytes total).", flush=True)

    results: dict[str, Any] = {
        "meta": {
            "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "pricing_usd_per_1m": {
                "uncached_input": PRICE_UNCACHED_IN,
                "cached_input": PRICE_CACHED_IN,
                "output": PRICE_OUT,
            },
            "s1_model": s1_model,
            "models": [sanitize_model_name(m) for m in s2_models],
            "files": [name for name, _ in RUST_FILES],
        },
        "models": {},
    }

    for model in s2_models:
        san_model = sanitize_model_name(model)
        print(f"\n=== Benchmarking model: {san_model} ===", flush=True)
        exp_a = run_experiment_a(
            base_url=s2_base_url,
            api_key=api_key,
            model=model,
            s1_base_url=s1_base_url,
            s1_model=s1_model,
            session_header=session_header,
            files=files,
        )
        exp_b = run_experiment_b(
            base_url=s2_base_url,
            api_key=api_key,
            model=model,
            session_header=session_header,
            files=files,
        )
        exp_c = run_experiment_c(
            base_url=s2_base_url,
            api_key=api_key,
            model=model,
            session_header=session_header,
            files=files,
        )
        results["models"][san_model] = {
            "experiment_a": exp_a,
            "experiment_b": exp_b,
            "experiment_c": exp_c,
        }

    sanitized = sanitize_obj(results, secrets)
    OUTPUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT_PATH.write_text(json.dumps(sanitized, indent=2), encoding="utf-8")
    print(f"\nSaved sanitized results to {OUTPUT_PATH}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
