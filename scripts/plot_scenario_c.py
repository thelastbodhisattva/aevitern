import json
from pathlib import Path
import matplotlib.pyplot as plt
import numpy as np

ROOT = Path(r"D:\aevitern")
SC = json.loads((ROOT / "results" / "v121" / "live_scenario_c_stress_suite.json").read_text(encoding="utf-8"))
FP = json.loads((ROOT / "results" / "v122" / "live_c2_subprocess_and_c4_ablation.json").read_text(encoding="utf-8"))

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "axes.edgecolor": "#cbd5e1",
    "axes.linewidth": 0.9,
})

fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(13.6, 5.0), dpi=180)
fig.patch.set_facecolor("#ffffff")

# Panel A: Scenario C B=128 Retention / KV Reuse Under Stress (with real OS subprocess C2)
labels = [
    "C1 Warm\n(N=3, 246K)",
    "C2 OS Subproc\n(PID 5392->21904)",
    "C3 240s Idle\n(TTL > 240s)",
    "C4 3-Worker\n(Sibling T0, 64K)",
    "C5 OptChat v2\n(Compacting & E2)",
]
c2_aev = FP["c2_real_os_subprocess_restart"]["aevitern_subprocess_lossless"]["post_restart_b128_retention_pct"]
c2_ctrl = FP["c2_real_os_subprocess_restart"]["lossy_subprocess_control"]["post_restart_b128_retention_pct"]
c4_aev = FP["c4_single_factor_ablation"]["arm1_full_coordinated"]["sibling_turn0_kv_hit_pct"]
c4_ctrl = FP["c4_single_factor_ablation"]["arm4_ablate_header_invariance"]["sibling_turn0_kv_hit_pct"]

aev_vals = [
    SC["c1_repeated_trials"]["subq_b128_retention_pct_mean"],
    c2_aev,
    SC["c3_idle_keepalive"]["aevitern_keepalive"]["post_idle_b128_retention_pct"],
    c4_aev,
    SC["c5_optchat_epoch_transition"]["during_compaction_b128_retention_pct"],
]
ctrl_vals = [
    None,
    c2_ctrl,
    SC["c3_idle_keepalive"]["no_keepalive_control"]["post_idle_b128_retention_pct"],
    c4_ctrl,
    None,
]

x = np.arange(len(labels))
w = 0.36
bars_aev = ax1.bar(x - w / 2, aev_vals, width=w, color="#10b981", edgecolor="#065f46", linewidth=0.8, label="Aevitern (Compiled Rust)")
ctrl_x = [i + w / 2 for i, v in enumerate(ctrl_vals) if v is not None]
ctrl_y = [v for v in ctrl_vals if v is not None]
bars_ctrl = ax1.bar(ctrl_x, ctrl_y, width=w, color="#94a3b8", edgecolor="#475569", linewidth=0.8, label="Control Arm")

for b in bars_aev:
    h = b.get_height()
    ax1.text(b.get_x() + b.get_width() / 2, h + 1.8, f"{h:.1f}%", ha="center", va="bottom", fontsize=8.3, fontweight="bold", color="#065f46")
for b in bars_ctrl:
    h = b.get_height()
    ax1.text(b.get_x() + b.get_width() / 2, h + 1.8, f"{h:.1f}%", ha="center", va="bottom", fontsize=8.3, color="#334155")

ax1.set_xticks(x)
ax1.set_xticklabels(labels, fontsize=8.2)
ax1.set_ylim(0, 115)
ax1.set_ylabel("SubQ B=128 Retention / Sibling T0 Reuse (%)", fontsize=9.2, fontweight="bold")
ax1.set_title("A. Scenario C: Cache Continuity Under Stress", fontsize=10.5, fontweight="bold", pad=10)
ax1.grid(axis="y", linestyle="--", alpha=0.35)
ax1.legend(loc="lower left", fontsize=8.2, frameon=True)

# Panel B: 4-Arm Single-Factor C4 Ablation (Sibling Turn-0 Reuse % & Uncached Tokens)
abl = FP["c4_single_factor_ablation"]
arms = [
    ("Full\nCoordinated", abl["arm1_full_coordinated"], "#10b981", "#065f46"),
    ("-Leader/\nStagger", abl["arm2_ablate_stagger_and_leader"], "#f59e0b", "#92400e"),
    ("-Shared\nKey", abl["arm3_ablate_shared_key"], "#ef4444", "#991b1b"),
    ("-Header\nInvariance", abl["arm4_ablate_header_invariance"], "#dc2626", "#7f1d1d"),
]
x2 = np.arange(len(arms))
sib_vals = [a[1]["sibling_turn0_kv_hit_pct"] for a in arms]
colors = [a[2] for a in arms]
edges = [a[3] for a in arms]
bars2 = ax2.bar(x2, sib_vals, width=0.52, color=colors, edgecolor=edges, linewidth=0.9)
for b, (_, d, _, ec) in zip(bars2, arms):
    h = b.get_height()
    unc = d["total_uncached_tokens"] / 1000.0
    sp = d["kv_spill_detector_spills"]
    ax2.text(b.get_x() + b.get_width() / 2, h + 2.0, f"{h:.1f}%\n({unc:.0f}K unc, {sp}sp)", ha="center", va="bottom", fontsize=8.1, fontweight="bold", color=ec)

ax2.set_xticks(x2)
ax2.set_xticklabels([a[0] for a in arms], fontsize=8.8)
ax2.set_ylim(0, 120)
ax2.set_ylabel("Sibling Turn-0 KV Hit (%)", fontsize=9.2, fontweight="bold")
ax2.set_title("B. C4 4-Arm Ablation (3 Workers @ 64K)", fontsize=10.5, fontweight="bold", pad=10)
ax2.grid(axis="y", linestyle="--", alpha=0.35)

fig.suptitle(
    "Aevitern v1.2.3 Scenario C Stress Matrix & 4-Arm C4 Ablation (subq-savant-1.5, Compiled Rust, 0 Guard Drifts)",
    fontsize=11.2,
    fontweight="bold",
    y=0.99,
)
plt.tight_layout(rect=[0, 0, 1, 0.95])
out = ROOT / "figures" / "v121_scenario_c_stress_matrix.png"
fig.savefig(out, dpi=180)
print(f"Wrote {out}")
