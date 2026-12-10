#!/usr/bin/env python3
"""External static, LoC, lock-safety, and zero-hardcoded-default judge for aevitern."""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_DIR = ROOT / "crates"

FORBIDDEN_DEFAULT_MODELS = [
    "gpt-4", "gpt-5", "gpt-6", "claude-3", "claude-4", "claude-sonnet", "claude-opus",
    "gemini-2", "gemini-3", "deepseek-v", "minimax-m", "subq-savant",
    "sk-proj-", "oc_sk_", "https://api.subq.ai", "https://opencode.ai",
]


def count_prod_loc(path: Path) -> tuple[int, int]:
    """Returns (non_blank_non_test_loc, total_non_blank_loc)."""
    lines = path.read_text(encoding="utf-8").splitlines()
    prod = 0
    total = 0
    in_test_mod = False
    brace_depth = 0
    pending_cfg_test = False
    for line in lines:
        stripped = line.strip()
        if not stripped:
            continue
        total += 1
        if not in_test_mod:
            if stripped.startswith("#[cfg(test)]"):
                pending_cfg_test = True
                continue
            if pending_cfg_test:
                pending_cfg_test = False
                if "mod tests" in stripped or stripped.startswith("mod "):
                    in_test_mod = True
                    brace_depth = stripped.count("{") - stripped.count("}")
                    continue
            prod += 1
        else:
            brace_depth += stripped.count("{") - stripped.count("}")
            if brace_depth <= 0:
                in_test_mod = False
                brace_depth = 0
    return prod, total


def main() -> int:
    rs_files = sorted(CRATES_DIR.glob("*/src/**/*.rs"))
    per_file = {}
    total_prod = 0
    total_all = 0
    mutex_locks = []
    double_lock_risks = []
    hardcoded_hits = []
    unsafe_hits = []

    for f in rs_files:
        rel = str(f.relative_to(ROOT))
        prod, tot = count_prod_loc(f)
        per_file[rel] = {"prod_loc": prod, "total_non_blank": tot}
        total_prod += prod
        total_all += tot

        text = f.read_text(encoding="utf-8")
        # Strip #[cfg(test)] tail for prod audits
        prod_text = text.split("#[cfg(test)]")[0]
        for idx, line in enumerate(prod_text.splitlines(), 1):
            if ".lock(" in line or "Mutex::lock" in line:
                mutex_locks.append(f"{rel}:{idx}: {line.strip()}")
            if "unsafe {" in line or "unsafe fn" in line:
                unsafe_hits.append(f"{rel}:{idx}: {line.strip()}")
            lower = line.lower()
            for needle in FORBIDDEN_DEFAULT_MODELS:
                if needle in lower:
                    hardcoded_hits.append(f"{rel}:{idx}: matched '{needle}'")

        # Check for >1 .lock() inside the same function body (conservative double-lock check)
        fn_blocks = re.split(r"\bfn\s+[a-zA-Z0-9_]+", prod_text)
        for blk in fn_blocks[1:]:
            if len(re.findall(r"\.lock\s*\(", blk)) > 1:
                double_lock_risks.append(f"{rel}: function contains multiple .lock() calls")

    report = {
        "prod_rust_loc": total_prod,
        "loc_limit": 8500,
        "loc_passed": total_prod <= 8500,
        "total_non_blank_loc": total_all,
        "files_counted": len(rs_files),
        "mutex_lock_sites": mutex_locks,
        "double_lock_risks": double_lock_risks,
        "hardcoded_model_or_secret_hits": hardcoded_hits,
        "unsafe_sites": unsafe_hits,
        "per_file": per_file,
    }
    print(json.dumps(report, indent=2))

    ok = (
        report["loc_passed"]
        and len(double_lock_risks) == 0
        and len(hardcoded_hits) == 0
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
