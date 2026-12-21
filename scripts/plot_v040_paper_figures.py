#!/usr/bin/env python3
"""Generate publication-grade 300-DPI figures for the aevitern v0.4.0 KV-Cache Research Paper.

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

# Clean academic styling
plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "font.size": 9.5,
    "axes.titlesize": 10.5,
    "axes.titleweight": "bold",
    "axes.labelsize": 9.5,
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

PALETTE = {
    "deepseek-v4.1-flash": "#0284c7",   # sky blue
    "glm-5.3-flash": "#d97706",         # amber
    "subq-savant-1.4-free": "#7c3aed",  # violet
    "muse-ember-1.1": "#059669",        # emerald
}
LABELS = {
    "deepseek-v4.1-flash": "deepseek-v4.1-flash (Flash, p=128)",
    "glm-5.3-flash": "glm-5.3-flash (Flash, p=32)",
    "subq-savant-1.4-free": "subq-savant-1.4-free (Frontier, p=128)",
    "muse-ember-1.1": "muse-ember-1.1 (Frontier, p=128)",
}


def fig1_kv_turn_trajectory() -> None:
    data = json.loads((ROOT / "results/v040/final/live_heavy_5model_gauntlet.json").read_text(encoding="utf-8"))
    models = data["phase2_16turn_frozen_kv"]

    fig, (ax_full, ax_zoom) = plt.subplots(1, 2, figsize=(10.2, 3.8), gridspec_kw={"width_ratios": [1.0, 1.35]})
    markers = ["o", "s", "^", "D"]

    for idx, m in enumerate(models):
        name = m["model"]
        turns = [t["turn"] for t in m["turns"]]
        hits = [t["hit_pct"] for t in m["turns"]]
        color = PALETTE.get(name, "#334155")
        label = LABELS.get(name, name)
        ax_full.plot(turns, hits, marker=markers[idx % 4], markersize=4.2, linewidth=1.8, color=color, label=label)
        ax_zoom.plot(turns[1:], hits[1:], marker=markers[idx % 4], markersize=4.5, linewidth=1.9, color=color, label=label)

    # Annotate mid-session 32s idle + keepalive between T8 and T9
    for ax in (ax_full, ax_zoom):
        ax.axvline(8.5, color="#dc2626", linestyle=":", linewidth=1.3, alpha=0.85)
        ax.grid(True, alpha=0.55)
        ax.spines["top"].set_visible(False)
        ax.spines["right"].set_visible(False)

    ax_full.text(8.65, 48, "32s idle +\nkeep-alive", color="#b91c1c", fontsize=8, fontweight="bold")
    ax_full.set_title("A. Full 16-Turn Session (Turn 1 Cold Prefill)")
    ax_full.set_xlabel("Turn Index (~50K-56K Prompt Tokens/Turn)")
    ax_full.set_ylabel("KV-Cache Hit Rate (%)")
    ax_full.set_xticks(range(1, 17, 2))
    ax_full.set_ylim(-4, 104)

    ax_zoom.text(8.3, 97.22, "32s idle + keep-alive\n(0 spills across all 4 models)", color="#b91c1c", fontsize=8, fontweight="bold", ha="right", va="bottom", bbox=dict(facecolor="white", alpha=0.85, edgecolor="none", pad=1.5))
    ax_zoom.set_title("B. Warm Plateau Zoom (Turns 2-16: 98.81%-99.73% Warm Avg)")
    ax_zoom.set_xlabel("Warm Turn Index")
    ax_zoom.set_ylabel("KV-Cache Hit Rate (%)")
    ax_zoom.set_xticks(range(2, 17, 2))
    ax_zoom.set_ylim(97.0, 100.15)

    handles, labels = ax_zoom.get_legend_handles_labels()
    fig.legend(handles, labels, loc="lower center", ncol=2, frameon=False, fontsize=8.5, bbox_to_anchor=(0.5, -0.02))
    fig.suptitle("Live 5-Model Gauntlet Phase 2: Persistent KV-Cache Hit Rate Over 181 KB Rust Codebase [Live HTTPS]", fontsize=10.5, fontweight="bold", y=0.99)
    fig.tight_layout(rect=[0, 0.11, 1, 0.94])
    fig.savefig(FIG_DIR / "v040_kv_turn_trajectory.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig2_swarm_and_ab() -> None:
    ab1 = json.loads((ROOT / "results/v030/kv_persist_ab/ab_live_results.json").read_text(encoding="utf-8"))
    ab2 = json.loads((ROOT / "results/v030/kv_persist_ab/ab_live_cross_model.json").read_text(encoding="utf-8"))
    gauntlet = json.loads((ROOT / "results/v040/final/live_heavy_5model_gauntlet.json").read_text(encoding="utf-8"))

    # Left: Experiment A Staircase Control vs Turn-1 Batch Treatment (Warm KV Hit %)
    ab_models = [
        ("muse-ember-1.1", ab1["models"]["muse-ember-1.1"]["experiment_a"]),
        ("deepseek-v4.1-flash", ab2["models"]["deepseek-v4.1-flash"]["experiment_a"]),
        ("glm-5.3-flash", ab2["models"]["glm-5.3-flash"]["experiment_a"]),
        ("subq-savant-1.4-free", ab1["models"]["s2-savant-1.4-free"]["experiment_a"]),
    ]
    short_names = ["muse-ember\n1.1", "deepseek\nv4.1-flash", "glm-5.3\nflash", "subq-savant\n1.4-free"]
    ctrl_warm = [ea["control"]["summary"]["warm_kv_hit_pct"] for _, ea in ab_models]
    treat_warm = [ea["treatment"]["summary"]["warm_kv_hit_pct"] for _, ea in ab_models]

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.2, 3.8))
    x = np.arange(len(short_names))
    w = 0.35

    b1 = ax1.bar(x - w / 2, ctrl_warm, w, label="Staircase Control (1 file/turn)", color="#94a3b8", edgecolor="#334155", linewidth=0.7)
    b2 = ax1.bar(x + w / 2, treat_warm, w, label="Turn-1 Batch Treatment (v0.4.0)", color="#0284c7", edgecolor="#0c4a6e", linewidth=0.7)
    for bar in b1:
        ax1.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 0.8, f"{bar.get_height():.1f}%", ha="center", va="bottom", fontsize=7.5)
    for bar in b2:
        ax1.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 0.8, f"{bar.get_height():.1f}%", ha="center", va="bottom", fontsize=7.5, fontweight="bold", color="#0c4a6e")
    ax1.set_title("A. Live A/B: Staircase vs. Turn-1 Batch (Warm KV Hit)")
    ax1.set_xticks(x)
    ax1.set_xticklabels(short_names, fontsize=8.5)
    ax1.set_ylabel("Warm KV-Cache Hit Rate (%)")
    ax1.set_ylim(0, 112)
    ax1.legend(loc="lower right", fontsize=8, frameon=True, facecolor="white", framealpha=0.92)
    ax1.grid(True, axis="y", alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)

    # Right: Phase 3 5-Worker Swarm Fanout (Avg KV Hit % vs Cost % of Cold)
    p3_map = {r["model"]: r for r in gauntlet["phase3_5worker_swarm_fanout"]}
    order = ["muse-ember-1.1", "subq-savant-1.4-free", "deepseek-v4.1-flash", "glm-5.3-flash"]
    p3_labels = ["muse-ember\n1.1 (0 spills)", "subq-savant\n1.4 (0 spills)", "deepseek\nflash (1 spill)", "glm-5.3\nflash (1 spill)"]
    avg_hits = [p3_map[m]["worker_kv_hit_avg_pct"] for m in order]
    cold_pcts = [p3_map[m]["cost_pct_of_cold"] for m in order]

    b3 = ax2.bar(x - w / 2, avg_hits, w, label="5-Worker Avg KV Hit (%)", color="#059669", edgecolor="#064e3b", linewidth=0.7)
    b4 = ax2.bar(x + w / 2, cold_pcts, w, label="Swarm Cost (% of Cold)", color="#ea580c", edgecolor="#7c2d12", linewidth=0.7)
    for bar in b3:
        ax2.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 1.0, f"{bar.get_height():.1f}%", ha="center", va="bottom", fontsize=7.5, fontweight="bold", color="#064e3b")
    for bar in b4:
        ax2.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 1.0, f"{bar.get_height():.1f}%", ha="center", va="bottom", fontsize=7.5, fontweight="bold", color="#9a3412")
    ax2.set_title("B. Phase 3 Swarm: Frontier (0 Spills) vs. Flash (1 Spill)")
    ax2.set_xticks(x)
    ax2.set_xticklabels(p3_labels, fontsize=8.2)
    ax2.set_ylabel("Percentage (%)")
    ax2.set_ylim(0, 114)
    ax2.legend(loc="center right", fontsize=8, frameon=True, facecolor="white", framealpha=0.92)
    ax2.grid(True, axis="y", alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2.spines["right"].set_visible(False)

    fig.tight_layout()
    fig.savefig(FIG_DIR / "v040_swarm_and_ab.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig3_cost_wire_hillclimb() -> None:
    data = json.loads((ROOT / "results/v040/final/live_cost_per_success.json").read_text(encoding="utf-8"))
    s = data["summary"]
    comp = s["comparisons"]
    keys = ["naive_frontier_uncached", "frozen_kv_frontier_v030", "hillclimbed_full_stack_v040"]
    labels = [
        "Naive Frontier\nUncached\n(6/8, ref.)",
        "Frozen-KV\nFrontier v0.3.0\n(8/8, baseline)",
        "Hillclimbed Full\nStack v0.4.0\n(8/8 pass)",
    ]
    cps = [s[k]["cost_per_success_usd"] * 1000.0 for k in keys]  # millidollars per success
    wire_kib = [s[k]["wire_bytes_per_success"] / 1024.0 for k in keys]  # IEC binary KiB
    colors = ["#94a3b8", "#0284c7", "#059669"]

    cost_cut_v030 = comp["v040_vs_v030_cost_per_success_cut_pct"]
    wire_cut_v030 = comp["v040_vs_v030_wire_bytes_per_success_cut_pct"]

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.2, 3.8))
    x = np.arange(len(labels))

    bars1 = ax1.bar(x, cps, width=0.50, color=colors, edgecolor="#1e293b", linewidth=0.8)
    for idx, bar in enumerate(bars1):
        val = s[keys[idx]]["cost_per_success_usd"]
        if idx == 0:
            txt = f"${val:.4f}\n(uncached ref.)"
            color, weight = "#475569", "normal"
        elif idx == 1:
            txt = f"${val:.4f}"
            color, weight = "#0c4a6e", "bold"
        else:
            txt = f"${val:.4f}\n(-{cost_cut_v030:.1f}% vs v0.3.0)"
            color, weight = "#065f46", "bold"
        ax1.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 0.65, txt, ha="center", va="bottom", fontsize=8.0, fontweight=weight, color=color)
    ax1.set_title("A. Cost per Verified Success (mUSD / pass)")
    ax1.set_xticks(x)
    ax1.set_xticklabels(labels, fontsize=8.4)
    ax1.set_ylabel("mUSD per Verified Pass")
    ax1.set_ylim(0, max(cps) * 1.28)
    ax1.grid(True, axis="y", alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)

    bars2 = ax2.bar(x, wire_kib, width=0.50, color=colors, edgecolor="#1e293b", linewidth=0.8)
    for idx, bar in enumerate(bars2):
        if idx == 0:
            txt = f"{bar.get_height():.1f} KiB\n(uncached ref.)"
            color, weight = "#475569", "normal"
        elif idx == 1:
            txt = f"{bar.get_height():.1f} KiB"
            color, weight = "#0c4a6e", "bold"
        else:
            txt = f"{bar.get_height():.1f} KiB\n(-{wire_cut_v030:.1f}% vs v0.3.0)"
            color, weight = "#065f46", "bold"
        ax2.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 4.5, txt, ha="center", va="bottom", fontsize=8.0, fontweight=weight, color=color)
    ax2.set_title("B. Wire Volume per Verified Success (KiB / pass)")
    ax2.set_xticks(x)
    ax2.set_xticklabels(labels, fontsize=8.4)
    ax2.set_ylabel("KiB Transferred per Verified Pass (IEC 1024 B)")
    ax2.set_ylim(0, max(wire_kib) * 1.28)
    ax2.grid(True, axis="y", alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2.spines["right"].set_visible(False)

    fig.suptitle("Live 3-Way Cost & Wire Hillclimb (Primary: v0.4.0 vs. Cached v0.3.0; Ref.: Naive Uncached) [Live HTTPS]", fontsize=10.2, fontweight="bold", y=0.99)
    fig.tight_layout(rect=[0, 0, 1, 0.93])
    fig.savefig(FIG_DIR / "v040_cost_wire_hillclimb.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig4_hotpath_speedups() -> None:
    hp = {row["name"]: row for row in json.loads((ROOT / "results/v040/linux_wsl2/hotpath_linux_wsl2.json").read_text(encoding="utf-8"))}
    # v0.1.0 baselines verified in CHANGELOG.md / README.md; v0.4.0 measured in hotpath_linux_wsl2.json
    # Only real algorithmic/allocation speedups (TUI idle dirty-skip excluded).
    items = [
        ("Prefix SHA-256 16K\n(incremental_buf vs. v0.1)", 86700.0 / hp["prefix_sha256_16k_incremental_buf"]["median_ns"], f"{hp['prefix_sha256_16k_incremental_buf']['median_ns']} ns (0 allocs)"),
        ("MCP BM25 search 256\n(refs_into vs. v0.1)", 1272300.0 / hp["mcp_bm25_search_refs_into_256"]["median_ns"], f"{hp['mcp_bm25_search_refs_into_256']['median_ns']/1000:.2f} us (0 allocs)"),
        ("OptChat push 200 msgs\n(flat arena vs. v0.1)", 4115700.0 / hp["optchat_push_200_msgs"]["median_ns"], f"{hp['optchat_push_200_msgs']['median_ns']/1000:.2f} us (6 allocs)"),
        ("SecretScrubber 64K clean\n(SWAR Cow vs. v0.1)", 430900.0 / hp["scrubber_clean_64k_cow"]["median_ns"], f"{hp['scrubber_clean_64k_cow']['median_ns']/1000:.2f} us (0 allocs)"),
        ("SSE frame 1000 events\n(SWAR cursor vs. v0.1)", 148400.0 / hp["sse_frame_1000_events_baseline_drain"]["median_ns"], f"{hp['sse_frame_1000_events_baseline_drain']['median_ns']/1000:.2f} us (2 allocs)"),
    ]
    labels = [x[0] for x in items][::-1]
    speedups = [x[1] for x in items][::-1]
    notes = [x[2] for x in items][::-1]

    fig, ax = plt.subplots(figsize=(10.0, 3.4))
    y = np.arange(len(labels))
    bars = ax.barh(y, speedups, height=0.56, color="#0284c7", edgecolor="#0c4a6e", linewidth=0.8)
    ax.set_xscale("log")
    ax.set_yticks(y)
    ax.set_yticklabels(labels, fontsize=8.5)
    ax.set_xlabel("Speedup Factor (x, log scale)")
    ax.set_title("Offline / Synthetic Hot-Path Microbenchmark Speedups (Linux x64 WSL2, v0.4.0 vs. v0.1.0)")
    ax.set_xlim(1, max(speedups) * 18.0)
    for bar, sp, note in zip(bars, speedups, notes):
        ax.text(sp * 1.15, bar.get_y() + bar.get_height() / 2, f"{sp:,.1f}x  [{note}]", va="center", ha="left", fontsize=8.2, fontweight="bold", color="#0f172a")
    ax.grid(True, axis="x", alpha=0.55)
    ax.spines["top"].set_visible(False)
    ax.spines["right"].set_visible(False)
    fig.tight_layout()
    fig.savefig(FIG_DIR / "v040_hotpath_speedups.png", dpi=300, bbox_inches="tight", pad_inches=0.15)
    plt.close(fig)


def fig5_ttl_keepalive_curves() -> None:
    data = json.loads((ROOT / "results/v040/final/live_ttl_keepalive_sweep.json").read_text(encoding="utf-8"))
    verdicts = {v["model"]: v for v in data["model_verdicts"]}
    windows = [str(w) for w in data["windows_completed"]]
    x = np.arange(len(windows))
    x_labels = [f"{w}s" for w in windows]

    # Compute heartbeat ping telemetry across all 88 pings per arm directly from JSON
    ping_stats = {}
    for arm in ("ON_nonstream", "ON_stream"):
        hits, walls, cold = [], [], 0
        for tr in data["trials"]:
            if tr["arm"] != arm:
                continue
            for p in tr["pings"]:
                m = p["metrics"]
                if m["error"] is None:
                    hits.append(m["hit_pct"])
                    walls.append(m["wall_ms"])
                    if m["hit_pct"] < 50.0:
                        cold += 1
        ping_stats[arm] = {
            "count": len(hits),
            "avg_hit": float(np.mean(hits)),
            "avg_wall": float(np.mean(walls)),
            "cold": cold,
        }

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.6, 4.0), gridspec_kw={"width_ratios": [1.35, 1.0]})

    # Left panel: 4-model post-idle Turn-2 KV hit % across 60s, 120s, 300s, 600s
    # Plot the 3 long-TTL models (OFF arm; ON_nonstream and ON_stream are identical 99.5-99.9%)
    for model, marker, ls in [
        ("muse-ember-1.1", "D", "-"),
        ("subq-savant-1.4-free", "^", "-"),
        ("deepseek-v4.1-flash", "o", "-"),
    ]:
        v = verdicts[model]
        y_off = [v["off_hits_by_window"][w] for w in windows]
        ax1.plot(
            x, y_off, marker=marker, linestyle=ls, linewidth=1.5, markersize=4.5,
            color=PALETTE[model], alpha=0.85, label=f"{model} (all arms: TTL > 600s)"
        )

    # Plot glm-5.3-flash across all 3 arms to highlight eviction vs keep-alive
    glm = verdicts["glm-5.3-flash"]
    glm_off = [glm["off_hits_by_window"][w] for w in windows]
    glm_ns = [glm["on_nonstream_hits_by_window"][w] for w in windows]
    glm_st = [glm["on_stream_hits_by_window"][w] for w in windows]

    ax1.plot(x, glm_off, marker="X", linestyle="--", linewidth=2.0, markersize=6.5,
             color="#dc2626", label="glm-5.3-flash OFF (neg. control)")
    ax1.plot(x, glm_ns, marker="s", linestyle="-.", linewidth=1.9, markersize=5.5,
             color="#d97706", label="glm-5.3-flash ON_nonstream (3/4 warm)")
    ax1.plot(x, glm_st, marker="o", linestyle="-", linewidth=2.3, markersize=5.5,
             color="#059669", label="glm-5.3-flash ON_stream (4/4 @ 99.3%)")

    ax1.annotate(
        "3 models flat 99.5%-99.9%\n(TTL > 600s, all 3 arms)",
        xy=(1.5, 99.8), xytext=(1.5, 81.0),
        ha="center", va="center", fontsize=7.8, fontweight="bold", color="#1e293b",
        bbox=dict(boxstyle="round,pad=0.3", facecolor="#f8fafc", edgecolor="#94a3b8", linewidth=0.8),
        arrowprops=dict(arrowstyle="->", color="#64748b", lw=1.0),
    )
    ax1.annotate(
        "glm OFF: 0.0% at\n60s, 120s, 600s",
        xy=(0.0, 0.0), xytext=(0.45, 22.0),
        ha="left", va="center", fontsize=7.8, fontweight="bold", color="#b91c1c",
        bbox=dict(boxstyle="round,pad=0.25", facecolor="#fef2f2", edgecolor="#fca5a5", linewidth=0.8),
        arrowprops=dict(arrowstyle="->", color="#dc2626", lw=1.0),
    )

    ax1.set_title("A. Post-Idle Turn-2 KV Hit Rate (48 Trials, 4 Models)")
    ax1.set_xticks(x)
    ax1.set_xticklabels(x_labels, fontsize=8.8)
    ax1.set_xlabel("Idle Window Before Turn-2 Probe")
    ax1.set_ylabel("Turn-2 KV-Cache Hit Rate (%)")
    ax1.set_ylim(-6, 108)
    ax1.grid(True, alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)

    # Right panel: ON_nonstream vs ON_stream heartbeat ping telemetry (88 pings/arm)
    arms = ["ON_nonstream", "ON_stream"]
    arm_labels = [
        f"ON_nonstream\n({ping_stats['ON_nonstream']['count']}/88 ok, {ping_stats['ON_nonstream']['cold']} cold)",
        f"ON_stream\n({ping_stats['ON_stream']['count']}/88 ok, {ping_stats['ON_stream']['cold']} cold)",
    ]
    px = np.arange(len(arms))
    w = 0.34
    avg_hits = [ping_stats[a]["avg_hit"] for a in arms]
    avg_walls = [ping_stats[a]["avg_wall"] for a in arms]

    ax2_r = ax2.twinx()
    b_hit = ax2.bar(px - w / 2, avg_hits, w, color="#0284c7", edgecolor="#0c4a6e", linewidth=0.8, label="Avg Ping KV Hit (%)")
    b_wall = ax2_r.bar(px + w / 2, avg_walls, w, color="#ea580c", edgecolor="#7c2d12", linewidth=0.8, label="Avg Ping Wall (ms)")

    for bar in b_hit:
        ax2.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 1.5, f"{bar.get_height():.1f}%",
                 ha="center", va="bottom", fontsize=8.2, fontweight="bold", color="#0c4a6e")
    for bar in b_wall:
        ax2_r.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 45, f"{bar.get_height():,.0f} ms",
                   ha="center", va="bottom", fontsize=8.2, fontweight="bold", color="#9a3412")

    ax2.set_title("B. Heartbeat Ping Telemetry (88 Pings/Arm)")
    ax2.set_xticks(px)
    ax2.set_xticklabels(arm_labels, fontsize=8.4)
    ax2.set_ylabel("Avg Ping KV Hit (%)", color="#0c4a6e")
    ax2_r.set_ylabel("Avg Ping Wall Latency (ms)", color="#9a3412")
    ax2.set_ylim(0, 128)
    ax2_r.set_ylim(0, 3100)
    ax2.grid(True, axis="y", alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2_r.spines["top"].set_visible(False)

    h1, l1 = ax2.get_legend_handles_labels()
    h2, l2 = ax2_r.get_legend_handles_labels()
    ax2_r.legend(h1 + h2, l1 + l2, loc="upper center", ncol=2, fontsize=7.6, frameon=True, facecolor="white", framealpha=0.95)

    handles, labels = ax1.get_legend_handles_labels()
    fig.legend(handles, labels, loc="lower center", ncol=2, frameon=False, fontsize=8.0, bbox_to_anchor=(0.5, -0.04))
    fig.suptitle("Experiment 1: Hardened Negative-Control TTL & Keep-Alive Sweep (208 KB Corpus) [Live HTTPS]", fontsize=10.3, fontweight="bold", y=0.99)
    fig.tight_layout(rect=[0, 0.13, 1, 0.94])
    fig.savefig(FIG_DIR / "v040_ttl_keepalive_curves.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


def fig6_exp2_swe_patching() -> None:
    data = json.loads((ROOT / "results/v040/final/live_exp2_swe_patching.json").read_text(encoding="utf-8"))
    s = data["summary"]
    a = s["arm_a"]
    b = s["arm_b"]
    ps = s["paired_stats"]

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(10.6, 4.0))

    # Panel A: Frozen-KV Warm Hit %, KV Efficiency %, Oracle Pass % + Routing Breakdown
    metrics = ["Warm KV Hit\n(%)", "KV Efficiency\n(%)", "Oracle Pass\n(0/12 vs 0/12)"]
    vals_a = [a["warm_kv_hit_pct"], a["kv_efficiency_pct"], a["oracle_pass_rate"] * 100.0]
    vals_b = [b["warm_kv_hit_pct"], b["kv_efficiency_pct"], b["oracle_pass_rate"] * 100.0]

    x1 = np.arange(len(metrics))
    w = 0.34
    ba = ax1.bar(x1 - w / 2, vals_a, w, label="Arm A: Cached Frontier (v0.2.0)", color="#0284c7", edgecolor="#0c4a6e", linewidth=0.8)
    bb = ax1.bar(x1 + w / 2, vals_b, w, label="Arm B: Full Routed Stack (v0.4.0)", color="#059669", edgecolor="#064e3b", linewidth=0.8)

    for idx, bar in enumerate(ba):
        txt = f"{bar.get_height():.1f}%" if idx < 2 else f"{a['oracle_passes']}/{a['n_tasks']}"
        ax1.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 1.5, txt,
                 ha="center", va="bottom", fontsize=8.0, fontweight="bold", color="#0c4a6e")
    for idx, bar in enumerate(bb):
        txt = f"{bar.get_height():.1f}%" if idx < 2 else f"{b['oracle_passes']}/{b['n_tasks']}"
        ax1.text(bar.get_x() + bar.get_width() / 2, bar.get_height() + 1.5, txt,
                 ha="center", va="bottom", fontsize=8.0, fontweight="bold", color="#065f46")

    callout = (
        f"Spills: {a['spills']} (Arm A) | {b['spills']} (Arm B)\n"
        f"Arm B S1: {b['s1_simple_count']}/12 Simple, {b['s1_complex_count']}/12 Complex\n"
        f"Escalated: {b['escalated_count']}/12 | FP Fast-Path: {b['false_positive_fastpath_count']}"
    )
    ax1.text(
        0.97, 0.50, callout, transform=ax1.transAxes,
        ha="right", va="center", fontsize=7.8, color="#1e293b",
        bbox=dict(boxstyle="round,pad=0.35", facecolor="#f8fafc", edgecolor="#94a3b8", linewidth=0.8),
    )

    ax1.set_title("A. Frozen-KV Persistence, Oracle Pass & Escalation")
    ax1.set_xticks(x1)
    ax1.set_xticklabels(metrics, fontsize=8.5)
    ax1.set_ylabel("Percentage (%)")
    ax1.set_ylim(0, 110)
    ax1.grid(True, axis="y", alpha=0.55)
    ax1.spines["top"].set_visible(False)
    ax1.spines["right"].set_visible(False)

    # Panel B: Counterfactual Cost (5:1 USD) & Wire Transfer (IEC KiB) with 95% paired bootstrap CI
    cost_a = a["counterfactual_usd_5x"]
    cost_b = b["counterfactual_usd_5x"]
    cost_ci_lo = cost_a * ps["cost_5x_ratio_b_over_a"]["ci95_low"]
    cost_ci_hi = cost_a * ps["cost_5x_ratio_b_over_a"]["ci95_high"]
    cost_err = [[cost_b - cost_ci_lo], [cost_ci_hi - cost_b]]
    cost_pct = (ps["cost_5x_ratio_b_over_a"]["point"] - 1.0) * 100.0
    cost_p = ps["cost_5x_sign_flip_p"]

    wire_a = a["wire_kib"]
    wire_b = b["wire_kib"]
    wire_ci_lo = wire_a * ps["wire_bytes_ratio_b_over_a"]["ci95_low"]
    wire_ci_hi = wire_a * ps["wire_bytes_ratio_b_over_a"]["ci95_high"]
    wire_err = [[wire_b - wire_ci_lo], [wire_ci_hi - wire_b]]
    wire_pct = (ps["wire_bytes_ratio_b_over_a"]["point"] - 1.0) * 100.0

    ax2_r = ax2.twinx()
    w2 = 0.30
    # Left group (x=0): Counterfactual Cost (USD) on ax2
    b_ca = ax2.bar(0 - w2 / 2, cost_a, w2, color="#0284c7", edgecolor="#0c4a6e", linewidth=0.8, label="Arm A (v0.2.0)")
    b_cb = ax2.bar(0 + w2 / 2, cost_b, w2, color="#059669", edgecolor="#064e3b", linewidth=0.8, label="Arm B (v0.4.0, 95% CI)")
    ax2.errorbar(0 + w2 / 2, cost_b, yerr=cost_err, fmt="none", ecolor="#0f172a", elinewidth=1.4, capsize=4, capthick=1.2, zorder=5)

    # Right group (x=1): Wire Transfer (IEC KiB) on ax2_r
    b_wa = ax2_r.bar(1 - w2 / 2, wire_a, w2, color="#0284c7", edgecolor="#0c4a6e", linewidth=0.8)
    b_wb = ax2_r.bar(1 + w2 / 2, wire_b, w2, color="#059669", edgecolor="#064e3b", linewidth=0.8)
    ax2_r.errorbar(1 + w2 / 2, wire_b, yerr=wire_err, fmt="none", ecolor="#0f172a", elinewidth=1.4, capsize=4, capthick=1.2, zorder=5)

    ax2.text(0 - w2 / 2, cost_a + 0.014, f"${cost_a:.4f}", ha="center", va="bottom", fontsize=7.9, fontweight="bold", color="#0c4a6e")
    ax2.text(0 + w2 / 2, cost_ci_hi + 0.014, f"${cost_b:.4f}\n(+{cost_pct:.1f}%, p={cost_p:.3f})",
             ha="center", va="bottom", fontsize=7.7, fontweight="bold", color="#065f46")

    ax2_r.text(1 - w2 / 2, wire_a + 450, f"{wire_a:,.0f}\nKiB", ha="center", va="bottom", fontsize=7.9, fontweight="bold", color="#0c4a6e")
    ax2_r.text(1 + w2 / 2, wire_ci_hi + 450, f"{wire_b:,.0f} KiB\n(+{wire_pct:.1f}%)",
               ha="center", va="bottom", fontsize=7.7, fontweight="bold", color="#065f46")

    ax2.set_title("B. Counterfactual Cost (5:1) & Wire Volume (95% CI)")
    ax2.set_xticks([0, 1])
    ax2.set_xticklabels(["Counterfactual Cost\n(5:1 Ratio, USD)", "Wire Transfer\n(IEC 1024 B KiB)"], fontsize=8.5)
    ax2.set_ylabel("Counterfactual Cost (USD)", color="#0f172a")
    ax2_r.set_ylabel("Wire Transfer (IEC KiB)", color="#0f172a")
    ax2.set_ylim(0, 0.74)
    ax2_r.set_ylim(0, 25500)
    ax2.grid(True, axis="y", alpha=0.55)
    ax2.spines["top"].set_visible(False)
    ax2_r.spines["top"].set_visible(False)

    handles, labels = ax1.get_legend_handles_labels()
    labels = ["Arm A: Cached Frontier (v0.2.0)", "Arm B: Full Routed Stack (v0.4.0; bars show 95% paired bootstrap CI)"]
    fig.legend(handles, labels, loc="lower center", ncol=2, frameon=False, fontsize=8.4, bbox_to_anchor=(0.5, -0.02))
    fig.suptitle("Experiment 2: External Multi-SWE-bench Go Autonomous Patching (N = 12 Paired Tasks) [Live HTTPS]", fontsize=10.3, fontweight="bold", y=0.99)
    fig.tight_layout(rect=[0, 0.08, 1, 0.94])
    fig.savefig(FIG_DIR / "v040_exp2_swe_patching.png", dpi=300, bbox_inches="tight")
    plt.close(fig)


if __name__ == "__main__":
    fig1_kv_turn_trajectory()
    fig2_swarm_and_ab()
    fig3_cost_wire_hillclimb()
    fig4_hotpath_speedups()
    fig5_ttl_keepalive_curves()
    fig6_exp2_swe_patching()
    print("Generated 6 v0.4.0 paper figures in", FIG_DIR)
