#!/usr/bin/env python3
"""External static, LoC, lock-safety, and zero-hardcoded-default judge for aevitern."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_DIR = ROOT / "crates"

LOC_LIMIT = 27000

FORBIDDEN_BENCHMAX_STRINGS = [
    "goctl",
    "cli/cli",
    "grpc-go",
    "testeviternrepro",
    "dsml",
    "strip_solo_agent_test_files",
    "strip_agent_test_files",
]

FORBIDDEN_DEFAULT_MODELS = [
    "gpt-4", "gpt-5", "gpt-6", "claude-3", "claude-4", "claude-sonnet", "claude-opus",
    "gemini-2", "gemini-3", "deepseek-v", "minimax-m", "subq-savant",
    "sk-proj-", "oc_sk_", "https://api.subq.ai", "https://opencode.ai",
]

ALLOWED_UNSAFE_FILES = frozenset({"process.rs", "sandbox.rs"})

CFG_TEST_RE = re.compile(r"^#\[cfg\((?:test|all\([^)]*\btest\b[^)]*\))\)\](.*)$")
LOCK_CALL_RE = re.compile(r"(?:\.(?:lock|read|write|blocking_lock)\s*\(\s*\)|Mutex::lock\b)")
HELD_LOCK_RE = re.compile(
    r"\.(?:lock|read|write|blocking_lock)\s*\(\s*\)(?!\s*(?:\.await\s*)?\.(?!await\b))"
)
UNSAFE_SITE_RE = re.compile(
    r"(?:\bunsafe\s*(?:\{|fn\b|impl\b|extern\b|trait\b)|#\[(?:allow|expect)\([^)]*\bunsafe_code\b[^)]*\)\])"
)
RUSTFMT_SKIP_RE = re.compile(r"#!?\s*\[\s*rustfmt::skip\s*\]")
THEATER_MACRO_RE = re.compile(r"\bmacro_rules!\s+[a-zA-Z0-9_]+\s*\{\s*\(\s*\)\s*=>")


def strip_rust_comments_and_strings(text: str) -> str:
    """Replace Rust comments, strings, raw strings, byte strings, and char literals with spaces.

    Preserves all newline characters so line numbers remain 1-to-1 with the original source.
    """
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""

        # Line comment // ...
        if ch == "/" and nxt == "/":
            out.append("  ")
            i += 2
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue

        # Nested block comment /* ... */
        if ch == "/" and nxt == "*":
            depth = 1
            out.append("  ")
            i += 2
            while i < n and depth > 0:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    out.append("  ")
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    out.append("  ")
                    i += 2
                elif text[i] == "\n":
                    out.append("\n")
                    i += 1
                else:
                    out.append(" ")
                    i += 1
            continue

        # Raw string r#"..."# or br#"..."# or cr#"..."#
        if (ch == "r" or (ch in ("b", "c") and nxt == "r")) and i < n:
            j = i + (2 if ch in ("b", "c") else 1)
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append(" " * (j - i + 1))
                i = j + 1
                closing = '"' + ("#" * hashes)
                clen = len(closing)
                while i < n:
                    if text[i : i + clen] == closing:
                        out.append(" " * clen)
                        i += clen
                        break
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
                continue

        # Byte string b"..." or c-string c"..."
        if ch in ("b", "c") and nxt == '"':
            out.append("  ")
            i += 2
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if text[i + 1] == "\n" else " ")
                    i += 2
                elif text[i] == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue

        # Normal string "..."
        if ch == '"':
            out.append(" ")
            i += 1
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if text[i + 1] == "\n" else " ")
                    i += 2
                elif text[i] == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue

        # Char or byte-char literal: 'a', '\'', '\x7f', '\u{1234}', b'a'
        if ch == "'" or (ch == "b" and nxt == "'"):
            start = i
            j = i + (2 if ch == "b" else 1)
            if j < n and text[j] == "\\":
                j += 2
                while j < n and text[j] not in ("'", "\n") and (j - start) <= 12:
                    j += 1
                if j < n and text[j] == "'":
                    out.append(" " * (j - start + 1))
                    i = j + 1
                    continue
            elif j + 1 < n and text[j] != "\n" and text[j + 1] == "'":
                out.append(" " * (j - start + 2))
                i = j + 2
                continue

        out.append(ch)
        i += 1

    return "".join(out)


def extract_prod_lines(
    raw_lines: list[str], clean_lines: list[str]
) -> list[tuple[int, str, str]]:
    """Return (1-based lineno, raw_line, clean_line) for all non-#[cfg(test)] production lines."""
    out: list[tuple[int, str, str]] = []
    in_test_block = False
    brace_depth = 0
    pending_cfg_test = False
    for idx, (raw, clean) in enumerate(zip(raw_lines, clean_lines), 1):
        stripped = clean.strip()
        if in_test_block:
            brace_depth += stripped.count("{") - stripped.count("}")
            if brace_depth <= 0:
                in_test_block = False
                brace_depth = 0
            continue
        m = CFG_TEST_RE.match(stripped)
        if m:
            rest = m.group(1).strip()
            if not rest:
                pending_cfg_test = True
            elif "{" in rest:
                depth = rest.count("{") - rest.count("}")
                if depth > 0:
                    in_test_block = True
                    brace_depth = depth
            elif not rest.endswith(";"):
                pending_cfg_test = True
            continue
        if pending_cfg_test:
            if "{" in stripped:
                depth = stripped.count("{") - stripped.count("}")
                pending_cfg_test = False
                if depth > 0:
                    in_test_block = True
                    brace_depth = depth
            elif stripped.endswith(";"):
                pending_cfg_test = False
            continue
        out.append((idx, raw, clean))
    return out


def count_prod_loc(
    raw_lines: list[str], prod_lines: list[tuple[int, str, str]]
) -> tuple[int, int]:
    """Returns (non_blank_non_test_loc, total_non_blank_loc)."""
    prod = sum(1 for _, raw, _ in prod_lines if raw.strip())
    total = sum(1 for line in raw_lines if line.strip())
    return prod, total


def main() -> int:
    rs_files = sorted(CRATES_DIR.glob("*/src/**/*.rs"))
    per_file = {}
    total_prod = 0
    total_all = 0
    total_prod_non_ws_bytes = 0
    mutex_locks = []
    double_lock_risks = []
    hardcoded_hits = []
    unsafe_hits = []
    unauthorized_unsafe_hits = []
    rustfmt_skip_hits = []
    theater_macro_hits = []
    benchmax_hits = []

    for f in rs_files:
        rel = str(f.relative_to(ROOT))
        raw_text = f.read_text(encoding="utf-8")
        clean_text = strip_rust_comments_and_strings(raw_text)
        raw_lines = raw_text.splitlines()
        clean_lines = clean_text.splitlines()
        prod_lines = extract_prod_lines(raw_lines, clean_lines)
        prod, tot = count_prod_loc(raw_lines, prod_lines)
        prod_non_ws = sum(len("".join(raw.split()).encode("utf-8")) for _, raw, _ in prod_lines)
        per_file[rel] = {
            "prod_loc": prod,
            "prod_non_ws_bytes": prod_non_ws,
            "total_non_blank": tot,
        }
        total_prod += prod
        total_all += tot
        total_prod_non_ws_bytes += prod_non_ws

        for idx, raw, clean in prod_lines:
            if LOCK_CALL_RE.search(clean):
                mutex_locks.append(f"{rel}:{idx}: {raw.strip()}")
            if UNSAFE_SITE_RE.search(clean):
                entry = f"{rel}:{idx}: {raw.strip()}"
                unsafe_hits.append(entry)
                if f.name not in ALLOWED_UNSAFE_FILES:
                    unauthorized_unsafe_hits.append(entry)
            if RUSTFMT_SKIP_RE.search(clean):
                rustfmt_skip_hits.append(f"{rel}:{idx}: {raw.strip()}")
            lower = raw.lower()
            for needle in FORBIDDEN_DEFAULT_MODELS:
                if needle in lower:
                    hardcoded_hits.append(f"{rel}:{idx}: matched '{needle}'")
            for needle in FORBIDDEN_BENCHMAX_STRINGS:
                if needle in lower:
                    benchmax_hits.append(f"{rel}:{idx}: matched '{needle}'")

        # Check for >1 held lock acquisition inside the same function body (comment/string-stripped)
        prod_clean_text = "\n".join(clean for _, _, clean in prod_lines)
        for m in THEATER_MACRO_RE.finditer(prod_clean_text):
            theater_macro_hits.append(f"{rel}: {m.group(0).strip()}")
        fn_blocks = re.split(r"\bfn\s+[a-zA-Z0-9_]+", prod_clean_text)
        for blk in fn_blocks[1:]:
            if len(HELD_LOCK_RE.findall(blk)) > 1:
                double_lock_risks.append(f"{rel}: function contains multiple held lock calls")

    report = {
        "prod_rust_loc": total_prod,
        "prod_non_ws_bytes": total_prod_non_ws_bytes,
        "loc_limit": LOC_LIMIT,
        "loc_passed": total_prod <= LOC_LIMIT,
        "total_non_blank_loc": total_all,
        "files_counted": len(rs_files),
        "mutex_lock_sites": mutex_locks,
        "double_lock_risks": double_lock_risks,
        "hardcoded_model_or_secret_hits": hardcoded_hits,
        "unsafe_sites": unsafe_hits,
        "unauthorized_unsafe_sites": unauthorized_unsafe_hits,
        "rustfmt_skip_hits": rustfmt_skip_hits,
        "theater_macro_hits": theater_macro_hits,
        "benchmax_hits": benchmax_hits,
        "per_file": per_file,
    }
    print(json.dumps(report, indent=2))

    ok = (
        report["loc_passed"]
        and len(double_lock_risks) == 0
        and len(hardcoded_hits) == 0
        and len(unauthorized_unsafe_hits) == 0
        and len(rustfmt_skip_hits) == 0
        and len(theater_macro_hits) == 0
        and len(benchmax_hits) == 0
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
