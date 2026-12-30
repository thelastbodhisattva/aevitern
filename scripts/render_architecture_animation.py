#!/usr/bin/env python3
"""Render a 4-scene architectural motion-graphics explainer for aevitern v1.2.0.

Outputs:
  - figures/aevitern-architecture.mp4  (1280x720, 60 fps, H.264)
  - figures/aevitern-architecture.gif  (960x540, 20 fps, palettegen/paletteuse)
"""
from __future__ import annotations

import math
import os
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
FIG_DIR = ROOT / "figures"
FIG_DIR.mkdir(parents=True, exist_ok=True)

PREVIEW_DIR = Path(
    os.environ.get(
        "AEVITERN_PREVIEW_DIR",
        r"C:\Users\Samael\.gemini\antigravity-cli\brain\f834e32c-0c96-4260-b831-22c85a57914d\scratch\arch_previews",
    )
)
PREVIEW_DIR.mkdir(parents=True, exist_ok=True)

W, H = 1280, 720
FPS = 60
SCENE_S = 3.6
NUM_SCENES = 4
TOTAL_FRAMES = int(FPS * SCENE_S * NUM_SCENES)  # 864 frames (14.4s)
SCENE_FRAMES = int(FPS * SCENE_S)  # 216 frames

# Studio Dark Palette
BG = (9, 13, 22)
DOT = (24, 34, 54)
CARD = (15, 23, 42)
CARD_ALT = (19, 30, 54)
BORDER = (36, 50, 76)
TEXT = (248, 250, 252)
MUTED = (148, 163, 184)
DIM = (100, 116, 139)

CYAN = (56, 189, 248)
EMERALD = (52, 211, 153)
VIOLET = (167, 139, 250)
AMBER = (251, 191, 36)
ROSE = (251, 113, 133)

STAGE_META = [
    ("01 / 04", "FROZEN KV PREFIX", EMERALD),
    ("02 / 04", "OPTCHAT V2 SHADOW SWAP", VIOLET),
    ("03 / 04", "PARALLEL TOOLS + SWARMBOARD", CYAN),
    ("04 / 04", "SANDBOX + CAS + VERIFIER", AMBER),
]


def load_font(candidates: list[str], size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    for path in candidates:
        if Path(path).exists():
            return ImageFont.truetype(path, size)
    return ImageFont.load_default()


SANS_B = [r"C:\Windows\Fonts\segoeuib.ttf", r"C:\Windows\Fonts\arialbd.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"]
SANS_R = [r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\arial.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]
MONO_B = [r"C:\Windows\Fonts\consolab.ttf", r"C:\Windows\Fonts\CascadiaMono.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"]
MONO_R = [r"C:\Windows\Fonts\CascadiaMono.ttf", r"C:\Windows\Fonts\consola.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]

F_H1 = load_font(SANS_B, 28)
F_H2 = load_font(SANS_B, 20)
F_H3 = load_font(SANS_B, 16)
F_BODY = load_font(SANS_R, 15)
F_SMALL = load_font(SANS_R, 13)
F_MONO_B = load_font(MONO_B, 15)
F_MONO = load_font(MONO_R, 14)
F_MONO_SM = load_font(MONO_R, 12)
F_BIG_NUM = load_font(MONO_B, 34)


def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return max(lo, min(hi, v))


def ease_out_cubic(t: float) -> float:
    t = clamp(t)
    return 1.0 - (1.0 - t) ** 3


def ease_in_out(t: float) -> float:
    t = clamp(t)
    return 3 * t * t - 2 * t * t * t


def blend(c1: tuple[int, int, int], c2: tuple[int, int, int], a: float) -> tuple[int, int, int]:
    a = clamp(a)
    return (
        int(c1[0] + (c2[0] - c1[0]) * a),
        int(c1[1] + (c2[1] - c1[1]) * a),
        int(c1[2] + (c2[2] - c1[2]) * a),
    )


def make_base_bg() -> Image.Image:
    img = Image.new("RGB", (W, H), BG)
    d = ImageDraw.Draw(img)
    for y in range(24, H, 28):
        for x in range(24, W, 28):
            d.point((x, y), fill=DOT)
    # Subtle top bar separator & bottom rail separator
    d.line([(0, 68), (W, 68)], fill=BORDER, width=1)
    d.line([(0, H - 56), (W, H - 56)], fill=BORDER, width=1)
    return img


BASE_BG = make_base_bg()


def rrect(d: ImageDraw.ImageDraw, xy: tuple[int, int, int, int], r: int, fill, outline=None, width: int = 2) -> None:
    d.rounded_rectangle(xy, radius=r, fill=fill, outline=outline, width=width)


def draw_badge(d: ImageDraw.ImageDraw, x: int, y: int, label: str, accent: tuple[int, int, int], font=F_MONO_SM) -> int:
    bb = d.textbbox((0, 0), label, font=font)
    tw, th = bb[2] - bb[0], bb[3] - bb[1]
    px, py = 10, 5
    bw, bh = tw + px * 2, th + py * 2
    rrect(d, (x, y, x + bw, y + bh), 6, fill=blend(BG, accent, 0.16), outline=blend(BG, accent, 0.65), width=1)
    d.text((x + px, y + py - 1), label, font=font, fill=accent)
    return bw


def draw_packet(d: ImageDraw.ImageDraw, p0: tuple[float, float], p1: tuple[float, float], t: float, color: tuple[int, int, int], radius: int = 5) -> None:
    t = t % 1.0
    x = p0[0] + (p1[0] - p0[0]) * t
    y = p0[1] + (p1[1] - p0[1]) * t
    # Glow ring
    d.ellipse((x - radius - 4, y - radius - 4, x + radius + 4, y + radius + 4), fill=blend(BG, color, 0.28))
    d.ellipse((x - radius, y - radius, x + radius, y + radius), fill=color)


def draw_arrow(d: ImageDraw.ImageDraw, p0: tuple[int, int], p1: tuple[int, int], color: tuple[int, int, int], width: int = 2) -> None:
    d.line([p0, p1], fill=color, width=width)
    dx, dy = p1[0] - p0[0], p1[1] - p0[1]
    ang = math.atan2(dy, dx)
    hl = 9
    a1 = ang + math.pi * 0.82
    a2 = ang - math.pi * 0.82
    d.polygon([p1, (p1[0] + hl * math.cos(a1), p1[1] + hl * math.sin(a1)), (p1[0] + hl * math.cos(a2), p1[1] + hl * math.sin(a2))], fill=color)


def draw_chrome(d: ImageDraw.ImageDraw, scene_idx: int, local_t: float) -> None:
    # Header
    d.text((36, 18), "aevitern", font=F_H1, fill=TEXT)
    draw_badge(d, 162, 22, "v1.2.0", CYAN, font=F_MONO_SM)

    num, title, accent = STAGE_META[scene_idx]
    draw_badge(d, 250, 22, f"{num}  {title}", accent, font=F_MONO_SM)

    right_lbl = "5.01 MiB static  |  26,996 prod LoC  |  25/25 TLC verified"
    bb = d.textbbox((0, 0), right_lbl, font=F_MONO_SM)
    d.text((W - 36 - (bb[2] - bb[0]), 27), right_lbl, font=F_MONO_SM, fill=MUTED)

    # Bottom 4-stage timeline rail
    rail_y = H - 36
    seg_w = (W - 72 - 36) // 4
    for i, (snum, stitle, sacc) in enumerate(STAGE_META):
        sx = 36 + i * (seg_w + 12)
        rrect(d, (sx, rail_y, sx + seg_w, rail_y + 8), 4, fill=CARD_ALT, outline=None, width=0)
        if i < scene_idx:
            rrect(d, (sx, rail_y, sx + seg_w, rail_y + 8), 4, fill=blend(BG, sacc, 0.55), outline=None, width=0)
        elif i == scene_idx:
            fw = max(8, int(seg_w * clamp(local_t)))
            rrect(d, (sx, rail_y, sx + fw, rail_y + 8), 4, fill=sacc, outline=None, width=0)
        lbl_col = TEXT if i == scene_idx else DIM
        d.text((sx, rail_y - 18), f"{snum.split('/')[0].strip()}. {stitle}", font=F_MONO_SM, fill=lbl_col)


def draw_scene_1(d: ImageDraw.ImageDraw, t: float) -> None:
    """Scene 1: Frozen Prefix & 100% B=128 KV Reuse across Tri-Provider Transport."""
    enter = ease_out_cubic(t / 0.28)
    d.text((40, 88), "Byte-Identical Frozen Prefix  ->  99.94%-100.00% Warm KV Reuse", font=F_H2, fill=TEXT)
    d.text((40, 118), "PrefixInvarianceGuard locks [Tools][System][Frozen Memory] across turns and --resume restarts.", font=F_BODY, fill=MUTED)

    # Main wire prompt container
    px, py, pw, ph = 40, 162, 740, 210
    rrect(d, (px, py, px + pw, py + ph), 12, fill=CARD, outline=blend(BORDER, EMERALD, 0.55), width=2)
    d.text((px + 18, py + 14), "WIRE PROMPT PREFIX  (PrefixInvarianceGuard + blake3::Hasher)", font=F_MONO_SM, fill=EMERALD)

    # 3 locked prefix blocks + 1 growing tail block
    blocks = [
        ("TOOLS", "9+1 Schemas", EMERALD, 145),
        ("SYSTEM", "Frozen Prompt", EMERALD, 155),
        ("MEMORY", "Frozen View", EMERALD, 155),
        ("LIVE TAIL", f"Turn +{1 + int(t * 24)} Appended", CYAN, 205),
    ]
    bx = px + 18
    by = py + 48
    for idx, (title, sub, col, bw) in enumerate(blocks):
        slide = ease_out_cubic((t - idx * 0.06) / 0.22)
        oy = int((1.0 - slide) * 24)
        fill_c = blend(CARD_ALT, col, 0.14 if idx < 3 else 0.18)
        rrect(d, (bx, by + oy, bx + bw, by + oy + 112), 8, fill=fill_c, outline=col, width=2)
        d.text((bx + 12, by + oy + 14), title, font=F_MONO_B, fill=col)
        d.text((bx + 12, by + oy + 40), sub, font=F_SMALL, fill=TEXT)
        tag = "LOCKED B=128" if idx < 3 else "APPEND-ONLY"
        draw_badge(d, bx + 12, by + oy + 72, tag, col, font=F_MONO_SM)
        bx += bw + 14

    # Frozen rail bar under first 3 blocks
    rail_w = int(483 * enter)
    rrect(d, (px + 18, py + 176, px + 18 + rail_w, py + 190), 4, fill=blend(BG, EMERALD, 0.35), outline=EMERALD, width=1)
    if enter > 0.5:
        d.text((px + 26, py + 176), "100% B=128 KV BLOCK RETENTION ACROSS --resume", font=F_MONO_SM, fill=EMERALD)

    # Tri-provider cards on the right
    providers = [
        ("OpenAI / Responses", "prompt_cache_key + encrypted_content", CYAN, 162),
        ("Anthropic Messages", "4-slot cache_control + 1h TTL + thinking", VIOLET, 266),
        ("Native Gemini", "cachedContent + thoughtSignature", AMBER, 370),
    ]
    for i, (pname, psub, pcol, card_y) in enumerate(providers):
        rrect(d, (860, card_y, 1240, card_y + 84), 10, fill=CARD, outline=blend(BORDER, pcol, 0.65), width=2)
        d.text((878, card_y + 14), pname, font=F_H3, fill=TEXT)
        d.text((878, card_y + 42), psub, font=F_MONO_SM, fill=MUTED)
        draw_arrow(d, (782, 266), (858, card_y + 42), blend(BORDER, pcol, 0.7), width=2)
        draw_packet(d, (784, 266), (856, card_y + 42), t * 2.2 + i * 0.33, pcol, radius=5)

    # Bottom metrics card (verified subq-savant-1.5 telemetry)
    rrect(d, (40, 404, 780, 620), 12, fill=CARD, outline=BORDER, width=2)
    d.text((60, 420), "STAGE 2: 4M SCALING LADDER  (subq-savant-1.5, 1 cold + 3 warm/tier)", font=F_MONO_SM, fill=CYAN)

    kv_val = 99.94 + (99.9965 - 99.94) * ease_in_out((t - 0.15) / 0.65)
    ttft_x = 2.31 + (10.93 - 2.31) * ease_in_out((t - 0.15) / 0.65)
    ctx_m = 0.24 + (3.64 - 0.24) * ease_in_out((t - 0.15) / 0.65)

    stats = [
        (f"{kv_val:.2f}%", "4M Ladder Warm KV", EMERALD, 60),
        (f"{ttft_x:.2f}x", "TTFT Speedup @ 3.64M", CYAN, 290),
        (f"{ctx_m:.2f}M", "Live Prompt Tokens", VIOLET, 535),
    ]
    for big, cap, col, sx in stats:
        d.text((sx, 456), big, font=F_BIG_NUM, fill=col)
        d.text((sx, 502), cap, font=F_SMALL, fill=MUTED)

    # Progress bar for KV meter
    bar_x, bar_y, bar_w = 60, 544, 680
    rrect(d, (bar_x, bar_y, bar_x + bar_w, bar_y + 16), 8, fill=CARD_ALT, outline=BORDER, width=1)
    rrect(d, (bar_x, bar_y, bar_x + int(bar_w * (kv_val / 100.0)), bar_y + 16), 8, fill=EMERALD, outline=None, width=0)
    d.text((60, 574), "Stage 1 --resume: 94.16% overall / 94.33% warm (10/10 oracle, 126.89s)", font=F_MONO_SM, fill=TEXT)

    # Right bottom callout
    rrect(d, (860, 476, 1240, 620), 12, fill=CARD, outline=blend(BORDER, EMERALD, 0.5), width=2)
    d.text((878, 494), "Why 0 Prefix Drift Matters", font=F_H3, fill=EMERALD)
    d.text((878, 524), "Every warm turn reuses 100% of", font=F_SMALL, fill=TEXT)
    d.text((878, 544), "prior 128-token KV blocks, even", font=F_SMALL, fill=TEXT)
    d.text((878, 564), "across headless --resume restarts.", font=F_SMALL, fill=TEXT)
    draw_badge(d, 878, 588, "67.49%-68.99% KV COST SAVINGS", EMERALD, font=F_MONO_SM)


def draw_scene_2(d: ImageDraw.ImageDraw, t: float) -> None:
    """Scene 2: OptChat v2 Non-Blocking Shadow Sawtooth + recall_history."""
    d.text((40, 88), "OptChat v2: Non-Blocking Shadow Compaction & Lossless Recall", font=F_H2, fill=TEXT)
    d.text((40, 118), "Distills old turns off the critical path at 70% context; swaps in 0 ms at 85% with 0% mid-epoch KV drift.", font=F_BODY, fill=MUTED)

    # Timeline phases inside scene 2:
    # 0.00-0.35: Context fills 50% -> 72% (triggers shadow worker)
    # 0.35-0.72: Shadow worker distills in background while live turns continue -> 85%
    # 0.72-1.00: 0ms atomic swap -> context drops to 28%, live tail preserved verbatim
    swapped = t >= 0.72
    if t < 0.35:
        fill_pct = 0.50 + 0.22 * ease_out_cubic(t / 0.35)
        state_lbl, state_col = "FILLING -> 70% SOFT WATER", CYAN
    elif t < 0.72:
        fill_pct = 0.72 + 0.13 * ((t - 0.35) / 0.37)
        state_lbl, state_col = "OPTCHAT:SHADOW  (0% KV DRIFT)", VIOLET
    else:
        swap_p = ease_out_cubic((t - 0.72) / 0.18)
        fill_pct = 0.85 - 0.55 * swap_p
        state_lbl, state_col = "0 ms ATOMIC EPOCH SWAP COMPLETE", EMERALD

    # Top Hot Track card
    rrect(d, (40, 162, 1240, 326), 12, fill=CARD, outline=blend(BORDER, state_col, 0.7), width=2)
    d.text((62, 178), "HOT EPOCH TRACK  (Main Coordinator Turn Loop)", font=F_MONO_SM, fill=TEXT)
    draw_badge(d, 900, 174, state_lbl, state_col, font=F_MONO_SM)

    # Context bar with 70% and 85% markers
    bx, by, bw, bh = 62, 224, 1156, 38
    rrect(d, (bx, by, bx + bw, by + bh), 8, fill=CARD_ALT, outline=BORDER, width=1)
    bar_col = EMERALD if swapped else (VIOLET if t >= 0.35 else CYAN)
    rrect(d, (bx, by, bx + int(bw * fill_pct), by + bh), 8, fill=bar_col, outline=None, width=0)

    # Watermarks
    x70 = bx + int(bw * 0.70)
    x85 = bx + int(bw * 0.85)
    d.line([(x70, by - 10), (x70, by + bh + 10)], fill=AMBER, width=2)
    d.text((x70 - 42, by + bh + 14), "70% soft", font=F_MONO_SM, fill=AMBER)
    d.line([(x85, by - 10), (x85, by + bh + 10)], fill=ROSE, width=2)
    d.text((x85 - 42, by + bh + 14), "85% high", font=F_MONO_SM, fill=ROSE)

    d.text((bx + 12, by + 10), f"Active Context: {int(fill_pct * 100)}%   |   Live Tail Preserved Verbatim (8 Recent Turns)", font=F_MONO_B, fill=BG if fill_pct > 0.32 else TEXT)

    # Bottom Left: Shadow Worker Card
    sh_active = 0.30 <= t < 0.76
    rrect(d, (40, 366, 610, 616), 12, fill=CARD, outline=VIOLET if sh_active else BORDER, width=2)
    d.text((62, 384), "SHADOW WORKER  (roles.system1 -> worker)", font=F_MONO_SM, fill=VIOLET)
    d.text((62, 412), "ShadowCompactionFsm + /dream Consolidation", font=F_H3, fill=TEXT)
    d.text((62, 444), "1. Forks older turns off critical path at 70%.", font=F_SMALL, fill=MUTED)
    d.text((62, 468), "2. Distills CAS-anchored summary (0 truncation).", font=F_SMALL, fill=MUTED)
    d.text((62, 492), "3. Stages MemoryEpochState::SwapReady.", font=F_SMALL, fill=MUTED)
    d.text((62, 516), "4. Hot KV prefix stays 100% immutable until swap.", font=F_SMALL, fill=MUTED)

    # Animated shadow progress bar
    sh_p = clamp((t - 0.32) / 0.38)
    rrect(d, (62, 556, 580, 574), 6, fill=CARD_ALT, outline=BORDER, width=1)
    if sh_p > 0:
        rrect(d, (62, 556, 62 + int(518 * sh_p), 574), 6, fill=VIOLET if not swapped else EMERALD, outline=None, width=0)
    d.text((62, 584), f"Background distillation: {int(sh_p * 100)}%", font=F_MONO_SM, fill=VIOLET if not swapped else EMERALD)

    # Animated packets from Hot Track -> Shadow Worker -> Swap Back
    draw_arrow(d, (320, 326), (320, 364), VIOLET, width=2)
    if t >= 0.28 and t < 0.72:
        draw_packet(d, (320, 328), (320, 362), t * 3.0, VIOLET, radius=5)
    if swapped:
        draw_arrow(d, (460, 364), (460, 326), EMERALD, width=2)
        draw_packet(d, (460, 362), (460, 328), t * 3.0, EMERALD, radius=5)

    # Bottom Right: SQLite Lossless Recall Card
    rrect(d, (660, 366, 1240, 616), 12, fill=CARD, outline=blend(BORDER, CYAN, 0.7), width=2)
    d.text((682, 384), "LOSSLESS ARCHIVE  (SQLite WAL + recall_history)", font=F_MONO_SM, fill=CYAN)
    d.text((682, 412), "Zero Information Ever Lost on Compaction", font=F_H3, fill=TEXT)
    d.text((682, 444), "- Full transcript archived in SQLite WAL before swap.", font=F_SMALL, fill=MUTED)
    d.text((682, 468), "- Read-only recall_history tool zooms any turn range.", font=F_SMALL, fill=MUTED)
    d.text((682, 492), "- SecretScrubber sanitizes recalled slices automatically.", font=F_SMALL, fill=MUTED)
    d.text((682, 516), "- Tier-1 deterministic folding fallback when offline.", font=F_SMALL, fill=MUTED)
    draw_badge(d, 682, 560, "tools.recall_history(query, id_range)", CYAN, font=F_MONO_SM)
    draw_arrow(d, (950, 364), (950, 326), CYAN, width=2)
    draw_packet(d, (950, 362), (950, 328), t * 2.1, CYAN, radius=5)


def draw_scene_3(d: ImageDraw.ImageDraw, t: float) -> None:
    """Scene 3: 9+1 Native Parallel Wire Tools, Lazy QuickJS CodeMode & SwarmBoard."""
    d.text((40, 88), "Unified SessionEngine: 9+1 Parallel Tools, CodeMode & SwarmBoard", font=F_H2, fill=TEXT)
    d.text((40, 118), "Parallel Rust host primitives shared across native wire tools, lazy QuickJS workers, and swarm peers.", font=F_BODY, fill=MUTED)

    # Left: SessionEngine Hub
    rrect(d, (40, 250, 270, 500), 12, fill=CARD, outline=CYAN, width=2)
    d.text((60, 270), "SessionEngine", font=F_H2, fill=CYAN)
    d.text((60, 304), "Unified Turn Loop", font=F_MONO_SM, fill=TEXT)
    d.text((60, 336), "- TUI / CLI / ACP", font=F_SMALL, fill=MUTED)
    d.text((60, 360), "- Daemon / Attach", font=F_SMALL, fill=MUTED)
    d.text((60, 384), "- 15s grace deadline", font=F_SMALL, fill=MUTED)
    d.text((60, 408), "- Zero-alloc glob", font=F_SMALL, fill=EMERALD)
    d.text((60, 432), "  (12.95x faster)", font=F_MONO_SM, fill=EMERALD)
    draw_badge(d, 60, 460, "ONE RUST ENGINE", CYAN, font=F_MONO_SM)

    # Middle Top: 9+1 Native Wire Tools
    rrect(d, (350, 162, 820, 382), 12, fill=CARD, outline=blend(BORDER, CYAN, 0.7), width=2)
    d.text((370, 178), "9+1 NATIVE PARALLEL WIRE TOOLS", font=F_MONO_SM, fill=CYAN)
    tools = [
        ("tx_patch v2", "Atomic multi-file + CRLF", EMERALD),
        ("lsp 3.17", "7 langs incl. Blood", CYAN),
        ("read_files", "Batch confined + scrub", CYAN),
        ("grep / glob", "regex-lite + 12.95x glob", EMERALD),
        ("repo_map", "SQLite symbol graph", VIOLET),
        ("run_cmd / mcp", "Sandbox + Streamable HTTP", AMBER),
    ]
    for i, (tn, ts, tc) in enumerate(tools):
        col_i = i % 2
        row_i = i // 2
        tx = 370 + col_i * 222
        ty = 212 + row_i * 52
        rrect(d, (tx, ty, tx + 210, ty + 42), 6, fill=CARD_ALT, outline=blend(BORDER, tc, 0.6), width=1)
        d.text((tx + 10, ty + 5), tn, font=F_MONO_B, fill=tc)
        d.text((tx + 10, ty + 23), ts, font=F_MONO_SM, fill=MUTED)

    # Middle Bottom: Lazy QuickJS CodeMode
    rrect(d, (350, 404, 820, 616), 12, fill=CARD, outline=blend(BORDER, AMBER, 0.65), width=2)
    d.text((370, 420), "LAZY QUICKJS CODEMODE  (OnceLock, rquickjs 0.15.0)", font=F_MONO_SM, fill=AMBER)
    d.text((370, 448), "Batch multi-file analysis & edits in one sandboxed JS turn", font=F_SMALL, fill=TEXT)
    rrect(d, (370, 478, 800, 566), 8, fill=BG, outline=BORDER, width=1)
    d.text((384, 490), "const hits = await tools.grep('STAGE_A_CACHE');", font=F_MONO_SM, fill=CYAN)
    d.text((384, 512), "await tools.tx_patch([{ op: 'modify', ... }]);", font=F_MONO_SM, fill=EMERALD)
    d.text((384, 534), "tools.swarm_note('contract', 'keep sig exact');", font=F_MONO_SM, fill=VIOLET)
    draw_badge(d, 370, 578, "OPT-OUT VIA --no-default-features", AMBER, font=F_MONO_SM)

    # Right: Swarm Workers + SwarmBoard
    rrect(d, (880, 162, 1240, 616), 12, fill=CARD, outline=blend(BORDER, VIOLET, 0.75), width=2)
    d.text((900, 178), "BRANCH_AND_FOLD SWARM", font=F_MONO_SM, fill=VIOLET)
    for w_i in range(3):
        wy = 214 + w_i * 78
        rrect(d, (900, wy, 1220, wy + 64), 8, fill=CARD_ALT, outline=blend(BORDER, VIOLET, 0.6), width=1)
        d.text((916, wy + 10), f"Worker {w_i + 1}  (isolated slice)", font=F_MONO_B, fill=TEXT)
        d.text((916, wy + 34), "System-1 + CodeMode · 0 spills", font=F_MONO_SM, fill=MUTED)

    # SwarmBoard Box
    rrect(d, (900, 466, 1220, 594), 8, fill=blend(BG, VIOLET, 0.16), outline=VIOLET, width=2)
    d.text((916, 480), "SwarmBoard Peer Blackboard", font=F_H3, fill=VIOLET)
    d.text((916, 508), "<= 32 scrubbed 240B notes/wave", font=F_MONO_SM, fill=TEXT)
    d.text((916, 530), "Piggybacks unread notes onto", font=F_SMALL, fill=MUTED)
    d.text((916, 548), "sibling tool results (0 extra turns).", font=F_SMALL, fill=MUTED)
    draw_badge(d, 916, 566, "0% KV DRIFT  |  10/10 ORACLE", EMERALD, font=F_MONO_SM)

    # Animated connections from SessionEngine
    draw_arrow(d, (272, 330), (348, 272), CYAN, width=2)
    draw_arrow(d, (272, 410), (348, 506), AMBER, width=2)
    draw_arrow(d, (822, 272), (878, 272), VIOLET, width=2)
    draw_arrow(d, (822, 510), (878, 510), VIOLET, width=2)
    draw_packet(d, (274, 330), (346, 272), t * 2.4, CYAN, radius=5)
    draw_packet(d, (274, 410), (346, 506), t * 2.4 + 0.5, AMBER, radius=5)
    draw_packet(d, (824, 272), (876, 272), t * 2.4 + 0.25, VIOLET, radius=5)
    draw_packet(d, (824, 510), (876, 510), t * 2.4 + 0.75, VIOLET, radius=5)


def draw_scene_4(d: ImageDraw.ImageDraw, t: float) -> None:
    """Scene 4: OS Sandbox, SQLite WAL + BLAKE3 CAS, Two-Stage Verifier & Formal TLC."""
    d.text((40, 88), "Safe-by-Default Sandbox, Crash-Durable CAS & Formal Verification", font=F_H2, fill=TEXT)
    d.text((40, 118), "Every write passes OS confinement, BLAKE3 CAS journaling, sound Stage-A caching, and TLA+ invariants.", font=F_BODY, fill=MUTED)

    # 3 Horizontal Pipeline Stages
    cols = [
        (40, "1. OS SANDBOX & AIR-GAP", AMBER, [
            "ApprovalMode::WorkspaceWrite",
            ".env / .ssh / .git read+write deny",
            "Linux Landlock + seccomp BPF",
            "macOS Seatbelt / Win Job Objects",
            "--hermetic zero-egress air-gap",
            "5-layer security audit (24 fixes)",
        ], "FAIL-CLOSED BY DEFAULT"),
        (454, "2. SQLITE WAL + BLAKE3 CAS", CYAN, [
            "Single-commit WAL (FULL sync)",
            "BLAKE3 snapshots + tombstones",
            "Ctrl-Z undo (incl. commit #1)",
            "Session-scoped rewind (8.83x)",
            "Incremental auto-vacuum + 0o600",
            "Lossless --resume & /fork",
        ], "CRASH-DURABLE LEDGER"),
        (868, "3. TWO-STAGE VERIFIER", EMERALD, [
            "STAGE_A_CACHE (32-entry sound)",
            "Keyed on (repo, HEAD, tree, cmd)",
            "Incremental Rust/Go/Py/TS/Blood",
            "TOCTOU hash drift detection",
            "Stage-B invariant & property review",
            "0 false approvals",
        ], "VERIFIED PASS"),
    ]

    for idx, (cx, title, col, items, badge_txt) in enumerate(cols):
        active = t >= idx * 0.22
        rrect(d, (cx, 166, cx + 372, 466), 12, fill=CARD, outline=col if active else BORDER, width=2)
        d.text((cx + 20, 184), title, font=F_MONO_B, fill=col)
        for j, line in enumerate(items):
            d.text((cx + 20, 224 + j * 30), f"- {line}", font=F_SMALL, fill=TEXT if active else MUTED)
        draw_badge(d, cx + 20, 420, badge_txt, col, font=F_MONO_SM)

    # Arrows + animated packets between stages
    draw_arrow(d, (414, 316), (452, 316), CYAN, width=2)
    draw_arrow(d, (828, 316), (866, 316), EMERALD, width=2)
    draw_packet(d, (416, 316), (450, 316), t * 2.5, CYAN, radius=5)
    draw_packet(d, (830, 316), (864, 316), t * 2.5 + 0.4, EMERALD, radius=5)

    # Bottom Formal Proof & Verification Banner
    rrect(d, (40, 496, 1240, 624), 12, fill=blend(CARD, EMERALD, 0.08), outline=EMERALD, width=2)
    d.text((64, 514), "MATHEMATICALLY & EMPIRICALLY VERIFIED  (v1.2.0)", font=F_MONO_B, fill=EMERALD)

    proofs = [
        ("19 Specs / 25 Runs", "570,729 TLC states, 0 violations", EMERALD, 64),
        ("239 / 239 Tests", "0 clippy warnings, 0 double locks", CYAN, 380),
        ("8.67 ms Cold-Start", "5.01 MiB static binary, 26,996 LoC", VIOLET, 700),
        ("10 / 10 Oracle", "0 spills up to 3.64M live tokens", AMBER, 1005),
    ]
    for big, sub, col, px in proofs:
        d.text((px, 548), big, font=F_H3, fill=col)
        d.text((px, 578), sub, font=F_MONO_SM, fill=MUTED)


SCENE_FNS = [draw_scene_1, draw_scene_2, draw_scene_3, draw_scene_4]


def render_frame(frame_idx: int) -> Image.Image:
    scene_idx = min(NUM_SCENES - 1, frame_idx // SCENE_FRAMES)
    local_idx = frame_idx % SCENE_FRAMES
    local_t = local_idx / float(SCENE_FRAMES)

    img = BASE_BG.copy()
    d = ImageDraw.Draw(img)
    draw_chrome(d, scene_idx, local_t)
    SCENE_FNS[scene_idx](d, local_t)

    # Smooth cross-fade in/out at scene boundaries (12 frames = 0.2s)
    fade_f = 12
    if local_idx < fade_f:
        alpha = local_idx / float(fade_f)
        img = Image.blend(BASE_BG, img, alpha)
    elif local_idx > SCENE_FRAMES - fade_f:
        alpha = (SCENE_FRAMES - local_idx) / float(fade_f)
        img = Image.blend(BASE_BG, img, alpha)
    return img


def find_ffmpeg() -> str:
    for cand in [r"C:\ffmpeg\bin\ffmpeg.exe", shutil.which("ffmpeg") or ""]:
        if cand and Path(cand).exists():
            return cand
    raise RuntimeError("ffmpeg not found on PATH or C:\\ffmpeg\\bin\\ffmpeg.exe")


def main() -> None:
    ffmpeg = find_ffmpeg()
    mp4_path = FIG_DIR / "aevitern-architecture.mp4"
    gif_path = FIG_DIR / "aevitern-architecture.gif"
    pal_path = PREVIEW_DIR / "palette.png"

    cmd = [
        ffmpeg, "-y", "-loglevel", "error",
        "-f", "rawvideo", "-vcodec", "rawvideo",
        "-pix_fmt", "rgb24", "-s", f"{W}x{H}", "-r", str(FPS),
        "-i", "-",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20",
        "-preset", "medium", "-movflags", "+faststart",
        str(mp4_path),
    ]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE)
    assert proc.stdin is not None

    preview_frames = {int((i + 0.58) * SCENE_FRAMES): i + 1 for i in range(NUM_SCENES)}
    for f in range(TOTAL_FRAMES):
        im = render_frame(f)
        if f in preview_frames:
            im.save(PREVIEW_DIR / f"frame_s{preview_frames[f]}.png")
        proc.stdin.write(im.tobytes())

    proc.stdin.close()
    rc = proc.wait()
    if rc != 0:
        raise RuntimeError(f"ffmpeg mp4 encode failed with rc={rc}")

    # 2-pass palettegen + paletteuse GIF (880x495, 16fps, compact for GitHub README)
    vf = "fps=16,scale=880:-1:flags=lanczos"
    subprocess.run(
        [ffmpeg, "-y", "-loglevel", "error", "-i", str(mp4_path), "-vf", f"{vf},palettegen=max_colors=96:stats_mode=diff", str(pal_path)],
        check=True,
    )
    subprocess.run(
        [ffmpeg, "-y", "-loglevel", "error", "-i", str(mp4_path), "-i", str(pal_path),
         "-lavfi", f"{vf} [x]; [x][1:v] paletteuse=dither=bayer:bayer_scale=3", str(gif_path)],
        check=True,
    )

    print(f"MP4: {mp4_path} ({mp4_path.stat().st_size:,} B)")
    print(f"GIF: {gif_path} ({gif_path.stat().st_size:,} B)")
    print(f"Previews: {PREVIEW_DIR}")


if __name__ == "__main__":
    main()
