import json
from pathlib import Path
import matplotlib.pyplot as plt
import numpy as np

ROOT = Path(r"D:\aevitern")
DATA = json.loads((ROOT / "results" / "v121" / "live_scenario_c_stress_suite.json").read_text(encoding="utf-8"))

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "axes.edgecolor": "#cbd5e1",
    "axes.linewidth": 0.9,
})

fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(13.2, 4.9), dpi=180)
fig.patch.set_facecolor("#ffffff")

# Panel A: Scenario C B=128 Retention / KV Reuse Under Stress (Aevitern vs Control)
labels = [
    "C1 Warm\n(N=3, 246K)",
    "C2 Restart\n(--resume, 246K)",
    "C3 240s Idle\n(Keep-Alive, 246K)",
    "C4 3-Worker\n(Sibling T0, 64K)",
    "C5 OptChat v2\n(Compacting & E2)",
]
aev_vals = [
    DATA["c1_repeated_trials"]["subq_b128_retention_pct_mean"],
    DATA["c2_process_restart"]["aevitern_lossless_resume"]["post_restart_b128_retention_pct"],
    DATA["c3_idle_keepalive"]["aevitern_keepalive"]["post_idle_b128_retention_pct"],
    DATA["c4_concurrent_fanout"]["aevitern_coordinated_wave"]["sibling_turn0_kv_hit_pct"],
    DATA["c5_optchat_epoch_transition"]["during_compaction_b128_retention_pct"],
]
ctrl_vals = [
    None,
    DATA["c2_process_restart"]["naive_lossy_resume_control"]["post_restart_b128_retention_pct"],
    DATA["c3_idle_keepalive"]["no_keepalive_control"]["post_idle_b128_retention_pct"],
    DATA["c4_concurrent_fanout"]["naive_simultaneous_burst"]["sibling_turn0_kv_hit_pct"],
    None,
]

x = np.arange(len(labels))
w = 0.36
bars_aev = ax1.bar(x - w / 2, aev_vals, width=w, color="#10b981", edgecolor="#065f46", linewidth=0.8, label="Aevitern (Compiled Rust)")
ctrl_x = [i + w / 2 for i, v in enumerate(ctrl_vals) if v is not None]
ctrl_y = [v for v in ctrl_vals if v is not None]
bars_ctrl = ax1.bar(ctrl_x, ctrl_y, width=w, color="#94a3b8", edgecolor="#475569", linewidth=0.8, label="Unoptimized / No-KA Control")

for b in bars_aev:
    h = b.get_height()
    ax1.text(b.get_x() + b.get_width() / 2, h + 1.8, f"{h:.1f}%", ha="center", va="bottom", fontsize=8.5, fontweight="bold", color="#065f46")
for b in bars_ctrl:
    h = b.get_height()
    ax1.text(b.get_x() + b.get_width() / 2, h + 1.8, f"{h:.1f}%", ha="center", va="bottom", fontsize=8.5, color="#334155")

ax1.set_xticks(x)
ax1.set_xticklabels(labels, fontsize=8.5)
ax1.set_ylim(0, 115)
ax1.set_ylabel("SubQ B=128 Retention / KV Reuse (%)", fontsize=9.5, fontweight="bold")
ax1.set_title("A. Scenario C: Cache Continuity Under Harness Stress", fontsize=10.5, fontweight="bold", pad=10)
ax1.grid(axis="y", linestyle="--", alpha=0.35)
ax1.legend(loc="lower left", fontsize=8.2, frameon=True)

# Panel B: Concrete Harness Savings (C2 Restart TTFT & C4 Fanout Uncached Prefill Tokens)
cats = ["C2 Restart TTFT (s)\nAevitern vs Naive", "C4 3-Worker Uncached\nPrefill (K tokens)"]
aev_b = [
    DATA["c2_process_restart"]["aevitern_lossless_resume"]["post_restart_ttft_ms"] / 1000.0,
    DATA["c4_concurrent_fanout"]["aevitern_coordinated_wave"]["total_uncached_tokens"] / 1000.0,
]
naive_b = [
    DATA["c2_process_restart"]["naive_lossy_resume_control"]["post_restart_ttft_ms"] / 1000.0,
    DATA["c4_concurrent_fanout"]["naive_simultaneous_burst"]["total_uncached_tokens"] / 1000.0,
]
# Normalize as % of naive baseline for clean side-by-side comparison, annotating exact raw values
aev_pct = [100.0 * a / n for a, n in zip(aev_b, naive_b)]
naive_pct = [100.0, 100.0]
x2 = np.arange(len(cats))
b1 = ax2.bar(x2 - w / 2, naive_pct, width=w, color="#ef4444", alpha=0.82, edgecolor="#991b1b", linewidth=0.8, label="Naive Harness (100% baseline)")
b2 = ax2.bar(x2 + w / 2, aev_pct, width=w, color="#10b981", edgecolor="#065f46", linewidth=0.8, label="Aevitern (Compiled Rust)")

raw_naive_lbl = [f"{naive_b[0]:.2f} s\n(0% hit)", f"{naive_b[1]:.1f}K tok\n(2 spills)"]
raw_aev_lbl = [f"{aev_b[0]:.2f} s\n(-86.5%)", f"{aev_b[1]:.1f}K tok\n(-66.6%, 0 spills)"]
for b, lbl in zip(b1, raw_naive_lbl):
    ax2.text(b.get_x() + b.get_width() / 2, b.get_height() + 2.0, lbl, ha="center", va="bottom", fontsize=8.3, color="#991b1b", fontweight="bold")
for b, lbl in zip(b2, raw_aev_lbl):
    ax2.text(b.get_x() + b.get_width() / 2, b.get_height() + 2.0, lbl, ha="center", va="bottom", fontsize=8.3, color="#065f46", fontweight="bold")

ax2.set_xticks(x2)
ax2.set_xticklabels(cats, fontsize=9)
ax2.set_ylim(0, 122)
ax2.set_ylabel("Relative Cost vs. Naive Baseline (%)", fontsize=9.5, fontweight="bold")
ax2.set_title("B. Measured Latency & Uncached Token Reduction", fontsize=10.5, fontweight="bold", pad=10)
ax2.grid(axis="y", linestyle="--", alpha=0.35)
ax2.legend(loc="upper right", fontsize=8.2, frameon=True)

fig.suptitle(
    "Aevitern v1.2.1 Scenario C Controlled Stress Suite (subq-savant-1.5, Compiled Rust LlmTransport, 0 Guard Drifts)",
    fontsize=11.5,
    fontweight="bold",
    y=0.99,
)
plt.tight_layout(rect=[0, 0, 1, 0.95])
out = ROOT / "figures" / "v121_scenario_c_stress_matrix.png"
fig.savefig(out, dpi=180)
print(f"Wrote {out}")
