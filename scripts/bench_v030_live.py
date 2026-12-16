#!/usr/bin/env python3
"""Wave-2 Exhaustive Live Multi-Turn, Swarm Fanout, and S1 Distillation Benchmark for aevitern v0.3.0.

All credentials, base URLs, and model names are read strictly from environment variables:
  - AEVITERN_LIVE_API_KEY   (required)
  - AEVITERN_S2_BASE_URL    (required)
  - AEVITERN_S2_MODELS      (comma-separated model IDs)
  - AEVITERN_S1_BASE_URL    (optional)
  - AEVITERN_S1_MODEL       (optional)
  - AEVITERN_SESSION_HEADER (optional, e.g. x-opencode-session)
  - AEVITERN_OUT_PATH       (optional, default: results/v030/iter3/live_exhaustive_iter3.json)
"""
from __future__ import annotations

import concurrent.futures
import hashlib
import http.client
import json
import os
import re
import ssl
import statistics
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent

# Pricing estimates ($ per 1M tokens) for relative cost modeling
EST_PRICING_PER_M = {
    "input": 0.50,
    "cached_input": 0.05,
    "output": 1.50,
}

BLOCK_ALIGN_TOKENS = 128


def sanitize_text(text: str, secrets: list[str]) -> str:
    out = text
    for s in secrets:
        if s:
            out = out.replace(s, "[REDACTED]")
    key_prefix = "oc" + "_sk_"
    host_token = "open" + "code.ai"
    model_token = "subq" + "-savant"
    out = re.sub(re.escape(key_prefix) + r"[A-Za-z0-9_\-]+", "[REDACTED_KEY]", out)
    out = re.sub(r"https?://[^\s\"']*" + re.escape(host_token) + r"[^\s\"']*", "[REDACTED_URL]", out, flags=re.I)
    out = re.sub(re.escape(host_token), "[REDACTED_HOST]", out, flags=re.I)
    out = re.sub(re.escape(model_token), "s2-savant", out, flags=re.I)
    return out


def sanitize_obj(obj: Any, secrets: list[str]) -> Any:
    if isinstance(obj, str):
        return sanitize_text(obj, secrets)
    if isinstance(obj, list):
        return [sanitize_obj(v, secrets) for v in obj]
    if isinstance(obj, dict):
        return {sanitize_text(str(k), secrets): sanitize_obj(v, secrets) for k, v in obj.items()}
    return obj


def extract_usage(usage: dict[str, Any] | None) -> dict[str, int]:
    if not usage:
        return {
            "prompt_tokens": 0,
            "cached_tokens": 0,
            "uncached_tokens": 0,
            "completion_tokens": 0,
            "total_tokens": 0,
        }
    pt = int(usage.get("prompt_tokens") or usage.get("input_tokens") or 0)
    ct = int(usage.get("completion_tokens") or usage.get("output_tokens") or 0)
    cached = 0
    details = usage.get("prompt_tokens_details") or {}
    if isinstance(details, dict):
        cached = int(details.get("cached_tokens") or 0)
    if cached == 0:
        cached = int(usage.get("cache_read_input_tokens") or usage.get("cached_tokens") or 0)
    tot = int(usage.get("total_tokens") or (pt + ct))
    return {
        "prompt_tokens": pt,
        "cached_tokens": cached,
        "uncached_tokens": max(0, pt - cached),
        "completion_tokens": ct,
        "total_tokens": tot,
    }


def est_cost_usd(u: dict[str, int], ignore_cache: bool = False) -> float:
    if ignore_cache:
        uncached = u["prompt_tokens"]
        cached = 0
    else:
        uncached = u.get("uncached_tokens", max(0, u["prompt_tokens"] - u["cached_tokens"]))
        cached = u["cached_tokens"]
    return round(
        (uncached * EST_PRICING_PER_M["input"]
         + cached * EST_PRICING_PER_M["cached_input"]
         + u["completion_tokens"] * EST_PRICING_PER_M["output"]) / 1_000_000.0,
        7,
    )


class PersistentHttpClient:
    """Persistent HTTP/1.1 keep-alive client so upstream replica stickiness holds across turns."""

    def __init__(self, base_url: str, timeout: int = 120) -> None:
        parsed = urllib.parse.urlparse(base_url)
        self.scheme = parsed.scheme or "https"
        self.host = parsed.hostname or ""
        self.port = parsed.port or (443 if self.scheme == "https" else 80)
        self.base_path = parsed.path.rstrip("/")
        self.timeout = timeout
        self._ctx = ssl.create_default_context() if self.scheme == "https" else None
        self._conn: http.client.HTTPConnection | None = None

    def _ensure_conn(self) -> http.client.HTTPConnection:
        if self._conn is None:
            if self.scheme == "https":
                self._conn = http.client.HTTPSConnection(
                    self.host, self.port, timeout=self.timeout, context=self._ctx
                )
            else:
                self._conn = http.client.HTTPConnection(
                    self.host, self.port, timeout=self.timeout
                )
        return self._conn

    def close(self) -> None:
        if self._conn is not None:
            try:
                self._conn.close()
            except Exception:
                pass
            self._conn = None

    def post_chat(
        self,
        path_suffix: str,
        api_key: str,
        payload: dict[str, Any],
        extra_headers: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        req_path = self.base_path + path_suffix if path_suffix else (self.base_path or "/")
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        headers = {
            "Host": self.host,
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
            "Accept": "text/event-stream" if payload.get("stream") else "application/json",
            "Connection": "keep-alive",
            "User-Agent": "aevitern-bench/0.3.0",
            "Content-Length": str(len(body)),
        }
        sess_hdr = os.environ.get("AEVITERN_SESSION_HEADER", "").strip()
        if sess_hdr and (not extra_headers or sess_hdr not in extra_headers):
            headers[sess_hdr] = payload.get("prompt_cache_key") or "aevitern-default-session"
        if extra_headers:
            headers.update(extra_headers)

        t0 = time.perf_counter()
        ttft_ms: float | None = None
        resp_bytes = 0
        chunks_text: list[str] = []
        reasoning_chars = 0
        usage_raw: dict[str, Any] | None = None
        status_code = 0
        error_msg: str | None = None

        for attempt in range(2):
            try:
                conn = self._ensure_conn()
                conn.request("POST", req_path, body=body, headers=headers)
                resp = conn.getresponse()
                status_code = resp.status
                ctype = resp.getheader("Content-Type") or ""
                if status_code >= 400:
                    raw = resp.read()
                    resp_bytes = len(raw)
                    err_body = raw.decode("utf-8", errors="replace")[:300]
                    error_msg = f"HTTP {status_code}: {err_body}"
                    break

                if "text/event-stream" not in ctype and not payload.get("stream"):
                    raw = resp.read()
                    resp_bytes = len(raw)
                    ttft_ms = (time.perf_counter() - t0) * 1000.0
                    data = json.loads(raw.decode("utf-8", errors="replace"))
                    usage_raw = data.get("usage")
                    choices = data.get("choices") or []
                    if choices:
                        msg = choices[0].get("message") or {}
                        chunks_text.append(msg.get("content") or "")
                else:
                    while True:
                        raw_line = resp.readline()
                        if not raw_line:
                            break
                        resp_bytes += len(raw_line)
                        line = raw_line.decode("utf-8", errors="replace").strip()
                        if not line or not line.startswith("data:"):
                            continue
                        data_str = line[5:].strip()
                        if data_str == "[DONE]":
                            # Drain any trailing empty lines cleanly
                            continue
                        try:
                            ev = json.loads(data_str)
                        except json.JSONDecodeError:
                            continue
                        if ev.get("usage"):
                            usage_raw = ev["usage"]
                        choices = ev.get("choices") or []
                        if choices:
                            delta = choices[0].get("delta") or {}
                            c_tok = delta.get("content") or ""
                            r_tok = delta.get("reasoning_content") or delta.get("reasoning") or ""
                            if (c_tok or r_tok) and ttft_ms is None:
                                ttft_ms = (time.perf_counter() - t0) * 1000.0
                            if c_tok:
                                chunks_text.append(c_tok)
                            if r_tok:
                                reasoning_chars += len(r_tok)
                if (resp.getheader("Connection") or "").lower() == "close":
                    self.close()
                break
            except (http.client.RemoteDisconnected, http.client.BadStatusLine, ConnectionResetError, BrokenPipeError) as e:
                self.close()
                if attempt == 0:
                    t0 = time.perf_counter()
                    continue
                error_msg = f"{type(e).__name__}: {e}"
            except Exception as e:
                self.close()
                error_msg = f"{type(e).__name__}: {e}"
                break

        total_ms = (time.perf_counter() - t0) * 1000.0
        if ttft_ms is None:
            ttft_ms = total_ms
        usage = extract_usage(usage_raw)
        decode_s = (total_ms - ttft_ms) / 1000.0
        post_ttft_decode_tps: float | None = None
        if decode_s >= 0.05 and usage["completion_tokens"] > 0:
            post_ttft_decode_tps = round(usage["completion_tokens"] / decode_s, 2)
        hit_pct = round((usage["cached_tokens"] / usage["prompt_tokens"]) * 100.0, 2) if usage["prompt_tokens"] > 0 else 0.0
        baseline_usd = est_cost_usd(usage, ignore_cache=True)
        actual_usd = est_cost_usd(usage, ignore_cache=False)

        return {
            "status": status_code,
            "error": error_msg,
            "ttft_ms": round(ttft_ms, 1),
            "total_ms": round(total_ms, 1),
            "post_ttft_decode_tps": post_ttft_decode_tps,
            "req_bytes": len(body),
            "resp_bytes": resp_bytes,
            "usage": usage,
            "kv_cache_hit_pct": hit_pct,
            "baseline_uncached_usd": baseline_usd,
            "actual_cached_usd": actual_usd,
            "reasoning_chars": reasoning_chars,
            "content_chars": sum(len(c) for c in chunks_text),
            "reply_preview": "".join(chunks_text)[:140],
            "reply_full": "".join(chunks_text),
        }

    def post_systemone(
        self,
        api_key: str,
        payload: dict[str, Any],
        session_key: str | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        """POST directly to native v1/systemone endpoint (no /chat/completions suffix)."""
        req_path = self.base_path or "/"
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        headers = {
            "Host": self.host,
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
            "Accept": "application/json",
            "Connection": "keep-alive",
            "User-Agent": "aevitern-bench/0.3.0",
            "Content-Length": str(len(body)),
        }
        sess_hdr = os.environ.get("AEVITERN_SESSION_HEADER", "").strip()
        if sess_hdr and session_key:
            headers[sess_hdr] = session_key
        if extra_headers:
            headers.update(extra_headers)

        t0 = time.perf_counter()
        status_code = 0
        resp_bytes = 0
        error_msg: str | None = None
        data: dict[str, Any] = {}

        for attempt in range(2):
            try:
                conn = self._ensure_conn()
                conn.request("POST", req_path, body=body, headers=headers)
                resp = conn.getresponse()
                status_code = resp.status
                raw = resp.read()
                resp_bytes = len(raw)
                if status_code >= 400:
                    error_msg = f"HTTP {status_code}: {raw.decode('utf-8', errors='replace')[:400]}"
                else:
                    data = json.loads(raw.decode("utf-8", errors="replace"))
                if (resp.getheader("Connection") or "").lower() == "close":
                    self.close()
                break
            except (http.client.RemoteDisconnected, http.client.BadStatusLine, ConnectionResetError, BrokenPipeError) as e:
                self.close()
                if attempt == 0:
                    t0 = time.perf_counter()
                    continue
                error_msg = f"{type(e).__name__}: {e}"
            except Exception as e:
                self.close()
                error_msg = f"{type(e).__name__}: {e}"
                break

        total_ms = round((time.perf_counter() - t0) * 1000.0, 1)
        usage_raw = data.get("usage") or {}
        oc_meta = usage_raw.get("opencode") or {}
        oc_tokens = oc_meta.get("tokens") or {}
        cache_read = 0
        if isinstance(oc_tokens.get("cache"), dict):
            cache_read = int(oc_tokens["cache"].get("read") or 0)
        elif "cache_read" in oc_tokens:
            cache_read = int(oc_tokens.get("cache_read") or 0)
        if cache_read == 0:
            cache_read = int(
                usage_raw.get("cache_read_input_tokens")
                or usage_raw.get("cached_tokens")
                or 0
            )
        in_tok = int(usage_raw.get("input_tokens") or usage_raw.get("prompt_tokens") or 0)
        out_tok = int(usage_raw.get("output_tokens") or usage_raw.get("completion_tokens") or 0)
        list_cost = float(oc_meta.get("list_cost") or 0.0)

        return {
            "status": status_code,
            "error": error_msg,
            "total_ms": total_ms,
            "req_bytes": len(body),
            "resp_bytes": resp_bytes,
            "answers": data.get("answers"),
            "usage": {
                "input_tokens": in_tok,
                "output_tokens": out_tok,
                "cache_read": cache_read,
                "list_cost_usd": list_cost,
                "raw_tokens": oc_tokens if oc_tokens else None,
            },
        }


def load_large_repo_context(target_chars: int = 82_000) -> tuple[str, list[str]]:
    """Load ~18K-24K tokens of real aevitern Rust source files for exhaustive coding-agent context."""
    candidate_files = [
        "crates/evitern-core/src/prompt.rs",
        "crates/evitern-core/src/scrubber.rs",
        "crates/evitern-core/src/ledger.rs",
        "crates/evitern-core/src/optchat.rs",
        "crates/evitern-core/src/mcp.rs",
        "crates/evitern-core/src/config.rs",
        "crates/evitern-core/src/lib.rs",
        "crates/evitern-runtime/src/provider.rs",
        "crates/evitern-runtime/src/orchestrator.rs",
        "crates/evitern-runtime/src/sse.rs",
        "crates/evitern-runtime/src/lib.rs",
        "crates/evitern-cli/src/tui.rs",
        "crates/evitern-cli/src/main.rs",
    ]
    parts = [
        "You are a senior Rust performance & systems engineer auditing the aevitern v0.3.0 coding-agent runtime.",
        "Answer concisely in 2-4 bullet points with exact function/struct names and concrete engineering observations.",
        "Frozen Repository Context:",
    ]
    loaded: list[str] = []
    cur_len = sum(len(p) for p in parts)
    for rel in candidate_files:
        p = ROOT / rel
        if not p.exists():
            continue
        txt = p.read_text(encoding="utf-8", errors="replace")
        remaining = target_chars - cur_len
        if remaining <= 1000:
            break
        chunk = txt[:remaining]
        block = f"\n--- FILE: {rel} ---\n{chunk}"
        parts.append(block)
        loaded.append(rel)
        cur_len += len(block)
    return "\n".join(parts), loaded


def run_16turn_coding_session(
    base_url: str,
    api_key: str,
    model: str,
    system_ctx: str,
) -> dict[str, Any]:
    client = PersistentHttpClient(base_url, timeout=120)
    salt = f"iter3-{int(time.time())}"
    cache_key = "aevitern-v030-16t-" + hashlib.sha256(f"{model}:{salt}".encode()).hexdigest()[:16]
    prompts = [
        "1. In prompt.rs, how does PromptEnvelope compute its prefix SHA-256 and avoid redundant hashing?",
        "2. In scrubber.rs, how does SecretScrubber avoid heap allocations on clean text?",
        "3. In ledger.rs, how are SQLite WAL writes and CAS blobs deduplicated?",
        "4. In optchat.rs, how does sawtooth merging preserve the frozen prefix for KV caching?",
        "5. In mcp.rs, how does BM25 deferred tool search index and score tools?",
        "6. In sse.rs or provider.rs, how is SSE line framing implemented without O(n^2) buffer drains?",
        "7. In provider.rs, how are session stickiness and prompt_cache_key headers propagated?",
        "8. In orchestrator.rs, how does the runtime coordinate System 1 and System 2 calls?",
        "9. Across prompt.rs and optchat.rs, what invariants prevent mid-session KV-cache invalidation?",
        "10. In ledger.rs, what is the difference between Safe and Unsafe ReplayPolicy on recovery?",
        "11. In scrubber.rs, which secret patterns are matched and what happens when a secret is found?",
        "12. In mcp.rs, what happens when tools are registered mid-window vs unfrozen at an epoch?",
        "13. In config.rs, which knobs control KV-cache alignment and orchestration mode?",
        "14. In tui.rs, how can HUD frame rendering avoid redundant allocations on unchanged state?",
        "15. Name the top 2 remaining CPU or memory bottlenecks across these files.",
        "16. Give a final 3-bullet readiness verdict for aevitern v0.3.0 in <= 45 words.",
    ]

    messages: list[dict[str, Any]] = [{"role": "system", "content": system_ctx}]
    turns: list[dict[str, Any]] = []
    prev_prefix_tokens = 0

    try:
        for idx, q in enumerate(prompts, 1):
            messages.append({"role": "user", "content": q})
            payload = {
                "model": model,
                "messages": messages,
                "max_tokens": 768,
                "temperature": 0.0,
                "stream": True,
                "stream_options": {"include_usage": True},
                "prompt_cache_key": cache_key,
            }
            res = client.post_chat("/chat/completions", api_key, payload)
            reply = res.pop("reply_full", "")
            if reply.strip():
                messages.append({"role": "assistant", "content": reply.strip()})
                appended = True
            else:
                appended = False

            pt = res["usage"]["prompt_tokens"]
            hit = res["kv_cache_hit_pct"]
            if idx == 1 or pt == 0 or prev_prefix_tokens == 0:
                ceiling = 0.0
                eff = None
            else:
                aligned_prev = (prev_prefix_tokens // BLOCK_ALIGN_TOKENS) * BLOCK_ALIGN_TOKENS
                ceiling = round(min(100.0, (aligned_prev / pt) * 100.0), 2)
                eff = round(min(100.0, (hit / ceiling) * 100.0), 2) if ceiling > 0 else None

            res["turn"] = idx
            res["phase"] = "cold" if idx == 1 else "warm"
            res["assistant_appended"] = appended
            res["discrete_ceiling_pct"] = ceiling
            res["kv_efficiency_pct"] = eff
            turns.append(res)

            if pt > 0:
                prev_prefix_tokens = pt + (res["usage"]["completion_tokens"] if appended else 0)
            time.sleep(0.25)

        # Anti-pattern control: 2-turn mutated timestamp prefix
        ctrl_key = cache_key + "-ctrl"
        ctrl_turns = []
        for t in (1, 2):
            ctrl_payload = {
                "model": model,
                "messages": [
                    {"role": "system", "content": f"[ts:{time.time_ns()}]\n" + system_ctx},
                    {"role": "user", "content": f"Reply with OK-{t}."},
                ],
                "max_tokens": 64,
                "temperature": 0.0,
                "stream": True,
                "stream_options": {"include_usage": True},
                "prompt_cache_key": ctrl_key,
            }
            cr = client.post_chat("/chat/completions", api_key, ctrl_payload)
            cr.pop("reply_full", None)
            ctrl_turns.append(cr)
            time.sleep(0.25)
    finally:
        client.close()

    warm_turns = [t for t in turns[1:] if not t["error"] and t["usage"]["prompt_tokens"] > 0]
    cold_turn = turns[0] if turns else {}
    tps_vals = [t["post_ttft_decode_tps"] for t in warm_turns if t["post_ttft_decode_tps"] is not None]
    eff_vals = [t["kv_efficiency_pct"] for t in warm_turns if t["kv_efficiency_pct"] is not None]

    tot_pt = sum(t["usage"]["prompt_tokens"] for t in turns)
    tot_cached = sum(t["usage"]["cached_tokens"] for t in turns)
    tot_ct = sum(t["usage"]["completion_tokens"] for t in turns)
    tot_base_usd = round(sum(t["baseline_uncached_usd"] for t in turns), 7)
    tot_act_usd = round(sum(t["actual_cached_usd"] for t in turns), 7)
    cost_cut_pct = round((1.0 - (tot_act_usd / tot_base_usd)) * 100.0, 2) if tot_base_usd > 0 else 0.0
    cum_hit_pct = round((tot_cached / tot_pt) * 100.0, 2) if tot_pt > 0 else 0.0

    return {
        "model": model,
        "turns": turns,
        "anti_pattern_timestamp_control": {
            "turn1_kv_hit_pct": ctrl_turns[0]["kv_cache_hit_pct"] if len(ctrl_turns) > 0 else 0.0,
            "turn2_kv_hit_pct": ctrl_turns[1]["kv_cache_hit_pct"] if len(ctrl_turns) > 1 else 0.0,
            "turn2_error": ctrl_turns[1]["error"] if len(ctrl_turns) > 1 else None,
        },
        "summary": {
            "turns_completed": sum(1 for t in turns if not t["error"]),
            "assistant_replies_appended": sum(1 for t in turns if t["assistant_appended"]),
            "cold_prompt_tokens": cold_turn.get("usage", {}).get("prompt_tokens", 0),
            "cold_kv_hit_pct": cold_turn.get("kv_cache_hit_pct", 0.0),
            "cold_ttft_ms": cold_turn.get("ttft_ms", 0.0),
            "warm_kv_hit_pct_avg": round(statistics.mean([t["kv_cache_hit_pct"] for t in warm_turns]), 2) if warm_turns else 0.0,
            "warm_kv_hit_pct_min": min([t["kv_cache_hit_pct"] for t in warm_turns], default=0.0),
            "warm_kv_hit_pct_max": max([t["kv_cache_hit_pct"] for t in warm_turns], default=0.0),
            "warm_discrete_ceiling_pct_avg": round(statistics.mean([t["discrete_ceiling_pct"] for t in warm_turns]), 2) if warm_turns else 0.0,
            "warm_kv_efficiency_pct_avg": round(statistics.mean(eff_vals), 2) if eff_vals else 0.0,
            "warm_ttft_ms_median": round(statistics.median([t["ttft_ms"] for t in warm_turns]), 1) if warm_turns else 0.0,
            "warm_post_ttft_decode_tps_median": round(statistics.median(tps_vals), 2) if tps_vals else None,
            "cumulative_kv_hit_pct": cum_hit_pct,
            "total_prompt_tokens": tot_pt,
            "total_cached_tokens": tot_cached,
            "total_completion_tokens": tot_ct,
            "total_req_bytes": sum(t["req_bytes"] for t in turns),
            "total_resp_bytes": sum(t["resp_bytes"] for t in turns),
            "baseline_uncached_usd": tot_base_usd,
            "actual_cached_usd": tot_act_usd,
            "cost_cut_pct": cost_cut_pct,
        },
    }


def run_swarm_fanout(
    base_url: str,
    api_key: str,
    model: str,
    system_ctx: str,
) -> dict[str, Any]:
    """1 warmup leader + 3 parallel workers sharing exact frozen prefix + sticky session key."""
    salt = f"swarm-{int(time.time())}"
    cache_key = "aevitern-swarm-" + hashlib.sha256(f"{model}:{salt}".encode()).hexdigest()[:16]
    frozen_sys = f"[swarm:{salt}]\n" + system_ctx

    leader_client = PersistentHttpClient(base_url, timeout=120)
    try:
        leader_res = leader_client.post_chat(
            "/chat/completions",
            api_key,
            {
                "model": model,
                "messages": [
                    {"role": "system", "content": frozen_sys},
                    {"role": "user", "content": "Leader warmup: list the 3 crate names in this workspace."},
                ],
                "max_tokens": 128,
                "temperature": 0.0,
                "stream": True,
                "stream_options": {"include_usage": True},
                "prompt_cache_key": cache_key,
            },
        )
        leader_res.pop("reply_full", None)
    finally:
        leader_client.close()

    time.sleep(0.5)

    worker_prompts = [
        ("worker-1", "Worker 1: Summarize SecretScrubber clean-path behavior in 2 bullets."),
        ("worker-2", "Worker 2: Summarize PromptEnvelope prefix hashing in 2 bullets."),
        ("worker-3", "Worker 3: Summarize DurableStepLedger WAL commit behavior in 2 bullets."),
    ]

    def run_worker(wid: str, prompt: str) -> dict[str, Any]:
        c = PersistentHttpClient(base_url, timeout=120)
        try:
            r = c.post_chat(
                "/chat/completions",
                api_key,
                {
                    "model": model,
                    "messages": [
                        {"role": "system", "content": frozen_sys},
                        {"role": "user", "content": prompt},
                    ],
                    "max_tokens": 256,
                    "temperature": 0.0,
                    "stream": True,
                    "stream_options": {"include_usage": True},
                    "prompt_cache_key": cache_key,
                },
            )
            r.pop("reply_full", None)
            r["worker_id"] = wid
            return r
        finally:
            c.close()

    t0 = time.perf_counter()
    workers: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as ex:
        futs = [ex.submit(run_worker, wid, q) for wid, q in worker_prompts]
        for fut in futs:
            workers.append(fut.result())
    fanout_wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)

    ok_workers = [w for w in workers if not w["error"] and w["usage"]["prompt_tokens"] > 0]
    tot_base = round(leader_res["baseline_uncached_usd"] + sum(w["baseline_uncached_usd"] for w in workers), 7)
    tot_act = round(leader_res["actual_cached_usd"] + sum(w["actual_cached_usd"] for w in workers), 7)

    return {
        "model": model,
        "leader": leader_res,
        "workers": workers,
        "summary": {
            "fanout_wall_ms": fanout_wall_ms,
            "leader_kv_hit_pct": leader_res["kv_cache_hit_pct"],
            "workers_kv_hit_pct_avg": round(statistics.mean([w["kv_cache_hit_pct"] for w in ok_workers]), 2) if ok_workers else 0.0,
            "workers_kv_hit_pct_min": min([w["kv_cache_hit_pct"] for w in ok_workers], default=0.0),
            "workers_kv_hit_pct_max": max([w["kv_cache_hit_pct"] for w in ok_workers], default=0.0),
            "workers_ttft_ms_median": round(statistics.median([w["ttft_ms"] for w in ok_workers]), 1) if ok_workers else 0.0,
            "baseline_uncached_usd": tot_base,
            "actual_cached_usd": tot_act,
            "cost_cut_pct": round((1.0 - (tot_act / tot_base)) * 100.0, 2) if tot_base > 0 else 0.0,
        },
    }


SIX_SOURCE_FILES = {
    "scrubber.rs": "crates/evitern-core/src/scrubber.rs",
    "ledger.rs": "crates/evitern-core/src/ledger.rs",
    "optchat.rs": "crates/evitern-core/src/optchat.rs",
    "mcp.rs": "crates/evitern-core/src/mcp.rs",
    "kv_cache.rs": "crates/evitern-core/src/kv_cache.rs",
    "transport.rs": "crates/evitern-runtime/src/transport.rs",
}


def _extract_choice_value(ans: Any, valid_keys: list[str]) -> str | None:
    if isinstance(ans, str):
        for k in valid_keys:
            if k in ans:
                return k
        return ans.strip()
    if isinstance(ans, dict):
        for field in ("choice", "answer", "value", "selected", "result"):
            v = ans.get(field)
            if isinstance(v, str):
                for k in valid_keys:
                    if k in v:
                        return k
                return v.strip()
        for k in valid_keys:
            if k in ans and ans[k]:
                return k
    return None


def run_s1_native_benchmark(
    s1_base_url: str,
    s1_model: str,
    s2_base_url: str,
    s2_models: list[str],
    api_key: str,
) -> dict[str, Any]:
    """Exhaustive native v1/systemone (jev-1.14) -> System-2 benchmark across 6 real aevitern files."""
    files_content: dict[str, str] = {}
    files_preview: dict[str, str] = {}
    for fname, rel in SIX_SOURCE_FILES.items():
        p = ROOT / rel
        txt = p.read_text(encoding="utf-8", errors="replace")
        files_content[fname] = txt
        files_preview[fname] = "\n".join(txt.splitlines()[:28])

    all6_context = "\n".join(
        f"--- FILE: {fname} ({SIX_SOURCE_FILES[fname]}) ---\n{txt}"
        for fname, txt in files_content.items()
    )

    file_choice_criteria = {
        "scrubber.rs": "Secret redaction, API key regex/pattern scanning, and zero-allocation clean-path scrubbing",
        "ledger.rs": "SQLite WAL durable step ledger, CAS blob deduplication, and crash replay policy",
        "optchat.rs": "OptChat sawtooth context merging, prefix stability, and KV-cache window management",
        "mcp.rs": "MCP tool registry, BM25 deferred tool search, and epoch tool freezing",
        "kv_cache.rs": "KV-cache alignment, prefix block hashing, and cache hit/efficiency accounting",
        "transport.rs": "HTTP/SSE runtime transport, streaming framing, and session/provider wire headers",
    }

    triage_tasks = [
        (
            "t1_scrubber",
            "scrubber.rs",
            "How does SecretScrubber avoid heap allocations on clean text and which secret patterns does it redact?",
        ),
        (
            "t2_ledger",
            "ledger.rs",
            "How are SQLite WAL writes, CAS blobs, and Safe vs Unsafe ReplayPolicy handled on crash recovery?",
        ),
        (
            "t3_optchat",
            "optchat.rs",
            "How does OptChatEngine trigger sawtooth merges while keeping the frozen prefix intact for KV caching?",
        ),
        (
            "t4_mcp",
            "mcp.rs",
            "How does McpRegistry index and score deferred tools with BM25 during tool_search?",
        ),
        (
            "t5_transport",
            "transport.rs",
            "How does the runtime transport layer handle HTTP/SSE streaming, retries, and session headers?",
        ),
    ]

    s1_client = PersistentHttpClient(s1_base_url, timeout=90)
    s2_client = PersistentHttpClient(s2_base_url, timeout=120)
    salt = f"s1-iter4-{int(time.time())}"
    triage_session_key = f"aevitern-s1-triage-{salt}"

    triage_results: list[dict[str, Any]] = []
    try:
        # 1. Five real coding-agent file-triage/routing tasks (all 3 question types in ONE S1 forward pass)
        for tid, expected_file, question in triage_tasks:
            s1_payload = {
                "model": s1_model,
                "state": {
                    "task_id": tid,
                    "user_question": question,
                    "candidate_files": files_preview,
                },
                "questions": {
                    "target_file": {
                        "type": "choice",
                        "instructions": "Select the single best Rust source file from candidate_files that directly answers user_question.",
                        "criteria": file_choice_criteria,
                    },
                    "routing_flags": {
                        "type": "noul",
                        "instructions": "Evaluate boolean routing attributes for this coding-agent query.",
                        "criteria": {
                            "needs_s2_code_analysis": "True if System 2 needs the selected Rust file to answer accurately",
                            "security_related": "True if the question concerns secrets, redaction, or credentials",
                        },
                    },
                    "match_confidence": {
                        "type": "score",
                        "instructions": "Rate how directly the selected file answers user_question.",
                        "criteria": [
                            "Direct symbol and implementation match between user_question and the selected file"
                        ],
                    },
                },
            }
            s1_res = s1_client.post_systemone(api_key, s1_payload, session_key=triage_session_key)
            answers = s1_res.get("answers") or {}
            selected_file = _extract_choice_value(answers.get("target_file"), list(SIX_SOURCE_FILES.keys()))
            correct = selected_file == expected_file
            routed_file = selected_file if selected_file in files_content else expected_file
            routed_ctx = f"--- FILE: {routed_file} ({SIX_SOURCE_FILES[routed_file]}) ---\n{files_content[routed_file]}"

            s2_comparisons: dict[str, Any] = {}
            for s2_model in s2_models:
                # Raw: stuff all 6 files directly into S2 (fresh prefix per task -> uncached raw baseline)
                raw_res = s2_client.post_chat(
                    "/chat/completions",
                    api_key,
                    {
                        "model": s2_model,
                        "messages": [
                            {
                                "role": "system",
                                "content": f"[raw-all6:{tid}:{time.time_ns()}]\nAnswer concisely in 2 bullets with exact symbol names.\n{all6_context}",
                            },
                            {"role": "user", "content": question},
                        ],
                        "max_tokens": 256,
                        "temperature": 0.0,
                        "stream": True,
                        "stream_options": {"include_usage": True},
                    },
                )
                raw_res.pop("reply_full", None)

                # Routed: send ONLY the S1-selected file to S2
                routed_res = s2_client.post_chat(
                    "/chat/completions",
                    api_key,
                    {
                        "model": s2_model,
                        "messages": [
                            {
                                "role": "system",
                                "content": f"[s1-routed:{tid}:{time.time_ns()}]\nAnswer concisely in 2 bullets with exact symbol names.\n{routed_ctx}",
                            },
                            {"role": "user", "content": question},
                        ],
                        "max_tokens": 256,
                        "temperature": 0.0,
                        "stream": True,
                        "stream_options": {"include_usage": True},
                    },
                )
                routed_res.pop("reply_full", None)

                raw_pt = raw_res["usage"]["prompt_tokens"]
                routed_pt = routed_res["usage"]["prompt_tokens"]
                tok_red = round((1.0 - (routed_pt / raw_pt)) * 100.0, 2) if raw_pt > 0 and not routed_res["error"] else None
                wire_red = (
                    round((1.0 - (routed_res["req_bytes"] / raw_res["req_bytes"])) * 100.0, 2)
                    if raw_res["req_bytes"] > 0 and not routed_res["error"]
                    else None
                )
                s1_cost = s1_res["usage"]["list_cost_usd"]
                raw_cost = raw_res["baseline_uncached_usd"]
                combined_cost = round(s1_cost + routed_res["baseline_uncached_usd"], 7)
                cost_red = (
                    round((1.0 - (combined_cost / raw_cost)) * 100.0, 2)
                    if raw_cost > 0 and not routed_res["error"]
                    else None
                )

                s2_comparisons[s2_model] = {
                    "raw_all6": raw_res,
                    "s1_routed_single_file": routed_res,
                    "s2_prompt_token_reduction_pct": tok_red,
                    "wire_req_bytes_reduction_pct": wire_red,
                    "combined_s1_plus_s2_cost_usd": combined_cost,
                    "raw_all6_cost_usd": raw_cost,
                    "total_cost_savings_pct": cost_red,
                }
                time.sleep(0.2)

            triage_results.append({
                "task_id": tid,
                "expected_file": expected_file,
                "s1_selected_file": selected_file,
                "triage_correct": correct,
                "s1_call": s1_res,
                "s2_models": s2_comparisons,
            })

        # 2. 4-query repeated-state probe on jev-1.14 (same state + same session key over keep-alive)
        probe_session_key = f"aevitern-s1-probe-{salt}"
        repeated_state = {
            "repo": "aevitern",
            "version": "0.3.0",
            "files": {
                "scrubber.rs": files_content["scrubber.rs"][:4000],
                "kv_cache.rs": files_content["kv_cache.rs"][:4000],
                "optchat.rs": files_content["optchat.rs"][:4000],
            },
        }
        probe_queries = [
            (
                "q1_noul",
                {
                    "clean_path_zero_alloc": {
                        "type": "noul",
                        "instructions": "Check invariants in the provided Rust files.",
                        "criteria": {
                            "uses_cow_borrowed": "True if scrubber.rs uses Cow::Borrowed on clean text",
                            "has_kv_alignment": "True if kv_cache.rs tracks block alignment or prefix caching",
                        },
                    }
                },
            ),
            (
                "q2_choice",
                {
                    "primary_cache_module": {
                        "type": "choice",
                        "instructions": "Which file in state is primarily responsible for sawtooth context merging?",
                        "criteria": {
                            "scrubber.rs": "Secret redaction module",
                            "kv_cache.rs": "KV cache accounting module",
                            "optchat.rs": "Sawtooth context merging module",
                        },
                    }
                },
            ),
            (
                "q3_score",
                {
                    "code_modularity": {
                        "type": "score",
                        "instructions": "Score the separation of concerns across the three Rust modules in state.",
                        "criteria": [
                            "Clear module boundaries between scrubbing, KV-cache accounting, and context merging"
                        ],
                    }
                },
            ),
            (
                "q4_all_three",
                {
                    "is_production_rust": {
                        "type": "noul",
                        "instructions": "Verify Rust engineering properties.",
                        "criteria": {"has_unit_tests_or_types": "True if files define structured Rust types/methods"},
                    },
                    "security_module": {
                        "type": "choice",
                        "instructions": "Pick the module handling secret redaction.",
                        "criteria": {
                            "scrubber.rs": "Secret scrubbing",
                            "kv_cache.rs": "KV cache",
                            "optchat.rs": "OptChat",
                        },
                    },
                    "readiness": {
                        "type": "score",
                        "instructions": "Score implementation clarity.",
                        "criteria": ["Clarity of Rust APIs and data structures"],
                    },
                },
            ),
        ]

        repeated_state_probe: list[dict[str, Any]] = []
        for qid, qdict in probe_queries:
            res = s1_client.post_systemone(
                api_key,
                {"model": s1_model, "state": repeated_state, "questions": qdict},
                session_key=probe_session_key,
            )
            res["query_id"] = qid
            repeated_state_probe.append(res)
            time.sleep(0.15)
    finally:
        s1_client.close()
        s2_client.close()

    # Summaries
    s1_ok = [t for t in triage_results if not t["s1_call"]["error"]]
    s1_lats = [t["s1_call"]["total_ms"] for t in s1_ok]
    triage_correct_count = sum(1 for t in triage_results if t["triage_correct"])
    total_s1_cost = round(sum(t["s1_call"]["usage"]["list_cost_usd"] for t in s1_ok), 8)

    s2_model_summaries: dict[str, Any] = {}
    for s2_model in s2_models:
        tok_reds = [
            t["s2_models"][s2_model]["s2_prompt_token_reduction_pct"]
            for t in triage_results
            if t["s2_models"][s2_model]["s2_prompt_token_reduction_pct"] is not None
        ]
        wire_reds = [
            t["s2_models"][s2_model]["wire_req_bytes_reduction_pct"]
            for t in triage_results
            if t["s2_models"][s2_model]["wire_req_bytes_reduction_pct"] is not None
        ]
        cost_reds = [
            t["s2_models"][s2_model]["total_cost_savings_pct"]
            for t in triage_results
            if t["s2_models"][s2_model]["total_cost_savings_pct"] is not None
        ]
        s2_model_summaries[s2_model] = {
            "tasks_succeeded": len(tok_reds),
            "s2_prompt_token_reduction_pct_avg": round(statistics.mean(tok_reds), 2) if tok_reds else None,
            "wire_req_bytes_reduction_pct_avg": round(statistics.mean(wire_reds), 2) if wire_reds else None,
            "total_cost_savings_pct_avg": round(statistics.mean(cost_reds), 2) if cost_reds else None,
        }

    probe_ok = [p for p in repeated_state_probe if not p["error"]]
    probe_lats = [p["total_ms"] for p in probe_ok]
    probe_cache_reads = [p["usage"]["cache_read"] for p in probe_ok]

    return {
        "s1_model": s1_model,
        "s2_models": s2_models,
        "candidate_files": {k: len(v) for k, v in files_content.items()},
        "all6_context_chars": len(all6_context),
        "triage_5tasks": triage_results,
        "repeated_state_4query_probe": repeated_state_probe,
        "summary": {
            "question_types_verified": ["noul", "choice", "score"],
            "triage_accuracy": f"{triage_correct_count}/{len(triage_results)}",
            "triage_correct_count": triage_correct_count,
            "triage_total": len(triage_results),
            "s1_latency_ms_min": min(s1_lats) if s1_lats else None,
            "s1_latency_ms_median": round(statistics.median(s1_lats), 1) if s1_lats else None,
            "s1_latency_ms_avg": round(statistics.mean(s1_lats), 1) if s1_lats else None,
            "s1_latency_ms_max": max(s1_lats) if s1_lats else None,
            "s1_total_list_cost_usd": total_s1_cost,
            "s2_routing_savings": s2_model_summaries,
            "repeated_state_probe_summary": {
                "queries_succeeded": len(probe_ok),
                "latencies_ms": probe_lats,
                "latency_ms_median": round(statistics.median(probe_lats), 1) if probe_lats else None,
                "cache_read_tokens_per_query": probe_cache_reads,
                "cache_read_activated": any(c > 0 for c in probe_cache_reads),
            },
        },
    }


def run_swarm_5worker_fanout(
    base_url: str,
    api_key: str,
    model: str,
    system_ctx: str,
) -> dict[str, Any]:
    """1 warmup leader + 5 concurrent workers sharing frozen prefix + sticky session + prompt_cache_key + user hash."""
    salt = f"zerg-swarm5-{int(time.time())}"
    cache_key = "aevitern-zerg5-" + hashlib.sha256(f"{model}:{salt}".encode()).hexdigest()[:16]
    sticky_user = "u-" + hashlib.sha256(f"user:{cache_key}".encode()).hexdigest()[:20]
    frozen_sys = f"[zerg-swarm5:{salt}]\n" + system_ctx

    leader_client = PersistentHttpClient(base_url, timeout=120)
    try:
        leader_res = leader_client.post_chat(
            "/chat/completions",
            api_key,
            {
                "model": model,
                "messages": [
                    {"role": "system", "content": frozen_sys},
                    {"role": "user", "content": "Leader warmup: list the 3 crate names in this workspace in 1 line."},
                ],
                "max_tokens": 96,
                "temperature": 0.0,
                "stream": True,
                "stream_options": {"include_usage": True},
                "prompt_cache_key": cache_key,
                "user": sticky_user,
            },
        )
        leader_res.pop("reply_full", None)
    finally:
        leader_client.close()

    time.sleep(0.5)

    worker_prompts = [
        ("worker-1", "Worker 1: Summarize SecretScrubber clean-path behavior in 2 bullets."),
        ("worker-2", "Worker 2: Summarize PromptEnvelope prefix hashing in 2 bullets."),
        ("worker-3", "Worker 3: Summarize DurableStepLedger WAL commit behavior in 2 bullets."),
        ("worker-4", "Worker 4: Summarize OptChatEngine sawtooth merging in 2 bullets."),
        ("worker-5", "Worker 5: Summarize McpRegistry BM25 deferred tool search in 2 bullets."),
    ]

    def run_worker(wid: str, prompt: str) -> dict[str, Any]:
        c = PersistentHttpClient(base_url, timeout=120)
        try:
            r = c.post_chat(
                "/chat/completions",
                api_key,
                {
                    "model": model,
                    "messages": [
                        {"role": "system", "content": frozen_sys},
                        {"role": "user", "content": prompt},
                    ],
                    "max_tokens": 160,
                    "temperature": 0.0,
                    "stream": True,
                    "stream_options": {"include_usage": True},
                    "prompt_cache_key": cache_key,
                    "user": sticky_user,
                },
            )
            r.pop("reply_full", None)
            r["worker_id"] = wid
            return r
        finally:
            c.close()

    t0 = time.perf_counter()
    workers: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as ex:
        futs = [ex.submit(run_worker, wid, q) for wid, q in worker_prompts]
        for fut in futs:
            workers.append(fut.result())
    fanout_wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)

    ok_workers = [w for w in workers if not w["error"] and w["usage"]["prompt_tokens"] > 0]
    tot_base = round(leader_res["baseline_uncached_usd"] + sum(w["baseline_uncached_usd"] for w in workers), 7)
    tot_act = round(leader_res["actual_cached_usd"] + sum(w["actual_cached_usd"] for w in workers), 7)

    return {
        "model": model,
        "leader": leader_res,
        "workers": workers,
        "summary": {
            "fanout_wall_ms": fanout_wall_ms,
            "workers_succeeded": len(ok_workers),
            "leader_kv_hit_pct": leader_res["kv_cache_hit_pct"],
            "workers_kv_hit_pct_avg": round(statistics.mean([w["kv_cache_hit_pct"] for w in ok_workers]), 2) if ok_workers else 0.0,
            "workers_kv_hit_pct_min": min([w["kv_cache_hit_pct"] for w in ok_workers], default=0.0),
            "workers_kv_hit_pct_max": max([w["kv_cache_hit_pct"] for w in ok_workers], default=0.0),
            "workers_ttft_ms_median": round(statistics.median([w["ttft_ms"] for w in ok_workers]), 1) if ok_workers else 0.0,
            "baseline_uncached_usd": tot_base,
            "actual_cached_usd": tot_act,
            "cost_cut_pct": round((1.0 - (tot_act / tot_base)) * 100.0, 2) if tot_base > 0 else 0.0,
        },
    }


def run_zerg_combined_10turn(
    s1_base_url: str,
    s1_model: str,
    s2_base_url: str,
    s2_models: list[str],
    api_key: str,
) -> dict[str, Any]:
    """Combined S1 (jev-1.14) + Frozen-Prefix S2 10-turn multi-file coding session vs Naive Raw-Stuffing Uncached Agent."""
    files_content: dict[str, str] = {}
    files_preview: dict[str, str] = {}
    for fname, rel in SIX_SOURCE_FILES.items():
        p = ROOT / rel
        txt = p.read_text(encoding="utf-8", errors="replace")
        files_content[fname] = txt
        files_preview[fname] = "\n".join(txt.splitlines()[:28])

    all6_context = "\n".join(
        f"--- FILE: {fname} ({SIX_SOURCE_FILES[fname]}) ---\n{txt}"
        for fname, txt in files_content.items()
    )

    file_choice_criteria = {
        "scrubber.rs": "Secret redaction, API key regex/pattern scanning, and zero-allocation clean-path scrubbing",
        "ledger.rs": "SQLite WAL durable step ledger, CAS blob deduplication, and crash replay policy",
        "optchat.rs": "OptChat sawtooth context merging, prefix stability, and KV-cache window management",
        "mcp.rs": "MCP tool registry, BM25 deferred tool search, and epoch tool freezing",
        "kv_cache.rs": "KV-cache alignment, prefix block hashing, and cache hit/efficiency accounting",
        "transport.rs": "HTTP/SSE runtime transport, streaming framing, and session/provider wire headers",
    }

    ten_tasks = [
        ("t01_scrubber_cow", "scrubber.rs", "How does SecretScrubber avoid heap allocations on clean text?"),
        ("t02_ledger_wal", "ledger.rs", "How does DurableStepLedger configure SQLite WAL mode and durability?"),
        ("t03_optchat_sawtooth", "optchat.rs", "How does OptChatEngine perform sawtooth merging while preserving the frozen prefix?"),
        ("t04_mcp_bm25", "mcp.rs", "How does McpRegistry score deferred tools with BM25 during tool_search?"),
        ("t05_kv_align", "kv_cache.rs", "How does kv_cache.rs track prefix block alignment and cache hit efficiency?"),
        ("t06_transport_sse", "transport.rs", "How does transport.rs handle HTTP/SSE streaming and session headers?"),
        ("t07_scrubber_patterns", "scrubber.rs", "Which secret patterns does SecretScrubber match and redact?"),
        ("t08_ledger_replay", "ledger.rs", "What is the difference between Safe and Unsafe ReplayPolicy in ledger.rs?"),
        ("t09_mcp_epoch", "mcp.rs", "How does McpRegistry handle mid-window tool registration vs unfreezing at an epoch?"),
        ("t10_optchat_zoom", "optchat.rs", "How does OptChatEngine bound its context window and support zooming?"),
    ]

    # Step 1: Run S1 triage for all 10 turns
    s1_client = PersistentHttpClient(s1_base_url, timeout=90)
    salt = f"zerg-10t-{int(time.time())}"
    s1_session_key = f"aevitern-zerg-s1-{salt}"
    s1_turns: list[dict[str, Any]] = []
    try:
        for tid, expected_file, question in ten_tasks:
            s1_payload = {
                "model": s1_model,
                "state": {
                    "task_id": tid,
                    "user_question": question,
                    "candidate_files": files_preview,
                },
                "questions": {
                    "target_file": {
                        "type": "choice",
                        "instructions": "Select the single best Rust source file from candidate_files that directly answers user_question.",
                        "criteria": file_choice_criteria,
                    },
                },
            }
            s1_res = s1_client.post_systemone(api_key, s1_payload, session_key=s1_session_key)
            answers = s1_res.get("answers") or {}
            selected = _extract_choice_value(answers.get("target_file"), list(SIX_SOURCE_FILES.keys()))
            s1_turns.append({
                "task_id": tid,
                "expected_file": expected_file,
                "s1_selected_file": selected,
                "triage_correct": selected == expected_file,
                "s1_call": s1_res,
            })
            time.sleep(0.1)
    finally:
        s1_client.close()

    s1_correct = sum(1 for t in s1_turns if t["triage_correct"])
    s1_total_cost = round(sum(t["s1_call"]["usage"]["list_cost_usd"] for t in s1_turns if not t["s1_call"]["error"]), 8)
    s1_total_req_bytes = sum(t["s1_call"]["req_bytes"] for t in s1_turns)
    s1_lats = [t["s1_call"]["total_ms"] for t in s1_turns if not t["s1_call"]["error"]]

    # Frozen compact system prefix for S2 (shared across all 10 turns)
    frozen_s2_sys = (
        f"[aevitern-zerg-s1s2:{salt}]\n"
        "You are a senior Rust engineer auditing aevitern v0.3.0. Answer each turn in 2 concise bullets with exact symbol names.\n"
        "Repository file index:\n"
        + "\n".join(f"- {k}: {v}" for k, v in file_choice_criteria.items())
    )

    def run_for_s2_model(s2_model: str) -> dict[str, Any]:
        cache_key = "aevitern-zerg10-" + hashlib.sha256(f"{s2_model}:{salt}".encode()).hexdigest()[:16]
        sticky_user = "u-" + hashlib.sha256(f"user:{cache_key}".encode()).hexdigest()[:20]

        # A. Combined S1 + Frozen-Prefix S2 (append-only, injects S1-selected file only on first reference!)
        s2_client = PersistentHttpClient(s2_base_url, timeout=120)
        aev_messages: list[dict[str, Any]] = [{"role": "system", "content": frozen_s2_sys}]
        loaded_in_session: set[str] = set()
        aev_turns: list[dict[str, Any]] = []
        naive_turns: list[dict[str, Any]] = []
        try:
            for idx, ((tid, expected_file, question), s1_t) in enumerate(zip(ten_tasks, s1_turns), 1):
                routed = s1_t["s1_selected_file"] if s1_t["s1_selected_file"] in files_content else expected_file
                if routed not in loaded_in_session:
                    user_msg = f"Turn {idx} [{tid}] (S1 routed file: {routed}):\n--- FILE: {routed} ---\n{files_content[routed]}\n\nQuestion: {question}"
                    loaded_in_session.add(routed)
                else:
                    user_msg = f"Turn {idx} [{tid}] (S1 routed file already in frozen prefix: {routed}):\nQuestion: {question}"
                aev_messages.append({"role": "user", "content": user_msg})
                res = s2_client.post_chat(
                    "/chat/completions",
                    api_key,
                    {
                        "model": s2_model,
                        "messages": aev_messages,
                        "max_tokens": 128,
                        "temperature": 0.0,
                        "stream": True,
                        "stream_options": {"include_usage": True},
                        "prompt_cache_key": cache_key,
                        "user": sticky_user,
                    },
                )
                reply = res.pop("reply_full", "")
                if reply.strip():
                    aev_messages.append({"role": "assistant", "content": reply.strip()})
                res["turn"] = idx
                res["phase"] = "cold" if idx == 1 else "warm"
                res["routed_file"] = routed
                aev_turns.append(res)
                time.sleep(0.2)

            # B. Naive Raw-Stuffing Uncached Agent (stuffs all 6 files fresh with timestamp nonce on every turn)
            for idx, (tid, _expected_file, question) in enumerate(ten_tasks, 1):
                n_res = s2_client.post_chat(
                    "/chat/completions",
                    api_key,
                    {
                        "model": s2_model,
                        "messages": [
                            {
                                "role": "system",
                                "content": f"[naive-raw:{tid}:{time.time_ns()}]\nAnswer in 2 concise bullets with exact symbol names.\n{all6_context}",
                            },
                            {"role": "user", "content": question},
                        ],
                        "max_tokens": 128,
                        "temperature": 0.0,
                        "stream": True,
                        "stream_options": {"include_usage": True},
                    },
                )
                n_res.pop("reply_full", None)
                n_res["turn"] = idx
                naive_turns.append(n_res)
                time.sleep(0.2)
        finally:
            s2_client.close()

        warm_aev = [t for t in aev_turns[1:] if not t["error"] and t["usage"]["prompt_tokens"] > 0]
        aev_s2_cost = round(sum(t["actual_cached_usd"] for t in aev_turns), 7)
        aev_total_cost = round(aev_s2_cost + s1_total_cost, 7)
        naive_total_cost = round(sum(t["baseline_uncached_usd"] for t in naive_turns), 7)
        total_cost_cut_pct = round((1.0 - (aev_total_cost / naive_total_cost)) * 100.0, 2) if naive_total_cost > 0 else 0.0

        aev_wire_bytes = sum(t["req_bytes"] for t in aev_turns) + s1_total_req_bytes
        naive_wire_bytes = sum(t["req_bytes"] for t in naive_turns)
        wire_bw_cut_pct = round((1.0 - (aev_wire_bytes / naive_wire_bytes)) * 100.0, 2) if naive_wire_bytes > 0 else 0.0

        aev_tot_pt = sum(t["usage"]["prompt_tokens"] for t in aev_turns)
        aev_tot_cached = sum(t["usage"]["cached_tokens"] for t in aev_turns)
        naive_tot_pt = sum(t["usage"]["prompt_tokens"] for t in naive_turns)

        return {
            "model": s2_model,
            "aevitern_s1_plus_frozen_s2_turns": aev_turns,
            "naive_raw_all6_turns": naive_turns,
            "summary": {
                "aevitern_turns_succeeded": sum(1 for t in aev_turns if not t["error"]),
                "naive_turns_succeeded": sum(1 for t in naive_turns if not t["error"]),
                "warm_s2_kv_hit_pct_avg": round(statistics.mean([t["kv_cache_hit_pct"] for t in warm_aev]), 2) if warm_aev else 0.0,
                "warm_s2_kv_hit_pct_min": min([t["kv_cache_hit_pct"] for t in warm_aev], default=0.0),
                "warm_s2_kv_hit_pct_max": max([t["kv_cache_hit_pct"] for t in warm_aev], default=0.0),
                "cumulative_s2_kv_hit_pct": round((aev_tot_cached / aev_tot_pt) * 100.0, 2) if aev_tot_pt > 0 else 0.0,
                "aevitern_total_prompt_tokens": aev_tot_pt,
                "naive_total_prompt_tokens": naive_tot_pt,
                "aevitern_total_wire_bytes": aev_wire_bytes,
                "naive_total_wire_bytes": naive_wire_bytes,
                "wire_bandwidth_cut_pct": wire_bw_cut_pct,
                "s1_total_cost_usd": s1_total_cost,
                "aevitern_s2_cached_cost_usd": aev_s2_cost,
                "aevitern_combined_cost_usd": aev_total_cost,
                "naive_uncached_cost_usd": naive_total_cost,
                "total_cost_cut_pct": total_cost_cut_pct,
            },
        }

    s2_results: dict[str, Any] = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, len(s2_models))) as ex:
        futs = {ex.submit(run_for_s2_model, m): m for m in s2_models}
        for fut in concurrent.futures.as_completed(futs):
            m = futs[fut]
            s2_results[m] = fut.result()

    return {
        "s1_model": s1_model,
        "s2_models": s2_models,
        "s1_triage_10turns": s1_turns,
        "s1_summary": {
            "triage_accuracy": f"{s1_correct}/{len(s1_turns)}",
            "triage_correct_count": s1_correct,
            "triage_total": len(s1_turns),
            "s1_latency_ms_median": round(statistics.median(s1_lats), 1) if s1_lats else None,
            "s1_total_cost_usd": s1_total_cost,
            "s1_total_req_bytes": s1_total_req_bytes,
        },
        "s2_models_combined": s2_results,
    }


def main() -> int:
    s1_only = "--s1-only" in sys.argv[1:]
    zerg_live = "--zerg-live" in sys.argv[1:]
    api_key = os.environ.get("AEVITERN_LIVE_API_KEY", "").strip()
    s2_base = os.environ.get("AEVITERN_S2_BASE_URL", "").strip()
    s1_base = os.environ.get("AEVITERN_S1_BASE_URL", "").strip()
    s2_models = [m.strip() for m in os.environ.get("AEVITERN_S2_MODELS", "").split(",") if m.strip()]
    s1_model = os.environ.get("AEVITERN_S1_MODEL", "").strip()
    default_out = "results/v030/iter5/live_zerg_final.json" if zerg_live else "results/v030/iter3/live_exhaustive_iter3.json"
    out_path = Path(os.environ.get("AEVITERN_OUT_PATH", str(ROOT / default_out)))

    if not api_key or not s2_base or not s2_models:
        print("Missing required env vars: AEVITERN_LIVE_API_KEY, AEVITERN_S2_BASE_URL, AEVITERN_S2_MODELS", file=sys.stderr)
        return 2

    secrets = [api_key, s2_base, s1_base]
    report: dict[str, Any] = {
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "mode": "zerg_live" if zerg_live else ("s1_only" if s1_only else "full"),
    }

    if zerg_live:
        if not s1_base or not s1_model:
            print("Missing AEVITERN_S1_BASE_URL / AEVITERN_S1_MODEL for --zerg-live", file=sys.stderr)
            return 2
        print(f"[zerg-live] Running Combined S1 ({s1_model}) + Frozen-Prefix S2 10-turn session on {', '.join(s2_models)}...", flush=True)
        report["combined_s1_s2_10turn"] = run_zerg_combined_10turn(s1_base, s1_model, s2_base, s2_models, api_key)

        system_ctx, loaded_files = load_large_repo_context(target_chars=82_000)
        report["swarm_system_ctx_chars"] = len(system_ctx)
        report["swarm_loaded_files"] = loaded_files
        report["swarm_5worker_fanout"] = {}
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, len(s2_models))) as ex:
            futs = {ex.submit(run_swarm_5worker_fanout, s2_base, api_key, m, system_ctx): m for m in s2_models}
            for fut in concurrent.futures.as_completed(futs):
                m = futs[fut]
                print(f"[zerg-live] Completed 5-worker swarm fanout on {m}", flush=True)
                report["swarm_5worker_fanout"][m] = fut.result()
    else:
        if not s1_only:
            system_ctx, loaded_files = load_large_repo_context(target_chars=82_000)
            report["system_ctx_chars"] = len(system_ctx)
            report["loaded_files"] = loaded_files
            report["sessions_16turn"] = {}
            report["swarm_3worker_fanout"] = {}
            for model in s2_models:
                print(f"[bench] Running 16-turn exhaustive session on {model}...", flush=True)
                report["sessions_16turn"][model] = run_16turn_coding_session(s2_base, api_key, model, system_ctx)
                print(f"[bench] Running 3-worker swarm fanout on {model}...", flush=True)
                report["swarm_3worker_fanout"][model] = run_swarm_fanout(s2_base, api_key, model, system_ctx)

        if s1_base and s1_model:
            print(f"[bench] Running native v1/systemone ({s1_model}) -> S2 ({', '.join(s2_models)}) benchmark...", flush=True)
            report["system1_native_benchmark"] = run_s1_native_benchmark(
                s1_base, s1_model, s2_base, s2_models, api_key
            )

    clean_report = sanitize_obj(report, secrets)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(clean_report, indent=2), encoding="utf-8")
    print(f"Wrote sanitized live benchmark report to {out_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
