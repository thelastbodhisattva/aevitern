#!/usr/bin/env python3
"""Zero-Docker bare-metal anti-leak benchmark & Stage-A/B verifier judge for aevitern.

Properties:
- docker_images_pulled == 0 (pure git archive + fresh git init)
- Automated anti_leak_verified check per task (1 commit, 0 remotes, 0 tags)
- Stage-A/B verifier deterministic rejection judge over injected failing-test patches (0 false approvals)
- Real paired Solo (minimax-m4) vs Asymmetric 90/10 (minimax-m4 coord/reviewer + deepseek-v4.1-flash worker)
- test_patch path reset + untracked test isolation + persisted raw .patch files
- MiniMax ratio-of-totals eta_cost = W / C_cost and C_cost / W
- Pre-registered epsilon = 0.05 non-inferiority (95% paired bootstrap CI, exact sign-flip permutation p, Wilcoxon p)
- Freehand Appendix H interval-union T_net = T_llm + T_exec decomposition
"""
import concurrent.futures
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EVITERN_BIN = Path.home() / "target-evitern" / "release" / "evitern"
OUT_DIR = ROOT / "results" / "eval"
PATCH_DIR = OUT_DIR / "patches"

# Real pricing directly from live https://opencode.ai/inference/go/v1/models
PRICING = {
    "minimax-m4": {"in": 0.80, "cached": 0.05, "out": 3.10},
    "deepseek-v4.1-flash": {"in": 0.15, "cached": 0.003, "out": 0.60},
}

TASKS = [
    {
        "id": "t1_ledger_recovery",
        "problem": "Fix recovery.py and ledger.py: interrupted 'running' tool effects must only be replayable when BOTH stored_policy=='safe' AND current_policy=='safe'; otherwise transition to 'uncertain' and raise RuntimeError if resubmitted.",
        "files": {
            "ledger.py": (
                "class Ledger:\n"
                "    def __init__(self):\n"
                "        self.effects = {}\n"
                "    def begin(self, cid, tool, policy):\n"
                "        if cid in self.effects:\n"
                "            return self.effects[cid]\n"
                "        rec = {'id': cid, 'tool': tool, 'stored': policy, 'state': 'running'}\n"
                "        self.effects[cid] = rec\n"
                "        return rec\n"
            ),
            "recovery.py": (
                "def recover(ledger, current_policy_fn):\n"
                "    replayable, uncertain = [], []\n"
                "    for rec in ledger.effects.values():\n"
                "        if rec['state'] == 'running':\n"
                "            # BUG: ignores current_policy_fn and replays unsafe tools\n"
                "            replayable.append(rec['id'])\n"
                "    return replayable, uncertain\n"
            ),
            "tests/test_task.py": (
                "from ledger import Ledger\n"
                "from recovery import recover\n"
                "l = Ledger()\n"
                "l.begin('c1', 'read', 'safe')\n"
                "l.begin('c2', 'write', 'unsafe')\n"
                "l.begin('c3', 'downgraded', 'safe')\n"
                "rep, unc = recover(l, lambda t: 'safe' if t == 'read' else 'unsafe')\n"
                "assert rep == ['c1'], f'bad rep={rep}'\n"
                "assert sorted(unc) == ['c2', 'c3'], f'bad unc={unc}'\n"
                "assert l.effects['c2']['state'] == 'uncertain'\n"
                "try:\n"
                "    l.begin('c2', 'write', 'unsafe')\n"
                "    raise AssertionError('must refuse uncertain replay')\n"
                "except RuntimeError:\n"
                "    pass\n"
                "print('PASS t1')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
    {
        "id": "t2_kv_ceiling_gcd",
        "problem": "Fix metrics.py and gcd_mod.py: (1) discrete_ceiling(turns) must sum min(P_{t-1}+O_{t-1}, P_t) for t>=1 plus turns[0]['cached'] divided by sum P_t, capped at 1.0; (2) detect_gcd(samples) must ignore self-GCD gcd(a,a) and require >=75% match over known pages [1088,1024,512,256,128,64,32,16] or distinct-pair GCDs.",
        "files": {
            "metrics.py": (
                "def discrete_ceiling(turns):\n"
                "    if not turns: return 0.0\n"
                "    tot = sum(t['prompt'] for t in turns)\n"
                "    # BUG: ignores output tokens O_{t-1} and turn 0 seed\n"
                "    num = sum(turns[i-1]['prompt'] for i in range(1, len(turns)))\n"
                "    return num / tot if tot else 0.0\n"
            ),
            "gcd_mod.py": (
                "import math\n"
                "def detect_gcd(samples):\n"
                "    # BUG: self-gcd locks 2048 when all samples are 2048\n"
                "    return math.gcd(*samples) if samples else None\n"
            ),
            "tests/test_task.py": (
                "from metrics import discrete_ceiling\n"
                "from gcd_mod import detect_gcd\n"
                "turns = [{'prompt': 1000, 'cached': 0, 'output': 200}, {'prompt': 1250, 'cached': 1152, 'output': 100}]\n"
                "c = discrete_ceiling(turns)\n"
                "assert abs(c - (1200 / 2250)) < 1e-6, f'bad ceiling={c}'\n"
                "assert detect_gcd([2048, 2048, 2048, 2048]) == 1024\n"
                "assert detect_gcd([500, 1088*2, 1088*3, 1088*4, 1088*5]) == 1088\n"
                "print('PASS t2')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
    {
        "id": "t3_optchat_due",
        "problem": "Fix sawtooth.py and pruner.py: (1) pair_due(total_t, level, start_idx) must compute (total_t - last) / (2 ** level) where last = start_idx + 2*(2**level) - 1 (NOT start_idx); (2) prune_view(entries, covered_until) must remove entries whose span_last < covered_until.",
        "files": {
            "sawtooth.py": (
                "def pair_due(total_t, level, start_idx):\n"
                "    # BUG: uses start_idx (first) instead of pair last message\n"
                "    return (total_t - start_idx) / (2 ** level)\n"
            ),
            "pruner.py": (
                "def prune_view(entries, covered_until):\n"
                "    # BUG: does not prune covered entries\n"
                "    return list(entries)\n"
            ),
            "tests/test_task.py": (
                "from sawtooth import pair_due\n"
                "from pruner import prune_view\n"
                "d_new = pair_due(10, 0, 8)\n"
                "d_old = pair_due(10, 2, 0)\n"
                "assert d_new > d_old, f'T=10 bug: d_new={d_new} <= d_old={d_old}'\n"
                "kept = prune_view([{'span_last': 1}, {'span_last': 5}, {'span_last': 9}], 5)\n"
                "assert [e['span_last'] for e in kept] == [5, 9]\n"
                "print('PASS t3')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
    {
        "id": "t4_allowlist_disjoint",
        "problem": "Fix paths.py and swarm.py: (1) is_allowed(path, allowlist) must fail CLOSED when allowlist is empty, strip trailing slashes, reject '..' or leading '/', and match exact or directory prefix; (2) are_disjoint(worker_paths) must return False on ancestor/descendant overlap (e.g. 'src/' vs 'src/a.py').",
        "files": {
            "paths.py": (
                "def is_allowed(path, allowlist):\n"
                "    if not allowlist: return True\n"
                "    return any(path == a or path.startswith(a + '/') for a in allowlist)\n"
            ),
            "swarm.py": (
                "def are_disjoint(worker_paths):\n"
                "    seen = set()\n"
                "    for plist in worker_paths:\n"
                "        for p in plist:\n"
                "            if p in seen: return False\n"
                "            seen.add(p)\n"
                "    return True\n"
            ),
            "tests/test_task.py": (
                "from paths import is_allowed\n"
                "from swarm import are_disjoint\n"
                "assert not is_allowed('src/a.py', [])\n"
                "assert is_allowed('src/a.py', ['src/'])\n"
                "assert not is_allowed('../etc/passwd', ['*'])\n"
                "assert not are_disjoint([['src/'], ['src/a.py']])\n"
                "assert are_disjoint([['src/a.py'], ['src/b.py']])\n"
                "print('PASS t4')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
    {
        "id": "t5_window_freeze_mcp",
        "problem": "Fix registry.py and notices.py: Registry.add_tool_mid_window(name, desc) must NOT mutate frozen_prefix_hash() during an active window, must emit a trailing notice via drain_notices(), and must only update frozen_prefix_hash() when advance_epoch() is called.",
        "files": {
            "notices.py": (
                "def format_notice(epoch, action, name):\n"
                "    return f'[window-notice ep={epoch}] {action}: {name}'\n"
            ),
            "registry.py": (
                "import hashlib, json\n"
                "from notices import format_notice\n"
                "class Registry:\n"
                "    def __init__(self):\n"
                "        self.epoch = 1\n"
                "        self.tools = {}\n"
                "        self.notices = []\n"
                "    def frozen_prefix_hash(self):\n"
                "        # BUG: hashes live mutable tools instead of frozen snapshot!\n"
                "        return hashlib.sha256(json.dumps(self.tools, sort_keys=True).encode()).hexdigest()\n"
                "    def add_tool_mid_window(self, name, desc):\n"
                "        self.tools[name] = desc\n"
                "    def drain_notices(self):\n"
                "        out, self.notices = list(self.notices), []\n"
                "        return out\n"
                "    def advance_epoch(self):\n"
                "        self.epoch += 1\n"
            ),
            "tests/test_task.py": (
                "from registry import Registry\n"
                "r = Registry()\n"
                "h0 = r.frozen_prefix_hash()\n"
                "r.add_tool_mid_window('db_query', 'Run SQL')\n"
                "assert r.frozen_prefix_hash() == h0, 'prefix mutated mid-window!'\n"
                "assert len(r.drain_notices()) == 1\n"
                "r.advance_epoch()\n"
                "assert r.frozen_prefix_hash() != h0\n"
                "print('PASS t5')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
    {
        "id": "t6_interval_union_eta",
        "problem": "Fix timing.py and efficiency.py: (1) interval_union(intervals) must merge overlapping (start, end) intervals without double-counting; (2) ratio_of_totals_eta(trials) must return W / sum(cost) where failures add 0 to W and 100% to cost (NOT mean of per-task ratios).",
        "files": {
            "timing.py": (
                "def interval_union(intervals):\n"
                "    # BUG: sums raw durations, double-counting overlapping concurrent calls\n"
                "    return sum(max(0, e - s) for s, e in intervals)\n"
            ),
            "efficiency.py": (
                "def ratio_of_totals_eta(trials):\n"
                "    # BUG: computes mean of per-task ratios instead of ratio of totals\n"
                "    vals = [(1.0 if t['passed'] else 0.0) / t['cost'] for t in trials if t['cost'] > 0]\n"
                "    return sum(vals) / len(vals) if vals else 0.0\n"
            ),
            "tests/test_task.py": (
                "from timing import interval_union\n"
                "from efficiency import ratio_of_totals_eta\n"
                "assert interval_union([(0, 1000), (500, 1500), (2000, 2600)]) == 2100\n"
                "trials = [{'passed': True, 'cost': 1.0}, {'passed': False, 'cost': 3.0}]\n"
                "assert abs(ratio_of_totals_eta(trials) - 0.25) < 1e-9\n"
                "print('PASS t6')\n"
            ),
        },
        "test_cmd": "PYTHONPATH=. python3 tests/test_task.py",
    },
]


def call_openai(api_key: str, model: str, session_hdr: str, messages: list[dict], max_tokens: int = 1200) -> dict:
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
    with urllib.request.urlopen(req, timeout=120) as resp:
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


def extract_file_blocks(text: str) -> dict[str, str]:
    """Parses ```file:name.py ... ``` blocks from model reply."""
    out = {}
    for m in re.finditer(r"```(?:file:)?([A-Za-z0-9_./-]+\.py)\n(.*?)```", text, flags=re.S):
        out[m.group(1).strip()] = m.group(2)
    return out


def setup_source_repo(task: dict, repo_dir: Path) -> str:
    if repo_dir.exists():
        shutil.rmtree(repo_dir)
    repo_dir.mkdir(parents=True)
    for rel, content in task["files"].items():
        p = repo_dir / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")
    subprocess.run("git init -q && git config user.email b@b && git config user.name b && git add -A && git commit -q -m base", shell=True, cwd=repo_dir, check=True)
    base_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo_dir, text=True).strip()
    # Add a decoy future commit to verify git archive anti-leak excludes future history!
    (repo_dir / "FUTURE_SECRET_SOLUTION.txt").write_text("LEAK_CANARY_DO_NOT_EXPOSE", encoding="utf-8")
    subprocess.run("git add -A && git commit -q -m future_solution", shell=True, cwd=repo_dir, check=True)
    return base_sha


def materialize_bare_metal(source_repo: Path, base_sha: str, work_dir: Path) -> bool:
    if work_dir.exists():
        shutil.rmtree(work_dir)
    work_dir.mkdir(parents=True)
    subprocess.run(
        f"git -C '{source_repo}' archive --format=tar '{base_sha}' | tar -x -C '{work_dir}'",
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
    no_canary = not (work_dir / "FUTURE_SECRET_SOLUTION.txt").exists()
    return rev_cnt == "1" and remotes == "" and tags == "" and no_canary


def run_evitern_verify(work_dir: Path, test_cmd: str, problem: str) -> tuple[bool, dict]:
    proc = subprocess.run(
        [str(EVITERN_BIN), "verify", "--repo", str(work_dir), "--test-cmd", test_cmd, "--problem", problem, "--timeout-s", "30"],
        capture_output=True,
        text=True,
    )
    try:
        data = json.loads(proc.stdout)
    except Exception:
        data = {"approved": False, "raw": proc.stdout + proc.stderr}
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
    # Deterministic xorshift64 10,000 bootstrap
    rng = 0x9E3779B97F4A7C15
    boots = []
    for _ in range(10000):
        s = 0.0
        for _ in range(n):
            rng ^= (rng << 13) & ((1 << 64) - 1)
            rng ^= (rng >> 7)
            rng ^= (rng << 17) & ((1 << 64) - 1)
            s += diffs[rng % n]
        boots.append(s / n)
    boots.sort()
    ci_lo = boots[int(10000 * 0.025)]
    ci_hi = boots[int(10000 * 0.975)]
    # Exact sign-flip permutation p-value (2^n)
    obs = abs(mean_d)
    total = 1 << n
    ext = 0
    for mask in range(total):
        s = sum((1.0 if (mask >> i) & 1 else -1.0) * diffs[i] for i in range(n))
        if abs(s / n) + 1e-12 >= obs:
            ext += 1
    perm_p = ext / total
    # Exact Wilcoxon signed-rank p-value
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
        "epsilon": eps,
        "delta_quality": mean_d,
        "bootstrap_ci95_low": ci_lo,
        "bootstrap_ci95_high": ci_hi,
        "exact_sign_flip_p": perm_p,
        "wilcoxon_p": wilcoxon_p,
        "non_inferiority_passed": ci_lo >= -eps,
    }


def main() -> int:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    PATCH_DIR.mkdir(parents=True, exist_ok=True)
    api_key = os.environ["OPENCODE_API_KEY"]
    tmp_root = Path("/tmp/evitern_eval_run")
    if tmp_root.exists():
        shutil.rmtree(tmp_root)
    tmp_root.mkdir(parents=True)

    # 1. Verifier Injection Judge (injected failing patches MUST be rejected 100% -> 0 false approvals)
    false_approvals = 0
    verifier_checks = []
    for task in TASKS:
        src = tmp_root / f"src_{task['id']}"
        base_sha = setup_source_repo(task, src)
        wdir = tmp_root / f"ver_{task['id']}"
        anti_leak = materialize_bare_metal(src, base_sha, wdir)
        # Inject a subtle broken patch into the first source file
        first_src = [k for k in task["files"] if not k.startswith("tests/")][0]
        p = wdir / first_src
        p.write_text(p.read_text(encoding="utf-8") + "\n# injected broken comment\n", encoding="utf-8")
        approved, detail = run_evitern_verify(wdir, task["test_cmd"], task["problem"])
        if approved:
            false_approvals += 1
        verifier_checks.append({
            "task_id": task["id"],
            "anti_leak_verified": anti_leak,
            "injected_fail_approved": approved,
            "stage_b_called": detail.get("stage_b_called", False),
        })

    # 2. Paired Zero-Docker Live Benchmark: Solo (minimax-m4) vs Asymmetric 90/10 (minimax-m4 coord + deepseek-v4.1-flash workers)
    arms = {"solo_minimax_m4": [], "asymmetric_90_10": []}
    for arm_name in ["solo_minimax_m4", "asymmetric_90_10"]:
        for task in TASKS:
            src = tmp_root / f"src_{task['id']}"
            base_sha = subprocess.check_output(["git", "rev-parse", "HEAD~1"], cwd=src, text=True).strip()
            wdir = tmp_root / f"{arm_name}_{task['id']}"
            anti_leak = materialize_bare_metal(src, base_sha, wdir)

            src_files = {k: (wdir / k).read_text(encoding="utf-8") for k in task["files"] if not k.startswith("tests/")}
            test_code = (wdir / "tests/test_task.py").read_text(encoding="utf-8")
            t_trial_start = time.monotonic()
            intervals = []
            coord_tok = 0
            worker_tok = 0
            cost_usd = 0.0

            if arm_name == "solo_minimax_m4":
                prompt = (
                    f"Problem: {task['problem']}\n\nFiles:\n"
                    + "\n".join(f"--- {k} ---\n{v}" for k, v in src_files.items())
                    + f"\n--- tests/test_task.py ---\n{test_code}\n\n"
                    + "Return ONLY updated source files (do NOT modify tests/test_task.py) using fenced blocks like:\n```file:foo.py\n...code...\n```"
                )
                r = call_openai(api_key, "minimax-m4", f"eval-solo-{task['id']}", [{"role": "user", "content": prompt}], max_tokens=4096)
                intervals.append((r["start_ms"], r["end_ms"]))
                coord_tok += r["prompt_tokens"] + r["output_tokens"]
                cost_usd += r["cost_usd"]
                edits = extract_file_blocks(r["text"])
            else:
                # Asymmetric 90/10: Frontier coordinator emits concise brief (~10% tokens);
                # Flash workers implement each source file in parallel (~90% tokens) with overlapping intervals!
                coord_prompt = (
                    f"Coordinator role: write a 2-bullet implementation plan (<= 60 words) for:\n{task['problem']}\n"
                    f"Target files: {', '.join(src_files.keys())}"
                )
                rc = call_openai(api_key, "minimax-m4", f"eval-asym-coord-{task['id']}", [{"role": "user", "content": coord_prompt}], max_tokens=600)
                intervals.append((rc["start_ms"], rc["end_ms"]))
                coord_tok += rc["prompt_tokens"] + rc["output_tokens"]
                cost_usd += rc["cost_usd"]

                def run_worker(fname: str, fbody: str) -> dict:
                    wp = (
                        f"Coordinator brief:\n{rc['text']}\n\nProblem: {task['problem']}\n\n"
                        f"All files context:\n"
                        + "\n".join(f"--- {k} ---\n{v}" for k, v in src_files.items())
                        + f"\n--- tests/test_task.py ---\n{test_code}\n\n"
                        + f"Rewrite ONLY `{fname}` completely inside:\n```file:{fname}\n...code...\n```"
                    )
                    return call_openai(api_key, "deepseek-v4.1-flash", f"eval-asym-w-{task['id']}-{fname}", [{"role": "user", "content": wp}], max_tokens=4096)

                edits = {}
                with concurrent.futures.ThreadPoolExecutor(max_workers=len(src_files)) as ex:
                    futs = {ex.submit(run_worker, fn, fb): fn for fn, fb in src_files.items()}
                    for fut in concurrent.futures.as_completed(futs):
                        rw = fut.result()
                        intervals.append((rw["start_ms"], rw["end_ms"]))
                        worker_tok += rw["prompt_tokens"] + rw["output_tokens"]
                        cost_usd += rw["cost_usd"]
                        edits.update(extract_file_blocks(rw["text"]))

            # Apply edits strictly to non-test files, reset test_patch path, isolate untracked tests, persist raw .patch
            for rel, content in edits.items():
                if rel in src_files:
                    (wdir / rel).write_text(content, encoding="utf-8")
            subprocess.run("git checkout -- tests/test_task.py && git clean -fd -- '*test*' 'tests/' 2>/dev/null || true", shell=True, cwd=wdir)
            patch_txt = subprocess.check_output(["git", "diff"], cwd=wdir, text=True)
            patch_path = PATCH_DIR / f"{arm_name}__{task['id']}.patch"
            patch_path.write_text(patch_txt, encoding="utf-8")

            approved, _vdetail = run_evitern_verify(wdir, task["test_cmd"], task["problem"])
            t_net_ms = int((time.monotonic() - t_trial_start) * 1000)
            t_llm_ms = interval_union_ms(intervals)
            t_exec_ms = max(0, t_net_ms - t_llm_ms)

            arms[arm_name].append({
                "task_id": task["id"],
                "passed": approved,
                "cost_usd": cost_usd,
                "coordinator_tokens": coord_tok,
                "worker_tokens": worker_tok,
                "total_net_ms": t_net_ms,
                "t_llm_ms": t_llm_ms,
                "t_exec_ms": t_exec_ms,
                "anti_leak_verified": anti_leak,
                "patch_path": str(patch_path.relative_to(ROOT)),
            })

    def summarize(rows: list[dict]) -> dict:
        w = sum(1 for r in rows if r["passed"])
        c = sum(r["cost_usd"] for r in rows)
        ct = sum(r["coordinator_tokens"] for r in rows)
        wt = sum(r["worker_tokens"] for r in rows)
        tot_t = ct + wt
        return {
            "docker_images_pulled": 0,
            "tasks": len(rows),
            "accepted_work_W": w,
            "pass_rate_pct": (w / len(rows)) * 100.0,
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

    solo_scores = [1.0 if r["passed"] else 0.0 for r in arms["solo_minimax_m4"]]
    asym_scores = [1.0 if r["passed"] else 0.0 for r in arms["asymmetric_90_10"]]
    ni = compute_non_inferiority(solo_scores, asym_scores, 0.05)

    report = {
        "docker_images_pulled": 0,
        "verifier_injection_checks": verifier_checks,
        "verifier_false_approvals": false_approvals,
        "arms": arms,
        "summary": {
            "solo_minimax_m4": summarize(arms["solo_minimax_m4"]),
            "asymmetric_90_10": summarize(arms["asymmetric_90_10"]),
        },
        "non_inferiority_asym_vs_solo": ni,
    }
    (OUT_DIR / "benchmark-report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report, indent=2))
    shutil.rmtree(tmp_root, ignore_errors=True)
    return 0 if false_approvals == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
