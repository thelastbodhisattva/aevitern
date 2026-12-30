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
| Windows (x64) | `evitern-v1.2.1-windows-x64.zip` |
| Windows (ARM64) | `evitern-v1.2.1-windows-arm64.zip` |
| macOS (Apple Silicon) | `evitern-v1.2.1-macos-apple-silicon.tar.gz` |
| macOS (Intel x64) | `evitern-v1.2.1-macos-intel.tar.gz` |
| Linux (x64) | `evitern-v1.2.1-linux-x64.tar.gz` |
| Linux (x64 static musl) | `evitern-v1.2.1-linux-x64-musl.tar.gz` |
| Linux (ARM64) | `evitern-v1.2.1-linux-arm64.tar.gz` |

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

<p align="center">
  <img src="figures/aevitern-architecture.gif" alt="Animated aevitern v1.2.0 architecture walkthrough: Frozen KV Prefix, OptChat v2 Shadow Sawtooth, 9+1 Parallel Tools + QuickJS CodeMode + SwarmBoard, and OS Sandbox + SQLite WAL + BLAKE3 CAS + Two-Stage Verifier" width="100%" />
  <br />
  <sub><em>4-stage architecture walkthrough: (1) Frozen Prefix &amp; 100% <code>B=128</code> KV reuse, (2) <code>OptChat v2</code> non-blocking shadow swap &amp; lossless <code>recall_history</code>, (3) 9+1 parallel wire tools, lazy QuickJS <code>CodeMode</code> &amp; <code>SwarmBoard</code>, and (4) OS sandbox, SQLite WAL + BLAKE3 CAS &amp; Two-Stage Verifier. <a href="figures/aevitern-architecture.mp4">60fps HD MP4</a> · <a href="scripts/render_architecture_animation.py">Generator script</a></em></sub>
</p>

### Workspace Crates

| Crate | Path | Responsibility |
| --- | --- | --- |
| `evitern-core` | [`crates/evitern-core`](crates/evitern-core) | SQLite WAL ledger, BLAKE3 CAS & baseline tombstones, `OptChat v2` shadow sawtooth FSM, KV-cache invariance & `EpochCoordinator`, MCP BM25 registry, `SecretScrubber`, `toml` config, reasoning & prompt contracts |
| `evitern-runtime` | [`crates/evitern-runtime`](crates/evitern-runtime) | Unified `SessionEngine`, native parallel wire tools (`tools.rs`), atomic `tx_patch` v2 (`patch_tx.rs`), lazy QuickJS `codemode`, polyglot `LspMux` & `repo_map`, tri-provider `LlmTransport`, `branch_and_fold` subagents (`swarm_exec.rs`), OS sandbox (`sandbox.rs`, `process.rs`), stdio/HTTP MCP client, polyglot two-stage verifier |
| `evitern-cli` | [`crates/evitern-cli`](crates/evitern-cli) | `evitern` binary, 1-key setup wizard, dirty-skip Ratatui TUI HUD, headless `run`/`solve`, detachable `daemon`/`attach`, full-duplex stdio ACP server (`acp.rs`), OS chaos test suite |

### Key Engineering Mechanisms

- **Frozen Prefix & Tri-Provider KV Parity (`kv_cache.rs`, `session_engine.rs`, `tui.rs`, `transport.rs`, `thinking.rs`):** Serializes prompts as `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]` under live per-block `PrefixInvarianceGuard` verification in both interactive `tui.rs` and headless `SessionEngine::run_until_done` (`blake3::Hasher` via `hash_hdr` / `feed_blk`). Preserves `thinking`/`redacted_thinking` blocks across prior Anthropic turns (4-slot `cache_control`, opt-in `ttl: "1h"`, adaptive thinking, matching keep-alive payloads), round-trips OpenAI `/v1/responses` `encrypted_content` with flat tool schemas, and round-trips Native Gemini `cachedContent` + `thoughtSignature`.
- **OptChat v2 Endless Session & Background `/dream` Consolidation (`optchat.rs`, `ledger.rs`, `session_engine.rs`, `tui.rs`):** Distills older turns in the background at `70%` context (`ShadowCompactionFsm`) via `resolve_scout_binding` (`system1 -> worker -> coordinator`) without mutating the hot KV prefix. Swaps in `0 ms` at `85%` or `/compact` while preserving concurrent tail turns, falls back to Tier-1 zero-LLM deterministic folding (`fold_stale_tool_messages`) when needed, and exposes read-only `recall_history` for secret-scrubbed SQLite transcript zoom. `/dream` runs an out-of-band `roles.system1` state-machine consolidation pass (`KNOWN -> TOOLS -> PATTERN -> OP`: `NEW`, `UPDATE`, `FORGET`, `LEAVE` with anti-hedging filtering) that writes `MemoryAction::{Promote, Consolidate, Tombstone}` to SQLite and stages `MemoryEpochState::SwapReady` with `0%` mid-epoch KV drift.
- **Polyglot Editing, LSP Deltas, `CodeMode`, and `SwarmBoard` (`patch_tx.rs`, `tools.rs`, `codemode.rs`, `lsp_client.rs`, `swarm_exec.rs`):** Atomic multi-file `tx_patch` v2 handles `create|modify|delete|rename`, CRLF preservation, minimum-common-indent rebasing, bottom-to-top hunk splicing, `scope::name` symbol selectors, and net-new LSP 3.17 diagnostic deltas (`rust-analyzer`, `gopls`, `basedpyright`/`pyright`, `vtsls`/`typescript-language-server`, `clangd`, `jdtls`, `blood lsp`). `codemode` runs behind lazy `OnceLock` QuickJS workers sharing the same Rust `HostCtx` primitives. Concurrent wave workers share a deterministic `8 KiB` scrubbed `<shared_wave_context>` manifest in their `system` prompt (`build_shared_wave_prefix`) and exchange dead ends and cross-file contracts mid-wave through an in-process bounded `SwarmBoard` (`tools.swarm_note(dead_end|contract|bug|note)`, `<= 32` scrubbed `240 B` notes/wave) piggybacked onto the tail of unread sibling tool results (`0` extra chat turns, `0%` KV-prefix drift).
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

Unified color-coded compilation across `v0.4.0` (**Amber**), `v0.6.0` (**Blue**), `v1.0.0` (**Violet**), and `v1.2.0` (**Emerald**). Every curve, bar, and table cell reads directly from version-controlled live telemetry ([`results/v040/`](results/v040/), [`results/v060/`](results/v060/), [`results/v100/`](results/v100/), [`results/v120/`](results/v120/)) via [`scripts/plot_cross_version_benchmarks.py`](scripts/plot_cross_version_benchmarks.py) with `T0 cached_tokens = 0` verified on every scaling tier and `0` synthetic numbers.

<p align="center">
  <img src="figures/benchmarks_cross_version_kv_scaling.png" alt="Cross-version 4M-context KV-cache hit rate and Cold-to-Warm TTFT speedup compilation across v0.4.0 (Amber), v0.6.0 (Blue), v1.0.0 (Violet), and v1.2.0 (Emerald)" width="49%" />
  <img src="figures/benchmarks_cross_version_agent_and_speed.png" alt="Cross-version hermetic --resume coding trajectory and verification/speed progression across v0.4.0, v0.6.0, v1.0.0, and v1.2.0" width="49%" />
</p>

| Release (Color) | Live Workload & Model | Peak Context | Warm KV Hit % | Peak TTFT Speedup | Oracle & Hygiene | Key Verified Result |
| --- | --- | ---: | ---: | ---: | --- | --- |
| **`v1.2.0` / `v1.2.1`** *(Emerald)* | 5-phase `--hermetic` `--resume`, 3-wave sequential `--resume`, mandatory 3-worker Rust swarm, direct-HTTP & Rust `LlmTransport` 4M ladders (`subq-savant-1.5`) | **`3,643,013`** (control) / **`3,599,351`** (Rust) | Rust 4M (`250K–2.0M`): **`99.97%–99.995%`** (`3.60M` warm hits `99.999%`, `1` T1 cold miss); Direct-HTTP 4M control: **`99.94%–99.9965%`**; `--resume`: **`94.16%`** / **`94.33%`**; 3-wave sequential: **`95.42%`** / **`95.55%`**; 3-worker Rust swarm: **`89.21%`** / **`90.40%`** | **`10.93x`** control (`120.5 s -> 11.0 s`); **`9.47x`** (`1.0M`) / **`21.3x`** warm-hit (`3.60M`) Rust | **`10/10`** coding, **`10/10`** 3-wave seq., **`3/3`** mandatory swarm (`0` spills, `0` guard drifts) | `100%` prior `B=128` retention across `--resume`; `2,048` Turn-0 cross-worker cached tokens in 3-worker swarm; **`12.95x`** glob, **`11.75x`** token est, **`8.83x`** rewind |
| **`v1.0.0`** *(Violet)* | 4-lang polyglot, 3-phase `--resume`, 4M ladder, `N=12` Go SWE (`subq-savant-1.4`) | **`3,699,810`** | **`99.83%–100.00%`** (`82.72%` 3-phase) | **`4.46x`** (`94.2 s -> 21.1 s`) | **`4/4`** smoke, **`4/4`** hard, **`8/8`** `--resume`, **`12/12`** SWE hygiene | `OptChat v2` + unified `SessionEngine` + `tx_patch` v2; `cli__cli-9938` PASS without pre-loaders |
| **`v0.6.0`** *(Blue)* | 20-turn 6.30M stress, autonomous patch, 4M ladder (`subq-savant-1.4-free`) | **`3,758,740`** | **`99.61%–99.99%`** (`99.48%` 20-turn) | **`5.50x`** (`98.8 s -> 18.0 s`) | `LEGIT / VERIFIED` (`47/47` SHA-256, `0` spills) | `100.00%` `B=128` efficiency across `45 s` idle pause; `3.29x` live gzip compression |
| **`v0.4.0`** *(Amber)* | 5-model heavy gauntlet (`5.1M` tokens), 3-way cost hillclimb | `~5.1M` cum. | **`98.81%–99.73%`** | `728.6x` prefix hash (`119 ns`) | **`16/16`** gauntlet, **`8/8`** hillclimb (`0` spills) | **`-87.10%`** `$/pass` (`$0.003494`/pass) and **`-99.62%`** deferred MCP wire bytes |

- **`v1.2.0` / `v1.2.1` (Emerald):** Stage 1 (`5,251,584 B`, SHA-256 `6bd617e1...`) lossless `--resume` cuts 5-phase turns from `49` to `25` (`126.89 s`, `94.16%` overall / `94.33%` warm, `98.90%–99.02%` on late 36K–45K turns). The 3-wave sequential `--resume` coding workload (`live_subq_v15_swarm_bench.json`, `6bd617e1...`, `swarm_calls = 0`) passes `10/10` in `151.32 s` (`95.42%` overall / `95.55%` warm, `0` spills). The mandatory 3-worker Rust swarm benchmark ([`live_rust_mandatory_swarm.json`](results/v121/live_rust_mandatory_swarm.json), `4,174,848 B`, SHA-256 `738eacde...`, `execute_subagent_swarm_hermetic`) spawns 3 parallel `Builder` workers (`3/3` `ok`, `3/3` files merged with CAS commit, `3/3` `SwarmBoard` notes, `3/3` oracle PASS, `0` `KvSpillDetector` spills, `2,048` Turn-0 cross-worker cached tokens, `89.21%` overall / `90.40%` warm KV in `85.02 s`). For 4M scaling, the compiled-Rust `LlmTransport` 4M ladder ([`live_rust_transport_4m_ladder.json`](results/v121/live_rust_transport_4m_ladder.json), `738eacde...`, `StickyKeyPool`, `PrefixInvarianceGuard` with `0` drifts, `KvSpillDetector`) sustains `99.97%–99.995%` warm KV (`100.0%` `B=128` retention) at `250K–2.0M` (`7.83x–9.47x` TTFT speedup) and `99.999%` warm hits (`11.45 s` / `10.46 s` vs `233.38 s` cold) at `3.60M` after `1` provider-side T1 cold miss; the companion direct-HTTP Python control ([`live_subq_v15_4m_regression.json`](results/v120/live_subq_v15_4m_regression.json), [`scripts/bench_subq_v15_4m.py`](scripts/bench_subq_v15_4m.py), `< 95%` script spill threshold) measures SubQ's provider-side prefix cache directly (`99.94%–99.9965%` up to `3.64M`). Reproducible via `crates/evitern-cli/examples/live_rust_kv_and_swarm_bench.rs`.
- **`v1.2.3` Scenario C Controlled Stress Suite ([`live_scenario_c_stress_suite.json`](results/v121/live_scenario_c_stress_suite.json), [`live_c2_subprocess_and_c4_ablation.json`](results/v122/live_c2_subprocess_and_c4_ablation.json), `0` guard drifts across all experiments):**
  - **C1 (`N=3` Repeated Trials @ `246K`):** `99.96% ± 0.00%` warm KV (`100.00% ± 0.00%` `B=128`), `4.94x ± 0.88x` TTFT speedup (`10.99 s -> 2.17 s`), `0` spills.
  - **C2 (Real OS Subprocess Restart @ `250K`, [`live_c2_subprocess_and_c4_ablation.json`](results/v122/live_c2_subprocess_and_c4_ablation.json)):** Fresh OS child process (PID `5392 -> 21904`) reconstructing `StickyKeyPool`, `PrefixInvarianceGuard`, `LlmTransport`, and messages solely from SQLite retains `99.94%` raw / `100.0%` `B=128` (`4,134.11 ms` TTFT, `0` drifts) vs. lossy subprocess control (PID `5392 -> 36068`) `0.0%` (`10,957.38 ms` TTFT, `-62.3%` first post-restart request TTFT).
  - **C3 (`240 s` Idle Wire Check @ `246K`):** `send_kv_keepalive_with_tools` fires `1`-output-token heartbeats (`246,144 / 246,185` cached, `99.98%` post-idle vs. `99.96%` control; SubQ TTL exceeds `240 s`, so no retention gain vs. control is claimed within `240 s`; live testing caught and fixed a hardcoded `temperature: 0.0` bug on reasoning models).
  - **C4 (4-Arm 3-Worker Ablation @ `64K`):** Full coordinated (`99.89%` sib T0, `113,309` uncached, `0` spills) vs. combined warmup-and-stagger ablation (`-Leader/Stagger`: `10.85%` sib T0, `313,717` unc) vs. `-SharedKey` (`0.00%` sib T0, `338,089` unc, `2` spills) vs. `-HeaderInv` (`0.00%` sib T0, `338,149` unc, `2` spills).
  - **C5 (`OptChat v2` Live Epoch Transition @ `122K`):** `100.00%` `B=128` retention on live turns while background `ShadowCompactionFsm` runs (`Compacting`), `1,060 µs` (`1.06 ms`) atomic `apply_ready_shadow_swap` preserving concurrent tail turns verbatim, `99.71%` prompt reduction (`122,332 -> 351` tokens), `7` lossless SQLite archive entries, and `100.00%` `B=128` warm hit on Epoch 2.
- **`v1.0.0` (Violet):** Passes `4/4` unseen polyglot smoke (Rust, Python, Node, Go), `4/4` multi-file stress, `8/8` 3-phase `--hermetic` `--resume` (`115.05 s`), and `12/12` zero-cheating Pure-Go Multi-SWE-bench forensic hygiene (`6.96M` tokens, `97.23%` `B=128` KV).
- **`v0.6.0` (Blue):** Independently audited over `26m 28s` (`1,588.32 s`, `0.00` recomputation drift), sustaining `99.48%` raw warm KV across 20 full-repo turns (`6.30M` tokens) and `99.61%–99.99%` up to `3.76M` live tokens.
- **`v0.4.0` (Amber):** Established the frozen-KV baseline across five live models (`jev-1.14`, `deepseek-v4.1-flash`, `glm-5.3-flash`, `subq-savant-1.4-free`, `muse-ember-1.1`) and zero-alloc Rust hot paths (`119 ns` incremental SHA-256, `29 ns` dirty-skip TUI HUD).

---

## Verification, Formal Proofs and Security

| Gate / Audit | Verified Outcome (Current) | Reference |
| --- | --- | --- |
| Static & Anti-Benchmaxxing Judge | **`26,997`** prod LoC (`<= 27,000`), `0` clippy warnings (default & minimal), `0` double locks, `0` hardcoded defaults, `0` `benchmax_hits` | [`scripts/static_judge.py`](scripts/static_judge.py) |
| Test Suites | **`240/240`** Windows MSVC (`0` failures, `1` ignored micro-benchmark) + **`235/235`** Linux x64 WSL2 (`v1.0.0`) | [`crates/`](crates/) |
| Release Footprint & Latency | **`5.01 MiB`** (`5,251,584 B`) Win (`8.67 ms` min / `9.06 ms` med `--version`, `50.62 ms` TTFI) / **`4.85 MiB`** (`5,087,024 B`, `1.31 ms` med, `v1.0.0`) Linux | [`Cargo.toml`](Cargo.toml) |
| Bounded Model Checking (TLA+ / TLC) | **`19` specs / `25/25` TLC runs** (`570,729` generated / `106,412` distinct abstract states, **`0` violations** across finite bounds) | [`specs/tla/tlc-results.json`](specs/tla/tlc-results.json) |
| OS Chaos & Security Hardening | **`5/5`** OS chaos tests (`0` orphan processes), 5-layer security hardening sweep, `RUSTSEC-2026-0709` (`rquickjs 0.15.0`) + `RUSTSEC-2026-0459` (`rusqlite 0.41.1`), `WorkspaceWrite` default + credential read/write denies | [`crates/evitern-cli/tests/chaos_suite.rs`](crates/evitern-cli/tests/chaos_suite.rs), [`docs/security-audit-v120.md`](docs/security-audit-v120.md), [`docs/security-audit-v040.md`](docs/security-audit-v040.md) |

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

- **Aevitern KV-Cache Architecture Deep Dive (Prefix Invariance, Tri-Provider Wire Parity & Empirical Analysis):**
  - [Markdown Edition (`docs/aevitern-kv-cache-architecture-deep-dive.md`)](docs/aevitern-kv-cache-architecture-deep-dive.md)
  - [PDF Edition (`docs/aevitern-kv-cache-architecture-deep-dive.pdf`)](docs/aevitern-kv-cache-architecture-deep-dive.pdf) ([Typst source](docs/aevitern-kv-cache-architecture-deep-dive.typ))
- **v1.2.0 Systems Hardening, Formal Proof & `subq-savant-1.5` 3.64M-Token Research Paper:**
  - [Markdown Edition (`docs/aevitern-v120-research-paper.md`)](docs/aevitern-v120-research-paper.md)
  - [PDF Edition (`docs/aevitern-v120-research-paper.pdf`)](docs/aevitern-v120-research-paper.pdf) ([Typst source](docs/aevitern-v120-research-paper.typ))
  - [v1.2.0 Full-Stack 5-Layer Security Audit](docs/security-audit-v120.md)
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
