#!/usr/bin/env python3
"""Plots the Solo vs Asymmetric 90/10 Large-Repo Crossover Benchmark and records results to Qualia."""
import asyncio
import json
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import qualia
from qualia import colors

ROOT = Path(__file__).resolve().parent.parent
REPORT_PATH = ROOT / "results" / "crossover" / "crossover-report.json"
FIG_DIR = ROOT / "figures"


def make_figure(report: dict) -> Path:
    FIG_DIR.mkdir(parents=True, exist_ok=True)
    strata_keys = list(report["per_stratum"].keys())
    per = report["per_stratum"]

    # Panel A includes Phase 3 compact cold baseline (from results/eval/benchmark-report.json)
    # alongside the 4 warm-cached crossover strata so the actual <1.0x -> >1.0x crossing is visible.
    p3_path = ROOT / "results" / "eval" / "benchmark-report.json"
    p3 = json.loads(p3_path.read_text(encoding="utf-8")) if p3_path.exists() else None

    a_labels, a_ratios, a_ni_pass, a_notes = [], [], [], []
    if p3 is not None:
        ps = p3["summary"]["solo_minimax_m4"]
        pa = p3["summary"]["asymmetric_90_10"]
        a_labels.append("2f / ~0.5K\n(cold base*)")
        a_ratios.append(pa["eta_cost_W_per_usd"] / ps["eta_cost_W_per_usd"])
        a_ni_pass.append(bool(p3["non_inferiority_asym_vs_solo"]["non_inferiority_passed"]))
        a_notes.append(f"{pa['accepted_work_W']}/{pa['tasks']} vs {ps['accepted_work_W']}/{ps['tasks']}")

    x_b_labels = []
    solo_tnet_s, asym_tnet_s, asym_kv = [], [], []
    for k in strata_keys:
        entry = per[k]
        s = entry["solo_minimax_m4"]
        a = entry["asymmetric_90_10"]
        p0_k = a["mean_p0_tokens"] / 1000.0
        lbl = f"{entry['k_files']}f / ~{p0_k:.0f}K"
        a_labels.append(lbl)
        a_ratios.append(entry["eta_ratio_asym_over_solo"])
        a_ni_pass.append(bool(entry["non_inferiority"]["non_inferiority_passed"]))
        a_notes.append(f"{a['accepted_work_W']}/{a['n_tasks']} vs {s['accepted_work_W']}/{s['n_tasks']}")

        x_b_labels.append(lbl)
        solo_tnet_s.append((s["total_t_net_ms"] / s["n_tasks"]) / 1000.0)
        asym_tnet_s.append((a["total_t_net_ms"] / a["n_tasks"]) / 1000.0)
        asym_kv.append(a["mean_warm_kv_hit_pct"])

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(11.6, 4.7), constrained_layout=True)

    # Panel A: Cost-Efficiency Multiplier (eta_asym / eta_solo) with 1.0x crossover line
    xa = np.arange(len(a_labels))
    bar_colors = [colors.theme_orange if ok else colors.theme_red for ok in a_ni_pass]
    bar_hatches = ["" if ok else "///" for ok in a_ni_pass]
    bars = ax1.bar(xa, a_ratios, width=0.56, color=bar_colors, edgecolor="black", linewidth=0.7)
    for b, h in zip(bars, bar_hatches):
        if h:
            b.set_hatch(h)

    ax1.axhline(1.0, color=colors.theme_blue, linestyle="--", linewidth=1.4)
    ymax1 = max(a_ratios) * 1.28
    ax1.set_ylim(0, ymax1)
    ax1.set_xlim(-0.55, len(a_labels) - 0.45)
    ax1.set_xticks(xa)
    ax1.set_xticklabels(a_labels, fontsize=8.8)
    ax1.set_xlabel("Task Scale (Files / Frozen Prompt Tokens)")
    ax1.set_ylabel("Cost-Efficiency Ratio, $\\eta_{\\mathrm{asym}} / \\eta_{\\mathrm{solo}}$")
    ax1.set_title("Asymmetric vs. Solo Cost Efficiency & NI Gate")
    ax1.grid(axis="y", alpha=0.25)

    for b, val, note in zip(bars, a_ratios, a_notes):
        y_pos = max(val + ymax1 * 0.02, 1.06) if val < 1.0 else val + ymax1 * 0.02
        ax1.text(
            b.get_x() + b.get_width() / 2, y_pos,
            f"{val:.2f}x\n({note})",
            ha="center", va="bottom", fontsize=8.0,
        )

    from matplotlib.patches import Patch
    from matplotlib.lines import Line2D
    ax1.legend(
        handles=[
            Patch(facecolor=colors.theme_orange, edgecolor="black", label="Passes $\\varepsilon=0.05$ NI"),
            Patch(facecolor=colors.theme_red, edgecolor="black", hatch="///", label="Fails $\\varepsilon=0.05$ NI"),
            Line2D([0], [0], color=colors.theme_blue, linestyle="--", linewidth=1.4, label="Solo parity (1.0x)"),
        ],
        loc="upper left", fontsize=7.8, frameon=True,
    )

    # Panel B: Appendix H Mean Net Wall Time per Task (s) across the 4 warm-cached strata
    xb = np.arange(len(x_b_labels))
    width = 0.35
    bars_s = ax2.bar(
        xb - width / 2, solo_tnet_s, width=width,
        color=colors.theme_blue, label="Solo (minimax-m4)",
    )
    bars_a = ax2.bar(
        xb + width / 2, asym_tnet_s, width=width,
        color=colors.theme_orange, label="Asymmetric 90/10 (coord + flash)",
    )
    ymax2 = max(max(solo_tnet_s), max(asym_tnet_s)) * 1.26
    ax2.set_ylim(0, ymax2)
    ax2.set_xticks(xb)
    ax2.set_xticklabels(x_b_labels, fontsize=8.8)
    ax2.set_xlabel("Warm-Cached Stratum (Files / Frozen Prompt Tokens)")
    ax2.set_ylabel("Mean Net Wall Time per Task, $T_{\\mathrm{net}}$ (s)")
    ax2.set_title("Wall Time & Parallel Worker Warm KV Hit")
    ax2.grid(axis="y", alpha=0.25)
    ax2.legend(loc="upper left", fontsize=8.0, frameon=True)

    for b, val in zip(bars_s, solo_tnet_s):
        ax2.text(
            b.get_x() + b.get_width() / 2, val + ymax2 * 0.015,
            f"{val:.1f}s", ha="center", va="bottom", fontsize=8.2,
        )
    for b, val, kv in zip(bars_a, asym_tnet_s, asym_kv):
        ax2.text(
            b.get_x() + b.get_width() / 2, val + ymax2 * 0.015,
            f"{val:.1f}s\n({kv:.1f}% KV)", ha="center", va="bottom", fontsize=7.6,
        )

    fig.suptitle(
        "Solo vs. Opt-In 90/10 Asymmetric Routing Across Repository Scale (*2f/~0.5K from Phase 3 cold suite)",
        fontsize=11.2,
    )

    qualia.style(fig)
    svg_path = FIG_DIR / "crossover_solo_vs_asymmetric.svg"
    png_path = FIG_DIR / "crossover_solo_vs_asymmetric.png"
    qualia.save_figure(fig, str(svg_path))
    fig.savefig(png_path, dpi=160, bbox_inches="tight")
    plt.close(fig)
    return svg_path


async def record_results(report: dict) -> None:
    rows = []
    row_ids = []
    for sname, entry in report["per_stratum"].items():
        s = entry["solo_minimax_m4"]
        a = entry["asymmetric_90_10"]
        ni = entry["non_inferiority"]
        rows.append({
            "stratum": sname,
            "k_files": int(entry["k_files"]),
            "mean_p0_tokens": float(a["mean_p0_tokens"]),
            "solo_pass_rate_pct": float(s["pass_rate_pct"]),
            "asym_pass_rate_pct": float(a["pass_rate_pct"]),
            "solo_cost_usd": float(s["total_cost_usd"]),
            "asym_cost_usd": float(a["total_cost_usd"]),
            "solo_eta_cost": float(s["eta_cost_W_per_usd"]),
            "asym_eta_cost": float(a["eta_cost_W_per_usd"]),
            "eta_ratio_asym_over_solo": float(entry["eta_ratio_asym_over_solo"] or 0.0),
            "asym_worker_token_share_pct": float(a["worker_token_share_pct"]),
            "asym_warm_kv_hit_pct": float(a["mean_warm_kv_hit_pct"]),
            "solo_t_net_ms": int(s["total_t_net_ms"]),
            "asym_t_net_ms": int(a["total_t_net_ms"]),
            "ni_delta_q": float(ni["delta_quality"]),
            "ni_ci95_low": float(ni["bootstrap_ci95_low"]),
            "ni_passed": bool(ni["non_inferiority_passed"]),
            "asym_overtakes_both": bool(entry["asym_overtakes_solo_on_both"]),
        })
        row_ids.append(sname)

    tbl = qualia.table("crossover-solo-vs-asym")
    receipt = await tbl.write(rows, row_ids=row_ids)
    print("TABLE RECEIPT:", receipt)

    lr = report["pooled_large_repo_ge8_files_50k"]
    c_min = int(report["crossover_min_files"] or 0)
    lr_asym_eta = float(lr["asymmetric_90_10"]["eta_cost_W_per_usd"])
    lr_solo_eta = float(lr["solo_minimax_m4"]["eta_cost_W_per_usd"])
    lr_warm_kv = float(lr["asymmetric_90_10"]["mean_warm_kv_hit_pct"])
    lr_ni_pass = bool(lr["non_inferiority"]["non_inferiority_passed"])

    for name, val in [
        ("crossover_min_files", c_min),
        ("large_repo_asym_eta_cost", lr_asym_eta),
        ("large_repo_solo_eta_cost", lr_solo_eta),
        ("large_repo_worker_warm_kv_pct", lr_warm_kv),
        ("large_repo_non_inferiority_passed", lr_ni_pass),
    ]:
        r = await qualia.submit_variable(variable_name=name, value=val)
        print("SUBMIT:", name, r)


def main() -> None:
    import sys
    report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
    svg_path = make_figure(report)
    print("SAVED FIGURE:", svg_path)
    if "--plot-only" not in sys.argv:
        asyncio.run(record_results(report))


if __name__ == "__main__":
    main()
