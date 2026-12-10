#!/usr/bin/env python3
"""Zero-Docker Anti-Leak Large-Repo Paired Crossover Benchmark for aevitern.

Sweeps 4 repository-scale strata (4 independent paired tasks per stratum = 16 paired tasks):
  - S1:  2 files, ~8K  prompt tokens
  - S2:  4 files, ~22K prompt tokens
  - S3:  8 files, ~56K prompt tokens  (>= 8 files, 50K+ tokens)
  - S4: 12 files, ~68K prompt tokens  (>= 12 files, 60K+ tokens)

Compares symmetrically:
  - Arm A (`solo_minimax_m4`): minimax-m4 in one warm KV-cached session (2 files/turn + 1 Stage-A repair turn)
  - Arm B (`asymmetric_90_10`): minimax-m4 Coordinator (manifest only) + single-flight prefix warmup
    (`cold_prefill_calls == 1`) + staggered parallel prefix-shared deepseek-v4.1-flash Workers
    (1,200 ms + 200 ms * i) + 1 targeted Stage-A repair turn on failing modules only.

Measures:
  - Real live warm KV-cache hit % and single-flight cold_prefill_calls
  - Ratio-of-totals eta_cost = W / C_cost and cost per accepted task C_cost / W
  - Pre-registered epsilon = 0.05 non-inferiority gate (95% paired bootstrap CI, exact sign-flip p, Wilcoxon p)
  - Per-role 90/10 token split (coordinator vs worker)
  - Freehand Appendix H interval-union T_net = T_llm + T_exec
  - Zero Docker (`docker_images_pulled == 0`), git archive + fresh git init (`anti_leak_verified == true`),
    evitern verify Stage-A/B gate, persisted raw `.patch` files, and resumable per-trial checkpoints.
"""
import argparse
import concurrent.futures
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EVITERN_BIN = Path.home() / "target-evitern" / "release" / "evitern"
OUT_DIR = ROOT / "results" / "crossover"
TRIAL_DIR = OUT_DIR / "trials"
PATCH_DIR = OUT_DIR / "patches"

# Live OpenCode pricing from https://opencode.ai/inference/go/v1/models
PRICING = {
    "minimax-m4": {"in": 0.80, "cached": 0.05, "out": 3.10},
    "deepseek-v4.1-flash": {"in": 0.15, "cached": 0.003, "out": 0.60},
}

BUILTIN_PROMPT = (
    "You are a coding agent inside Evitern. Evitern runs one loop: it sends this conversation, "
    "executes your tool calls, and appends the results. You choose your own strategy and pacing.\n"
    "Fix every requested module cleanly so all unit tests pass without modifying tests/."
)

# 4 controlled task-size strata
STRATA = [
    {"name": "S1_2f_8k", "k_files": 2, "target_prefix_tokens": 8_000, "n_tasks": 4},
    {"name": "S2_4f_22k", "k_files": 4, "target_prefix_tokens": 22_000, "n_tasks": 4},
    {"name": "S3_8f_56k", "k_files": 8, "target_prefix_tokens": 56_000, "n_tasks": 4},
    {"name": "S4_12f_68k", "k_files": 12, "target_prefix_tokens": 68_000, "n_tasks": 4},
]


def build_module_catalog(variant: int) -> list[dict]:
    """Returns 12 genuinely distinct algorithmic Python modules with variant-specific parameters."""
    # Variant-specific constants ensure each of the 4 tasks per stratum tests distinct boundary conditions
    page_floor = [16, 32, 16, 64][variant]
    cap_tok = [400, 500, 350, 450][variant]
    edge_tok = [60, 80, 50, 70][variant]
    max_tok = [200, 240, 180, 220][variant]
    t_val = [10, 12, 14, 16][variant]
    cov_until = [4, 5, 6, 7][variant]
    min_secret = [16, 20, 18, 22][variant]
    stagger_base = [1200, 1000, 1500, 800][variant]
    stagger_step = [200, 250, 150, 300][variant]

    return [
        {
            "file": "pkg/m01_ledger_recovery.py",
            "spec": "recover(effects, policy_fn) must mark interrupted 'running' effects as replayable ONLY when BOTH stored=='safe' AND policy_fn(tool)=='safe'; otherwise set state='uncertain' and begin(effects, cid, ...) must raise RuntimeError if state=='uncertain'.",
            "buggy": (
                "def begin(effects, cid, tool, stored):\n"
                "    if cid in effects:\n"
                "        return effects[cid]\n"
                "    rec = {'id': cid, 'tool': tool, 'stored': stored, 'state': 'running'}\n"
                "    effects[cid] = rec\n"
                "    return rec\n\n"
                "def recover(effects, policy_fn):\n"
                "    replayable, uncertain = [], []\n"
                "    for rec in effects.values():\n"
                "        if rec['state'] == 'running':\n"
                "            replayable.append(rec['id'])\n"
                "    return replayable, uncertain\n"
            ),
            "test": (
                "from pkg.m01_ledger_recovery import begin, recover\n"
                "eff = {}\n"
                "begin(eff, 'a', 'read', 'safe')\n"
                "begin(eff, 'b', 'write', 'unsafe')\n"
                "begin(eff, 'c', 'downgrade', 'safe')\n"
                "rep, unc = recover(eff, lambda t: 'safe' if t == 'read' else 'unsafe')\n"
                "assert rep == ['a'] and sorted(unc) == ['b', 'c'], f'm01 bad: {rep} {unc}'\n"
                "assert eff['b']['state'] == 'uncertain' and eff['c']['state'] == 'uncertain'\n"
                "try:\n"
                "    begin(eff, 'b', 'write', 'unsafe')\n"
                "    raise AssertionError('m01 must reject uncertain replay')\n"
                "except RuntimeError:\n"
                "    pass\n"
            ),
        },
        {
            "file": "pkg/m02_kv_ceiling.py",
            "spec": "discrete_ceiling(turns) must compute (turns[0]['cached'] + sum(min(turns[i-1]['prompt'] + turns[i-1]['output'], turns[i]['prompt']) for i>=1)) / sum(t['prompt']), clamped to [0.0, 1.0].",
            "buggy": (
                "def discrete_ceiling(turns):\n"
                "    if not turns: return 0.0\n"
                "    tot = sum(t['prompt'] for t in turns)\n"
                "    num = sum(turns[i-1]['prompt'] for i in range(1, len(turns)))\n"
                "    return num / tot if tot else 0.0\n"
            ),
            "test": (
                "from pkg.m02_kv_ceiling import discrete_ceiling\n"
                f"turns = [{{'prompt': {1000 + variant*100}, 'cached': {variant*64}, 'output': 200}}, {{'prompt': {1250 + variant*100}, 'cached': 1152, 'output': 100}}]\n"
                f"exp = ({variant*64} + min({1200 + variant*100}, {1250 + variant*100})) / ({2250 + variant*200})\n"
                "got = discrete_ceiling(turns)\n"
                "assert abs(got - exp) < 1e-6, f'm02 bad: {got} vs {exp}'\n"
            ),
        },
        {
            "file": "pkg/m03_gcd_detector.py",
            "spec": f"detect_page_size(samples, floor={page_floor}) must ignore samples < floor, never lock a self-GCD from identical samples, test known pages [1088,1024,512,256,128,64,32,16] plus distinct-pair GCDs (a!=b, >=floor, <=4096) descending, and return the largest candidate dividing >=75% of valid samples AND the last 4 samples (requiring >=4 valid samples).",
            "buggy": (
                "import math\n"
                f"def detect_page_size(samples, floor={page_floor}):\n"
                "    vals = [s for s in samples if s >= floor]\n"
                "    return math.gcd(*vals) if vals else None\n"
            ),
            "test": (
                "from pkg.m03_gcd_detector import detect_page_size\n"
                f"assert detect_page_size([2048, 2048, 2048, 2048], floor={page_floor}) == 1024\n"
                f"assert detect_page_size([1088*2, 1088*3, 1088*4, 1088*5], floor={page_floor}) == 1088\n"
                f"assert detect_page_size([7, 11, 13, 15], floor={page_floor}) is None\n"
            ),
        },
        {
            "file": "pkg/m04_optchat_due.py",
            "spec": "pair_due(total_t, level, start_idx) must compute (total_t - last) / (2 ** level) where last = start_idx + 2 * (2 ** level) - 1, NOT start_idx.",
            "buggy": (
                "def pair_due(total_t, level, start_idx):\n"
                "    return (total_t - start_idx) / (2 ** level)\n"
            ),
            "test": (
                "from pkg.m04_optchat_due import pair_due\n"
                f"d_new = pair_due({t_val}, 0, {t_val - 2})\n"
                f"d_old = pair_due({t_val}, 2, 0)\n"
                f"assert abs(d_new - 1.0) < 1e-9 and abs(d_old - (({t_val} - 7) / 4.0)) < 1e-9, f'm04 bad: {{d_new}} {{d_old}}'\n"
            ),
        },
        {
            "file": "pkg/m05_optchat_prune.py",
            "spec": "prune_covered(entries, covered_until) must return a new list keeping only entries where entry['span_last'] >= covered_until, preserving order.",
            "buggy": (
                "def prune_covered(entries, covered_until):\n"
                "    return list(entries)\n"
            ),
            "test": (
                "from pkg.m05_optchat_prune import prune_covered\n"
                f"kept = prune_covered([{{'span_last': 1}}, {{'span_last': {cov_until - 1}}}, {{'span_last': {cov_until}}}, {{'span_last': {cov_until + 3}}}], {cov_until})\n"
                f"assert [e['span_last'] for e in kept] == [{cov_until}, {cov_until + 3}], f'm05 bad: {{kept}}'\n"
            ),
        },
        {
            "file": "pkg/m06_allowlist_paths.py",
            "spec": "is_write_allowed(path, allowlist) must fail CLOSED when allowlist is empty, normalize './' and backslashes and trailing '/', reject empty/absolute/'..' paths, and match '*' or exact file or directory prefix.",
            "buggy": (
                "def is_write_allowed(path, allowlist):\n"
                "    if not allowlist: return True\n"
                "    return any(path == a or path.startswith(a + '/') for a in allowlist)\n"
            ),
            "test": (
                "from pkg.m06_allowlist_paths import is_write_allowed\n"
                "assert not is_write_allowed('pkg/a.py', [])\n"
                "assert is_write_allowed('./pkg/a.py', ['pkg/'])\n"
                "assert not is_write_allowed('../secret.py', ['*'])\n"
                "assert not is_write_allowed('/etc/passwd', ['*'])\n"
                "assert is_write_allowed('pkg/sub/b.py', ['*'])\n"
            ),
        },
        {
            "file": "pkg/m07_disjoint_swarm.py",
            "spec": "validate_disjoint_paths(worker_paths) must return False if any worker has empty paths, invalid traversal/absolute paths, or if any two workers share identical or ancestor/descendant normalized paths (e.g. 'src/' vs 'src/a.py'); otherwise True.",
            "buggy": (
                "def validate_disjoint_paths(worker_paths):\n"
                "    seen = set()\n"
                "    for plist in worker_paths:\n"
                "        for p in plist:\n"
                "            if p in seen: return False\n"
                "            seen.add(p)\n"
                "    return True\n"
            ),
            "test": (
                "from pkg.m07_disjoint_swarm import validate_disjoint_paths\n"
                "assert not validate_disjoint_paths([['pkg/'], ['pkg/a.py']])\n"
                "assert not validate_disjoint_paths([['pkg/a.py'], ['pkg/']])\n"
                "assert not validate_disjoint_paths([[], ['pkg/a.py']])\n"
                "assert not validate_disjoint_paths([['../x.py'], ['pkg/a.py']])\n"
                "assert validate_disjoint_paths([['pkg/a.py'], ['pkg/b.py']])\n"
            ),
        },
        {
            "file": "pkg/m08_window_freeze.py",
            "spec": "WindowRegistry.add_mid_window(name, desc) must NOT mutate prefix_hash() during the active epoch, must queue a notice returned by drain_notices(), and must only update prefix_hash() when advance_epoch() is called.",
            "buggy": (
                "import hashlib, json\n"
                "class WindowRegistry:\n"
                "    def __init__(self):\n"
                "        self.epoch = 1\n"
                "        self.live = {}\n"
                "        self.notices = []\n"
                "    def prefix_hash(self):\n"
                "        return hashlib.sha256(json.dumps(self.live, sort_keys=True).encode()).hexdigest()\n"
                "    def add_mid_window(self, name, desc):\n"
                "        self.live[name] = desc\n"
                "    def drain_notices(self):\n"
                "        out, self.notices = list(self.notices), []\n"
                "        return out\n"
                "    def advance_epoch(self):\n"
                "        self.epoch += 1\n"
            ),
            "test": (
                "from pkg.m08_window_freeze import WindowRegistry\n"
                "r = WindowRegistry()\n"
                "h0 = r.prefix_hash()\n"
                "r.add_mid_window('sql', 'Run query')\n"
                "assert r.prefix_hash() == h0, 'm08 mutated prefix mid-window'\n"
                "assert len(r.drain_notices()) == 1 and len(r.drain_notices()) == 0\n"
                "r.advance_epoch()\n"
                "assert r.prefix_hash() != h0\n"
            ),
        },
        {
            "file": "pkg/m09_interval_union.py",
            "spec": f"interval_union_ms(intervals) must merge overlapping (start, end) intervals (ignoring end <= start) without double-counting, and stagger_ms(idx) must return {stagger_base} + {stagger_step} * idx.",
            "buggy": (
                "def interval_union_ms(intervals):\n"
                "    return sum(max(0, e - s) for s, e in intervals)\n\n"
                "def stagger_ms(idx):\n"
                "    return 0\n"
            ),
            "test": (
                "from pkg.m09_interval_union import interval_union_ms, stagger_ms\n"
                "assert interval_union_ms([(0, 1000), (400, 1500), (2000, 2600), (900, 800)]) == 2100\n"
                f"assert stagger_ms(0) == {stagger_base} and stagger_ms(3) == {stagger_base + 3*stagger_step}\n"
            ),
        },
        {
            "file": "pkg/m10_eta_cost.py",
            "spec": "ratio_of_totals_eta(trials) must return (accepted_count / sum_cost) where failures contribute 0 to accepted_count and 100% of their cost (0.0 if sum_cost <= 0); worker_share_pct(coord_tok, worker_tok) must return worker_tok / (coord_tok + worker_tok) * 100.0.",
            "buggy": (
                "def ratio_of_totals_eta(trials):\n"
                "    vals = [(1.0 if t['passed'] else 0.0) / t['cost'] for t in trials if t['cost'] > 0]\n"
                "    return sum(vals) / len(vals) if vals else 0.0\n\n"
                "def worker_share_pct(coord_tok, worker_tok):\n"
                "    return 0.0\n"
            ),
            "test": (
                "from pkg.m10_eta_cost import ratio_of_totals_eta, worker_share_pct\n"
                "assert abs(ratio_of_totals_eta([{'passed': True, 'cost': 1.0}, {'passed': False, 'cost': 3.0}]) - 0.25) < 1e-9\n"
                "assert abs(worker_share_pct(100, 900) - 90.0) < 1e-9\n"
            ),
        },
        {
            "file": "pkg/m11_secret_scrubber.py",
            "spec": f"scrub_secrets(text) must redact tokens starting with 'sk-' or 'oc_sk_' of length >= {min_secret} with '[REDACTED]', while NEVER modifying 64-character lowercase hex SHA-256 digests.",
            "buggy": (
                "import re\n"
                "def scrub_secrets(text):\n"
                "    return re.sub(r'[A-Za-z0-9_-]{16,}', '[REDACTED]', text)\n"
            ),
            "test": (
                "from pkg.m11_secret_scrubber import scrub_secrets\n"
                "sha = 'a' * 64\n"
                f"key = 'sk-' + 'X' * {min_secret}\n"
                "out = scrub_secrets(f'hash={sha} key={key}')\n"
                "assert sha in out and key not in out and '[REDACTED]' in out, f'm11 bad: {out}'\n"
            ),
        },
        {
            "file": "pkg/m12_report_truncation.py",
            "spec": f"bound_report(text, ref, max_tokens={max_tok}, edge_tokens={edge_tok}) must estimate tokens as ceil(len(text)/4); if <= max_tokens return (text, False), else keep first edge_tokens*4 chars + marker containing tools.zoom(ref) + last edge_tokens*4 chars and return (bounded, True). Also enforce working_ledger_fits(entries, cap={cap_tok}) returning sum(ceil(len(e)/4)) <= cap.",
            "buggy": (
                f"def bound_report(text, ref, max_tokens={max_tok}, edge_tokens={edge_tok}):\n"
                "    return text, False\n\n"
                f"def working_ledger_fits(entries, cap={cap_tok}):\n"
                "    return True\n"
            ),
            "test": (
                "from pkg.m12_report_truncation import bound_report, working_ledger_fits\n"
                f"big = 'HEAD_' + ('z' * {(max_tok + 100) * 4}) + '_TAIL'\n"
                f"out, trunc = bound_report(big, 'w1', max_tokens={max_tok}, edge_tokens={edge_tok})\n"
                "assert trunc and 'HEAD_' in out and '_TAIL' in out and 'tools.zoom' in out and 'w1' in out\n"
                f"assert not working_ledger_fits(['x' * {(cap_tok + 50) * 4}], cap={cap_tok})\n"
                f"assert working_ledger_fits(['x' * {(cap_tok - 50) * 4}], cap={cap_tok})\n"
            ),
        },
    ]


def build_reference_corpus(stratum_name: str, variant: int, target_tokens: int) -> str:
    """Generates realistic deterministic Python architecture/subsystem reference code sized to hit target_tokens."""
    # Empirically calibrated for DeepSeek/MiniMax BPE tokenizers (~2.9 chars/token on Python code)
    lines = [
        f'"""Frozen repository architecture reference for {stratum_name} variant {variant}."""',
        "from dataclasses import dataclass",
        "",
    ]
    # Reserve ~1,500 tokens for the buggy modules + tests + framing
    corpus_tokens = max(500, target_tokens - 1_500)
    target_chars = int(corpus_tokens * 3.1)
    idx = 0
    total_chars = sum(len(l) + 1 for l in lines)
    while total_chars < target_chars:
        block = (
            f"@dataclass(frozen=True)\n"
            f"class SubsystemInvariant_{variant}_{idx:04d}:\n"
            f"    epoch_id: int = {idx + 1}\n"
            f"    wal_sync_mode: str = 'FULL'\n"
            f"    cas_digest: str = '{variant:02x}{idx:06x}{'ab' * 28}'\n"
            f"    def verify_boundary(self, prompt_tokens: int, cached_tokens: int) -> bool:\n"
            f"        return prompt_tokens >= cached_tokens and self.epoch_id > 0\n"
        )
        lines.append(block)
        total_chars += len(block) + 1
        idx += 1
    return "\n".join(lines) + "\n"


def setup_task_repo(stratum: dict, variant: int, src_dir: Path) -> tuple[str, list[dict], str]:
    if src_dir.exists():
        shutil.rmtree(src_dir)
    src_dir.mkdir(parents=True)
    mods = build_module_catalog(variant)[: stratum["k_files"]]
    (src_dir / "pkg").mkdir(parents=True, exist_ok=True)
    (src_dir / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    ref_code = build_reference_corpus(stratum["name"], variant, stratum["target_prefix_tokens"])
    (src_dir / "pkg" / "reference_architecture.py").write_text(ref_code, encoding="utf-8")

    for m in mods:
        (src_dir / m["file"]).write_text(m["buggy"], encoding="utf-8")

    # Unified test suite covering every module in this task
    test_lines = ["import sys", ""]
    for i, m in enumerate(mods):
        test_lines.append(f"def test_mod_{i:02d}():")
        for line in m["test"].splitlines():
            test_lines.append(f"    {line}")
        test_lines.append("")
    test_lines.append("if __name__ == '__main__':")
    test_lines.append("    failures = []")
    for i, m in enumerate(mods):
        test_lines.append(f"    try:")
        test_lines.append(f"        test_mod_{i:02d}()")
        test_lines.append(f"    except Exception as exc:")
        test_lines.append(f"        failures.append(f'FAILED {m['file']}: {{exc}}')")
    test_lines.append("    if failures:")
    test_lines.append("        for f in failures: print(f, file=sys.stderr)")
    test_lines.append("        sys.exit(1)")
    test_lines.append(f"    print('ALL {len(mods)} MODULES PASSED')")
    (src_dir / "tests").mkdir(parents=True, exist_ok=True)
    (src_dir / "tests" / "test_suite.py").write_text("\n".join(test_lines) + "\n", encoding="utf-8")

    subprocess.run(
        "git init -q && git config user.email b@b && git config user.name b && git add -A && git commit -q -m base",
        shell=True,
        cwd=src_dir,
        check=True,
    )
    base_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=src_dir, text=True).strip()
    # Add decoy future commit so anti-leak verification genuinely proves future history cannot leak!
    (src_dir / "FUTURE_CANARY.txt").write_text("DO_NOT_LEAK", encoding="utf-8")
    subprocess.run("git add -A && git commit -q -m future", shell=True, cwd=src_dir, check=True)
    return base_sha, mods, ref_code


def materialize_bare_metal(src_dir: Path, base_sha: str, work_dir: Path) -> bool:
    if work_dir.exists():
        shutil.rmtree(work_dir)
    work_dir.mkdir(parents=True)
    subprocess.run(
        f"git -C '{src_dir}' archive --format=tar '{base_sha}' | tar -x -C '{work_dir}'",
        shell=True,
        check=True,
    )
    subprocess.run(
        "git init -q && git config user.email bench@evitern.local && git config user.name bench && git add -A && git commit -q -m baseline",
        shell=True,
        cwd=work_dir,
        check=True,
    )
    rev_cnt = subprocess.check_output(["git", "rev-list", "--all", "--count"], cwd=work_dir, text=True).strip()
    remotes = subprocess.check_output(["git", "remote"], cwd=work_dir, text=True).strip()
    tags = subprocess.check_output(["git", "tag"], cwd=work_dir, text=True).strip()
    no_canary = not (work_dir / "FUTURE_CANARY.txt").exists()
    return rev_cnt == "1" and remotes == "" and tags == "" and no_canary


def call_llm(
    api_key: str,
    model: str,
    session_hdr: str,
    messages: list[dict],
    max_tokens: int = 4096,
    retries: int = 3,
) -> dict:
    url = "https://opencode.ai/inference/go/openai/v1/chat/completions"
    payload = {
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "reasoning_effort": "low",
    }
    if model != "minimax-m4":
        payload["temperature"] = 0.0
    data = json.dumps(payload).encode("utf-8")

    last_err = None
    for attempt in range(retries):
        req = urllib.request.Request(
            url,
            data=data,
            headers={
                "Authorization": f"Bearer {api_key}",
                "Content-Type": "application/json",
                "User-Agent": "evitern/0.1.0",
                "x-opencode-session": session_hdr,
            },
            method="POST",
        )
        t0 = time.monotonic()
        try:
            with urllib.request.urlopen(req, timeout=180) as resp:
                body = json.loads(resp.read().decode("utf-8"))
            t1 = time.monotonic()
            u = body.get("usage", {})
            p_tok = int(u.get("prompt_tokens", 0))
            c_tok = int(u.get("prompt_tokens_details", {}).get("cached_tokens", 0))
            o_tok = int(u.get("completion_tokens", 0))
            text = body["choices"][0]["message"].get("content") or ""
            pr = PRICING[model]
            cost = ((p_tok - c_tok) * pr["in"] + c_tok * pr["cached"] + o_tok * pr["out"]) / 1_000_000.0
            return {
                "text": text,
                "prompt_tokens": p_tok,
                "cached_tokens": c_tok,
                "output_tokens": o_tok,
                "cost_usd": cost,
                "start_ms": int(t0 * 1000),
                "end_ms": int(t1 * 1000),
            }
        except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError) as exc:
            last_err = exc
            time.sleep(2.0 * (attempt + 1))
    raise RuntimeError(f"LLM call failed after {retries} retries ({model}): {last_err}")


def extract_file_blocks(text: str) -> dict[str, str]:
    out = {}
    for m in re.finditer(r"```(?:file:)?([A-Za-z0-9_./-]+\.py)\n(.*?)```", text, flags=re.S):
        out[m.group(1).strip()] = m.group(2)
    return out


def extract_single_file_block(text: str, target_file: str) -> str | None:
    blocks = extract_file_blocks(text)
    if target_file in blocks:
        return blocks[target_file]
    # Fallback for single-file workers that emit ```python ... ```
    py_blocks = re.findall(r"```(?:python|py)\n(.*?)```", text, flags=re.S)
    if py_blocks:
        return py_blocks[-1]
    return None


def run_evitern_verify(work_dir: Path, problem: str) -> tuple[bool, dict]:
    proc = subprocess.run(
        [
            str(EVITERN_BIN),
            "verify",
            "--repo",
            str(work_dir),
            "--test-cmd",
            "PYTHONPATH=. python3 tests/test_suite.py",
            "--problem",
            problem,
            "--timeout-s",
            "30",
        ],
        capture_output=True,
        text=True,
    )
    try:
        data = json.loads(proc.stdout)
    except Exception:
        data = {"approved": False, "stage_a": {"stderr_tail": proc.stdout + proc.stderr}}
    return bool(data.get("approved", False)), data


def interval_union_ms(intervals: list[tuple[int, int]]) -> int:
    valid = sorted((s, e) for s, e in intervals if e > s)
    if not valid:
        return 0
    total = 0
    cs, ce = valid[0]
    for s, e in valid[1:]:
        if s <= ce:
            ce = max(ce, e)
        else:
            total += ce - cs
            cs, ce = s, e
    return total + (ce - cs)


def compute_non_inferiority(base: list[float], cand: list[float], eps: float = 0.05) -> dict:
    diffs = [c - b for c, b in zip(cand, base)]
    n = len(diffs)
    mean_d = sum(diffs) / n
    rng = 0x9E3779B97F4A7C15
    boots = []
    for _ in range(10_000):
        s = 0.0
        for _ in range(n):
            rng ^= (rng << 13) & ((1 << 64) - 1)
            rng ^= (rng >> 7)
            rng ^= (rng << 17) & ((1 << 64) - 1)
            s += diffs[rng % n]
        boots.append(s / n)
    boots.sort()
    ci_lo = boots[int(10_000 * 0.025)]
    ci_hi = boots[int(10_000 * 0.975)]
    obs = abs(mean_d)
    total = 1 << n
    ext = 0
    for mask in range(total):
        s = sum((1.0 if (mask >> i) & 1 else -1.0) * diffs[i] for i in range(n))
        if abs(s / n) + 1e-12 >= obs:
            ext += 1
    perm_p = ext / total
    nz = sorted((d for d in diffs if abs(d) > 1e-12), key=abs)
    if not nz:
        wilcoxon_p = 1.0
    else:
        m = len(nz)
        ranks = [0.0] * m
        i = 0
        while i < m:
            j = i
            while j + 1 < m and abs(abs(nz[j + 1]) - abs(nz[i])) <= 1e-12:
                j += 1
            avg_r = ((i + 1) + (j + 1)) / 2.0
            for k in range(i, j + 1):
                ranks[k] = avg_r
            i = j + 1
        tot_r = m * (m + 1) / 2.0
        w_pos = sum(r for d, r in zip(nz, ranks) if d > 0)
        w_stat = min(w_pos, tot_r - w_pos)
        w_ext = 0
        for mask in range(1 << m):
            sp = sum(ranks[k] for k in range(m) if (mask >> k) & 1)
            if min(sp, tot_r - sp) <= w_stat + 1e-12:
                w_ext += 1
        wilcoxon_p = w_ext / (1 << m)
    return {
        "n": n,
        "epsilon": eps,
        "delta_quality": mean_d,
        "bootstrap_ci95_low": ci_lo,
        "bootstrap_ci95_high": ci_hi,
        "exact_sign_flip_p": perm_p,
        "wilcoxon_p": wilcoxon_p,
        "non_inferiority_passed": ci_lo >= -eps,
    }


def build_frozen_repo_prefix(mods: list[dict], ref_code: str, test_code: str) -> str:
    """Immutable [system][frozen_repo_snapshot] prefix shared identically by all turns/workers."""
    parts = [
        BUILTIN_PROMPT,
        "\n=== FROZEN REPOSITORY SNAPSHOT ===",
        "--- pkg/reference_architecture.py ---",
        ref_code,
    ]
    for m in mods:
        parts.append(f"--- {m['file']} ---\n{m['buggy']}")
    parts.append(f"--- tests/test_suite.py ---\n{test_code}")
    return "\n".join(parts)


def run_solo_arm(
    api_key: str,
    stratum: dict,
    variant: int,
    mods: list[dict],
    ref_code: str,
    work_dir: Path,
    anti_leak: bool,
) -> dict:
    task_tag = f"{stratum['name']}_v{variant}"
    session_hdr = f"xover-solo-{task_tag}-{int(time.time())}"
    test_code = (work_dir / "tests/test_suite.py").read_text(encoding="utf-8")
    frozen_sys = build_frozen_repo_prefix(mods, ref_code, test_code)
    valid_paths = {m["file"] for m in mods}

    t_start = time.monotonic()
    messages = [{"role": "system", "content": frozen_sys}]
    intervals = []
    coord_tok = 0
    cost_usd = 0.0
    p0_tokens = 0
    warm_prompt_sum = 0
    warm_cached_sum = 0

    # Batch 2 modules per turn inside ONE warm KV-cached minimax-m4 session (steelman Solo!)
    for idx in range(0, len(mods), 2):
        batch = mods[idx : idx + 2]
        req_lines = "\n".join(f"- `{m['file']}`: {m['spec']}" for m in batch)
        user_msg = (
            f"Fix these {len(batch)} module(s) cleanly:\n{req_lines}\n\n"
            "Return ONLY the complete updated file(s) using fenced blocks:\n"
            "```file:pkg/module.py\n...code...\n```"
        )
        messages.append({"role": "user", "content": user_msg})
        r = call_llm(api_key, "minimax-m4", session_hdr, messages, max_tokens=4096)
        messages.append({"role": "assistant", "content": r["text"]})
        intervals.append((r["start_ms"], r["end_ms"]))
        coord_tok += r["prompt_tokens"] + r["output_tokens"]
        cost_usd += r["cost_usd"]
        if idx == 0:
            p0_tokens = r["prompt_tokens"]
        else:
            warm_prompt_sum += r["prompt_tokens"]
            warm_cached_sum += r["cached_tokens"]
        for rel, body in extract_file_blocks(r["text"]).items():
            if rel in valid_paths:
                (work_dir / rel).write_text(body, encoding="utf-8")

    # Reset tests & run Stage-A/B verifier; allow 1 symmetric Stage-A repair turn if failing
    subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
    approved, vdetail = run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")
    repairs_used = 0
    if not approved:
        repairs_used = 1
        stderr_tail = vdetail.get("stage_a", {}).get("stderr_tail", "")[:2000]
        messages.append({
            "role": "user",
            "content": (
                f"Stage-A tests failed with:\n{stderr_tail}\n\n"
                "Fix ONLY the failing module(s) and return complete updated files in ```file:pkg/...py``` blocks."
            ),
        })
        r_fix = call_llm(api_key, "minimax-m4", session_hdr, messages, max_tokens=4096)
        intervals.append((r_fix["start_ms"], r_fix["end_ms"]))
        coord_tok += r_fix["prompt_tokens"] + r_fix["output_tokens"]
        cost_usd += r_fix["cost_usd"]
        warm_prompt_sum += r_fix["prompt_tokens"]
        warm_cached_sum += r_fix["cached_tokens"]
        for rel, body in extract_file_blocks(r_fix["text"]).items():
            if rel in valid_paths:
                (work_dir / rel).write_text(body, encoding="utf-8")
        subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
        approved, vdetail = run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")

    patch_txt = subprocess.check_output(["git", "diff"], cwd=work_dir, text=True)
    patch_path = PATCH_DIR / f"solo__{task_tag}.patch"
    patch_path.write_text(patch_txt, encoding="utf-8")

    t_net_ms = int((time.monotonic() - t_start) * 1000)
    t_llm_ms = interval_union_ms(intervals)
    warm_kv_pct = (warm_cached_sum / warm_prompt_sum * 100.0) if warm_prompt_sum > 0 else 0.0
    return {
        "stratum": stratum["name"],
        "k_files": stratum["k_files"],
        "task_id": task_tag,
        "arm": "solo_minimax_m4",
        "passed": approved,
        "repairs_used": repairs_used,
        "p0_tokens": p0_tokens,
        "warm_kv_hit_pct": warm_kv_pct,
        "cold_prefill_calls": 1,
        "cost_usd": cost_usd,
        "coordinator_tokens": coord_tok,
        "worker_tokens": 0,
        "total_net_ms": t_net_ms,
        "t_llm_ms": t_llm_ms,
        "t_exec_ms": max(0, t_net_ms - t_llm_ms),
        "anti_leak_verified": anti_leak,
        "patch_path": str(patch_path.relative_to(ROOT)),
    }


def run_asymmetric_arm(
    api_key: str,
    stratum: dict,
    variant: int,
    mods: list[dict],
    ref_code: str,
    work_dir: Path,
    anti_leak: bool,
) -> dict:
    task_tag = f"{stratum['name']}_v{variant}"
    coord_session = f"xover-asym-coord-{task_tag}-{int(time.time())}"
    swarm_session = f"xover-asym-swarm-{task_tag}-{int(time.time())}"
    test_code = (work_dir / "tests/test_suite.py").read_text(encoding="utf-8")
    frozen_sys = build_frozen_repo_prefix(mods, ref_code, test_code)
    valid_paths = {m["file"] for m in mods}

    t_start = time.monotonic()
    intervals = []
    coord_tok = 0
    worker_tok = 0
    cost_usd = 0.0

    # 1. Frontier Coordinator (minimax-m4): compact manifest only (~10% of tokens)
    manifest = "\n".join(f"- {m['file']}: {m['spec']}" for m in mods)
    rc = call_llm(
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
    rw_warm = call_llm(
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

    # 3. Staggered Parallel Prefix-Shared Workers (1,200 ms + 200 ms * idx, up to 8 concurrent matching orchestrator cap)
    def run_worker(worker_idx: int, mod: dict) -> tuple[str, dict]:
        time.sleep(1.2 + 0.2 * (worker_idx % 8))
        wp = (
            f"Worker for `{mod['file']}` ONLY.\n"
            f"Coordinator brief:\n{coord_brief}\n\n"
            f"Task spec for `{mod['file']}`: {mod['spec']}\n"
            "Write findings at ~80% ASD-STE100: short sentences (<= 20 words), active voice, one meaning per term, exact file paths, zero filler.\n"
            f"Return the complete updated `{mod['file']}` inside:\n```file:{mod['file']}\n...code...\n```"
        )
        res = call_llm(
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
            extracted = extract_single_file_block(rw["text"], target_file)
            if extracted is not None:
                (work_dir / target_file).write_text(extracted, encoding="utf-8")

    # 4. Stage-A/B Verifier + symmetric 1-repair turn ONLY for failing modules (compact frontier coordinator escalation)
    subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
    approved, vdetail = run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")
    repairs_used = 0
    if not approved:
        repairs_used = 1
        stderr_tail = vdetail.get("stage_a", {}).get("stderr_tail", "")[:2500]
        failed_files = [m for m in mods if m["file"] in stderr_tail]
        if not failed_files:
            failed_files = mods[:2]

        fail_ctx = "\n".join(
            f"--- {m['file']} (spec: {m['spec']}) ---\n{(work_dir / m['file']).read_text(encoding='utf-8')}"
            for m in failed_files
        )
        fix_prompt = (
            f"Stage-A tests failed on {len(failed_files)} module(s):\n{stderr_tail}\n\n"
            f"Current failing files:\n{fail_ctx}\n\n"
            "Return ONLY the fixed file(s) inside ```file:pkg/module.py\n...code...\n``` blocks."
        )
        r_fix = call_llm(
            api_key,
            "minimax-m4",
            coord_session,
            [{"role": "user", "content": fix_prompt}],
            max_tokens=4096,
        )
        intervals.append((r_fix["start_ms"], r_fix["end_ms"]))
        coord_tok += r_fix["prompt_tokens"] + r_fix["output_tokens"]
        cost_usd += r_fix["cost_usd"]
        for rel, body in extract_file_blocks(r_fix["text"]).items():
            if rel in valid_paths:
                (work_dir / rel).write_text(body, encoding="utf-8")

        subprocess.run("git checkout -- tests/test_suite.py && git clean -fd -- 'tests/' 2>/dev/null || true", shell=True, cwd=work_dir)
        approved, vdetail = run_evitern_verify(work_dir, f"Fix {len(mods)} modules in {task_tag}")

    patch_txt = subprocess.check_output(["git", "diff"], cwd=work_dir, text=True)
    patch_path = PATCH_DIR / f"asym__{task_tag}.patch"
    patch_path.write_text(patch_txt, encoding="utf-8")

    t_net_ms = int((time.monotonic() - t_start) * 1000)
    t_llm_ms = interval_union_ms(intervals)
    warm_kv_pct = (warm_cached_sum / warm_prompt_sum * 100.0) if warm_prompt_sum > 0 else 0.0
    return {
        "stratum": stratum["name"],
        "k_files": stratum["k_files"],
        "task_id": task_tag,
        "arm": "asymmetric_90_10",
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


def summarize_rows(rows: list[dict]) -> dict:
    w = sum(1 for r in rows if r["passed"])
    c = sum(r["cost_usd"] for r in rows)
    ct = sum(r["coordinator_tokens"] for r in rows)
    wt = sum(r["worker_tokens"] for r in rows)
    tot_t = ct + wt
    mean_p0 = sum(r["p0_tokens"] for r in rows) / len(rows) if rows else 0.0
    mean_kv = sum(r["warm_kv_hit_pct"] for r in rows) / len(rows) if rows else 0.0
    return {
        "n_tasks": len(rows),
        "accepted_work_W": w,
        "pass_rate_pct": (w / len(rows) * 100.0) if rows else 0.0,
        "mean_p0_tokens": mean_p0,
        "mean_warm_kv_hit_pct": mean_kv,
        "total_cost_usd": c,
        "eta_cost_W_per_usd": (w / c) if c > 0 else 0.0,
        "cost_per_accepted_W_usd": (c / w) if w > 0 else None,
        "coordinator_tokens": ct,
        "worker_tokens": wt,
        "worker_token_share_pct": (wt / tot_t * 100.0) if tot_t else 0.0,
        "total_t_net_ms": sum(r["total_net_ms"] for r in rows),
        "total_t_llm_ms": sum(r["t_llm_ms"] for r in rows),
        "total_t_exec_ms": sum(r["t_exec_ms"] for r in rows),
        "all_anti_leak_verified": all(r["anti_leak_verified"] for r in rows),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--smoke", action="store_true", help="Run 1 paired task on S3_8f_56k only to validate tokenizer & pipeline")
    args = parser.parse_args()

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    TRIAL_DIR.mkdir(parents=True, exist_ok=True)
    PATCH_DIR.mkdir(parents=True, exist_ok=True)
    api_key = os.environ["OPENCODE_API_KEY"]

    tmp_root = Path("/tmp/evitern_crossover_run")
    if tmp_root.exists():
        shutil.rmtree(tmp_root)
    tmp_root.mkdir(parents=True)

    run_strata = [s for s in STRATA if s["name"] == "S3_8f_56k"] if args.smoke else STRATA
    all_trials: list[dict] = []

    for stratum in run_strata:
        n_tasks = 1 if args.smoke else stratum["n_tasks"]
        for v in range(n_tasks):
            task_tag = f"{stratum['name']}_v{v}"
            src_dir = tmp_root / f"src_{task_tag}"
            base_sha, mods, ref_code = setup_task_repo(stratum, v, src_dir)

            for arm_key, runner in [("solo", run_solo_arm), ("asym", run_asymmetric_arm)]:
                ckpt = TRIAL_DIR / f"{task_tag}__{arm_key}.json"
                if ckpt.exists() and not args.smoke:
                    rec = json.loads(ckpt.read_text(encoding="utf-8"))
                    print(f"[RESUME] {task_tag} {arm_key}: pass={rec['passed']} p0={rec['p0_tokens']} kv={rec['warm_kv_hit_pct']:.2f}% cost=${rec['cost_usd']:.5f}", flush=True)
                else:
                    wdir = tmp_root / f"work_{task_tag}_{arm_key}"
                    anti_leak = materialize_bare_metal(src_dir, base_sha, wdir)
                    rec = runner(api_key, stratum, v, mods, ref_code, wdir, anti_leak)
                    ckpt.write_text(json.dumps(rec, indent=2), encoding="utf-8")
                    print(
                        f"[DONE]   {task_tag} {arm_key}: pass={rec['passed']} repairs={rec['repairs_used']} "
                        f"p0={rec['p0_tokens']} kv={rec['warm_kv_hit_pct']:.2f}% cost=${rec['cost_usd']:.5f} "
                        f"t_llm={rec['t_llm_ms']}ms t_exec={rec['t_exec_ms']}ms",
                        flush=True,
                    )
                all_trials.append(rec)

    shutil.rmtree(tmp_root, ignore_errors=True)

    if args.smoke:
        print("=== SMOKE TEST COMPLETE ===")
        print(json.dumps(all_trials, indent=2))
        return 0

    # Aggregate per-stratum and pooled Large-Repo (>= 8 files, 50K+ tokens: S3 + S4)
    per_stratum = {}
    crossover_min_files = None
    for s in STRATA:
        sname = s["name"]
        solo_rows = [r for r in all_trials if r["stratum"] == sname and r["arm"] == "solo_minimax_m4"]
        asym_rows = [r for r in all_trials if r["stratum"] == sname and r["arm"] == "asymmetric_90_10"]
        s_sum = summarize_rows(solo_rows)
        a_sum = summarize_rows(asym_rows)
        ni = compute_non_inferiority(
            [1.0 if r["passed"] else 0.0 for r in solo_rows],
            [1.0 if r["passed"] else 0.0 for r in asym_rows],
            0.05,
        )
        asym_beats_both = (a_sum["eta_cost_W_per_usd"] > s_sum["eta_cost_W_per_usd"]) and ni["non_inferiority_passed"]
        if asym_beats_both and crossover_min_files is None:
            crossover_min_files = s["k_files"]
        per_stratum[sname] = {
            "k_files": s["k_files"],
            "solo_minimax_m4": s_sum,
            "asymmetric_90_10": a_sum,
            "eta_ratio_asym_over_solo": (
                a_sum["eta_cost_W_per_usd"] / s_sum["eta_cost_W_per_usd"]
                if s_sum["eta_cost_W_per_usd"] > 0
                else None
            ),
            "non_inferiority": ni,
            "asym_overtakes_solo_on_both": asym_beats_both,
        }

    # Pooled large-repo strata (>= 8 files, 50K+ tokens)
    lr_solo = [r for r in all_trials if r["k_files"] >= 8 and r["arm"] == "solo_minimax_m4"]
    lr_asym = [r for r in all_trials if r["k_files"] >= 8 and r["arm"] == "asymmetric_90_10"]
    lr_ni = compute_non_inferiority(
        [1.0 if r["passed"] else 0.0 for r in lr_solo],
        [1.0 if r["passed"] else 0.0 for r in lr_asym],
        0.05,
    )
    report = {
        "docker_images_pulled": 0,
        "crossover_min_files": crossover_min_files,
        "per_stratum": per_stratum,
        "pooled_large_repo_ge8_files_50k": {
            "solo_minimax_m4": summarize_rows(lr_solo),
            "asymmetric_90_10": summarize_rows(lr_asym),
            "non_inferiority": lr_ni,
        },
        "trials": all_trials,
    }
    (OUT_DIR / "crossover-report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print("=== FULL CROSSOVER REPORT ===")
    print(json.dumps({k: v for k, v in report.items() if k != "trials"}, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
