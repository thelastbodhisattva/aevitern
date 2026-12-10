#!/usr/bin/env python3
"""Render Before-vs-After hot-path speedup, allocation reduction, and footprint chart."""
import json
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import qualia
from qualia import colors

ROOT = Path(__file__).resolve().parent.parent
BEFORE_PATH = ROOT / "results" / "delusional" / "baseline.json"
AFTER_PATH = ROOT / "results" / "delusional" / "after.json"
CEIL_PATH = ROOT / "results" / "delusional" / "ceilings.json"
FIG_DIR = ROOT / "figures"

LABELS = {
    "mcp_bm25_search_256": "MCP BM25 search (256 tools)",
    "optchat_push_200_msgs": "OptChat push (200 msgs)",
    "scrubber_clean_64k": "SecretScrubber clean (64 KB)",
    "sse_frame_1000_events_baseline_drain": "SSE framing (1,000 events)",
    "cas_commit_32x4k_inmem": "LayerFS CAS commit (32x4 KB)",
    "ledger_effect_inmem": "Ledger tool effect (in-mem)",
    "ledger_append_transcript_inmem": "Ledger transcript append",
    "prefix_sha256_16k": "Prefix SHA-256 (16 KB)",
    "ledger_effect_disk_full_fsync": "Ledger commit (WAL fsync)*",
    "tui_frame_layout_120x40": "TUI layout 120x40 (opt-z)**",
}


def main() -> None:
    FIG_DIR.mkdir(parents=True, exist_ok=True)
    before = {r["name"]: r for r in json.loads(BEFORE_PATH.read_text())}
    after = {r["name"]: r for r in json.loads(AFTER_PATH.read_text())}
    ceil = json.loads(CEIL_PATH.read_text())

    keys = [k for k in LABELS if k in before and k in after]
    rows = []
    for k in keys:
        b, a = before[k], after[k]
        spd = b["median_ns"] / max(a["median_ns"], 1.0)
        alloc_red = b["allocs_per_op"] / max(a["allocs_per_op"], 0.001) if b["allocs_per_op"] > 0 else 1.0
        rows.append((LABELS[k], spd, alloc_red, b["median_ns"] / 1000.0, a["median_ns"] / 1000.0))

    # Order top-to-bottom by latency speedup
    rows.sort(key=lambda r: r[1])
    y_labels = [r[0] for r in rows]
    speedups = [r[1] for r in rows]
    alloc_reds = [r[2] for r in rows]

    fig, (ax1, ax2) = plt.subplots(
        1, 2, figsize=(12.2, 5.4), gridspec_kw={"width_ratios": [1.55, 1.0]}, constrained_layout=True
    )

    # Panel A: Horizontal log-scale grouped bars (Latency speedup + Allocation reduction)
    y = np.arange(len(rows))
    h = 0.36
    b_spd = ax1.barh(
        y + h / 2, speedups, height=h, color=colors.theme_orange, label="Latency speedup (median)"
    )
    b_alc = ax1.barh(
        y - h / 2, alloc_reds, height=h, color=colors.theme_green, label="Allocation reduction (allocs/op)"
    )
    ax1.axvline(1.0, color="#666666", linestyle="--", linewidth=1.1, zorder=1)
    ax1.set_xscale("log")
    ax1.set_xlim(0.25, 5500.0)
    ax1.set_yticks(y)
    ax1.set_yticklabels(y_labels, fontsize=8.8)
    ax1.set_xlabel("Improvement Factor vs. v0.1.0 Baseline (log scale, >1x is better)")
    ax1.set_title("Hot-Path Speedup & Allocation Reduction")
    ax1.grid(axis="x", which="major", alpha=0.25)
    ax1.legend(loc="lower right", fontsize=8.2, frameon=True)

    for bar, val in zip(b_spd, speedups):
        ax1.text(
            val * 1.12, bar.get_y() + bar.get_height() / 2,
            f"{val:.1f}x" if val >= 10 else f"{val:.2f}x",
            va="center", ha="left", fontsize=7.6,
        )
    for bar, val in zip(b_alc, alloc_reds):
        lbl = f"{val:,.0f}x" if val >= 100 else (f"{val:.1f}x" if val >= 10 else f"{val:.2f}x")
        ax1.text(
            val * 1.12, bar.get_y() + bar.get_height() / 2,
            lbl,
            va="center", ha="left", fontsize=7.6,
        )

    # Panel B: Footprint Before vs After (% of v0.1.0 baseline, with exact absolute annotations)
    fp_names = ["Stripped Binary\n(Linux x64)", "Cargo.lock\nPackages", "Production\nRust LoC"]
    fp_before_abs = [10.38, 368.0, 8125.0]
    fp_after_abs = [
        ceil["stripped_binary_bytes"] / (1024.0 * 1024.0),
        float(ceil["cargo_lock_packages"]),
        float(ceil["prod_rust_loc"]),
    ]
    fp_before_pct = [100.0, 100.0, 100.0]
    fp_after_pct = [100.0 * a / b for a, b in zip(fp_after_abs, fp_before_abs)]
    fp_before_txt = ["10.38 MiB", "368", "8,125"]
    fp_after_txt = [
        f"{fp_after_abs[0]:.2f} MiB\n(-{100 - fp_after_pct[0]:.1f}%)",
        f"{int(fp_after_abs[1])}\n(-{100 - fp_after_pct[1]:.1f}%)",
        f"{int(fp_after_abs[2]):,}\n(-{100 - fp_after_pct[2]:.1f}%)",
    ]

    x = np.arange(len(fp_names))
    w = 0.34
    gap = 0.04
    bars_b = ax2.bar(x - (w + gap) / 2, fp_before_pct, width=w, color=colors.theme_blue, label="v0.1.0 Before")
    bars_a = ax2.bar(x + (w + gap) / 2, fp_after_pct, width=w, color=colors.theme_orange, label="v0.2.0 After")
    ax2.set_ylim(0, 132)
    ax2.set_xlim(-0.58, len(fp_names) - 0.42)
    ax2.set_xticks(x)
    ax2.set_xticklabels(fp_names, fontsize=9.0)
    ax2.set_ylabel("Size Relative to v0.1.0 Baseline (%)")
    ax2.set_title("Binary, Dependency & Codebase Footprint")
    ax2.grid(axis="y", alpha=0.25)
    ax2.legend(loc="upper right", fontsize=8.0, frameon=True)

    for bar, txt in zip(bars_b, fp_before_txt):
        ax2.text(
            bar.get_x() + bar.get_width() / 2, bar.get_height() + 2.2,
            txt, ha="center", va="bottom", fontsize=7.8,
        )
    for bar, txt in zip(bars_a, fp_after_txt):
        ax2.text(
            bar.get_x() + bar.get_width() / 2 + 0.02, bar.get_height() + 2.2,
            txt, ha="center", va="bottom", fontsize=7.6,
        )

    fig.suptitle("Evitern v0.1.0 vs. v0.2.0: Hot-Path Performance and Release Footprint", fontsize=12.0, fontweight="bold")
    fig.text(
        0.01, -0.025,
        "*WAL synchronous=FULL bounded by 16.4 us raw POSIX 4 KiB fsync floor.   "
        "**ratatui compiled at opt-level='z' (-1.7 MiB binary; 139 us/frame = 7,181 FPS).",
        fontsize=7.6, color="#555555",
    )

    qualia.style(fig)
    svg_path = FIG_DIR / "delusional_before_after.svg"
    png_path = FIG_DIR / "delusional_before_after_inspect.png"
    qualia.save_figure(fig, str(svg_path))
    fig.savefig(str(png_path), dpi=160, bbox_inches="tight")
    plt.close(fig)
    print(f"Saved {svg_path} and {png_path}")


if __name__ == "__main__":
    main()
