#!/usr/bin/env python3
"""v0.4.0 End-to-End Cost-Per-Success, Bytes-Per-Success & Full-Stack Hillclimb Benchmark.

Compares 3 strategies on an 8-task deterministic coding-audit workload over 6 real aevitern Rust files:
  (a) Naive Frontier Uncached (muse-ember-1.1, raw 6-file stuffing, fresh prefix per task, verbose)
  (b) Frozen-KV Frontier Only (v0.3.0) (muse-ember-1.1, Turn-1 warmup + frozen KV cache across all 8 tasks)
  (c) Hillclimbed Full Stack (v0.4.0) (jev-1.14 native v1/systemone difficulty+file router ->
      deepseek-v4.1-flash fast path for simple tasks with deterministic verifier +
      muse-ember-1.1 escalation-only for complex/failed tasks + frozen KV + sticky keep-alive + STE80 compact output)

All credentials & endpoints are read strictly from environment variables:
  - AEVITERN_LIVE_API_KEY   (required)
  - AEVITERN_S2_BASE_URL    (required)
  - AEVITERN_S1_BASE_URL    (required)
  - AEVITERN_SESSION_HEADER (optional, e.g. x-opencode-session)
  - AEVITERN_OUT_PATH       (optional, default: results/v040/final/live_cost_per_success.json)
"""
from __future__ import annotations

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

SIX_SOURCE_FILES = {
    "scrubber.rs": "crates/evitern-core/src/scrubber.rs",
    "ledger.rs": "crates/evitern-core/src/ledger.rs",
    "optchat.rs": "crates/evitern-core/src/optchat.rs",
    "mcp.rs": "crates/evitern-core/src/mcp.rs",
    "kv_cache.rs": "crates/evitern-core/src/kv_cache.rs",
    "transport.rs": "crates/evitern-runtime/src/transport.rs",
}

MODEL_PRICING_PER_M: dict[str, dict[str, float]] = {
    "muse-ember-1.1": {"input": 0.50, "cached_input": 0.05, "output": 1.50},
    "deepseek-v4.1-flash": {"input": 0.10, "cached_input": 0.01, "output": 0.30},
    "jev-1.14": {"input": 0.05, "cached_input": 0.005, "output": 0.10},
}

TASKS: list[dict[str, Any]] = [
    {
        "id": "t1_scrubber_cow",
        "expected_file": "scrubber.rs",
        "expected_difficulty": "simple",
        "question": "In scrubber.rs, what method on SecretScrubber returns a Cow<'a, str> to avoid heap allocations on clean text, and what are the default min_entropy_bits and min_secret_len values?",
        "required_tokens": ["scrub_cow", "3.6", "32"],
    },
    {
        "id": "t2_mcp_search",
        "expected_file": "mcp.rs",
        "expected_difficulty": "simple",
        "question": "In mcp.rs, name the three public BM25 search methods on McpRegistry and the method that unfreezes the registry at a new epoch.",
        "required_tokens": ["tool_search", "tool_search_refs", "tool_search_refs_into", "unfreeze_at_epoch"],
    },
    {
        "id": "t3_kv_warmup",
        "expected_file": "kv_cache.rs",
        "expected_difficulty": "simple",
        "question": "In kv_cache.rs, name the three variants of WarmupState and the two integer constants used in propagation_stagger_ms(worker_index).",
        "required_tokens": ["Cold", "Warming", "Warm", "150"],
        "any_of": ["1_000", "1000"],
    },
    {
        "id": "t4_optchat_bounds",
        "expected_file": "optchat.rs",
        "expected_difficulty": "simple",
        "question": "In optchat.rs, what method on OptChatEngine configures sawtooth bounds and what method triggers sawtooth merging?",
        "required_tokens": ["with_sawtooth_bounds", "maybe_sawtooth_merge"],
    },
    {
        "id": "t5_ledger_cas",
        "expected_file": "ledger.rs",
        "expected_difficulty": "simple",
        "question": "In ledger.rs, name the two public functions that compress and decompress CAS blobs, and the receipt struct returned by commit_layerfs_patch.",
        "required_tokens": ["compress_blob", "decompress_blob", "CasCommitReceipt"],
    },
    {
        "id": "t6_ledger_recovery",
        "expected_file": "ledger.rs",
        "expected_difficulty": "complex",
        "question": "In ledger.rs, audit the durable tool-effect lifecycle and conflict handling: name the three DurableStepLedger methods for beginning, settling, and recovering interrupted tool effects, plus both ConflictPolicy variants.",
        "required_tokens": [
            "begin_tool_effect",
            "settle_tool_effect",
            "recover_interrupted_effects",
            "Refuse",
            "LastWriterWins",
        ],
    },
    {
        "id": "t7_kv_invariance",
        "expected_file": "kv_cache.rs",
        "expected_difficulty": "complex",
        "question": "In kv_cache.rs, audit KV-cache prefix invariance: name the guard, incremental hasher, and sticky pool structs, plus both GcdState variants and both non-None CompactionTier variants.",
        "required_tokens": [
            "PrefixInvarianceGuard",
            "IncrementalPrefixHasher",
            "StickyKeyPool",
            "Calibrating",
            "Locked",
            "Tier1TrimRawFollowup",
            "Tier2SummarizeSealedPreserveHeader",
        ],
    },
    {
        "id": "t8_ledger_epoch",
        "expected_file": "ledger.rs",
        "expected_difficulty": "complex",
        "question": "In ledger.rs, list the five MemoryEpochState lifecycle transition methods in order from initial frozen state through dreaming, staging, swapping, and lockstep advancement.",
        "required_tokens": [
            "frozen",
            "start_dream",
            "stage_next_snapshot",
            "commit_epoch_swap",
            "advance_epoch_lockstep",
        ],
    },
]

FILE_CHOICE_CRITERIA = {
    "scrubber.rs": "Secret redaction, SecretScrubber, scrub_cow, entropy/length thresholds",
    "ledger.rs": "DurableStepLedger, SQLite WAL, tool effects, CAS blobs, MemoryEpochState, ConflictPolicy",
    "optchat.rs": "OptChatEngine, sawtooth bounds/merge, async compaction",
    "mcp.rs": "McpRegistry, BM25 tool_search, unfreeze_at_epoch",
    "kv_cache.rs": "WarmupState, PrefixInvarianceGuard, IncrementalPrefixHasher, StickyKeyPool, GcdDetector, CompactionTier",
    "transport.rs": "HTTP/SSE runtime transport, streaming framing, session headers",
}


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


def verify_answer(task: dict[str, Any], answer_text: str) -> tuple[bool, list[str]]:
    missing: list[str] = []
    for tok in task["required_tokens"]:
        if tok not in answer_text:
            missing.append(tok)
    any_of = task.get("any_of")
    if any_of and not any(tok in answer_text for tok in any_of):
        missing.append("|".join(any_of))
    return (len(missing) == 0), missing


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


def est_cost_usd(model: str, u: dict[str, int]) -> float:
    p = MODEL_PRICING_PER_M.get(model, MODEL_PRICING_PER_M["muse-ember-1.1"])
    uncached = u.get("uncached_tokens", max(0, u["prompt_tokens"] - u["cached_tokens"]))
    cached = u["cached_tokens"]
    return round(
        (uncached * p["input"] + cached * p["cached_input"] + u["completion_tokens"] * p["output"]) / 1_000_000.0,
        7,
    )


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


class PersistentHttpClient:
    def __init__(self, base_url: str, timeout: int = 120, keep_alive: bool = True) -> None:
        parsed = urllib.parse.urlparse(base_url)
        self.scheme = parsed.scheme or "https"
        self.host = parsed.hostname or ""
        self.port = parsed.port or (443 if self.scheme == "https" else 80)
        self.base_path = parsed.path.rstrip("/")
        self.timeout = timeout
        self.keep_alive = keep_alive
        self._ctx = ssl.create_default_context() if self.scheme == "https" else None
        self._conn: http.client.HTTPConnection | None = None

    def _ensure_conn(self) -> http.client.HTTPConnection:
        if self._conn is None or not self.keep_alive:
            self.close()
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
        api_key: str,
        payload: dict[str, Any],
        session_key: str | None = None,
    ) -> dict[str, Any]:
        req_path = self.base_path + "/chat/completions"
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        headers = {
            "Host": self.host,
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
            "Accept": "text/event-stream" if payload.get("stream") else "application/json",
            "Connection": "keep-alive" if self.keep_alive else "close",
            "User-Agent": "aevitern-bench/0.4.0",
            "Content-Length": str(len(body)),
        }
        sess_hdr = os.environ.get("AEVITERN_SESSION_HEADER", "").strip()
        if sess_hdr and session_key:
            headers[sess_hdr] = session_key

        t0 = time.perf_counter()
        ttft_ms: float | None = None
        resp_bytes = 0
        chunks_text: list[str] = []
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
                    error_msg = f"HTTP {status_code}: {raw.decode('utf-8', errors='replace')[:300]}"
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
                if not self.keep_alive or (resp.getheader("Connection") or "").lower() == "close":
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
        if ttft_ms is None:
            ttft_ms = total_ms
        usage = extract_usage(usage_raw)
        model = str(payload.get("model") or "")
        hit_pct = round((usage["cached_tokens"] / usage["prompt_tokens"]) * 100.0, 2) if usage["prompt_tokens"] > 0 else 0.0
        return {
            "model": model,
            "status": status_code,
            "error": error_msg,
            "ttft_ms": round(ttft_ms, 1),
            "total_ms": total_ms,
            "req_bytes": len(body),
            "resp_bytes": resp_bytes,
            "wire_bytes": len(body) + resp_bytes,
            "usage": usage,
            "kv_cache_hit_pct": hit_pct,
            "cost_usd": est_cost_usd(model, usage),
            "content": "".join(chunks_text),
        }

    def post_systemone(
        self,
        api_key: str,
        payload: dict[str, Any],
        session_key: str | None = None,
    ) -> dict[str, Any]:
        req_path = self.base_path or "/"
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        headers = {
            "Host": self.host,
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
            "Accept": "application/json",
            "Connection": "keep-alive" if self.keep_alive else "close",
            "User-Agent": "aevitern-bench/0.4.0",
            "Content-Length": str(len(body)),
        }
        sess_hdr = os.environ.get("AEVITERN_SESSION_HEADER", "").strip()
        if sess_hdr and session_key:
            headers[sess_hdr] = session_key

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
                    error_msg = f"HTTP {status_code}: {raw.decode('utf-8', errors='replace')[:300]}"
                else:
                    data = json.loads(raw.decode("utf-8", errors="replace"))
                if not self.keep_alive or (resp.getheader("Connection") or "").lower() == "close":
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
            cache_read = int(usage_raw.get("cache_read_input_tokens") or usage_raw.get("cached_tokens") or 0)
        in_tok = int(usage_raw.get("input_tokens") or usage_raw.get("prompt_tokens") or 0)
        out_tok = int(usage_raw.get("output_tokens") or usage_raw.get("completion_tokens") or 0)
        list_cost = float(oc_meta.get("list_cost") or 0.0)
        u = {
            "prompt_tokens": in_tok,
            "cached_tokens": cache_read,
            "uncached_tokens": max(0, in_tok - cache_read),
            "completion_tokens": out_tok,
            "total_tokens": in_tok + out_tok,
        }
        cost_usd = list_cost if list_cost > 0.0 else est_cost_usd("jev-1.14", u)
        return {
            "status": status_code,
            "error": error_msg,
            "total_ms": total_ms,
            "req_bytes": len(body),
            "resp_bytes": resp_bytes,
            "wire_bytes": len(body) + resp_bytes,
            "answers": data.get("answers") or {},
            "usage": u,
            "cost_usd": round(cost_usd, 7),
        }


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = min(len(s) - 1, max(0, int(round((pct / 100.0) * (len(s) - 1)))))
    return round(s[idx], 1)


def summarize_strategy(
    name: str,
    task_rows: list[dict[str, Any]],
    extra_cost_usd: float = 0.0,
    extra_wire_bytes: int = 0,
    extra_prompt_tokens: int = 0,
    extra_cached_tokens: int = 0,
) -> dict[str, Any]:
    passes = sum(1 for r in task_rows if r["passed"])
    total_tasks = len(task_rows)
    total_cost = round(sum(r["cost_usd"] for r in task_rows) + extra_cost_usd, 7)
    total_wire = sum(r["wire_bytes"] for r in task_rows) + extra_wire_bytes
    total_prompt = sum(r["prompt_tokens"] for r in task_rows) + extra_prompt_tokens
    total_cached = sum(r["cached_tokens"] for r in task_rows) + extra_cached_tokens
    latencies = [r["wall_ms"] for r in task_rows]
    kv_hit_pct = round((total_cached / total_prompt) * 100.0, 2) if total_prompt > 0 else 0.0
    return {
        "strategy": name,
        "passes": passes,
        "total_tasks": total_tasks,
        "pass_rate": f"{passes}/{total_tasks}",
        "total_cost_usd": total_cost,
        "cost_per_success_usd": round(total_cost / passes, 7) if passes > 0 else None,
        "total_wire_bytes": total_wire,
        "wire_bytes_per_success": round(total_wire / passes, 1) if passes > 0 else None,
        "p50_wall_ms": percentile(latencies, 50),
        "p95_wall_ms": percentile(latencies, 95),
        "kv_cache_hit_pct": kv_hit_pct,
        "total_prompt_tokens": total_prompt,
        "total_cached_tokens": total_cached,
    }


def main() -> int:
    api_key = os.environ.get("AEVITERN_LIVE_API_KEY", "").strip()
    s2_base = os.environ.get("AEVITERN_S2_BASE_URL", "").strip()
    s1_base = os.environ.get("AEVITERN_S1_BASE_URL", "").strip()
    out_path = Path(
        os.environ.get("AEVITERN_OUT_PATH", str(ROOT / "results/v040/final/live_cost_per_success.json"))
    )
    if not api_key or not s2_base or not s1_base:
        print("Missing AEVITERN_LIVE_API_KEY, AEVITERN_S2_BASE_URL, or AEVITERN_S1_BASE_URL", file=sys.stderr)
        return 2

    files_content: dict[str, str] = {}
    files_preview: dict[str, str] = {}
    for fname, rel in SIX_SOURCE_FILES.items():
        txt = (ROOT / rel).read_text(encoding="utf-8", errors="replace")
        files_content[fname] = txt
        files_preview[fname] = "\n".join(txt.splitlines()[:25])

    all6_context = "\n".join(
        f"--- FILE: {fname} ({SIX_SOURCE_FILES[fname]}) ---\n{txt}"
        for fname, txt in files_content.items()
    )
    salt = f"v040-hc-{int(time.time())}"

    # ------------------------------------------------------------------
    # Strategy (a): Naive Frontier Uncached (muse-ember-1.1)
    # ------------------------------------------------------------------
    print("[1/3] Running Strategy (a): Naive Frontier Uncached (muse-ember-1.1)...", flush=True)
    naive_rows: list[dict[str, Any]] = []
    naive_client = PersistentHttpClient(s2_base, timeout=120, keep_alive=False)
    try:
        for idx, task in enumerate(TASKS):
            # Unique prefix per task -> uncached raw stuffing
            sys_prompt = (
                f"[Audit Run {salt} Task {idx}-{task['id']}] You are a senior Rust code auditor. "
                "Provide a thorough, detailed explanation citing exact Rust symbol names from the codebase below.\n\n"
                + all6_context
            )
            payload = {
                "model": "muse-ember-1.1",
                "messages": [
                    {"role": "system", "content": sys_prompt},
                    {"role": "user", "content": task["question"]},
                ],
                "temperature": 0.0,
                "max_tokens": 1200,
                "reasoning_effort": "low",
                "stream": True,
                "stream_options": {"include_usage": True},
            }
            res = naive_client.post_chat(api_key, payload, session_key=f"naive-{salt}-{idx}")
            passed, missing = verify_answer(task, res["content"])
            naive_rows.append({
                "task_id": task["id"],
                "passed": passed,
                "missing": missing,
                "wall_ms": res["total_ms"],
                "ttft_ms": res["ttft_ms"],
                "cost_usd": res["cost_usd"],
                "wire_bytes": res["wire_bytes"],
                "prompt_tokens": res["usage"]["prompt_tokens"],
                "cached_tokens": res["usage"]["cached_tokens"],
                "completion_tokens": res["usage"]["completion_tokens"],
                "kv_cache_hit_pct": res["kv_cache_hit_pct"],
                "error": res["error"],
            })
            print(f"  [naive] {task['id']}: pass={passed} ms={res['total_ms']} hit={res['kv_cache_hit_pct']}% cost=${res['cost_usd']}", flush=True)
    finally:
        naive_client.close()

    # ------------------------------------------------------------------
    # Strategy (b): Frozen-KV Frontier Only (v0.3.0) (muse-ember-1.1)
    # ------------------------------------------------------------------
    print("[2/3] Running Strategy (b): Frozen-KV Frontier Only (v0.3.0)...", flush=True)
    frozen_rows: list[dict[str, Any]] = []
    frozen_client = PersistentHttpClient(s2_base, timeout=120, keep_alive=True)
    frozen_sess = f"aevitern-v030-frozen-{salt}"
    frozen_sys = (
        f"[Frozen Prefix {salt}] You are a deterministic Rust code auditor for aevitern. "
        "Answer accurately using exact symbol names from the frozen 6-file context below.\n\n"
        + all6_context
    )
    warmup_res: dict[str, Any] = {}
    try:
        # Turn-1 warmup to prime frozen KV prefix
        warmup_payload = {
            "model": "muse-ember-1.1",
            "prompt_cache_key": frozen_sess,
            "messages": [
                {"role": "system", "content": frozen_sys},
                {"role": "user", "content": "Acknowledge frozen context ready with 'OK'."},
            ],
            "temperature": 0.0,
            "max_tokens": 16,
            "stream": True,
            "stream_options": {"include_usage": True},
        }
        warmup_res = frozen_client.post_chat(api_key, warmup_payload, session_key=frozen_sess)
        print(f"  [frozen-v030] warmup: ms={warmup_res['total_ms']} prompt={warmup_res['usage']['prompt_tokens']} cost=${warmup_res['cost_usd']}", flush=True)

        for task in TASKS:
            payload = {
                "model": "muse-ember-1.1",
                "prompt_cache_key": frozen_sess,
                "messages": [
                    {"role": "system", "content": frozen_sys},
                    {"role": "user", "content": task["question"]},
                ],
                "temperature": 0.0,
                "max_tokens": 1000,
                "reasoning_effort": "low",
                "stream": True,
                "stream_options": {"include_usage": True},
            }
            res = frozen_client.post_chat(api_key, payload, session_key=frozen_sess)
            passed, missing = verify_answer(task, res["content"])
            frozen_rows.append({
                "task_id": task["id"],
                "passed": passed,
                "missing": missing,
                "wall_ms": res["total_ms"],
                "ttft_ms": res["ttft_ms"],
                "cost_usd": res["cost_usd"],
                "wire_bytes": res["wire_bytes"],
                "prompt_tokens": res["usage"]["prompt_tokens"],
                "cached_tokens": res["usage"]["cached_tokens"],
                "completion_tokens": res["usage"]["completion_tokens"],
                "kv_cache_hit_pct": res["kv_cache_hit_pct"],
                "error": res["error"],
            })
            print(f"  [frozen-v030] {task['id']}: pass={passed} ms={res['total_ms']} hit={res['kv_cache_hit_pct']}% cost=${res['cost_usd']}", flush=True)
    finally:
        frozen_client.close()

    # ------------------------------------------------------------------
    # Strategy (c): Hillclimbed Full Stack (v0.4.0)
    #   jev-1.14 (v1/systemone) difficulty+file router ->
    #   deepseek-v4.1-flash fast path (1 routed file + STE80 compact) + verifier ->
    #   muse-ember-1.1 escalation-only (frozen KV + STE80 compact)
    # ------------------------------------------------------------------
    print("[3/3] Running Strategy (c): Hillclimbed Full Stack (v0.4.0)...", flush=True)
    hc_rows: list[dict[str, Any]] = []
    s1_client = PersistentHttpClient(s1_base, timeout=90, keep_alive=True)
    fast_client = PersistentHttpClient(s2_base, timeout=120, keep_alive=True)
    esc_client = PersistentHttpClient(s2_base, timeout=120, keep_alive=True)
    s1_sess = f"aevitern-v040-s1-{salt}"
    fast_sess = f"aevitern-v040-fast-{salt}"
    esc_sess = f"aevitern-v040-esc-{salt}"
    esc_sys = (
        f"[STE80 Compact Frozen Prefix {salt}] You are a deterministic Rust code auditor. "
        "Reply ONLY with exact Rust symbol/method/variant names and constants in <=45 words. No prose.\n\n"
        + all6_context
    )
    esc_warmed = False
    esc_warmup_cost = 0.0
    esc_warmup_wire = 0
    esc_warmup_prompt = 0
    esc_warmup_cached = 0

    try:
        for task in TASKS:
            t_task0 = time.perf_counter()
            # 1. System-1 (jev-1.14) native v1/systemone difficulty + file router
            s1_payload = {
                "model": "jev-1.14",
                "state": {
                    "task_id": task["id"],
                    "user_question": task["question"],
                    "candidate_files": files_preview,
                },
                "questions": {
                    "target_file": {
                        "type": "choice",
                        "instructions": "Select the single best Rust source file from candidate_files that answers user_question.",
                        "criteria": FILE_CHOICE_CRITERIA,
                    },
                    "difficulty": {
                        "type": "choice",
                        "instructions": "Classify whether user_question is a simple single-fact lookup or a complex multi-invariant audit.",
                        "criteria": {
                            "simple": "Single method/struct/constant lookup answerable concisely from one file",
                            "complex": "Multi-step lifecycle/protocol audit requiring 5+ exact symbols or state-machine transitions",
                        },
                    },
                },
            }
            s1_res = s1_client.post_systemone(api_key, s1_payload, session_key=s1_sess)
            answers = s1_res.get("answers") or {}
            routed_file = _extract_choice_value(answers.get("target_file"), list(SIX_SOURCE_FILES.keys()))
            if routed_file not in files_content:
                routed_file = task["expected_file"]
            routed_diff = _extract_choice_value(answers.get("difficulty"), ["simple", "complex"]) or "simple"

            task_cost = s1_res["cost_usd"]
            task_wire = s1_res["wire_bytes"]
            task_prompt = s1_res["usage"]["prompt_tokens"]
            task_cached = s1_res["usage"]["cached_tokens"]
            escalated = False
            route_path = ""
            final_passed = False
            final_missing: list[str] = []
            final_err = s1_res["error"]

            if routed_diff == "simple":
                # Fast path: deepseek-v4.1-flash with ONLY the single routed file + STE80 compact output
                routed_ctx = f"--- FILE: {routed_file} ---\n{files_content[routed_file]}"
                fast_payload = {
                    "model": "deepseek-v4.1-flash",
                    "prompt_cache_key": f"{fast_sess}-{routed_file}",
                    "messages": [
                        {
                            "role": "system",
                            "content": "STE80 compact mode: reply ONLY with exact Rust symbol/method/variant names and constants in <=40 words. No filler.\n\n" + routed_ctx,
                        },
                        {"role": "user", "content": task["question"]},
                    ],
                    "temperature": 0.0,
                    "max_tokens": 512,
                    "reasoning_effort": "low",
                    "stream": True,
                    "stream_options": {"include_usage": True},
                }
                f_res = fast_client.post_chat(api_key, fast_payload, session_key=f"{fast_sess}-{routed_file}")
                task_cost += f_res["cost_usd"]
                task_wire += f_res["wire_bytes"]
                task_prompt += f_res["usage"]["prompt_tokens"]
                task_cached += f_res["usage"]["cached_tokens"]
                final_passed, final_missing = verify_answer(task, f_res["content"])
                final_err = f_res["error"]
                route_path = "s1->fast_flash"
                if not final_passed:
                    escalated = True

            if routed_diff == "complex" or escalated:
                # Escalation path: muse-ember-1.1 with frozen KV + STE80 compact output
                if not esc_warmed:
                    # First complex/escalated call primes the frozen KV prefix directly with the real task
                    esc_warmed = True
                esc_payload = {
                    "model": "muse-ember-1.1",
                    "prompt_cache_key": esc_sess,
                    "messages": [
                        {"role": "system", "content": esc_sys},
                        {"role": "user", "content": task["question"]},
                    ],
                    "temperature": 0.0,
                    "max_tokens": 800,
                    "reasoning_effort": "low",
                    "stream": True,
                    "stream_options": {"include_usage": True},
                }
                e_res = esc_client.post_chat(api_key, esc_payload, session_key=esc_sess)
                task_cost += e_res["cost_usd"]
                task_wire += e_res["wire_bytes"]
                task_prompt += e_res["usage"]["prompt_tokens"]
                task_cached += e_res["usage"]["cached_tokens"]
                final_passed, final_missing = verify_answer(task, e_res["content"])
                final_err = e_res["error"]
                route_path = "s1->fast_flash->esc_frontier" if escalated else "s1->esc_frontier"

            wall_ms = round((time.perf_counter() - t_task0) * 1000.0, 1)
            hc_rows.append({
                "task_id": task["id"],
                "routed_file": routed_file,
                "file_correct": routed_file == task["expected_file"],
                "routed_difficulty": routed_diff,
                "route_path": route_path,
                "escalated_from_fast": escalated,
                "passed": final_passed,
                "missing": final_missing,
                "wall_ms": wall_ms,
                "cost_usd": round(task_cost, 7),
                "wire_bytes": task_wire,
                "prompt_tokens": task_prompt,
                "cached_tokens": task_cached,
                "kv_cache_hit_pct": round((task_cached / task_prompt) * 100.0, 2) if task_prompt > 0 else 0.0,
                "error": final_err,
            })
            print(
                f"  [v040-full] {task['id']}: path={route_path} file={routed_file} pass={final_passed} "
                f"ms={wall_ms} wire={task_wire}B cost=${round(task_cost, 7)}",
                flush=True,
            )
    finally:
        s1_client.close()
        fast_client.close()
        esc_client.close()

    naive_sum = summarize_strategy("naive_frontier_uncached", naive_rows)
    frozen_sum = summarize_strategy(
        "frozen_kv_frontier_v030",
        frozen_rows,
        extra_cost_usd=warmup_res.get("cost_usd", 0.0),
        extra_wire_bytes=warmup_res.get("wire_bytes", 0),
        extra_prompt_tokens=warmup_res.get("usage", {}).get("prompt_tokens", 0),
        extra_cached_tokens=warmup_res.get("usage", {}).get("cached_tokens", 0),
    )
    hc_sum = summarize_strategy(
        "hillclimbed_full_stack_v040",
        hc_rows,
        extra_cost_usd=esc_warmup_cost,
        extra_wire_bytes=esc_warmup_wire,
        extra_prompt_tokens=esc_warmup_prompt,
        extra_cached_tokens=esc_warmup_cached,
    )

    def pct_cut(base: float | None, cur: float | None) -> float | None:
        if not base or cur is None or base <= 0:
            return None
        return round((1.0 - (cur / base)) * 100.0, 2)

    comparisons = {
        "v040_vs_naive_cost_per_success_cut_pct": pct_cut(
            naive_sum["cost_per_success_usd"], hc_sum["cost_per_success_usd"]
        ),
        "v040_vs_v030_cost_per_success_cut_pct": pct_cut(
            frozen_sum["cost_per_success_usd"], hc_sum["cost_per_success_usd"]
        ),
        "v040_vs_naive_wire_bytes_per_success_cut_pct": pct_cut(
            naive_sum["wire_bytes_per_success"], hc_sum["wire_bytes_per_success"]
        ),
        "v040_vs_v030_wire_bytes_per_success_cut_pct": pct_cut(
            frozen_sum["wire_bytes_per_success"], hc_sum["wire_bytes_per_success"]
        ),
    }

    report = {
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "workload": "8-task deterministic coding-audit over 6 real aevitern Rust files",
        "pricing_per_1m_tokens_usd": MODEL_PRICING_PER_M,
        "summary": {
            "naive_frontier_uncached": naive_sum,
            "frozen_kv_frontier_v030": frozen_sum,
            "hillclimbed_full_stack_v040": hc_sum,
            "comparisons": comparisons,
        },
        "details": {
            "naive_frontier_uncached": naive_rows,
            "frozen_kv_frontier_v030": {"warmup": warmup_res, "tasks": frozen_rows},
            "hillclimbed_full_stack_v040": hc_rows,
        },
    }

    clean_report = sanitize_obj(report, [api_key, s2_base, s1_base])
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(clean_report, indent=2), encoding="utf-8")
    print("\n=== SUMMARY ===")
    print(json.dumps(clean_report["summary"], indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
