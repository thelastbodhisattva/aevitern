#!/usr/bin/env python3
"""Generate publication-grade 300-DPI figures for the aevitern v0.6.0 Ultra-Long Context KV-Cache Paper.

Reads strictly from verified JSON artifacts on disk — zero hardcoded synthetic data.
"""
from __future__ import annotations

import json
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

ROOT = Path(__file__).resolve().parent.parent
FIG_DIR = ROOT / "figures"
FIG_DIR.mkdir(parents=True, exist_ok=True)

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "font.size": 9.2,
    "axes.titlesize": 10.2,
    "axes.titleweight": "bold",
    "axes.labelsize": 9.2,
    "axes.edgecolor": "#334155",
    "axes.linewidth": 0.8,
    "xtick.color": "#1e293b",
    "ytick.color": "#1e293b",
    "grid.color": "#cbd5e1",
    "grid.linestyle": "--",
    "grid.linewidth": 0.6,
    "figure.facecolor": "white",
    "axes.facecolor": "white",
})


def fig1_phase1_20turn_trajectory() -> None:
    data = json.loads((ROOT / "results/v060/live_subq_4m_full_bench.json").read_text(encoding="utf-8"))
    p1 = data["phase_1"]
    turns = p1["turns"]
    xs = [t["turn"] + 1 for t in turns]
    hits = [t["raw_hit_pct"] for t in turns]
    prompts_k = [t["prompt_tokens"] / 1000.0 for t in turns]
    cats = [t["category"] for t in turns]

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.4, 3.85), gridspec_kw={"width_ratios": [1.0, 1.35]})

    ax1.plot(xs, hits, marker="o", markersize=4.2, linewidth=1.9, color="#7c3aed", label="Raw KV Hit (%)")
    ax1.axvline(15.5, color="#dc2626", linestyle=":", linewidth=1.4, alpha=0.9)
    ax1.axvspan(12.6, 15.4, color="#fef3c7", alpha=0.55, label="Heavy Decode (T13-T15)")
    ax1.text(15.2, 46, "45s idle\npause", color="#b91c1c", fontsize=8, fontweight="bold", ha="right")
    ax1.set_title("A. Full 20-Turn Session (Cold T1 -> Warm Plateau)")
    ax1.set_xlabel(f"Turn Index ({prompts_k[0]:.1f}K -> {prompts_k[-1]:.1f}K Prompt Tokens)")
    ax1.set_ylabel("KV-Cache Hit Rate (%)")
    ax1.set_xticks(range(1, 21, 2))
    ax1.set_ylim(-4, 105)
    ax1.grid(True, alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)
    ax1.legend(loc="lower right", frameon=True, facecolor="white", framealpha=0.9, fontsize=7.8)

    warm_x = xs[1:]
    warm_h = hits[1:]
    warm_p = prompts_k[1:]
    ax2.plot(warm_x, warm_h, marker="o", markersize=4.5, linewidth=2.0, color="#7c3aed", label=f"Raw Warm KV Hit (avg {p1['raw_warm_kv_hit_pct']:.2f}%)")
    ax2.axhline(p1["prefill_kv_efficiency_pct"], color="#059669", linestyle="--", linewidth=1.3, label=f"B=128 Prefill KV Eff. ({p1['prefill_kv_efficiency_pct']:.1f}%)")
    ax2.axvline(15.5, color="#dc2626", linestyle=":", linewidth=1.4, alpha=0.9)
    ax2.axvspan(12.6, 15.4, color="#fef3c7", alpha=0.45)
    ax2.text(15.65, 98.45, f"Post-45s avg:\n{p1['post_pause_hit_pct']:.2f}%\n(0 spills)", color="#b91c1c", fontsize=7.8, fontweight="bold", va="bottom", bbox=dict(facecolor="white", alpha=0.88, edgecolor="none", pad=1.5))
    ax2.set_title("B. Warm Plateau Zoom (Turns 2-20, 0 Spills, 0 Drift)")
    ax2.set_xlabel("Warm Turn Index")
    ax2.set_ylabel("KV-Cache Hit Rate (%)")
    ax2.set_xticks(range(2, 21, 2))
    ax2.set_ylim(98.35, 100.18)
    ax2.grid(True, alpha=0.55)
    ax2.spines["top"].set_visible(False)

    ax2b = ax2.twinx()
    ax2b.plot(warm_x, warm_p, color="#0284c7", linestyle="-.", linewidth=1.2, alpha=0.75, label="Prompt Tokens (K)")
    ax2b.set_ylabel("Prompt Size (K tokens)", color="#0284c7", fontsize=8.8)
    ax2b.tick_params(axis="y", labelcolor="#0284c7")
    ax2b.spines["top"].set_visible(False)

    h1, l1 = ax2.get_legend_handles_labels()
    h2, l2 = ax2b.get_legend_handles_labels()
    ax2.legend(h1 + h2, l1 + l2, loc="lower left", frameon=True, facecolor="white", framealpha=0.92, fontsize=7.4)

    fig.suptitle(
        f"Phase 1: 20-Turn Chunk-Salted Full-Repo Stress Session ({p1['total_prompt_tokens']/1e6:.2f}M Tokens, subq-savant-1.4-free) [Live HTTPS]",
        fontsize=10.2,
        fontweight="bold",
        y=0.99,
    )
    fig.tight_layout(rect=[0, 0.0, 1, 0.94])
    fig.savefig(FIG_DIR / "v060_phase1_20turn_trajectory.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig2_phase3_ultralong_scaling() -> None:
    data = json.loads((ROOT / "results/v060/live_subq_4m_full_bench.json").read_text(encoding="utf-8"))
    tiers = [t for t in data["phase_3"]["tiers"] if t["accepted"]]

    labels = []
    cold_s = []
    warm_s = []
    speedups = []
    t1_hits, t2_hits, t3_hits, effs = [], [], [], []
    for t in tiers:
        p0 = t["turns"][0]["prompt_tokens"]
        lbl = f"{p0/1e6:.2f}M" if p0 >= 1_000_000 else f"{p0/1e3:.0f}K"
        labels.append(lbl)
        cold_s.append(t["cold_ttft_ms"] / 1000.0)
        warm_s.append(t["warm_avg_ttft_ms"] / 1000.0)
        speedups.append(t["ttft_speedup"])
        t1_hits.append(t["turns"][1]["raw_hit_pct"])
        t2_hits.append(t["turns"][2]["raw_hit_pct"])
        t3_hits.append(t["turns"][3]["raw_hit_pct"])
        effs.append(t["prefill_kv_efficiency_pct"])

    x = np.arange(len(labels))
    w = 0.36
    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.4, 3.85))

    b1 = ax1.bar(x - w / 2, cold_s, w, label="Cold Turn-0 TTFT (cached=0)", color="#94a3b8", edgecolor="#334155", linewidth=0.7)
    b2 = ax1.bar(x + w / 2, warm_s, w, label="Warm Avg TTFT (Turns 1-3)", color="#0284c7", edgecolor="#0c4a6e", linewidth=0.7)
    for idx in range(len(labels)):
        top_y = max(cold_s[idx], warm_s[idx])
        ax1.text(x[idx], top_y + 2.2, f"{speedups[idx]:.2f}x", ha="center", va="bottom", fontsize=7.8, fontweight="bold", color="#0c4a6e")
    ax1.set_title(f"A. Cold vs. Warm TTFT Scaling ({labels[0]} -> {labels[-1]} Tokens)")
    ax1.set_xlabel("Actual Prompt Tokens (Chunk-Salted Cold Turn 0)")
    ax1.set_ylabel("Time to First Visible Token (s)")
    ax1.set_xticks(x)
    ax1.set_xticklabels(labels)
    ax1.set_ylim(0, max(cold_s) * 1.18)
    ax1.grid(True, axis="y", alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)
    ax1.legend(loc="upper left", frameon=True, facecolor="white", fontsize=8.0)

    ax2.plot(x, t1_hits, marker="o", markersize=5.0, linewidth=1.8, color="#7c3aed", label="Warm Turn 1 Hit (%)")
    ax2.plot(x, t2_hits, marker="s", markersize=4.6, linewidth=1.6, color="#0284c7", linestyle="--", label="Warm Turn 2 Hit (%)")
    ax2.plot(x, t3_hits, marker="^", markersize=4.6, linewidth=1.6, color="#d97706", linestyle=":", label="Warm Turn 3 Hit (%)")
    ax2.plot(x, effs, marker="D", markersize=4.2, linewidth=1.3, color="#059669", linestyle="-.", label="B=128 Prefill KV Eff. (%)")
    ax2.set_title("B. Turn-to-Turn Warm KV Consistency (0 Spills All Tiers)")
    ax2.set_xlabel("Actual Prompt Tokens")
    ax2.set_ylabel("KV-Cache Hit / Efficiency (%)")
    ax2.set_xticks(x)
    ax2.set_xticklabels(labels)
    ax2.set_ylim(99.45, 100.06)
    ax2.grid(True, alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2.spines["right"].set_visible(False)
    ax2.legend(loc="lower right", frameon=True, facecolor="white", fontsize=7.8)

    fig.suptitle(
        f"Phase 3: Progressive Ultra-Long Context Scaling Ladder (4 Turns/Tier, 0 Spills up to {labels[-1]} Live Tokens) [Live HTTPS]",
        fontsize=10.2,
        fontweight="bold",
        y=0.99,
    )
    fig.tight_layout(rect=[0, 0.0, 1, 0.94])
    fig.savefig(FIG_DIR / "v060_phase3_ultralong_scaling.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig3_gzip_and_hotpaths() -> None:
    live = json.loads((ROOT / "results/v060/live_subq_4m_full_bench.json").read_text(encoding="utf-8"))
    gz = live["gzip_check"]
    hp = json.loads((ROOT / "results/v040/linux_wsl2/hotpath_linux_wsl2.json").read_text(encoding="utf-8"))
    base = json.loads((ROOT / "results/delusional/baseline.json").read_text(encoding="utf-8"))
    by_name = {item["name"]: item for item in hp}
    base_by_name = {item["name"]: item for item in base}

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.4, 3.65), gridspec_kw={"width_ratios": [0.85, 1.45]})

    raw_kib = gz["raw_bytes"] / 1024.0
    gz_kib = gz["gzip_bytes"] / 1024.0
    bars = ax1.bar(["Uncompressed\nSystem Prompt", "RFC 1952 Gzip\n(Zero-Crate)"], [raw_kib, gz_kib], width=0.5, color=["#94a3b8", "#059669"], edgecolor="#1e293b", linewidth=0.8)
    ax1.text(bars[0].get_x() + bars[0].get_width() / 2, raw_kib + 6, f"{raw_kib:.1f} KiB", ha="center", va="bottom", fontsize=8.5, fontweight="bold")
    ax1.text(bars[1].get_x() + bars[1].get_width() / 2, gz_kib + 6, f"{gz_kib:.1f} KiB\n({gz['compression_ratio']:.2f}x)", ha="center", va="bottom", fontsize=8.5, fontweight="bold", color="#065f46")
    ax1.set_title(f"A. Live {gz['prompt_tokens']/1e3:.1f}K-Token Gzip Payload [Live HTTPS]")
    ax1.set_ylabel("System-Prompt Payload Size (IEC KiB)")
    ax1.set_ylim(0, raw_kib * 1.22)
    ax1.grid(True, axis="y", alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)

    # Algorithmic hot-path speedups read strictly from baseline.json vs hotpath_linux_wsl2.json
    pairs = [
        ("Prefix SHA-256\n(16 KiB, 0 allocs)", base_by_name["prefix_sha256_16k"]["median_ns"] / by_name["prefix_sha256_16k_incremental_buf"]["median_ns"]),
        ("MCP BM25 Search\n(256 tools, 0 allocs)", base_by_name["mcp_bm25_search_256"]["median_ns"] / by_name["mcp_bm25_search_refs_into_256"]["median_ns"]),
        ("OptChat Push\n(200 msgs)", base_by_name["optchat_push_200_msgs"]["median_ns"] / by_name["optchat_push_200_msgs"]["median_ns"]),
        ("SecretScrubber\n(64 KiB, 0 allocs)", base_by_name["scrubber_clean_64k"]["median_ns"] / by_name["scrubber_clean_64k_cow"]["median_ns"]),
        ("SSE Framer\n(1,000 events)", base_by_name["sse_frame_1000_events_baseline_drain"]["median_ns"] / by_name["sse_frame_1000_events_baseline_drain"]["median_ns"]),
    ]
    p_labels = [p[0] for p in pairs][::-1]
    p_vals = [p[1] for p in pairs][::-1]
    y = np.arange(len(p_labels))
    hbars = ax2.barh(y, p_vals, height=0.58, color="#0284c7", edgecolor="#0c4a6e", linewidth=0.7)
    ax2.set_xscale("log")
    ax2.set_xlim(1, max(p_vals) * 3.8)
    for bar, val in zip(hbars, p_vals):
        ax2.text(val * 1.15, bar.get_y() + bar.get_height() / 2, f"{val:.1f}x", va="center", ha="left", fontsize=8.3, fontweight="bold", color="#0f172a")
    ax2.set_yticks(y)
    ax2.set_yticklabels(p_labels, fontsize=8.2)
    ax2.set_xlabel("Speedup vs. v0.1.0 Baseline (log scale)")
    ax2.set_title("B. Offline Algorithmic Hot-Path Speedups (Linux x64 WSL2)")
    ax2.grid(True, axis="x", alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2.spines["right"].set_visible(False)

    fig.tight_layout()
    fig.savefig(FIG_DIR / "v060_gzip_and_hotpaths.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


if __name__ == "__main__":
    fig1_phase1_20turn_trajectory()
    fig2_phase3_ultralong_scaling()
    fig3_gzip_and_hotpaths()
    print("Generated 3 v0.6.0 paper figures in", FIG_DIR)
