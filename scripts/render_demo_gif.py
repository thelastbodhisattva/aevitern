#!/usr/bin/env python3
"""Render a crisp, genuine terminal demo GIF of aevitern in action.

Combines real `evitern` CLI stdout (`--version`, `codemode`) with real
Ratatui `render_hud` frames dumped by `cargo run --example record_demo_frames`.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
OUT_GIF = ROOT / "figures" / "aevitern-demo.gif"
FRAMES_JSON = ROOT / "target" / "demo_frames.json"
SCRATCH_DIR = Path(
    r"C:\Users\Samael\.gemini\antigravity-cli\brain\f834e32c-0c96-4260-b831-22c85a57914d\scratch"
)

COLS, ROWS = 128, 30
CELL_W, CELL_H = 8, 17
PAD_X, PAD_TOP, PAD_BOT = 16, 38, 14
IMG_W = COLS * CELL_W + PAD_X * 2
IMG_H = ROWS * CELL_H + PAD_TOP + PAD_BOT

BG_WIN = (15, 23, 42)        # #0f172a
BG_BAR = (30, 41, 59)        # #1e293b
BORDER_WIN = (51, 65, 85)    # #334155
TITLE_FG = (148, 163, 184)   # #94a3b8

PALETTE = {
    "reset": (226, 232, 240),      # #e2e8f0
    "black": (15, 23, 42),         # #0f172a
    "red": (248, 113, 113),        # #f87171
    "green": (74, 222, 128),       # #4ade80
    "yellow": (250, 204, 21),      # #facc15
    "blue": (96, 165, 250),        # #60a5fa
    "magenta": (192, 132, 252),    # #c084fc
    "cyan": (56, 189, 248),        # #38bdf8
    "gray": (148, 163, 184),       # #94a3b8
    "dark_gray": (100, 116, 139),  # #64748b
    "white": (248, 250, 252),      # #f8fafc
}

BOX_CHARS = set("─│┌┐└┘├┤┬┴┼═║╔╗╚╝")
SPARK_LEVELS = {
    "▁": 1, "▂": 2, "▃": 3, "▄": 4, "▅": 5, "▆": 6, "▇": 7, "█": 8,
}


def load_font(bold: bool = False) -> ImageFont.FreeTypeFont:
    candidates = (
        [r"C:\Windows\Fonts\consolab.ttf", r"C:\Windows\Fonts\CascadiaMono.ttf"]
        if bold
        else [r"C:\Windows\Fonts\CascadiaMono.ttf", r"C:\Windows\Fonts\consola.ttf"]
    )
    for path in candidates:
        if os.path.exists(path):
            return ImageFont.truetype(path, 13)
    return ImageFont.load_default()


def resolve_color(name: str, is_bg: bool) -> tuple[int, int, int]:
    if name == "reset":
        return BG_WIN if is_bg else PALETTE["reset"]
    if name.startswith("#") and len(name) == 7:
        return (int(name[1:3], 16), int(name[3:5], 16), int(name[5:7], 16))
    return PALETTE.get(name, BG_WIN if is_bg else PALETTE["reset"])


def draw_box_char(draw: ImageDraw.ImageDraw, ch: str, x: int, y: int, fg: tuple[int, int, int]) -> None:
    cx = x + CELL_W // 2
    cy = y + CELL_H // 2
    x1, y1 = x + CELL_W - 1, y + CELL_H - 1
    if ch in ("─", "═"):
        draw.line([(x, cy), (x1, cy)], fill=fg, width=1)
    elif ch in ("│", "║"):
        draw.line([(cx, y), (cx, y1)], fill=fg, width=1)
    elif ch in ("┌", "╔"):
        draw.line([(cx, cy), (x1, cy)], fill=fg, width=1)
        draw.line([(cx, cy), (cx, y1)], fill=fg, width=1)
    elif ch in ("┐", "╗"):
        draw.line([(x, cy), (cx, cy)], fill=fg, width=1)
        draw.line([(cx, cy), (cx, y1)], fill=fg, width=1)
    elif ch in ("└", "╚"):
        draw.line([(cx, y), (cx, cy)], fill=fg, width=1)
        draw.line([(cx, cy), (x1, cy)], fill=fg, width=1)
    elif ch in ("┘", "╝"):
        draw.line([(cx, y), (cx, cy)], fill=fg, width=1)
        draw.line([(x, cy), (cx, cy)], fill=fg, width=1)
    elif ch == "├":
        draw.line([(cx, y), (cx, y1)], fill=fg, width=1)
        draw.line([(cx, cy), (x1, cy)], fill=fg, width=1)
    elif ch == "┤":
        draw.line([(cx, y), (cx, y1)], fill=fg, width=1)
        draw.line([(x, cy), (cx, cy)], fill=fg, width=1)
    elif ch == "┬":
        draw.line([(x, cy), (x1, cy)], fill=fg, width=1)
        draw.line([(cx, cy), (cx, y1)], fill=fg, width=1)
    elif ch == "┴":
        draw.line([(x, cy), (x1, cy)], fill=fg, width=1)
        draw.line([(cx, y), (cx, cy)], fill=fg, width=1)
    elif ch == "┼":
        draw.line([(x, cy), (x1, cy)], fill=fg, width=1)
        draw.line([(cx, y), (cx, y1)], fill=fg, width=1)


def render_grid(
    rows: list[list[tuple[str, str, str, bool]]],
    font_reg: ImageFont.FreeTypeFont,
    font_bold: ImageFont.FreeTypeFont,
    title: str = "evitern  |  live heavy session  (128x30)",
) -> Image.Image:
    img = Image.new("RGB", (IMG_W, IMG_H), BG_WIN)
    draw = ImageDraw.Draw(img)

    # Top bar + border
    draw.rectangle([0, 0, IMG_W - 1, PAD_TOP - 8], fill=BG_BAR)
    draw.line([(0, PAD_TOP - 8), (IMG_W - 1, PAD_TOP - 8)], fill=BORDER_WIN, width=1)
    draw.rectangle([0, 0, IMG_W - 1, IMG_H - 1], outline=BORDER_WIN, width=1)

    # macOS traffic lights
    for idx, col in enumerate([(239, 68, 68), (245, 158, 11), (34, 197, 94)]):
        cx = 20 + idx * 18
        cy = 16
        draw.ellipse([cx - 5, cy - 5, cx + 5, cy + 5], fill=col)

    draw.text((IMG_W // 2 - 140, 8), title, fill=TITLE_FG, font=font_reg)

    for r_idx, row in enumerate(rows[:ROWS]):
        y = PAD_TOP + r_idx * CELL_H
        for c_idx, cell in enumerate(row[:COLS]):
            sym, fg_name, bg_name, is_bold = cell
            x = PAD_X + c_idx * CELL_W
            bg = resolve_color(bg_name, is_bg=True)
            fg = resolve_color(fg_name, is_bg=False)
            if bg != BG_WIN:
                draw.rectangle([x, y, x + CELL_W - 1, y + CELL_H - 1], fill=bg)
            if not sym or sym == " ":
                continue
            if sym in BOX_CHARS:
                draw_box_char(draw, sym, x, y, fg)
            elif sym in SPARK_LEVELS:
                lvl = SPARK_LEVELS[sym]
                h = max(2, round(CELL_H * lvl / 8))
                draw.rectangle([x, y + CELL_H - h, x + CELL_W - 1, y + CELL_H - 1], fill=fg)
            elif sym == "▌":
                draw.rectangle([x, y, x + CELL_W // 2, y + CELL_H - 1], fill=fg)
            elif sym == "▐":
                draw.rectangle([x + CELL_W // 2, y, x + CELL_W - 1, y + CELL_H - 1], fill=fg)
            elif sym == "▀":
                draw.rectangle([x, y, x + CELL_W - 1, y + CELL_H // 2], fill=fg)
            else:
                fnt = font_bold if is_bold else font_reg
                draw.text((x, y + 1), sym, fill=fg, font=fnt)
    return img


def make_cli_grid(lines: list[list[tuple[str, str, bool]]]) -> list[list[tuple[str, str, str, bool]]]:
    grid = [[(" ", "reset", "reset", False) for _ in range(COLS)] for _ in range(ROWS)]
    for r_idx, spans in enumerate(lines[:ROWS]):
        c = 0
        for text, fg, bold in spans:
            for ch in text:
                if c >= COLS:
                    break
                grid[r_idx][c] = (ch, fg, "reset", bold)
                c += 1
    return grid


def run_real_cli() -> tuple[str, list[str]]:
    bin_path = ROOT / "target" / "debug" / ("evitern.exe" if os.name == "nt" else "evitern")
    ver = subprocess.run(
        [str(bin_path), "--version"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()

    cm = subprocess.run(
        [
            str(bin_path),
            "codemode",
            "--workspace",
            ".",
            "--code",
            '(() => { const r = tools.read_file("Cargo.toml"); return { ok: r.ok, file: "Cargo.toml", bytes: r.ok ? r.data.length : 0 }; })()',
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    try:
        parsed = json.loads(cm)
        cm_lines = json.dumps(parsed, indent=2).splitlines()[:10]
    except json.JSONDecodeError:
        cm_lines = cm.splitlines()[:10]
    return ver, cm_lines


def build_cli_frames() -> list[tuple[int, str, list[list[tuple[str, str, str, bool]]]]]:
    ver, cm_lines = run_real_cli()
    frames: list[tuple[int, str, list[list[tuple[str, str, str, bool]]]]] = []
    prompt = [("samael@aevitern", "green", True), (":", "reset", False), ("~/aevitern", "cyan", True), ("$ ", "reset", False)]

    def add_typing(history: list[list[tuple[str, str, bool]]], cmd: str, step: int = 3) -> None:
        for i in range(0, len(cmd) + 1, step):
            cur = history + [prompt + [(cmd[:i], "white", False), ("█", "cyan", False)]]
            frames.append((70, "", make_cli_grid(cur)))
        cur = history + [prompt + [(cmd, "white", False)]]
        frames.append((180, "", make_cli_grid(cur)))

    hist: list[list[tuple[str, str, bool]]] = []
    cmd1 = "evitern --version"
    add_typing(hist, cmd1, step=2)
    hist.append(prompt + [(cmd1, "white", False)])
    hist.append([(ver, "cyan", True)])
    hist.append([])
    frames.append((550, "", make_cli_grid(hist)))

    cmd2 = 'evitern codemode --code \'tools.read_file("Cargo.toml")\''
    add_typing(hist, cmd2, step=4)
    hist.append(prompt + [(cmd2, "white", False)])
    for ln in cm_lines:
        hist.append([(ln[:98], "gray", False)])
    hist.append([])
    frames.append((900, "cli", make_cli_grid(hist)))

    cmd3 = "evitern tui --config evitern.toml --db .evitern/ledger.sqlite"
    add_typing(hist, cmd3, step=4)
    hist.append(prompt + [(cmd3, "white", False)])
    frames.append((350, "", make_cli_grid(hist)))
    return frames


def main() -> int:
    if not FRAMES_JSON.exists():
        print(f"ERROR: {FRAMES_JSON} not found. Run record_demo_frames first.", file=sys.stderr)
        return 1

    font_reg = load_font(bold=False)
    font_bold = load_font(bold=True)

    cli_frames = build_cli_frames()
    tui_frames = json.loads(FRAMES_JSON.read_text(encoding="utf-8"))

    all_frames: list[tuple[int, str, list[list[tuple[str, str, str, bool]]]]] = list(cli_frames)
    for f in tui_frames:
        all_frames.append((int(f["duration_ms"]), str(f.get("tag", "")), f["rows"]))

    SCRATCH_DIR.mkdir(parents=True, exist_ok=True)
    OUT_GIF.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        concat_lines: list[str] = []
        total_ms = 0
        for idx, (dur_ms, tag, grid) in enumerate(all_frames):
            img = render_grid(grid, font_reg, font_bold)
            png_path = tmp_path / f"f_{idx:04d}.png"
            img.save(png_path, format="PNG")
            if tag == "live_warm":
                img.save(SCRATCH_DIR / "demo_live_warm.png", format="PNG")
            elif tag == "live_swarm":
                img.save(SCRATCH_DIR / "demo_live_swarm.png", format="PNG")
            elif tag == "live_final":
                img.save(SCRATCH_DIR / "demo_live_final.png", format="PNG")
            concat_lines.append(f"file '{png_path.as_posix()}'")
            concat_lines.append(f"duration {dur_ms / 1000.0:.3f}")
            total_ms += dur_ms

        # ffmpeg concat demuxer requires repeating the last file
        last_png = tmp_path / f"f_{len(all_frames) - 1:04d}.png"
        concat_lines.append(f"file '{last_png.as_posix()}'")

        concat_file = tmp_path / "frames.txt"
        concat_file.write_text("\n".join(concat_lines) + "\n", encoding="utf-8")
        palette_png = tmp_path / "palette.png"

        ffmpeg = shutil.which("ffmpeg") or r"C:\ffmpeg\bin\ffmpeg.exe"
        subprocess.run(
            [
                ffmpeg,
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_file),
                "-vf",
                "palettegen=max_colors=64:stats_mode=diff",
                str(palette_png),
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                ffmpeg,
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_file),
                "-i",
                str(palette_png),
                "-lavfi",
                "paletteuse=dither=none",
                "-loop",
                "0",
                str(OUT_GIF),
            ],
            check=True,
            capture_output=True,
        )

    size_kb = OUT_GIF.stat().st_size / 1024.0
    print(
        f"Rendered {OUT_GIF} ({IMG_W}x{IMG_H}, {len(all_frames)} frames, "
        f"{total_ms / 1000.0:.1f}s, {size_kb:.1f} KiB)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
