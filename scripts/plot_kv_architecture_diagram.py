#!/usr/bin/env python3
"""Render a crisp 300-DPI 2-panel schematic of Aevitern's 7-Layer KV-Cache Architecture."""
from __future__ import annotations

from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import matplotlib.patches as patches

ROOT = Path(__file__).resolve().parent.parent
FIG_DIR = ROOT / "figures"
FIG_DIR.mkdir(parents=True, exist_ok=True)

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "figure.facecolor": "white",
    "axes.facecolor": "white",
})


def box(ax, x, y, w, h, fc, ec, title, sub="", title_color="#0f172a", sub_color="#475569", lw=1.4, r=0.02):
    p = patches.FancyBboxPatch(
        (x, y), w, h,
        boxstyle=f"round,pad=0.01,rounding_size={r}",
        facecolor=fc, edgecolor=ec, linewidth=lw,
    )
    ax.add_patch(p)
    if sub:
        ax.text(x + w / 2, y + h * 0.64, title, ha="center", va="center", fontsize=8.3, fontweight="bold", color=title_color)
        ax.text(x + w / 2, y + h * 0.30, sub, ha="center", va="center", fontsize=7.0, color=sub_color)
    else:
        ax.text(x + w / 2, y + h / 2, title, ha="center", va="center", fontsize=8.3, fontweight="bold", color=title_color)


def main() -> None:
    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(11.2, 4.35), gridspec_kw={"width_ratios": [1.1, 1.15]})
    for ax in (ax1, ax2):
        ax.set_xlim(0, 1)
        ax.set_ylim(0, 1)
        ax.axis("off")

    # ---- Panel A: Frozen Prefix vs 1-Byte Cliff ----
    ax1.text(0.5, 0.96, "A. Byte-Identical Wire Prefix vs. One-Byte Cliff", ha="center", va="top",
             fontsize=9.8, fontweight="bold", color="#0f172a")

    # Top track: Aevitern append-only prefix
    ax1.text(0.02, 0.86, "aevitern (Append-Only, 100% B=128 Block Retention):", fontsize=7.8, fontweight="bold", color="#065f46")
    box(ax1, 0.02, 0.64, 0.21, 0.17, "#ecfdf5", "#059669", "TOOLS", "9+1 Schemas", "#065f46")
    box(ax1, 0.25, 0.64, 0.21, 0.17, "#ecfdf5", "#059669", "SYSTEM", "Frozen Prompt", "#065f46")
    box(ax1, 0.48, 0.64, 0.21, 0.17, "#ecfdf5", "#059669", "MEMORY", "Frozen View", "#065f46")
    box(ax1, 0.71, 0.64, 0.27, 0.17, "#eff6ff", "#0284c7", "LIVE TAIL", "+New Turn Only", "#0369a1")

    # Lock rail
    ax1.plot([0.02, 0.69], [0.59, 0.59], color="#059669", linewidth=2.5)
    ax1.text(0.355, 0.54, "PrefixInvarianceGuard + blake3::Hasher (hash_hdr / feed_blk)",
             ha="center", va="center", fontsize=6.9, fontweight="bold", color="#059669")

    # Formula box
    box(ax1, 0.02, 0.36, 0.96, 0.13, "#f8fafc", "#cbd5e1",
        "Rust: min(P_t, P_{t-1}+O_{t-1}) | SubQ B=128: floor(P_{t-1}/128)*128",
        "Stage 1 --resume: 94.16% overall / 94.33% warm | Stage 2 4M ladder: 99.94%-99.9965% warm",
        "#0f172a", "#334155", lw=1.0, r=0.015)

    # Bottom track: Typical harness 1-byte mutation
    ax1.text(0.02, 0.29, "Typical Harness (Mid-Prefix Mutation / Timestamp / Tool Shuffling):", fontsize=7.8, fontweight="bold", color="#991b1b")
    box(ax1, 0.02, 0.08, 0.21, 0.16, "#ecfdf5", "#059669", "TOOLS", "Cached", "#065f46")
    box(ax1, 0.25, 0.08, 0.21, 0.16, "#fef2f2", "#dc2626", "SYSTEM*", "1 Byte Edited", "#991b1b")
    box(ax1, 0.48, 0.08, 0.21, 0.16, "#fef2f2", "#dc2626", "MEMORY", "CACHE MISS", "#991b1b")
    box(ax1, 0.71, 0.08, 0.27, 0.16, "#fef2f2", "#dc2626", "TAIL", "100% RE-PREFILL", "#991b1b")
    ax1.text(0.61, 0.02, "Single byte change at token k invalidates 100% of blocks [k..T]",
             ha="center", va="center", fontsize=6.9, fontweight="bold", color="#dc2626")

    # ---- Panel B: 7-Layer Invariance Stack ----
    ax2.text(0.5, 0.96, "B. Aevitern Seven-Layer KV-Cache Invariance Stack", ha="center", va="top",
             fontsize=9.8, fontweight="bold", color="#0f172a")

    layers = [
        ("L1  Frozen PromptEnvelope", "PrefixInvarianceGuard + PrefixDriftBlame (kv_cache.rs)", "#ecfdf5", "#059669", "#065f46"),
        ("L2  EpochCoordinator Rollover", "/dream, /mcp reload, /ste stage SwapReady (0% mid-epoch drift)", "#ecfdf5", "#059669", "#065f46"),
        ("L3  Tri-Provider Wire Parity", "OpenAI Responses, Anthropic 4-slot/thinking, Gemini cachedContent", "#eff6ff", "#0284c7", "#0369a1"),
        ("L4  Affinity & Spill Control", "StickyKeyPool (routing hint) + HTTP/1.1 LRU (32) + Keep-Alive", "#eff6ff", "#0284c7", "#0369a1"),
        ("L5  OptChat v2 Shadow Swap", "70% soft-water system1 distill -> 85% 0 ms swap (keep 8 turns)", "#f5f3ff", "#7c3aed", "#5b21b6"),
        ("L6  Lossless --resume Replay", "Exact Turn-0 manifest + tool calls/results from SQLite WAL", "#fffbeb", "#d97706", "#92400e"),
        ("L7  SwarmBoard Tail Piggyback", "Peer notes appended to sibling tool outputs (0 extra turns)", "#f5f3ff", "#7c3aed", "#5b21b6"),
    ]
    y_top = 0.80
    step = 0.122
    for i, (t, s, fc, ec, tc) in enumerate(layers):
        y = y_top - i * step
        box(ax2, 0.02, y, 0.96, 0.098, fc, ec, t, s, tc, "#334155", lw=1.2, r=0.015)

    fig.suptitle(
        "Inside Aevitern's KV-Cache Architecture: From Wire-Level Block Alignment to Endless-Session Continuity",
        fontsize=10.3,
        fontweight="bold",
        y=0.99,
    )
    fig.tight_layout(rect=[0, 0.0, 1, 0.95])
    fig.savefig(FIG_DIR / "kv_cache_7layer_mechanism.png", dpi=300, bbox_inches="tight")
    plt.close(fig)
    print("Generated", FIG_DIR / "kv_cache_7layer_mechanism.png")


if __name__ == "__main__":
    main()
