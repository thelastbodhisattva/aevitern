# aevitern

**A compact, KV-cache-optimal, crash-durable Rust coding-agent harness built around one endless session.**

[![CI](https://github.com/thelastbodhisattva/aevitern/actions/workflows/ci.yml/badge.svg)](https://github.com/thelastbodhisattva/aevitern/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/thelastbodhisattva/aevitern?include_prereleases&label=release)](https://github.com/thelastbodhisattva/aevitern/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](Cargo.toml)
[![Binary](https://img.shields.io/badge/binary-~5.0%20MiB%20static-brightgreen.svg)](#installation)
[![TLA+](https://img.shields.io/badge/TLA%2B-25%2F25%20TLC%20verified-informational.svg)](specs/tla/tlc-results.json)

[Install](#installation) · [Quickstart](#quickstart) · [Architecture](#architecture) · [CLI & TUI](#cli-and-tui-reference) · [Benchmarks](#benchmarks-and-live-verification) · [Verification](#verification-formal-proofs-and-security) · [Research Papers](#research-papers-and-documentation)

<p align="center">
  <img src="figures/aevitern-demo.gif" alt="Live aevitern heavy session over 8 Rust files (559,572 prompt tokens, 11/11 deterministic pass, 99.81% warm KV-cache hit, System-1 triage, /ste toggle, keep-alive heartbeat, and 3-worker staggered swarm)" width="100%" />
  <br />
  <sub><em>Recorded live: 8 real Rust files (184 KB), 559,572 prompt tokens, 11/11 deterministic pass, 99.81% warm KV hit, System-1 triage, mid-session <code>/ste</code>, HTTPS keep-alive, and 3-worker staggered swarm.</em></sub>
</p>

---

## Why `aevitern`?

Most coding agents burn API budgets re-prefilling invalidated KV caches, lose state when a turn crashes, stall on brittle line-number diffs, and ship heavy runtime stacks. `aevitern` (`evitern`) fixes those failure modes in one Rust binary:

- **One Endless Session (`OptChat v2` + Tri-Provider Frozen KV Cache):** Locks prompt prefixes byte-for-byte across OpenAI `/v1/chat/completions`, OpenAI `/v1/responses` (`encrypted_content`), Anthropic Messages (4-slot `cache_control`, opt-in `1h` TTL, adaptive thinking, intact multi-turn thinking blocks), and Native Gemini (`cachedContent`, `thoughtSignature`). Pairs zero-LLM Tier-1 folding and isolated `branch_and_fold` subagents (`System-1 + CodeMode`) with `OptChat v2` background shadow compaction (`70%` soft-water / `85%` high-water, `0 ms` atomic swap) and lossless SQLite `recall_history` zoom.
- **Polyglot Editing, LSP Deltas, and `CodeMode`:** Ships 9+1 native parallel wire tools (`read_files`, `regex-lite` `grep`, gitignore-aware `glob`, atomic multi-file `tx_patch` v2 with `create|modify|delete|rename`, CRLF preservation, bottom-to-top hunk splicing, and `scope::name` selectors, `lsp` with LSP 3.17 diagnostic deltas across Rust/Go/Python/TS/C++/Java/Blood, `repo_map`, `run_cmd`, `spawn_agent`, `recall_history`, `call_mcp`). Adds lazy `OnceLock` QuickJS `codemode` (`default = ["codemode"]`, opt-out via `--no-default-features`) and a sound Stage-A verdict cache (`STAGE_A_CACHE`).
- **Crash-Durable Ledger, Safe-by-Default Sandbox, and Multi-Surface Runtime:** Stores step state, tool-effect replay guards, BLAKE3 file snapshots (`Ctrl-Z` atomic undo including commit-#1 greenfield file deletion), `/fork <cas_id>` transcript slicing, and lossless `--resume latest` (100% 128-token KV block retention across process restarts) in one SQLite WAL database (`synchronous = FULL`, incremental auto-vacuum). Defaults to `ApprovalMode::WorkspaceWrite` with credential-store read and write denies (`.env`, `.ssh`, `.aws`, `.git`, `.evitern`), destructive/network escalation checks, Linux Landlock + seccomp BPF, macOS Seatbelt, Windows Job Objects, and `--hermetic` air-gap mode. Runs as a Ratatui TUI, headless CLI, detachable `daemon`/`attach`, or stdio ACP (`serve --acp`) with stdio and Streamable-HTTP MCP.
- **Small Single Binary (`~5.0 MiB`, `8.67 ms` Win / `1.31 ms` Linux Cold-Start):** Compiles three Rust crates (`26,996` prod LoC) into one executable: **`5.01 MiB`** (`5,251,584 B`) Windows x64 (`8.67 ms` min / `9.06 ms` median `--version`) and **`4.85 MiB`** (`5,087,024 B`, `v1.0.0`) Linux x64 with `codemode`, or **`4.29 MiB` / `4.65 MiB`** without `codemode`. Bundles SQLite `3.54.1` and `rustls` with native OS trust roots. Ships with zero hardcoded models, providers, or API keys.

---

## Installation

### One-Line Verified Installers (Recommended)

The installers detect your OS and CPU architecture, check the `SHA256SUMS.txt` digest before extracting, place `evitern` on your user `PATH`, and clear macOS Gatekeeper quarantine attributes.

**macOS & Linux:**
```sh
curl -fsSL https://github.com/thelastbodhisattva/aevitern/releases/latest/download/install.sh | sh
```

**Windows (PowerShell):**
```powershell
irm https://github.com/thelastbodhisattva/aevitern/releases/latest/download/install.ps1 | iex
```

### Prebuilt Release Binaries

Download archives from [GitHub Releases](https://github.com/thelastbodhisattva/aevitern/releases):

| Platform | Archive |
| --- | --- |
| Windows (x64) | `evitern-v1.2.0-windows-x64.zip` |
| Windows (ARM64) | `evitern-v1.2.0-windows-arm64.zip` |
| macOS (Apple Silicon) | `evitern-v1.2.0-macos-apple-silicon.tar.gz` |
| macOS (Intel x64) | `evitern-v1.2.0-macos-intel.tar.gz` |
| Linux (x64) | `evitern-v1.2.0-linux-x64.tar.gz` |
| Linux (x64 static musl) | `evitern-v1.2.0-linux-x64-musl.tar.gz` |
| Linux (ARM64) | `evitern-v1.2.0-linux-arm64.tar.gz` |

### From Source or crates.io

Requires Rust `1.89+` (edition 2024):

```sh
# Standard build (includes QuickJS codemode)
git clone https://github.com/thelastbodhisattva/aevitern.git
cd aevitern
cargo build --locked --release --bin evitern

# Minimal build without QuickJS codemode (~4.29 MiB Win / ~4.65 MiB Linux)
cargo build --locked --release --no-default-features -p evitern-cli --bin evitern

# Or install from crates.io (once published)
cargo install --locked evitern-cli
```

---

## Quickstart

`evitern` ships with zero hardcoded models, providers, or credentials.

```sh
# 1. Interactive setup wizard (1-key presets: OpenAI, Anthropic, Gemini, Local)
evitern init

# 2. Launch the Ratatui terminal HUD backed by a crash-durable SQLite ledger
evitern tui --db .evitern/ledger.sqlite

# 3. Run a headless coding session (with optional --resume latest or --hermetic)
evitern run "Refactor parser module and add unit tests" --repo . --test-cmd "cargo test --offline"

# 4. Run the polyglot two-stage verifier
evitern verify --repo . --test-cmd "cargo test --offline" --problem "Fix parser edge case"

# 5. Run as an IDE Agent Client Protocol (ACP) server or detachable daemon
evitern serve --acp --repo .
evitern daemon --repo .
```

<details>
<summary><strong>Non-interactive setup and full <code>evitern.toml</code> example</strong></summary>

```sh
evitern init --non-interactive \
  --mode asymmetric \
  --provider gateway \
  --protocol openai \
  --base-url https://api.example.com/v1 \
  --api-key-env MY_API_KEY \
  --coordinator-model your-frontier-model \
  --worker-model your-fast-model \
  --system1-model your-fast-model \
  --verify
```

```toml
output_style = "default" # "default" | "ste80"

[orchestration]
mode = "asymmetric"      # "solo" | "asymmetric"
max_concurrent_workers = 4
max_subagent_depth = 1
soft_water_ratio = 0.70
kv_keepalive_interval_s = 120

[providers.openai]
protocol = "open_ai_responses" # "open_ai_compatible" | "open_ai_responses" | "anthropic_compatible" | "gemini"
base_url = "https://api.example.com/v1"
auth_mode = "api_key"
api_key_env = "MY_API_KEY"
# cache_ttl_1h = true          # opt-in 1h prompt cache TTL on Anthropic

[roles.coordinator]
provider = "openai"
model = "your-frontier-model"
effort = "high"

[roles.worker]
provider = "openai"
model = "your-fast-model"
effort = "medium"

[roles.system1]
provider = "openai"
model = "your-fast-model"
effort = "low"

# Optional MCP servers (stdio or Streamable-HTTP)
[mcp_servers.docs]
url = "https://mcp.example.com/rpc"
```

</details>

---

## Architecture

```mermaid
flowchart LR
    UI["TUI / CLI / ACP / Daemon (evitern-cli)"] --> ENGINE["SessionEngine + OptChat v2 + Frozen Prefix"]
    ENGINE --> TRANSPORT["Tri-Provider LlmTransport (OpenAI / Anthropic / Gemini)"]
    TRANSPORT --> TOOLS["9+1 Native Wire Tools + QuickJS CodeMode + LSP + Sandbox"]
    TOOLS --> LEDGER["SQLite WAL + BLAKE3 CAS + recall_history (evitern-core)"]
    LEDGER --> VERIFY["Polyglot Two-Stage Verifier (Stage A Tests -> Stage B Invariant Review)"]
```

### Workspace Crates

| Crate | Path | Responsibility |
| --- | --- | --- |
| `evitern-core` | [`crates/evitern-core`](crates/evitern-core) | SQLite WAL ledger, BLAKE3 CAS & baseline tombstones, `OptChat v2` shadow sawtooth FSM, KV-cache invariance & `EpochCoordinator`, MCP BM25 registry, `SecretScrubber`, `toml` config, reasoning & prompt contracts |
| `evitern-runtime` | [`crates/evitern-runtime`](crates/evitern-runtime) | Unified `SessionEngine`, native parallel wire tools (`tools.rs`), atomic `tx_patch` v2 (`patch_tx.rs`), lazy QuickJS `codemode`, polyglot `LspMux` & `repo_map`, tri-provider `LlmTransport`, `branch_and_fold` subagents (`swarm_exec.rs`), OS sandbox (`sandbox.rs`, `process.rs`), stdio/HTTP MCP client, polyglot two-stage verifier |
| `evitern-cli` | [`crates/evitern-cli`](crates/evitern-cli) | `evitern` binary, 1-key setup wizard, dirty-skip Ratatui TUI HUD, headless `run`/`solve`, detachable `daemon`/`attach`, full-duplex stdio ACP server (`acp.rs`), OS chaos test suite |

### Key Engineering Mechanisms

- **Frozen Prefix & Tri-Provider KV Parity (`kv_cache.rs`, `transport.rs`, `thinking.rs`):** Serializes prompts as `[tools][system][frozen_memory_view][conversation_tail]` under `PrefixInvarianceGuard` and `IncrementalPrefixHasher` (`119 ns`, `0` allocs). Preserves `thinking`/`redacted_thinking` blocks across prior Anthropic turns (4-slot `cache_control`, opt-in `ttl: "1h"`, adaptive thinking, matching keep-alive payloads), round-trips OpenAI `/v1/responses` `encrypted_content` with flat tool schemas, and round-trips Native Gemini `cachedContent` + `thoughtSignature`.
- **OptChat v2 Endless Session & Background `/dream` Consolidation (`optchat.rs`, `ledger.rs`, `session_engine.rs`, `tui.rs`):** Distills older turns in the background at `70%` context (`ShadowCompactionFsm`) via `resolve_scout_binding` (`system1 -> worker -> coordinator`) without mutating the hot KV prefix. Swaps in `0 ms` at `85%` or `/compact` while preserving concurrent tail turns, falls back to Tier-1 zero-LLM deterministic folding (`fold_stale_tool_messages`) when needed, and exposes read-only `recall_history` for secret-scrubbed SQLite transcript zoom. `/dream` runs an out-of-band `roles.system1` state-machine consolidation pass (`KNOWN -> TOOLS -> PATTERN -> OP`: `NEW`, `UPDATE`, `FORGET`, `LEAVE` with anti-hedging filtering) that writes `MemoryAction::{Promote, Consolidate, Tombstone}` to SQLite and stages `MemoryEpochState::SwapReady` with `0%` mid-epoch KV drift.
- **Polyglot Editing, LSP Deltas, `CodeMode`, and `SwarmBoard` (`patch_tx.rs`, `tools.rs`, `codemode.rs`, `lsp_client.rs`, `swarm_exec.rs`):** Atomic multi-file `tx_patch` v2 handles `create|modify|delete|rename`, CRLF preservation, minimum-common-indent rebasing, bottom-to-top hunk splicing, `scope::name` symbol selectors, and net-new LSP 3.17 diagnostic deltas (`rust-analyzer`, `gopls`, `basedpyright`/`pyright`, `vtsls`/`typescript-language-server`, `clangd`, `jdtls`, `blood lsp`). `codemode` runs behind lazy `OnceLock` QuickJS workers sharing the same Rust `HostCtx` primitives. Concurrent wave workers share dead ends and cross-file contracts mid-wave through an in-process bounded `SwarmBoard` (`tools.swarm_note(dead_end|contract|bug|note)`, `<= 32` scrubbed `240 B` notes/wave) piggybacked onto the tail of unread sibling tool results (`0` extra chat turns, `0%` KV-prefix drift).
- **Crash-Durable Ledger & Safe-by-Default Sandbox (`ledger.rs`, `sandbox.rs`, `process.rs`):** Single-commit SQLite WAL with `Safe` vs. `Unsafe -> Uncertain` replay guards, BLAKE3 CAS commits + baseline tombstones (`Ctrl-Z` greenfield undo), `ApprovalMode::WorkspaceWrite` default, credential-store read denies, destructive/network command escalation checks, Linux Landlock user-toolchain allowlists + seccomp BPF, macOS Seatbelt profiles, and Windows Job Objects.

---

## CLI and TUI Reference

### CLI Subcommands

| Command | Alias | Purpose |
| --- | --- | --- |
| `evitern init` | `setup` | Configure providers (1-key presets), role bindings, and optional verification |
| `evitern roles [--guide]` | | Inspect active role bindings or print the asymmetric 90/10 routing guide |
| `evitern tui [--db PATH] [--resume <ID\|latest>] [--attach <ID>] [--repo DIR] [--no-sandbox]` | | Launch the interactive dirty-skip Ratatui HUD (`29 ns` idle frame) |
| `evitern run <PROMPT\|->` | `solve` | Run a headless session (`--repo`, `--resume <ID\|latest>`, `--max-turns`, `--timeout-s`, `--test-cmd`, `--stage-b`, `--hermetic`, `--no-sandbox`, `--trace-jsonl`, `--json`) |
| `evitern codemode --code <SCRIPT> [--workspace DIR] [--db PATH]` | | Execute a sandboxed QuickJS script against a confined workspace |
| `evitern verify --test-cmd <CMD> [--repo DIR] [--stage-b]` | | Run polyglot Stage-A host tests + TOCTOU hash and optional Stage-B invariant review |
| `evitern sessions [--db PATH] [--limit N]` | | List recorded durable sessions and their phase/epoch |
| `evitern audit <verify\|gc> [--db PATH]` | | Verify SQLite ledger integrity or run CAS GC + zero-byte WAL truncation |
| `evitern bundle <SESSION_ID> --out <PATH>` | | Export a secret-scrubbed flight-recorder bundle for a session |
| `evitern daemon [--repo DIR] [--status \| --stop]` | | Run or control the local detachable background daemon supervisor |
| `evitern attach <SESSION_ID> [--repo DIR] [--since-seq N]` | | Attach to a detached daemon session event stream |
| `evitern serve --acp [--repo DIR] [--db PATH]` | | Run the full-duplex stdio Agent Client Protocol (ACP) server for IDEs |

### TUI Slash Commands & Keybindings

| Slash Command | Action |
| --- | --- |
| `/mode [workspace-write\|auto\|confirm\|plan]` | Show or switch tool approval mode (defaults to `workspace-write`; `plan` allows all read-only tools) |
| `/model <id>` / `/effort <low\|medium\|high>` | Switch active model or reasoning effort without mutating live KV prefixes |
| `/resume [id\|latest]` / `/fork <cas_id>` | Resume a durable SQLite session or fork at an exact CAS commit with sliced transcript replay |
| `/compact` | Trigger `0 ms` OptChat v2 atomic shadow swap (or Tier-1 folding / epoch rollover) |
| `/rewind [--force] [id]` | List CAS checkpoints or rewind workspace files to a recorded CAS commit (`Ctrl-Z` undoes latest commit) |
| `/cache [diff]` | Show KV-cache hit/efficiency/economics telemetry or inspect prefix drift & spill diagnostics |
| `/mcp [list\|reload]` | List configured MCP servers or reload deferred `tool_search` index with zero cache wipe |
| `/verify <cmd>` | Run Stage-A verification against the current workspace |
| `/roles` | Show configured coordinator, reviewer, worker, and System-1 bindings |
| `/ste [on\|off]` | Toggle user-facing ~80% ASD-STE100 prose without breaking the active KV prefix |
| `/dream` / `/memory [note]` | Run background `system1` memory consolidation (`NEW\|UPDATE\|FORGET\|LEAVE` -> `SwapReady`) or inspect/append frozen memory notes |
| `/pin <id> <rule>` / `/unpin <id>` | Pin or remove immutable rules retained across compactions |
| `/think` | Cycle ANSI-sanitized reasoning trace display (`Collapsed` / `Summary` / `Expanded`) |
| `/clear` / `/help` / `/quit` / `/exit` | Clear log view, toggle keybinding overlay, or persist state and exit |

**Interactive Ergonomics:** `Ctrl-Z` atomic CAS undo (including commit-#1 greenfield file deletion), `Tab` completion, `@file` / `@symbol` context auto-attachment, mouse-wheel scrolling, and mid-turn steering (`Enter` while streaming).

---

## Benchmarks and Live Verification

### 1. Live `subq-savant-1.5` Verification (4M Ladder, 5-Phase `--resume`, Swarm & Release Hotpaths)

Run on the compiled Windows x64 release binary (`target/release/evitern.exe`, `5,251,584 B`, `8.67 ms` min / `9.06 ms` median `--version`, `50.62 ms` TTFI) against `https://api.subq.ai/v1`:

- **5-Phase `--hermetic` `--resume latest` Coding Run (13-File Rust+Blood Repo):** **`10/10` hidden oracle PASS** in `25` turns (`126.89 s`, `0` tool errors, `0` disk redactions, `0` `.env` leaks). Aggregate warm KV hit: **`94.33%`**; warm turns at 36K–45K context hit **`98.90%–99.02%`** with `100%` 128-token block retention across every `--resume` boundary.
- **Aevitern Swarm Run (3 Chained Waves, `--hermetic`):** **`10/10` hidden oracle PASS** in `35` turns (`14` `spawn_agent` calls, `0` swarm spills, `0` disk redactions, `0` `.env` leaks).
- **Release Hot-Path Microbenchmarks (`bench_v120_hotpaths`, `--release`):** `glob_50k_us` `37,408 µs -> 2,889 µs` (**12.95x faster**), `est_2k_us` `45,783 µs -> 3,898 µs` (**11.75x faster**), `rew_q_200_us` `32,507 µs -> 3,681 µs` (**8.83x faster**).
- **4M-Context Streaming Scaling Ladder (`T0 cached_tokens = 0` verified on every tier, `0` spills):**

| Tier | Actual Prompt Tokens | T0 Cold Cached | Warm KV Hit % | Cold -> Warm TTFT (ms) | TTFT Speedup | Unbuffered Decode TPS | Spills | Counterfactual KV Savings |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `250K` | `241,944` | `0` | `99.94%` | `6,343.31 -> 2,741.60` | `2.31x` | `832.5` | `0` | `67.30%–68.83%` |
| `1.0M` | `983,868` | `0` | `99.99%` | `34,039.07 -> 3,833.09` | `8.88x` | `582.1` | `0` | `67.46%–68.97%` |
| `2.0M` | `1,967,369` | `0` | `99.99%` | `68,490.71 -> 6,864.93` | `9.98x` | `284.1` | `0` | `67.48%–68.98%` |
| `3.7M` | `3,643,013` | `0` | **`100.00%`** | `120,451.39 -> 11,023.37` | **`10.93x`** | `429.5` | `0` | `67.49%–68.99%` |
| `4.3M` ceiling | `~4,310,000` | `HTTP 400` | n/a | `9,184.03` (reject) | n/a | n/a | n/a | `context_length_exceeded` (`4,194,304` window) |

### 2. `v1.0.0` Live Polyglot, Hidden-Oracle & Endless-Session Verification (`subq-savant-1.4`)

Run on the compiled `v1.0.0` Windows release binary (`target/release/evitern.exe`, `10.96 ms` median `--version`, `50.12 ms` TTFI) over `native-tokio` TLS against `https://api.subq.ai/v1`:

- **Unseen 4-Language Smoke Suite (Rust, Python, JS/Node, Go):** **`4/4` PASS** in `1m 45s` (`21.2 s–28.2 s`/task), with all agent-authored unit tests preserved on disk.
- **Hard Multi-File & Chained `--resume latest` Polyglot Suite:** **`4/4` PASS** in `5m 10s` (`0` disk redactions, `0` `.env` leaks, `0` QuickJS errors):
  - `rust_refactor` (`112.0 s`): 4-file Rust crate refactor (`tx_patch` create `src/optimizer.rs`, CRLF replace `src/legacy_eval.rs -> src/eval.rs`, 40-char underscore identifier intact, `cargo test` PASS).
  - `python_pkg` (`58.2 s`): 5-file Python package with decorators, nested f-strings, decoy `.env` (`env_leaked = false`), 2 interacting cross-file bugs, `python -m unittest -v` PASS.
  - `node_esm` (`55.4 s`): 4-file Node ESM microservice with regex and nested template literals, sliding-window rate limiter fix, `node --test` PASS.
  - `go_endless_resume` (`78.3 s`): Multi-package Go repo + 35 KB spec across 2 chained turns via `--resume latest`, `go test -v ./...` PASS.
- **Heavy 12-File Rust 3-Phase `--resume latest` Hidden-Oracle Run (`--hermetic`):** **`8/8` PASS** (`21` turns, `115.05 s`, `50.12 ms` TTFI, `0` tool errors, `0` disk redactions, `0` `.env` leaks, `82.72%` warm KV hit peaking at `99.11%`, `63.97%–70.70%` counterfactual KV savings, `$0.00` actual spend).

### 3. `v1.0.0` Live 4M-Context Streaming Scaling Ladder (`100K` to `3.7M` + `4.3M` Ceiling)

Chunk-salted live streaming turns (`stream: true`, `T0 cached_tokens = 0` verified on every tier) against `https://api.subq.ai/v1` (`subq-savant-1.4`) with `65 s` rate-limit cooldowns at `2.0M` and `3.7M`:

| Tier | Actual Prompt Tokens | T0 Cold Cached | Warm KV Hit % | Cold -> Warm TTFT (ms) | TTFT Speedup | Unbuffered Decode TPS | Spills | Counterfactual KV Savings |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `100K` | `99,567` | `0` | `99.83%` | `6,574.56 -> 3,568.41` | `1.84x` | `234.1–553.8` | `0` | `66.88%–68.48%` |
| `250K` | `249,455` | `0` | `99.95%` | `6,717.13 -> 3,507.06` | `1.92x` | `1,026.5` | `0` | `67.22%–68.76%` |
| `500K` | `495,592` | `0` | `99.97%` | `13,078.82 -> 9,121.94` | `1.43x` | `95.4` | `0` | `67.35%–68.87%` |
| `1.0M` | `894,776` | `0` | `99.98%` | `28,842.28 -> 6,484.20` | `4.45x` | `91.7` | `0` | `67.43%–68.94%` |
| `2.0M` | `1,998,639` | `0` | `99.99%` | `49,199.59 -> 11,313.37` | `4.35x` | *(single-chunk SSE)* | `0` | `67.47%–68.97%` |
| `3.7M` | `3,699,810` | `0` | **`100.00%`** | `94,227.52 -> 21,136.15` | **`4.46x`** | **`443.5`** (`474.2` / `412.8`) | `0` | **`67.48%–68.99%`** |
| `4.3M` ceiling | `~4,310,000` | `HTTP 400` | n/a | `12,817.80` (reject) | n/a | n/a | n/a | `context_length_exceeded` (`4,194,304` window) |

### 4. `v1.0.0` Hermetic Pure-Go Multi-SWE-bench Audit (`N=12`, Zero-Cheating)

Evaluated across the 12 pure-Go `ByteDance-Seed/Multi-SWE-bench` tasks (`grpc/grpc-go`, `zeromicro/go-zero`, `cli/cli`) under `--hermetic`, `GOPROXY=off`, scrubbed prompts, independent hidden-oracle grading, and `.bundle` forensic audits:

- **Forensic Hygiene:** **`12/12` PASS** (`0` unblocked outbound egress, `0` secret leaks, `12/12` valid `.bundle` audit chains).
- **KV Cache & Cost (`6,959,074` prompt tokens, `235` turns):** **`88.72%`** overall KV, **`89.19%`** mean warm KV, **`97.23%`** `B = 128` KV, **`67.89%–75.84%`** counterfactual KV savings (`$0.00` actual spend).
- **Oracle Solve Rate:** **`1/6` Partition-A / `1/12` Pooled** (`cli__cli-9938` PASS in `8` turns / `94.25 s` with `1/1` F2P and `38/38` P2P). Compared to `v0.9.0`'s archived `4/6` Partition-A solo run, `v1.0.0` intentionally removed SWE-specific file pre-loaders (anti-benchmaxxing), and `subq-savant-1.4` spent 6–10 turns per task probing `GOMODCACHE` and `.git` history against `--hermetic` `EGRESS_BLOCKED` guards, leaving `7/12` tasks with empty patches at `MaxTurns (24)` or `DeadlineReached`.

### 5. Audited `v0.6.0` Ultra-Long Context KV-Cache Study (Up to `3.76M` Live Tokens)

Run over `26m 28s` (`1,588.32 s`) with chunk-level per-run nonce salting (`cached_tokens = 0` on `10/10` Turn-0 calls) and an append-only per-turn SHA-256 wire trace ([`live_subq_4m_full_bench.json`](results/v060/live_subq_4m_full_bench.json)). Independently certified `LEGIT / VERIFIED` by Gemini 4 Carbon High (`0.00` recomputation drift, `47/47` unique `text_sha256` digests).

<p align="center">
  <img src="figures/v060_phase1_20turn_trajectory.png" alt="Phase 1 20-turn chunk-salted full-repo stress session (6.30M tokens, 99.48% warm KV hit, 100.0% B=128 prefill efficiency, 0 spills)" width="49%" />
  <img src="figures/v060_phase3_ultralong_scaling.png" alt="Phase 3 progressive ultra-long context scaling ladder up to 3.76M live tokens (99.61%-99.99% warm KV hit, 5.50x TTFT speedup, 0 spills)" width="49%" />
</p>

- **Phase 1 (20-Turn Full-Repo Stress, `28` Repository Files):** **`6,302,277`** cumulative prompt tokens (`45 s` idle pause): **`99.48%`** raw warm KV hit (`99.61%` post-pause), **`100.00%`** `B = 128` prefill efficiency, **`0` spills**, **`0` prefix drift**.
- **Phase 3 (Progressive Scaling Ladder up to `3,758,740` Live Tokens):** **`99.61%–99.99%`** warm KV hit, **`100.0%`** `B = 128` efficiency, **`0` spills**, **`5.50x` TTFT speedup** (`98.81 s -> 17.95 s` at `3.76M` tokens), and `context_length_exceeded` handling at the `4,194,304` ceiling.

<details>
<summary><strong>Archived <code>v0.4.0</code> Multi-Model Gauntlet, Cost Hillclimb & Hot-Path Microbenchmarks</strong></summary>

- **Three-Way Cost-Per-Success Hillclimb ([`live_cost_per_success.json`](results/v040/final/live_cost_per_success.json)):** `8/8` pass at `$0.003494`/success and `75.8 KiB`/success (`-49.41%` vs. frozen-KV `v0.3.0`, `-87.10%` vs. naive uncached frontier).
- **Five-Model Heavy Gauntlet ([`live_heavy_5model_gauntlet.json`](results/v040/final/live_heavy_5model_gauntlet.json)):** `~5.1M` live prompt tokens across `jev-1.14`, `deepseek-v4.1-flash`, `glm-5.3-flash`, `subq-savant-1.4-free`, and `muse-ember-1.1`: `16/16` deterministic accuracy, `98.81%–99.73%` warm KV hit, `0` spills.
- **Hot-Path Microbenchmarks (Linux x64 WSL2, [`hotpath_linux_wsl2.json`](results/v040/linux_wsl2/hotpath_linux_wsl2.json)):** `prefix_sha256_16k_incremental_buf` **`119 ns`** (`0` allocs, `728.6x` vs. v0.1.0), `mcp_bm25_search_refs_into_256` **`2.78 µs`** (`0` allocs, `458x`), `scrubber_clean_64k_cow` **`92.64 µs`** (`0` allocs, `4.65x`), `sse_frame_1000_events` **`52.11 µs`** (`2` allocs, `1,613x` less heap), `tui_hud_dirty_skip_120x40` **`29 ns`** (`0` allocs), deferred MCP schema **`234 B`** (`-99.62%` wire bytes).

</details>

---

## Verification, Formal Proofs and Security

| Gate / Audit | Verified Outcome (Current) | Reference |
| --- | --- | --- |
| Static & Anti-Benchmaxxing Judge | **`26,996`** prod LoC (`<= 27,000`), `0` clippy warnings (default & minimal), `0` double locks, `0` hardcoded defaults, `0` `benchmax_hits` | [`scripts/static_judge.py`](scripts/static_judge.py) |
| Test Suites | **`239/239`** Windows MSVC (`0` failures, `1` ignored micro-benchmark) + **`235/235`** Linux x64 WSL2 (`v1.0.0`) | [`crates/`](crates/) |
| Release Footprint & Latency | **`5.01 MiB`** (`5,251,584 B`) Win (`8.67 ms` min / `9.06 ms` med `--version`, `50.62 ms` TTFI) / **`4.85 MiB`** (`5,087,024 B`, `1.31 ms` med, `v1.0.0`) Linux | [`Cargo.toml`](Cargo.toml) |
| TLA+ / TLC Formal Proof | **`19` specs / `25/25` TLC runs** (`570,729` generated / `106,412` distinct states, **`0` violations**), including `VerdictCacheSoundness`, `CasDiskTwoPhaseCommitAndRewind`, `MultiClientSessionAndCancellation`, and `WireProtocolSecurityAndCacheKeySoundness` | [`specs/tla/tlc-results.json`](specs/tla/tlc-results.json) |
| OS Chaos & Security Hardening | **`5/5`** OS chaos tests (`0` orphan processes), 5-layer security hardening sweep, `RUSTSEC-2026-0709` (`rquickjs 0.15.0`) + `RUSTSEC-2026-0459` (`rusqlite 0.41.1`), `WorkspaceWrite` default + credential read/write denies | [`crates/evitern-cli/tests/chaos_suite.rs`](crates/evitern-cli/tests/chaos_suite.rs), [`docs/security-audit-v040.md`](docs/security-audit-v040.md) |

Run the full local verification suite:

```sh
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo clippy --locked --offline -p evitern-cli --no-default-features --all-targets -- -D warnings
cargo test --locked --offline --workspace
python3 scripts/static_judge.py
```

---

## Research Papers and Documentation

- **v1.0.0 Architecture & Cross-Version Comparative Research Paper:** [Markdown Edition (`docs/aevitern-v100-architecture-research-paper.md`)](docs/aevitern-v100-architecture-research-paper.md)
- **v0.6.0 Ultra-Long Context KV-Cache Research Paper (`LEGIT / VERIFIED` by Gemini 4 Carbon High):**
  - [Markdown Edition (`docs/aevitern-v060-kv-cache-research-paper.md`)](docs/aevitern-v060-kv-cache-research-paper.md)
  - [PDF Edition (`docs/aevitern-v060-kv-cache-research-paper.pdf`)](docs/aevitern-v060-kv-cache-research-paper.pdf) ([Typst source](docs/aevitern-v060-kv-cache-research-paper.typ))
- [v0.4.0 KV-Cache Architecture & Empirical Research Paper (PDF)](docs/aevitern-v040-kv-cache-research-paper.pdf) ([Typst source](docs/aevitern-v040-kv-cache-research-paper.typ))
- [v0.4.0 Full-Stack Security Audit](docs/security-audit-v040.md)
- [Architecture & KV-Cache Crossover Paper (v0.1.0–v0.2.0)](docs/aevitern-architecture-and-kv-crossover-paper.md)
- [ADR-001: Primary-Source Conflict Resolution](docs/ADR-001-reconciliation.md)
- [Asymmetric 90/10 Role Routing Guide](docs/asymmetric-role-routing.md)
- [20-Invariant Formal Audit & Counterexample Ledger](docs/invariant-ledger.md)
- [Changelog](CHANGELOG.md)

## License

MIT. See [LICENSE](LICENSE).
