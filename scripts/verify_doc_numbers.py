import json
import re
import sys
from pathlib import Path

ROOT = Path(r"D:\aevitern")

cargo_toml = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
m_ver = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.M)
assert m_ver, "Could not parse workspace version from Cargo.toml"
VER = m_ver.group(1)

reg = json.loads((ROOT / "results" / "v120" / "live_subq_v15_4m_regression.json").read_text(encoding="utf-8"))
rust4m = json.loads((ROOT / "results" / "v121" / "live_rust_transport_4m_ladder.json").read_text(encoding="utf-8"))
fp = json.loads((ROOT / "results" / "v122" / "live_c2_subprocess_and_c4_ablation.json").read_text(encoding="utf-8"))

errors = []

kv_md = (ROOT / "docs" / "aevitern-kv-cache-architecture-deep-dive.md").read_text(encoding="utf-8")
kv_typ = (ROOT / "docs" / "aevitern-kv-cache-architecture-deep-dive.typ").read_text(encoding="utf-8")
v120_md = (ROOT / "docs" / "aevitern-v120-research-paper.md").read_text(encoding="utf-8")
v120_typ = (ROOT / "docs" / "aevitern-v120-research-paper.typ").read_text(encoding="utf-8")
readme = (ROOT / "README.md").read_text(encoding="utf-8")

# 1. Version stamp consistency
if f"`aevitern v{VER}`" not in kv_md:
    errors.append(f"kv deep-dive .md missing `aevitern v{VER}`")
if f"`aevitern v{VER}`" not in kv_typ:
    errors.append(f"kv deep-dive .typ subtitle missing `aevitern v{VER}`")
if f"(v{VER})" not in kv_typ:
    errors.append(f"kv deep-dive .typ running header missing (v{VER})")

# 2. Direct-HTTP 4M numbers must match live_subq_v15_4m_regression.json verbatim
for stale in ["242,404", "983,040", "1,953,792"]:
    for name, txt in [("kv_md", kv_md), ("kv_typ", kv_typ), ("v120_md", v120_md), ("v120_typ", v120_typ)]:
        if stale in txt:
            errors.append(f"{name} contains stale direct-HTTP number {stale}")

for t in reg["stage2_4m_ladder"][:4]:
    tok_s = f"{t['t0_prompt_tokens']:,}"
    sp_s = f"{t['ttft_speedup_x']:.2f}x"
    if tok_s not in kv_md or sp_s not in kv_md:
        errors.append(f"kv_md missing exact direct-HTTP {t['tier']} ({tok_s}, {sp_s})")

# 3. Compiled-Rust 3.7M aggregate warm-hit qualification (66.6661%) must appear in both .md and .typ
t37_agg = f"{rust4m['tiers'][3]['warm_kv_hit_pct']:.4f}%"
for name, txt in [("kv_md", kv_md), ("kv_typ", kv_typ)]:
    if t37_agg not in txt:
        errors.append(f"{name} missing 3.7M aggregate warm-hit {t37_agg}")

# 4. Real OS subprocess C2 and 4-arm C4 ablation numbers must appear verbatim
c2_aev = fp["c2_real_os_subprocess_restart"]["aevitern_subprocess_lossless"]
c4_abl = fp["c4_single_factor_ablation"]
for needle in [
    str(c2_aev["parent_pid"]),
    str(c2_aev["child_pid"]),
    f"{c4_abl['arm1_full_coordinated']['sibling_turn0_kv_hit_pct']:.2f}%",
    f"{c4_abl['arm2_ablate_stagger_and_leader']['sibling_turn0_kv_hit_pct']:.2f}%",
]:
    if needle not in kv_md:
        errors.append(f"kv_md missing fullproof value {needle}")

# 5. Zero em dashes and zero broken local markdown links
for p in [
    ROOT / "README.md",
    ROOT / "docs" / "aevitern-kv-cache-architecture-deep-dive.md",
    ROOT / "docs" / "aevitern-kv-cache-architecture-deep-dive.typ",
    ROOT / "docs" / "aevitern-v120-research-paper.md",
    ROOT / "docs" / "aevitern-v120-research-paper.typ",
]:
    txt = p.read_text(encoding="utf-8")
    if "\u2014" in txt:
        errors.append(f"{p.name} contains em dash")
    if p.suffix == ".md":
        for m in re.finditer(r"\]\(([^)#http][^)]*)\)", txt):
            t = m.group(1)
            if not (p.parent / t).exists():
                errors.append(f"{p.name} broken link: {t}")

if errors:
    print("DOC VERIFICATION FAILED:")
    for e in errors:
        print(" -", e)
    sys.exit(1)

print(f"DOC VERIFICATION PASSED (version=v{VER}, 0 stale numbers, 0 em dashes, 0 broken links)")
