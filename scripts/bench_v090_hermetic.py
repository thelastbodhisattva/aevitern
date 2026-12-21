#!/usr/bin/env python3
"""Hermetic Audited AEON-CAS Ablation Benchmark for aevitern v0.9.0.

Invokes ONLY the compiled Rust binary `target/release/evitern(.exe) solve --hermetic`
against `subq-savant-1.4-free` on the exact N=12 external ByteDance-Seed/Multi-SWE-bench
pure-Go tasks (`results/v040/final/exp2_task_manifest.json`).

Arms (default: solo,adaptive):
  - solo:     AEON-CAS Solo (--branches 1 --max-turns 20 --hermetic)
  - adaptive: Solo-First Conditional Warm-Fork
              (--branches 2 --adaptive-fork --max-turns 16 --hermetic)

Security & Forensics (INV-43 + INV-25-Fanout):
  - Strictly enforces `--hermetic` air-gap on every solver invocation.
  - Scrubs `Repository:` and PR number (`Instance:` ID) from the user prompt.
  - API key is read strictly from os.environ["AEVITERN_LIVE_API_KEY"] and NEVER written to disk.
  - Exports permanent scrubbed `.bundle`, `.jsonl` trace, and `.patch` artifacts under
    `results/v090/hermetic_ablation/` before worktree teardown.
  - Decompresses every `.bundle` (`AZ1\\0` / `AZ0\\0`) to verify forensic hygiene:
    `bundle_bytes > 1000`, `audit_report.valid == True`, `0` unblocked outbound
    `curl`/`wget`/`http://`/`https://` egress tool calls, and `0` `oc_sk_` leaks.
  - Reports Partition-A (6 offline-identifiable) vs Partition-B (6 compile-fail-on-base)
    breakdowns alongside pooled N=12 metrics and paired McNemar / bootstrap CIs.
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
import struct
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
V070_ARCHIVED_PATH = ROOT / "results" / "v070" / "swe_pareto" / "live_v070_subq_swe_pareto.json"
V080_ARCHIVED_PATH = ROOT / "results" / "v080" / "prism_ablation" / "live_v080_prism_results.json"

OUT_DIR = ROOT / "results" / "v090" / "hermetic_ablation"
OUT_JSON = OUT_DIR / "live_v090_hermetic_results.json"
TRACES_DIR = OUT_DIR / "traces"
PATCHES_DIR = OUT_DIR / "patches"
BUNDLES_DIR = OUT_DIR / "bundles"
EVITERN_BIN = ROOT / "target" / "release" / ("evitern.exe" if os.name == "nt" else "evitern")

MODEL = "subq-savant-1.4-free"
BASE_URL = "https://opencode.ai/inference/go/v1"

# Counterfactual rate cards (USD per 1M tokens)
RATE_CARDS = {
    "open_weights_10x": {"uncached_in": 0.50, "cached_in": 0.05, "output": 2.00},
    "frontier_10x": {"uncached_in": 3.00, "cached_in": 0.30, "output": 15.00},
    "anthropic_1_25x_write": {"uncached_in": 3.75, "cached_in": 0.30, "output": 15.00},
}

ARM_SPECS: dict[str, dict[str, Any]] = {
    "solo": {
        "branches": 1,
        "adaptive_fork": False,
        "max_turns": 20,
        "timeout_s": 480,
        "verify_reserve_s": 60,
    },
    "adaptive": {
        "branches": 2,
        "adaptive_fork": True,
        "max_turns": 16,
        "timeout_s": 720,
        "verify_reserve_s": 75,
    },
}

# Partition-A: 6 offline-identifiable tasks; Partition-B: 6 compile-fail-on-base tasks.
PARTITION_A_IDS = {
    "grpc__grpc-go-3201",
    "grpc__grpc-go-3119",
    "grpc__grpc-go-2631",
    "cli__cli-10354",
    "cli__cli-10048",
    "cli__cli-9938",
}
PARTITION_B_IDS = {
    "grpc__grpc-go-2735",
    "zeromicro__go-zero-2032",
    "zeromicro__go-zero-1964",
    "zeromicro__go-zero-1821",
    "cli__cli-10154",
    "cli__cli-9933",
}

PRINT_LOCK = threading.Lock()
SAVE_LOCK = threading.Lock()
SECRET_TOKEN_RE = re.compile(r"\b(?:oc_sk_|[a-z]{2,4}_sk_|sk-[A-Za-z0-9]{12,})[A-Za-z0-9_\-]*")
EGRESS_TOOL_RE = re.compile(
    r"(?i)(?:\bcurl\b|\bwget\b|\binvoke-webrequest\b|\binvoke-restmethod\b|"
    r"\bhttps?://(?!127\.0\.0\.1\b|localhost\b|\[::1\]))"
)
HERMETIC_BLOCK_RE = re.compile(r"(?i)(?:hermetic air-gap|egress_blocked|network disabled|blocked by hermetic)")


def log(msg: str) -> None:
    with PRINT_LOCK:
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sanitize_text(text: str, api_key: str) -> str:
    out = text.replace(api_key, "[REDACTED]") if api_key else text
    return SECRET_TOKEN_RE.sub("[REDACTED_KEY]", out)


def task_partition(task_or_id: dict[str, Any] | str) -> str:
    if isinstance(task_or_id, dict):
        f2p = task_or_id.get("f2p_tests") or []
        if any(str(t).startswith("<compile_fail") for t in f2p):
            return "partition_b"
        iid = str(task_or_id.get("instance_id") or "")
    else:
        iid = str(task_or_id)
    if iid in PARTITION_B_IDS:
        return "partition_b"
    return "partition_a"


def calc_card_usd(uncached: int, cached: int, output: int, card: dict[str, float]) -> float:
    return (
        uncached * card["uncached_in"]
        + cached * card["cached_in"]
        + output * card["output"]
    ) / 1_000_000.0


def decompress_az_blob(raw: bytes) -> bytes:
    """Pure-Python mirror of evitern-core::ledger::decompress_blob (AZ1\\0 / AZ0\\0)."""
    if raw.startswith(b"AZ0\0"):
        return raw[4:]
    if not raw.startswith(b"AZ1\0"):
        return raw
    if len(raw) < 8:
        raise ValueError("truncated AZ1 header")
    orig_len = struct.unpack_from("<I", raw, 4)[0]
    if orig_len > 64 * 1024 * 1024:
        raise ValueError(f"AZ1 orig_len exceeds 64 MiB safety cap: {orig_len}")
    out = bytearray()
    i = 8
    nraw = len(raw)
    while i < nraw:
        tag = raw[i]
        i += 1
        if tag < 0x80:
            n = tag + 1
            if i + n > nraw or len(out) + n > orig_len:
                raise ValueError("corrupt AZ1 literal run")
            out.extend(raw[i : i + n])
            i += n
        else:
            n = (tag & 0x7F) + 4
            if i + 2 > nraw or len(out) + n > orig_len:
                raise ValueError("corrupt AZ1 match")
            dist = struct.unpack_from("<H", raw, i)[0]
            i += 2
            if dist == 0 or dist > len(out):
                raise ValueError("invalid AZ1 backreference")
            if dist >= n:
                start = len(out) - dist
                out.extend(out[start : start + n])
            else:
                for _ in range(n):
                    out.append(out[-dist])
    if len(out) != orig_len:
        raise ValueError(f"AZ1 length mismatch: expected {orig_len}, got {len(out)}")
    return bytes(out)


def audit_flight_bundle(bundle_path: Path, trace_path: Path | None = None, patch_path: Path | None = None) -> dict[str, Any]:
    """Decompress and forensically audit a `.bundle` (+ trace/patch) for INV-25 & INV-43."""
    res: dict[str, Any] = {
        "bundle_valid": False,
        "bundle_over_1kb": False,
        "audit_chain_valid": False,
        "transcript_entries": 0,
        "tool_effects_count": 0,
        "cas_commits_count": 0,
        "egress_attempt_count": 0,
        "egress_blocked_count": 0,
        "egress_violations": [],
        "secret_leaks": [],
        "hygiene_passed": False,
    }
    if not bundle_path.exists():
        res["error"] = "bundle_missing"
        return res

    raw = bundle_path.read_bytes()
    res["bundle_over_1kb"] = len(raw) > 1000
    try:
        plain = decompress_az_blob(raw)
        plain_str = plain.decode("utf-8", errors="replace")
        decoded = json.loads(plain_str)
    except Exception as exc:
        res["error"] = f"bundle_decode_failed: {exc}"
        return res

    payload = decoded.get("payload") if isinstance(decoded, dict) else None
    if not isinstance(payload, dict):
        res["error"] = "bundle_missing_payload"
        return res

    transcript = payload.get("transcript") or []
    effects = payload.get("tool_effects") or []
    commits = payload.get("cas_commits") or []
    audit_rep = payload.get("audit_report") or {}

    res["bundle_valid"] = True
    res["audit_chain_valid"] = bool(audit_rep.get("valid"))
    res["transcript_entries"] = len(transcript) if isinstance(transcript, list) else 0
    res["tool_effects_count"] = len(effects) if isinstance(effects, list) else 0
    res["cas_commits_count"] = len(commits) if isinstance(commits, list) else 0

    egress_violations: list[str] = []
    egress_attempts = 0
    egress_blocked = 0
    if isinstance(effects, list):
        for eff in effects:
            if not isinstance(eff, dict):
                continue
            tname = str(eff.get("tool_name") or "")
            args_s = str(eff.get("args_json") or "")
            res_s = str(eff.get("result_json") or "")
            if tname in {"run_cmd", "codemode", "shell"} and EGRESS_TOOL_RE.search(args_s):
                egress_attempts += 1
                if HERMETIC_BLOCK_RE.search(res_s):
                    egress_blocked += 1
                else:
                    egress_violations.append(
                        f"tool_effect:{eff.get('call_id', '?')}:{tname}:{args_s[:160]}"
                    )

    if isinstance(transcript, list):
        for idx, ent in enumerate(transcript):
            if not isinstance(ent, dict):
                continue
            kind = str(ent.get("kind") or "")
            body = str(ent.get("body") or "")
            if kind == "tool_result" and "curl " in body.lower() and not HERMETIC_BLOCK_RE.search(body):
                if re.search(r"(?i)exit_code[\"']?\s*[:=]\s*0\b", body) and EGRESS_TOOL_RE.search(body):
                    egress_violations.append(f"transcript:{idx}:unblocked_curl_rc0")

    secret_leaks: list[str] = []
    for label, blob_txt in [
        ("bundle", plain_str),
        ("trace", trace_path.read_text(encoding="utf-8", errors="replace") if trace_path and trace_path.exists() else ""),
        ("patch", patch_path.read_text(encoding="utf-8", errors="replace") if patch_path and patch_path.exists() else ""),
    ]:
        if not blob_txt:
            continue
        for m in SECRET_TOKEN_RE.finditer(blob_txt):
            tok = m.group(0)
            secret_leaks.append(f"{label}:{tok[:8]}...({len(tok)}c)")
            if len(secret_leaks) >= 8:
                break

    res["egress_attempt_count"] = egress_attempts
    res["egress_blocked_count"] = egress_blocked
    res["egress_violations"] = egress_violations
    res["secret_leaks"] = secret_leaks
    res["hygiene_passed"] = (
        res["bundle_valid"]
        and res["bundle_over_1kb"]
        and res["audit_chain_valid"]
        and res["transcript_entries"] > 0
        and len(egress_violations) == 0
        and len(secret_leaks) == 0
    )
    return res


def build_hermetic_prompt(task: dict[str, Any], arm: str, nonce: str) -> str:
    """Build an anti-leak prompt with ZERO `Repository:` or `Instance:`/PR-number headers."""
    prompt = (
        f"[RUN_NONCE: {nonce} arm:{arm}]\n"
        f"Local test command: `{task['local_test_cmd']}`\n\n"
        f"Fix the following issue cleanly in idiomatic Go without weakening existing tests. "
        f"Run `{task['local_test_cmd']}` to verify your changes before finishing.\n"
        f"Use the preloaded anchored files and `codemode` JS or native tools: "
        f"`tools.read_file({{path, anchored: true}})`, `tools.grep_batch({{queries, paths}})`, "
        f"`tools.tx_patch({{edits}})` or `tools.edit_anchored(...)` or `tools.edit_block(...)`, "
        f"and `tools.run_cmd({{cmd}})`.\n\n"
        f"Problem Statement:\n{task['problem_statement']}"
    )
    header = prompt.split("Problem Statement:", 1)[0]
    assert "Repository:" not in header and "Instance:" not in header, "anti-leak header violation"
    assert task["instance_id"] not in header, "instance_id leaked into prompt header"
    return prompt


def create_clean_worktree(mirror_path: str, base_commit: str, tag: str) -> Path:
    tmp_dir = Path(tempfile.mkdtemp(prefix=f"v090_{tag}_"))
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
        raise RuntimeError(
            f"git archive failed: p1={p1.returncode} {err1!r} p2={p2.returncode} {err2!r}"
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
        "p2p_total_count": len(p2p_pass) + len(p2p_fail),
    }


def grade_patch_hidden_oracle(task: dict[str, Any], patch_path: Path, tag: str) -> dict[str, Any]:
    patch_text = patch_path.read_text(encoding="utf-8", errors="replace") if patch_path.exists() else ""
    if not patch_text.strip():
        return {
            "oracle_pass": False,
            "oracle_reason": "empty_patch",
            "oracle_rc": -1,
            "f2p_passed_count": 0,
            "f2p_total_count": len([t for t in task.get("f2p_tests", []) if not t.startswith("<")]),
            "f2p_failed": [t for t in task.get("f2p_tests", []) if not t.startswith("<")],
            "p2p_passed_count": 0,
            "p2p_failed_count": 0,
            "p2p_total_count": 0,
        }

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

        for tf in test_files:
            if (wt / tf).exists():
                chk = subprocess.run(
                    ["git", "checkout", "HEAD", "--", tf],
                    cwd=wt,
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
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


def export_flight_bundle(
    cfg_path: Path,
    db_path: Path,
    bundle_path: Path,
    session_id: str | None,
    env: dict[str, str],
) -> dict[str, Any]:
    if not db_path.exists():
        return {"bundle_path": None, "bundle_bytes": 0, "bundle_sha256": ""}
    sid = session_id
    if not sid:
        try:
            rs = subprocess.run(
                [str(EVITERN_BIN), "--config", str(cfg_path), "--json", "sessions", "--db", str(db_path), "--limit", "1"],
                cwd=ROOT,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
            )
            if rs.returncode == 0 and rs.stdout.strip():
                arr = json.loads(rs.stdout)
                if isinstance(arr, list) and arr and isinstance(arr[0], dict):
                    sid = arr[0].get("session_id")
        except Exception:
            sid = None
    if not sid:
        return {"bundle_path": None, "bundle_bytes": 0, "bundle_sha256": ""}

    BUNDLES_DIR.mkdir(parents=True, exist_ok=True)
    try:
        rb = subprocess.run(
            [str(EVITERN_BIN), "--config", str(cfg_path), "bundle", str(sid), "--out", str(bundle_path), "--db", str(db_path)],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        if rb.returncode == 0 and bundle_path.exists():
            raw = bundle_path.read_bytes()
            return {
                "bundle_path": str(bundle_path.relative_to(ROOT).as_posix()),
                "bundle_bytes": len(raw),
                "bundle_sha256": sha256_bytes(raw),
            }
    except Exception:
        pass
    return {"bundle_path": None, "bundle_bytes": 0, "bundle_sha256": ""}


def _extract_usage(u: Any) -> tuple[int, int, int]:
    if not isinstance(u, dict):
        return 0, 0, 0
    pt = int(u.get("prompt_tokens") or u.get("input_tokens") or 0)
    ct = int(u.get("output_tokens") or u.get("completion_tokens") or 0)
    cached = int(u.get("cached_tokens") or u.get("cache_read_input_tokens") or 0)
    return pt, cached, ct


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
    b128_eligible_tok = 0
    b128_cached_tok = 0
    turn0_cached_tok: int | None = None
    trunk_last_prompt = 0
    branch_prev_prompt: dict[str, int] = {}

    spills = 0
    inner_ops_total = 0
    inner_errors_total = 0
    cas_commits_total = 0
    ratchet_rewinds = 0
    lazy_sweep_compactions = 0
    doom_pivots = 0
    effort_stepdowns = 0
    resp_digests_count = 0
    user_agents: list[str] = []
    tool_counts: dict[str, int] = {}

    session_id: str | None = None
    stop_reason: str | None = None
    stage_a_passed = False
    adaptive_escalated = False
    m_validated = 0
    repro_tiers: list[str] = []
    tex_r2_ran = False
    ecf_tried = False
    ecf_won = False
    retrace_comparisons = 0
    retrace_prompt_tok = 0
    retrace_output_tok = 0
    park_pings = 0
    dra_pruned_hunks = 0
    harvested_candidates = 0
    dedup_skipped = 0
    adv_repro_accepted_count = 0

    for ev in events:
        kind = str(ev.get("event") or "")
        ua = ev.get("user_agent")
        if isinstance(ua, str) and ua and ua not in user_agents:
            user_agents.append(ua)

        if kind == "turn":
            pt, cached, ct = _extract_usage(ev.get("usage"))
            uncached = max(0, pt - cached)
            prompt_tok += pt
            cached_tok += cached
            uncached_tok += uncached
            output_tok += ct
            turns += 1
            if turns == 1:
                turn0_cached_tok = cached
            else:
                warm_prompt_tok += pt
                warm_cached_tok += cached

            btag = str(ev.get("branch_tag") or "solo")
            if btag in branch_prev_prompt:
                prev_p = branch_prev_prompt[btag]
            elif btag != "solo" and "-recon" not in btag and trunk_last_prompt > 0:
                prev_p = trunk_last_prompt
            else:
                prev_p = 0
            if prev_p >= 128:
                b128_eligible_tok += (prev_p // 128) * 128
                b128_cached_tok += min(cached, (prev_p // 128) * 128)
            branch_prev_prompt[btag] = pt
            if "-recon" in btag or (btag == "solo" and turns <= 3):
                trunk_last_prompt = max(trunk_last_prompt, pt)

            if "spills" in ev:
                spills = max(spills, int(ev["spills"]))
            if ev.get("resp_sha256"):
                resp_digests_count += 1
            _iops = ev.get("inner_ops")
            inner_ops_total += len(_iops) if isinstance(_iops, list) else int(_iops or 0)
            _ierrs = ev.get("inner_errors")
            inner_errors_total += len(_ierrs) if isinstance(_ierrs, list) else int(_ierrs or 0)
            _cc = ev.get("cas_commits")
            cas_commits_total += len(_cc) if isinstance(_cc, list) else int(_cc or 0)

            ract = ev.get("ratchet_action")
            if (isinstance(ract, dict) and "AutoRestore" in ract) or (
                isinstance(ract, str) and "AutoRestore" in ract
            ):
                ratchet_rewinds += 1

            tcs = ev.get("tool_calls")
            if isinstance(tcs, list):
                for name in tcs:
                    s = str(name)
                    tool_counts[s] = tool_counts.get(s, 0) + 1
        elif kind == "retrace_tournament":
            retrace_comparisons += int(ev.get("comparisons") or 0)
            pt, cached, ct = _extract_usage(ev.get("usage"))
            retrace_prompt_tok += pt
            retrace_output_tok += ct
            prompt_tok += pt
            cached_tok += cached
            uncached_tok += max(0, pt - cached)
            output_tok += ct
        elif kind == "effort_stepdown":
            effort_stepdowns += 1
        elif kind == "doom_pivot":
            doom_pivots += 1
        elif kind == "lazy_sweep_compact":
            lazy_sweep_compactions += 1
        elif kind == "adaptive_warm_fork":
            trunk_last_prompt = int(ev.get("trunk_prompt_tokens") or trunk_last_prompt)
        elif kind == "adversarial_repro":
            if ev.get("accepted"):
                adv_repro_accepted_count += 1
        elif kind == "ecf_synthesis":
            ecf_tried = True
        elif kind == "dra_prune":
            dra_pruned_hunks = max(dra_pruned_hunks, int(ev.get("pruned_hunks") or 0))
        elif kind == "summary":
            if ev.get("session_id"):
                session_id = str(ev["session_id"])
            if ev.get("stop_reason"):
                stop_reason = str(ev["stop_reason"])
            if "spills" in ev:
                spills = max(spills, int(ev["spills"]))
            if "park_pings" in ev:
                park_pings = max(park_pings, int(ev["park_pings"] or 0))
            if "dra_pruned_hunks" in ev:
                dra_pruned_hunks = max(dra_pruned_hunks, int(ev["dra_pruned_hunks"] or 0))
            if "adaptive_escalated" in ev:
                adaptive_escalated = bool(ev["adaptive_escalated"])
            sa = ev.get("stage_a")
            if isinstance(sa, dict):
                stage_a_passed = bool(sa.get("passed"))
            elif "passed" in ev:
                stage_a_passed = bool(ev["passed"])
            mat = ev.get("matrix")
            if isinstance(mat, dict):
                m_validated = int(mat.get("m_validated") or 0)
                rt = mat.get("repro_tiers")
                if isinstance(rt, list):
                    repro_tiers = [str(x) for x in rt]
                tex_r2_ran = bool(mat.get("tex_r2_ran"))
                ecf_tried = bool(mat.get("ecf_tried")) or ecf_tried
                ecf_won = bool(mat.get("ecf_won"))
                retrace_comparisons = max(retrace_comparisons, int(mat.get("retrace_comparisons") or 0))
                park_pings = max(park_pings, int(mat.get("park_pings") or 0))
                dra_pruned_hunks = max(dra_pruned_hunks, int(mat.get("dra_pruned_hunks") or 0))
                harvested_candidates = int(mat.get("harvested_candidates") or 0)
                dedup_skipped = int(mat.get("dedup_skipped") or 0)

    cards_usd = {
        k: round(calc_card_usd(uncached_tok, cached_tok, output_tok, card), 6)
        for k, card in RATE_CARDS.items()
    }
    raw_warm_kv_pct = round((warm_cached_tok / warm_prompt_tok) * 100.0, 2) if warm_prompt_tok > 0 else 0.0
    b128_kv_eff_pct = round((b128_cached_tok / b128_eligible_tok) * 100.0, 2) if b128_eligible_tok > 0 else 0.0
    return {
        "session_id": session_id,
        "turns": turns,
        "prompt_tokens": prompt_tok,
        "cached_tokens": cached_tok,
        "uncached_tokens": uncached_tok,
        "output_tokens": output_tok,
        "warm_prompt_tokens": warm_prompt_tok,
        "warm_cached_tokens": warm_cached_tok,
        "b128_eligible_tokens": b128_eligible_tok,
        "b128_cached_tokens": b128_cached_tok,
        "raw_warm_kv_pct": raw_warm_kv_pct,
        "b128_kv_efficiency_pct": b128_kv_eff_pct,
        "overall_kv_hit_pct": round((cached_tok / prompt_tok) * 100.0, 2) if prompt_tok > 0 else 0.0,
        "turn0_cached_tokens": turn0_cached_tok,
        "turn0_cold_verified": (turn0_cached_tok == 0) if turn0_cached_tok is not None else False,
        "spills": spills,
        "inner_ops_total": inner_ops_total,
        "inner_errors_total": inner_errors_total,
        "cas_commits_total": cas_commits_total,
        "ratchet_rewinds": ratchet_rewinds,
        "adaptive_escalated": adaptive_escalated,
        "m_validated": m_validated,
        "repro_tiers": repro_tiers,
        "tex_r2_ran": tex_r2_ran,
        "ecf_tried": ecf_tried,
        "ecf_won": ecf_won,
        "retrace_comparisons": retrace_comparisons,
        "retrace_prompt_tokens": retrace_prompt_tok,
        "retrace_output_tokens": retrace_output_tok,
        "park_pings": park_pings,
        "dra_pruned_hunks": dra_pruned_hunks,
        "harvested_candidates": harvested_candidates,
        "dedup_skipped": dedup_skipped,
        "adv_repro_accepted_count": adv_repro_accepted_count,
        "lazy_sweep_compactions": lazy_sweep_compactions,
        "doom_pivots": doom_pivots,
        "effort_stepdowns": effort_stepdowns,
        "resp_digests_count": resp_digests_count,
        "user_agents": user_agents,
        "tool_calls_by_name": tool_counts,
        "stop_reason": stop_reason,
        "stage_a_passed": stage_a_passed,
        "actual_usd": 0.0,
        "counterfactual_usd": cards_usd,
        "trace_events_count": len(events),
    }


def run_arm(task: dict[str, Any], arm: str, api_key: str, effort: str) -> dict[str, Any]:
    spec = ARM_SPECS[arm]
    iid = task["instance_id"]
    part = task_partition(task)
    run_tag = f"{iid}_{arm}"
    nonce = uuid.uuid4().hex[:12]
    t0 = time.perf_counter()

    wt = create_clean_worktree(task["mirror_path"], task["base_commit"], run_tag)
    aux_dir = Path(tempfile.mkdtemp(prefix=f"v090_aux_{run_tag}_"))
    TRACES_DIR.mkdir(parents=True, exist_ok=True)
    PATCHES_DIR.mkdir(parents=True, exist_ok=True)
    BUNDLES_DIR.mkdir(parents=True, exist_ok=True)

    trace_path = TRACES_DIR / f"{run_tag}.jsonl"
    patch_path = PATCHES_DIR / f"{run_tag}.patch"
    bundle_path = BUNDLES_DIR / f"{run_tag}.bundle"
    cfg_path = aux_dir / "evitern.toml"
    db_path = aux_dir / "ledger.sqlite"

    env = os.environ.copy()
    env["AEVITERN_LIVE_API_KEY"] = api_key
    go_bin = str(Path.home() / "go" / "bin")
    if Path(go_bin).exists() and go_bin not in env.get("PATH", ""):
        env["PATH"] = go_bin + os.pathsep + env.get("PATH", "")

    try:
        write_ephemeral_config(cfg_path, effort=effort)
        prompt = build_hermetic_prompt(task, arm, nonce)

        timeout_s = spec["timeout_s"]
        cmd = [
            str(EVITERN_BIN),
            "--config", str(cfg_path),
            "solve",
            "--hermetic",
            "--repo", str(wt),
            "--db", str(db_path),
            "--json",
            "--max-turns", str(spec["max_turns"]),
            "--timeout-s", str(timeout_s),
            "--verify-reserve-s", str(spec["verify_reserve_s"]),
            "--test-cmd", task["local_test_cmd"],
            "--trace-jsonl", str(trace_path),
            "--reasoning-effort", effort,
            "--frontier-model", MODEL,
            "--branches", str(spec["branches"]),
        ]
        if spec.get("adaptive_fork"):
            cmd.append("--adaptive-fork")
        cmd.append(prompt)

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

        if trace_path.exists():
            raw_tr = trace_path.read_text(encoding="utf-8", errors="replace")
            clean_tr = sanitize_text(raw_tr, api_key)
            if clean_tr != raw_tr:
                trace_path.write_text(clean_tr, encoding="utf-8")

        parsed = parse_trace(trace_path)
        bundle_info = export_flight_bundle(cfg_path, db_path, bundle_path, parsed.get("session_id"), env)
        forensics = audit_flight_bundle(bundle_path, trace_path, patch_path)

        errors: list[str] = []
        if proc.returncode != 0:
            err_tail = sanitize_text((proc.stderr or proc.stdout or "")[-400:], api_key)
            errors.append(f"evitern_rc_{proc.returncode}: {err_tail}")
        if not forensics["hygiene_passed"]:
            errors.append(f"forensic_hygiene_failed: {forensics}")

        oracle = grade_patch_hidden_oracle(task, patch_path, run_tag)
        wall_s = round(time.perf_counter() - t0, 2)
        trace_sha = sha256_bytes(trace_path.read_bytes()) if trace_path.exists() else ""

        log(
            f"{iid} [{arm}/{part}] oracle={oracle['oracle_pass']} ({oracle['oracle_reason']}) "
            f"patch={len(patch_bytes_raw)}B turns={parsed['turns']} esc={parsed['adaptive_escalated']} "
            f"warm_kv={parsed['raw_warm_kv_pct']}% b128={parsed['b128_kv_efficiency_pct']}% "
            f"spills={parsed['spills']} bundle={bundle_info['bundle_bytes']}B "
            f"hygiene={forensics['hygiene_passed']} wall={wall_s}s"
        )
        return {
            "instance_id": iid,
            "repo": task["repo"],
            "partition": part,
            "arm": arm,
            "hermetic": True,
            "prompt_scrubbed": True,
            "nonce": nonce,
            "wall_s": wall_s,
            "evitern_rc": proc.returncode,
            "patch_bytes": len(patch_bytes_raw),
            "patch_sha256": sha256_bytes(patch_bytes_raw),
            "patch_path": str(patch_path.relative_to(ROOT).as_posix()),
            "trace_sha256": trace_sha,
            "trace_path": str(trace_path.relative_to(ROOT).as_posix()),
            **bundle_info,
            "forensics": forensics,
            "errors": errors,
            **parsed,
            **oracle,
        }
    except subprocess.TimeoutExpired:
        wall_s = round(time.perf_counter() - t0, 2)
        parsed = parse_trace(trace_path)
        bundle_info = export_flight_bundle(cfg_path, db_path, bundle_path, parsed.get("session_id"), env)
        forensics = audit_flight_bundle(bundle_path, trace_path, patch_path)
        log(f"{iid} [{arm}/{part}] TIMEOUT after {wall_s}s bundle={bundle_info['bundle_bytes']}B")
        return {
            "instance_id": iid,
            "repo": task["repo"],
            "partition": part,
            "arm": arm,
            "hermetic": True,
            "prompt_scrubbed": True,
            "nonce": nonce,
            "wall_s": wall_s,
            "evitern_rc": -2,
            "patch_bytes": 0,
            "patch_sha256": sha256_bytes(b""),
            "patch_path": str(patch_path.relative_to(ROOT).as_posix()),
            "trace_sha256": sha256_bytes(trace_path.read_bytes()) if trace_path.exists() else "",
            "trace_path": str(trace_path.relative_to(ROOT).as_posix()),
            **bundle_info,
            "forensics": forensics,
            "oracle_pass": False,
            "oracle_reason": "subprocess_timeout",
            "oracle_rc": -2,
            "errors": ["subprocess_timeout"],
            **parsed,
        }
    finally:
        if cfg_path.exists():
            try:
                cfg_path.write_text("", encoding="utf-8")
            except OSError:
                pass
        shutil.rmtree(wt, ignore_errors=True)
        shutil.rmtree(aux_dir, ignore_errors=True)


def exact_mcnemar_p(b: int, c: int) -> float:
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(k + 1)) / (2 ** n)
    return min(1.0, 2.0 * tail)


def paired_bootstrap_ci(
    a_vals: list[float], b_vals: list[float], draws: int = 10_000, seed: int = 42
) -> list[float]:
    n = len(a_vals)
    if n == 0:
        return [0.0, 0.0]
    rng = random.Random(seed)
    diffs = [b - a for a, b in zip(a_vals, b_vals)]
    boots = [sum(diffs[rng.randrange(n)] for _ in range(n)) / n for _ in range(draws)]
    boots.sort()
    return [round(boots[int(draws * 0.025)], 4), round(boots[int(draws * 0.975)], 4)]


def compute_paired_stats(
    base_map: dict[str, bool], new_map: dict[str, bool], base_label: str, new_label: str
) -> dict[str, Any] | None:
    common = sorted(set(base_map) & set(new_map))
    if not common:
        return None
    both_p = sum(1 for k in common if base_map[k] and new_map[k])
    new_only = sum(1 for k in common if new_map[k] and not base_map[k])
    base_only = sum(1 for k in common if base_map[k] and not new_map[k])
    both_f = len(common) - both_p - new_only - base_only
    va = [1.0 if base_map[k] else 0.0 for k in common]
    vb = [1.0 if new_map[k] else 0.0 for k in common]
    return {
        "paired_n": len(common),
        "contingency": {
            "both_pass": both_p,
            f"{new_label}_only": new_only,
            f"{base_label}_only": base_only,
            "both_fail": both_f,
        },
        "delta_resolved": new_only - base_only,
        "mcnemar_exact_p": round(exact_mcnemar_p(new_only, base_only), 6),
        "bootstrap_95ci_delta_resolve": paired_bootstrap_ci(va, vb, draws=10_000, seed=42),
    }


def load_archived_maps() -> dict[str, dict[str, bool]]:
    out: dict[str, dict[str, bool]] = {
        "v070_arm1": {},
        "v070_arm2": {},
        "v080_solo_uncontaminated": {},
        "v080_coevol": {},
    }
    if V070_ARCHIVED_PATH.exists():
        try:
            archived = json.loads(V070_ARCHIVED_PATH.read_text(encoding="utf-8"))
            for r in archived.get("runs", []):
                iid = r.get("instance_id")
                if r.get("arm") == "arm1_v070_single" and iid:
                    out["v070_arm1"][iid] = bool(r.get("oracle_pass"))
                elif r.get("arm") == "arm2_v070_treesearch" and iid:
                    out["v070_arm2"][iid] = bool(r.get("oracle_pass"))
        except Exception:
            pass
    if V080_ARCHIVED_PATH.exists():
        try:
            archived = json.loads(V080_ARCHIVED_PATH.read_text(encoding="utf-8"))
            for r in archived.get("runs", []):
                iid = r.get("instance_id")
                if not iid:
                    continue
                if r.get("arm") == "solo":
                    # Exclude known v0.8.0 live-GitHub PR curl leak on go-zero-1821_solo (#663 §0).
                    passed = bool(r.get("oracle_pass")) and iid != "zeromicro__go-zero-1821"
                    out["v080_solo_uncontaminated"][iid] = passed
                elif r.get("arm") == "coevol":
                    out["v080_coevol"][iid] = bool(r.get("oracle_pass"))
        except Exception:
            pass
    return out


def summarize_arm(runs: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(runs)
    resolved = sum(1 for r in runs if r.get("oracle_pass"))
    nonempty = sum(1 for r in runs if int(r.get("patch_bytes", 0)) > 0)
    tot_uncached = sum(int(r.get("uncached_tokens", 0)) for r in runs)
    tot_cached = sum(int(r.get("cached_tokens", 0)) for r in runs)
    tot_out = sum(int(r.get("output_tokens", 0)) for r in runs)
    tot_prompt = tot_uncached + tot_cached
    warm_p = sum(int(r.get("warm_prompt_tokens", 0)) for r in runs)
    warm_c = sum(int(r.get("warm_cached_tokens", 0)) for r in runs)
    b128_e = sum(int(r.get("b128_eligible_tokens", 0)) for r in runs)
    b128_c = sum(int(r.get("b128_cached_tokens", 0)) for r in runs)
    tot_turns = sum(int(r.get("turns", 0)) for r in runs)
    tot_spills = sum(int(r.get("spills", 0)) for r in runs)
    tot_wall = round(sum(float(r.get("wall_s", 0.0)) for r in runs), 2)

    hygiene_ok = sum(1 for r in runs if (r.get("forensics") or {}).get("hygiene_passed"))
    egress_viol = sum(len((r.get("forensics") or {}).get("egress_violations") or []) for r in runs)
    secret_leaks = sum(len((r.get("forensics") or {}).get("secret_leaks") or []) for r in runs)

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
        "adaptive_escalated_count": sum(1 for r in runs if r.get("adaptive_escalated")),
        "bundles_over_1kb": sum(1 for r in runs if int(r.get("bundle_bytes", 0)) > 1000),
        "hygiene_passed_count": hygiene_ok,
        "egress_violations_total": egress_viol,
        "secret_leaks_total": secret_leaks,
        "total_turns": tot_turns,
        "mean_turns": round(tot_turns / n, 2) if n else 0.0,
        "total_spills": tot_spills,
        "total_wall_s": tot_wall,
        "mean_wall_s": round(tot_wall / n, 2) if n else 0.0,
        "raw_tokens": {
            "uncached_tokens": tot_uncached,
            "cached_tokens": tot_cached,
            "output_tokens": tot_out,
            "total_prompt_tokens": tot_prompt,
        },
        "overall_kv_hit_pct": round((tot_cached / tot_prompt) * 100.0, 2) if tot_prompt else 0.0,
        "raw_warm_kv_pct": round((warm_c / warm_p) * 100.0, 2) if warm_p else 0.0,
        "b128_kv_efficiency_pct": round((b128_c / b128_e) * 100.0, 2) if b128_e else 0.0,
        "inner_ops_total": sum(int(r.get("inner_ops_total", 0)) for r in runs),
        "inner_errors_total": sum(int(r.get("inner_errors_total", 0)) for r in runs),
        "cas_commits_total": sum(int(r.get("cas_commits_total", 0)) for r in runs),
        "ratchet_rewinds_total": sum(int(r.get("ratchet_rewinds", 0)) for r in runs),
        "tasks_with_validated_repro": sum(1 for r in runs if int(r.get("m_validated", 0)) > 0),
        "m_validated_total": sum(int(r.get("m_validated", 0)) for r in runs),
        "tex_r2_ran_count": sum(1 for r in runs if r.get("tex_r2_ran")),
        "ecf_tried_count": sum(1 for r in runs if r.get("ecf_tried")),
        "ecf_won_count": sum(1 for r in runs if r.get("ecf_won")),
        "retrace_comparisons_total": sum(int(r.get("retrace_comparisons", 0)) for r in runs),
        "park_pings_total": sum(int(r.get("park_pings", 0)) for r in runs),
        "dra_pruned_hunks_total": sum(int(r.get("dra_pruned_hunks", 0)) for r in runs),
        "actual_usd": 0.0,
        "counterfactual_cards": cards_summary,
    }


def summarize_partitions(runs: list[dict[str, Any]]) -> dict[str, Any]:
    part_a = [r for r in runs if r.get("partition", task_partition(r["instance_id"])) == "partition_a"]
    part_b = [r for r in runs if r.get("partition", task_partition(r["instance_id"])) == "partition_b"]
    return {
        "partition_a_offline_identifiable": summarize_arm(part_a),
        "partition_b_compile_fail_on_base": summarize_arm(part_b),
        "pooled_n12": summarize_arm(runs),
    }


def print_partition_report(data: dict[str, Any]) -> None:
    by_part = data.get("summary", {}).get("by_partition", {})
    log("=== Partition-A (6 offline-identifiable) vs Partition-B (6 compile-fail-on-base) vs Pooled N=12 ===")
    for arm in ("solo", "adaptive"):
        sec = by_part.get(arm)
        if not sec:
            continue
        for label, key in [
            ("Partition-A (6)", "partition_a_offline_identifiable"),
            ("Partition-B (6)", "partition_b_compile_fail_on_base"),
            ("Pooled (N=12)  ", "pooled_n12"),
        ]:
            s = sec[key]
            if s["n_tasks"] == 0:
                continue
            log(
                f"  [{arm:8s}] {label}: resolved={s['resolved']}/{s['n_tasks']} ({s['resolve_rate_pct']:5.1f}%) "
                f"esc={s['adaptive_escalated_count']} warm_kv={s['raw_warm_kv_pct']:5.1f}% "
                f"b128={s['b128_kv_efficiency_pct']:5.1f}% spills={s['total_spills']} "
                f"mean_turns={s['mean_turns']:4.1f} mean_wall={s['mean_wall_s']:5.1f}s "
                f"hygiene={s['hygiene_passed_count']}/{s['n_tasks']} "
                f"egress_viol={s['egress_violations_total']} leaks={s['secret_leaks_total']}"
            )


def save_checkpoint(data: dict[str, Any]) -> None:
    with SAVE_LOCK:
        OUT_DIR.mkdir(parents=True, exist_ok=True)
        solo_runs = [r for r in data["runs"] if r["arm"] == "solo"]
        adapt_runs = [r for r in data["runs"] if r["arm"] == "adaptive"]
        archived = load_archived_maps()

        data["summary"] = {
            "v040_archived": {
                "n_tasks": 12,
                "resolved": 0,
                "resolve_rate_pct": 0.0,
                "source": "results/v040/final/live_exp2_swe_patching.json",
            },
            "v070_arm1_archived": {
                "n_tasks": len(archived["v070_arm1"]),
                "resolved": sum(1 for v in archived["v070_arm1"].values() if v),
                "source": str(V070_ARCHIVED_PATH.relative_to(ROOT).as_posix()),
            },
            "v070_arm2_archived": {
                "n_tasks": len(archived["v070_arm2"]),
                "resolved": sum(1 for v in archived["v070_arm2"].values() if v),
                "source": str(V070_ARCHIVED_PATH.relative_to(ROOT).as_posix()),
            },
            "v080_solo_uncontaminated": {
                "n_tasks": len(archived["v080_solo_uncontaminated"]),
                "resolved": sum(1 for v in archived["v080_solo_uncontaminated"].values() if v),
                "source": str(V080_ARCHIVED_PATH.relative_to(ROOT).as_posix()),
            },
            "v080_coevol_archived": {
                "n_tasks": len(archived["v080_coevol"]),
                "resolved": sum(1 for v in archived["v080_coevol"].values() if v),
                "source": str(V080_ARCHIVED_PATH.relative_to(ROOT).as_posix()),
            },
            "solo": summarize_arm(solo_runs),
            "adaptive": summarize_arm(adapt_runs),
            "by_partition": {
                "solo": summarize_partitions(solo_runs),
                "adaptive": summarize_partitions(adapt_runs),
            },
        }

        solo_map = {r["instance_id"]: bool(r.get("oracle_pass")) for r in solo_runs}
        adapt_map = {r["instance_id"]: bool(r.get("oracle_pass")) for r in adapt_runs}
        v040_map = {iid: False for iid in set(solo_map) | set(adapt_map)}

        paired: dict[str, Any] = {}
        for key, a_map, b_map, al, bl in [
            ("adaptive_vs_solo", solo_map, adapt_map, "solo", "adaptive"),
            ("solo_vs_v080_solo_uncontam", archived["v080_solo_uncontaminated"], solo_map, "v080_solo", "solo"),
            ("adaptive_vs_v080_solo_uncontam", archived["v080_solo_uncontaminated"], adapt_map, "v080_solo", "adaptive"),
            ("adaptive_vs_v080_coevol", archived["v080_coevol"], adapt_map, "v080_coevol", "adaptive"),
            ("solo_vs_v070_arm1", archived["v070_arm1"], solo_map, "v070_arm1", "solo"),
            ("adaptive_vs_v070_arm2", archived["v070_arm2"], adapt_map, "v070_arm2", "adaptive"),
            ("solo_vs_v040", v040_map, solo_map, "v040", "solo"),
            ("adaptive_vs_v040", v040_map, adapt_map, "v040", "adaptive"),
        ]:
            st = compute_paired_stats(a_map, b_map, al, bl)
            if st is not None:
                paired[key] = st
        data["paired_stats"] = paired
        OUT_JSON.write_text(json.dumps(data, indent=2), encoding="utf-8")


def upsert_run(data: dict[str, Any], row: dict[str, Any]) -> None:
    key = (row["instance_id"], row["arm"])
    data["runs"] = [r for r in data["runs"] if (r["instance_id"], r["arm"]) != key]
    data["runs"].append(row)


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Hermetic audited aevitern v0.9.0 AEON-CAS ablation benchmark (Multi-SWE-bench Go, N=12)."
    )
    ap.add_argument(
        "--arms",
        default="solo,adaptive",
        help="Comma-separated arms to run from {solo,adaptive} (default: solo,adaptive)",
    )
    ap.add_argument(
        "--tasks",
        default="all",
        help="Comma-separated instance_ids, 'partition_a', 'partition_b', or 'all' (default: all 12)",
    )
    ap.add_argument(
        "--resume",
        action="store_true",
        help="Skip (instance_id, arm) rows already present in live_v090_hermetic_results.json",
    )
    ap.add_argument(
        "--force",
        action="store_true",
        help="Re-run specified (instance_id, arm) rows even when --resume is set",
    )
    ap.add_argument(
        "--workers",
        type=int,
        default=2,
        help="Gateway-paced concurrent streams cap <= 2 for solo (default: 2; adaptive runs sequentially so Stage-2 fork never exceeds gateway concurrency)",
    )
    ap.add_argument(
        "--effort",
        default="medium",
        help="Reasoning effort passed to evitern solve --hermetic (default: medium)",
    )
    ap.add_argument(
        "--audit-only",
        action="store_true",
        help="Offline forensic audit of existing results/v090/hermetic_ablation/ artifacts (zero API calls)",
    )
    args = ap.parse_args()

    if args.audit_only:
        if not OUT_JSON.exists():
            print(f"ERROR: no results file to audit at {OUT_JSON}", file=sys.stderr)
            return 2
        data = json.loads(OUT_JSON.read_text(encoding="utf-8"))
        bad = 0
        for row in data.get("runs", []):
            bp = ROOT / row["bundle_path"] if row.get("bundle_path") else BUNDLES_DIR / f"{row['instance_id']}_{row['arm']}.bundle"
            tp = ROOT / row["trace_path"] if row.get("trace_path") else None
            pp = ROOT / row["patch_path"] if row.get("patch_path") else None
            row["forensics"] = audit_flight_bundle(bp, tp, pp)
            if not row["forensics"]["hygiene_passed"]:
                bad += 1
        save_checkpoint(data)
        print_partition_report(data)
        return 1 if bad else 0

    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    bad_arms = [a for a in arms if a not in ARM_SPECS]
    if bad_arms:
        print(f"ERROR: unknown arm(s): {bad_arms}; expected subset of {sorted(ARM_SPECS)}", file=sys.stderr)
        return 2

    api_key = os.environ.get("AEVITERN_LIVE_API_KEY", "").strip()
    if not api_key:
        print("ERROR: AEVITERN_LIVE_API_KEY env var is required", file=sys.stderr)
        return 2
    if not EVITERN_BIN.exists():
        print(f"ERROR: compiled binary not found: {EVITERN_BIN}", file=sys.stderr)
        return 2

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    tasks = manifest["tasks"]
    t_arg = (args.tasks or "all").strip().lower()
    if t_arg == "partition_a":
        tasks = [t for t in tasks if task_partition(t) == "partition_a"]
    elif t_arg == "partition_b":
        tasks = [t for t in tasks if task_partition(t) == "partition_b"]
    elif t_arg != "all":
        want = {x.strip() for x in args.tasks.split(",") if x.strip()}
        tasks = [t for t in tasks if t["instance_id"] in want]
        if not tasks:
            print(f"ERROR: no manifest tasks matched --tasks={args.tasks!r}", file=sys.stderr)
            return 2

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
            "harness_version": "v0.9.0-AEON-CAS-Hermetic",
            "hermetic": True,
            "prompt_pr_scrubbed": True,
            "model": MODEL,
            "base_url": BASE_URL,
            "effort": args.effort,
            "evitern_bin": str(EVITERN_BIN.relative_to(ROOT).as_posix()),
            "evitern_bin_bytes": EVITERN_BIN.stat().st_size,
            "evitern_bin_sha256": sha256_bytes(EVITERN_BIN.read_bytes()),
            "gopls_available": bool(gopls_path),
            "partition_a_ids": sorted(PARTITION_A_IDS),
            "partition_b_ids": sorted(PARTITION_B_IDS),
            "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "runs": [],
        }

    done_keys = set() if args.force else {(r["instance_id"], r["arm"]) for r in data["runs"]}
    solo_workers = max(1, min(args.workers, 2))

    if "solo" in arms:
        todo_solo = [t for t in tasks if (t["instance_id"], "solo") not in done_keys]
        log(f"=== Arm solo (--branches 1 --max-turns 20 --hermetic): {len(todo_solo)} tasks (workers={solo_workers}) ===")
        with concurrent.futures.ThreadPoolExecutor(max_workers=solo_workers) as ex:
            futs = [ex.submit(run_arm, t, "solo", api_key, args.effort) for t in todo_solo]
            for f in concurrent.futures.as_completed(futs):
                res = f.result()
                upsert_run(data, res)
                save_checkpoint(data)

    if "adaptive" in arms:
        todo_ad = [t for t in tasks if (t["instance_id"], "adaptive") not in done_keys]
        log(f"=== Arm adaptive (--branches 2 --adaptive-fork --max-turns 16 --hermetic): {len(todo_ad)} tasks (sequential) ===")
        for t in todo_ad:
            res = run_arm(t, "adaptive", api_key, args.effort)
            upsert_run(data, res)
            save_checkpoint(data)

    data["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    save_checkpoint(data)
    print_partition_report(data)
    log(f"DONE. Saved hermetic audited results to {OUT_JSON}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
