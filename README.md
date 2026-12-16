# aevitern

**A minimalist, KV-cache-optimal, crash-durable Rust terminal coding-agent harness.**

[![CI](https://github.com/thelastbodhisattva/aevitern/actions/workflows/ci.yml/badge.svg)](https://github.com/thelastbodhisattva/aevitern/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/thelastbodhisattva/aevitern?include_prereleases&label=release)](https://github.com/thelastbodhisattva/aevitern/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](Cargo.toml)
[![Binary](https://img.shields.io/badge/binary-%3C%205%20MiB%20static-brightgreen.svg)](#installation)

[Install](#installation) · [Quickstart](#quickstart) · [Architecture](#architecture) · [CLI & TUI](#cli-and-tui-reference) · [Benchmarks](#live-multi-model-benchmarks) · [Verification](#verification-and-security) · [Research Paper](docs/aevitern-v040-kv-cache-research-paper.pdf)

<p align="center">
  <img src="figures/aevitern-demo.gif" alt="Live aevitern heavy session over 8 Rust files (559,572 prompt tokens, 11/11 deterministic pass, 99.81% warm KV-cache hit, jev-1.14 System-1 triage, /ste toggle, keep-alive heartbeat, and 3-worker staggered swarm)" width="100%" />
  <br />
  <sub><em>Recorded live: 8 real Rust files (184 KB), 559,572 prompt tokens, 11/11 deterministic pass, 99.81% warm KV hit, native System-1 triage, mid-session <code>/ste</code>, HTTPS keep-alive, and 3-worker staggered swarm.</em></sub>
</p>

---

## Why `aevitern`?

Coding agents burn most of their API budget re-prefilling invalidated KV caches, lose state on mid-step crashes, and ship heavy runtime stacks. `aevitern` (`evitern`) solves those failure modes in one static Rust binary:

- **Persistent ~99% KV-cache reuse:** Freezes prompt prefixes byte-for-byte across turns, idle gaps, and multi-worker fanouts, cutting live cost per passing task by **87.10%** and wire bytes by **62.60%**.
- **Single-commit crash durability:** Stores step state, tool-effect replay guards, compressed BLAKE3 file snapshots, and lossless transcripts inside one SQLite WAL database (`synchronous = FULL`).
- **Sandboxed execution and independent verification:** Runs model-generated orchestration inside a frozen QuickJS sandbox (`codemode`) and gates patches through host tests (`Stage A`) before a clean-context diff review (`Stage B`).
- **Zero-dependency single binary:** Compiles three Rust crates (`6,711` production LoC) into one `< 5 MiB` static executable with bundled SQLite (`3.54.1`) and pure-Rust `rustls` TLS. You bring your own provider, model, and API key.

## Installation

### One-Line Verified Installers (Recommended)

The installers detect your OS and CPU architecture, verify the `SHA256SUMS.txt` digest before extracting, install `evitern` into your user `PATH`, and clear macOS Gatekeeper quarantine attributes.

**macOS & Linux:**
```sh
curl -fsSL https://github.com/thelastbodhisattva/aevitern/releases/latest/download/install.sh | sh
```

**Windows (PowerShell):**
```powershell
irm https://github.com/thelastbodhisattva/aevitern/releases/latest/download/install.ps1 | iex
```

### Prebuilt Release Binaries

Download archives directly from [GitHub Releases](https://github.com/thelastbodhisattva/aevitern/releases):

| Platform | Archive |
| --- | --- |
| Windows (x64) | `evitern-v0.4.0-windows-x64.zip` |
| Windows (ARM64) | `evitern-v0.4.0-windows-arm64.zip` |
| macOS (Apple Silicon) | `evitern-v0.4.0-macos-apple-silicon.tar.gz` |
| macOS (Intel x64) | `evitern-v0.4.0-macos-intel.tar.gz` |
| Linux (x64) | `evitern-v0.4.0-linux-x64.tar.gz` |
| Linux (ARM64) | `evitern-v0.4.0-linux-arm64.tar.gz` |

### From Source or crates.io

Requires Rust `1.89+` (edition 2024):

```sh
# Build from source
git clone https://github.com/thelastbodhisattva/aevitern.git
cd aevitern
cargo build --locked --release --bin evitern

# Or install from crates.io (once published)
cargo install evitern-cli
```

## Quickstart

`evitern` ships with zero hardcoded models, providers, or credentials.

```sh
# 1. Configure your provider, model roles, and optional System-1 router
evitern init

# 2. Launch the Ratatui terminal HUD backed by a crash-durable SQLite ledger
evitern tui --db .evitern/ledger.sqlite

# 3. Run the two-stage execution-backed verifier against a repository
evitern verify --repo . --test-cmd "cargo test --offline" --problem "Fix parser edge case"
```

<details>
<summary><strong>Non-interactive setup and full <code>evitern.toml</code> example</strong></summary>

```sh
evitern init --non-interactive \
  --mode solo \
  --provider my-provider \
  --protocol openai \
  --base-url https://api.example.com/v1 \
  --api-key-env MY_API_KEY \
  --coordinator-model my-model \
  --system1-protocol system_one \
  --system1-base-url https://api.example.com/systemone/v1/systemone \
  --system1-model my-s1-model \
  --verify
```

```toml
output_style = "default" # "default" | "ste80"

[orchestration]
mode = "solo"            # "solo" | "asymmetric"
soft_water_ratio = 0.6
working_ledger_max_tokens = 500
max_host_cmd_timeout_s = 86400
allow_disjoint_write_swarm = false
kv_keepalive_interval_s = 120

[providers.gateway]
protocol = "open_ai_compatible"
base_url = "https://api.example.com/v1"
auth_mode = "api_key"
api_key_env = "MY_API_KEY"

[roles.coordinator]
provider = "gateway"
model = "your-frontier-model"
effort = "high"
```

</details>

## Architecture

```mermaid
flowchart LR
    TUI["TUI HUD / CLI (evitern-cli)"] --> PREFIX["Frozen Prefix Pipeline & StickyKeyPool"]
    PREFIX --> TRANSPORT["LlmTransport (HTTP/1.1 Affinity + System-1)"]
    TRANSPORT --> CODEMODE["QuickJS Codemode Sandbox (tools.* / models.*)"]
    CODEMODE --> LEDGER["SQLite WAL + BLAKE3 LZ77 CAS (evitern-core)"]
    LEDGER --> VERIFY["Two-Stage Verifier (Stage A Host Tests -> Stage B Diff Review)"]
```

### Workspace Crates

| Crate | Path | Responsibility |
| --- | --- | --- |
| `evitern-core` | [`crates/evitern-core`](crates/evitern-core) | SQLite WAL ledger, LZ77/RLE BLAKE3 CAS, KV-cache invariance, OptChat sawtooth tree, MCP BM25 registry, secret scrubber, config and prompt contracts |
| `evitern-runtime` | [`crates/evitern-runtime`](crates/evitern-runtime) | QuickJS `codemode` sandbox, direct `hyper-rustls` HTTP/1.1 keep-alive & System-1 transport, two-stage verifier, OS process-group isolation, anti-leak eval harness |
| `evitern-cli` | [`crates/evitern-cli`](crates/evitern-cli) | `evitern` binary, interactive setup wizard, dirty-skip Ratatui HUD, live protocol probes, and OS chaos harnesses |

### Key Engineering Mechanisms

- **Frozen Prefix & Swarm Stability (`kv_cache.rs`, `optchat.rs`, `mcp.rs`, `transport.rs`):** Serializes prompts strictly as `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]` verified by `PrefixInvarianceGuard` and `IncrementalPrefixHasher` (`119 ns`, `0` allocs). Mid-window memory updates, MCP tool/skill additions, role changes, and `/ste` toggles append trailing user notices and fold into `[system]` only at lockstep compaction boundaries. `KvSpillDetector`, closed-loop `AdaptiveSwarmThrottle::next_wave`, `KvKeepAliveScheduler`, and single-socket HTTP/1.1 per-session affinity (`affinity_clients` LRU) maintain ~99% warm cache hits across turns, idle gaps, and worker fanouts.
- **Crash-Durable Ledger (`ledger.rs`):** Unifies step transitions, `safe` vs. `unsafe` tool-effect replay guards (transitioning in-flight unsafe effects to non-replayable `uncertain` on crash), `PRAGMA data_version` cross-process CAS coherency, fail-closed `write_paths` allowlists, `ConflictPolicy::Refuse` branch commits, and an append-only `<= 500`-token `working_ledger`.
- **Sandboxed QuickJS `codemode` & Native System-1 (`codemode.rs`):** Exposes one fixed `codemode` tool schema with IIFE-locked, `Object.freeze`'d `tools.*` (`read_file`, `read_files_batch`, `write_file`, `run_cmd`, `search_tools`, `compact_now`, `zoom`) and deadline-aware semaphore-bounded System-1 triage (`models.classify`, `models.extract`, native `ProtocolFormat::SystemOne` `decide`). Every host binding returns `{ ok: true, data } | { ok: false, error }` without throwing.
- **Built-In ~80% ASD-STE100 Contract & Opt-In `/ste` (`prompt.rs`):** Ships a 238-word (`~366`-token) model-agnostic `[system]` contract. Internal machine-to-machine handoffs use compact ~80% ASD-STE100; user-facing replies remain natural prose unless you opt in via `output_style = "ste80"`, `--output-style ste80`, or `/ste on`.
- **Two-Stage Verifier (`verifier.rs`):** Stage A runs host compilation and tests deterministically (`$0.00`) and hashes the workspace (including untracked non-ASCII files via `git -c core.quotePath=false status --porcelain -uall -z`) for TOCTOU drift detection. Stage B runs a clean-context diff review over SQLite and `git diff` state only after Stage A exits `0`.

## CLI and TUI Reference

### CLI Subcommands

| Command | Alias | Purpose |
| --- | --- | --- |
| `evitern init` | `setup` | Configure providers, role bindings, and System-1 interactively or via `--non-interactive` |
| `evitern roles [--guide]` | | Inspect active role bindings or print the asymmetric 90/10 routing guide |
| `evitern tui [--db PATH]` | | Launch the dirty-skip Ratatui HUD (`29 ns` idle frame) |
| `evitern codemode --code JS` | | Execute a sandboxed QuickJS script against a confined workspace |
| `evitern verify --repo DIR --test-cmd CMD` | | Run Stage-A host tests + TOCTOU hash and optional Stage-B diff review |
| `evitern probe --base-url URL ...` | | Run live protocol and KV-cache prefix-reuse probes |
| `evitern chaos <sigkill\|deadline\|window-freeze>` | | Run real OS crash, process-tree teardown, and prefix-freeze chaos suites |

### TUI Slash Commands

| Slash Command | Action |
| --- | --- |
| `/roles` | Show configured coordinator, reviewer, worker, and System-1 bindings |
| `/ste [on\|off]` | Toggle user-facing ~80% ASD-STE100 prose without breaking the active KV prefix |
| `/dream` | Queue a background memory consolidation pass for the next compaction boundary |
| `/memory` | Inspect frozen memory view and pending mid-window updates |
| `/compact` | Trigger an atomic OptChat compaction and lockstep epoch swap |
| `/think` | Toggle ANSI-sanitized reasoning trace display in the HUD |
| `/quit` | Persist state cleanly and exit the TUI |

## Live Multi-Model Benchmarks

All live benchmarks issue real HTTPS requests over real `aevitern` Rust source files with deterministic exact-symbol grading (zero synthetic stubs).

<p align="center">
  <img src="figures/v040_cost_wire_hillclimb.png" alt="Three-way cost-per-success and wire-bytes hillclimb comparison" width="49%" />
  <img src="figures/v040_kv_turn_trajectory.png" alt="16-turn warm KV-cache hit trajectory across four live models" width="49%" />
</p>

### 1. Three-Way End-to-End Cost-Per-Success Hillclimb

Measured over an 8-task coding-audit workload on 6 real `aevitern` Rust files ([`results/v040/final/live_cost_per_success.json`](results/v040/final/live_cost_per_success.json)):

| Strategy | Pass Rate | Cost / Success | Wire Bytes / Success | p95 Wall | Savings vs. Naive |
| --- | ---: | ---: | ---: | ---: | ---: |
| Naive Frontier Uncached (`muse-ember-1.1`) | 6/8 | `$0.027082` | `207.6 KB` | `4,789 ms` | baseline |
| Frozen-KV Frontier (`v0.3.0`, `muse-ember-1.1`) | **8/8** | `$0.006906` | `162.3 KB` | `5,009 ms` | `-74.5%` $/pass |
| **Hillclimbed Full Stack (`v0.4.0`: `jev-1.14` + `deepseek-v4.1-flash` + `muse-ember-1.1`)** | **8/8** | **`$0.003494`** | **`77.6 KB`** | **`3,362 ms`** | **`-87.10%` $/pass / `-62.60%` wire** |

### 2. Five-Model Heavy Live Gauntlet

Compiled-Rust end-to-end gauntlet (`~5.1M` live prompt tokens over 8 real Rust files, `180,773 B` / `~50K-56K` tokens) including a mid-session `32 s` idle + `send_kv_keepalive` check ([`results/v040/final/live_heavy_5model_gauntlet.json`](results/v040/final/live_heavy_5model_gauntlet.json)):

| Model | Phase 2 (16-Turn Frozen KV) | Warm KV Hit | GCD Page | Spills | Post-Idle T9 Hit | Cost vs. Cold | Phase 3 (5-Worker Swarm) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `jev-1.14` (System 1) | 16/16 file + 16/16 diff triage (p50 `432 ms`) | n/a | n/a | n/a | n/a | n/a | 24-item `classify` `669 ms` |
| `deepseek-v4.1-flash` | **16/16** | **99.73%** | `128` | **0** | **99.73%** | **-83.88%** | **5/5** (`79.83%` avg, 1 spill) |
| `glm-5.3-flash` | **16/16** | **98.81%** | `32` | **0** | **98.28%** | **-83.12%** | **5/5** (`79.67%` avg, 1 spill) |
| `subq-savant-1.4-free` | **16/16** | **99.65%** | `128` | **0** | **99.63%** | **-83.56%** | **5/5** (**99.79%** avg, **0** spills) |
| `muse-ember-1.1` | **16/16** | **99.72%** | `128` | **0** | **99.81%** | **-83.26%** | **5/5** (**99.68%** avg, **0** spills) |

<details>
<summary><strong>Offline Hot-Path Microbenchmarks (Linux x64 WSL2, <code>v0.4.0</code> vs. <code>v0.1.0</code>)</strong></summary>

Measured via `cargo run --release --example hotpath_bench` ([`results/v040/linux_wsl2/hotpath_linux_wsl2.json`](results/v040/linux_wsl2/hotpath_linux_wsl2.json)):

| Hot Path | v0.1.0 | v0.4.0 (Linux x64) | Improvement |
| --- | ---: | ---: | ---: |
| `prefix_sha256_16k_incremental_buf` | `86.7 µs` (`47.2 KB`) | **`119 ns` (`0` allocs, `0 B`)** | **728.6x faster** |
| `mcp_bm25_search_refs_into_256` | `1,272.3 µs` (`11,069` allocs) | **`2.78 µs` (`0` allocs, `0 B`)** | **458x faster** |
| `optchat_push_200_msgs` | `4,115.7 µs` (`37,966` allocs) | **`22.65 µs` (`6` allocs)** | **181.7x faster / 6,328x fewer allocs** |
| `scrubber_clean_64k_cow` | `430.9 µs` (`1,413` allocs) | **`92.64 µs` (`0` allocs, `0 B`)** | **4.65x faster** |
| `sse_frame_1000_events` | `148.4 µs` (`3,002` allocs, `100 KB`) | **`52.11 µs` (`2` allocs, `62 B`)** | **2.85x faster / 1,613x less heap** |
| `tui_hud_dirty_skip_120x40` | `196.1 µs` (full layout) | **`29 ns` (`0` allocs, `0 B`)** | **6,763x faster idle frame** |
| Deferred MCP schema bandwidth | `60,965 B` (256 tools inline) | **`234 B`** | **-99.62% wire bytes** |

</details>

## Verification and Security

| Gate / Audit | Verified Outcome | Reference |
| --- | --- | --- |
| Static & LoC Judge | `6,711` prod LoC (`<= 8,500`), `0` clippy warnings, `0` double locks, `0` hardcoded defaults | [`scripts/static_judge.py`](scripts/static_judge.py) |
| Dual-Platform Test Suites | **117/117** Windows MSVC + **118/118** Linux x64 WSL2 tests (`>200,000` seeded property cases) | [`crates/`](crates/) |
| TLA+ / TLC Formal Proof | **13/13** specs / **19** runs (`343,430` generated / `98,895` distinct states, **`0` violations**) | [`results/v040/final/tlc_final.json`](results/v040/final/tlc_final.json) |
| Dual-Platform OS Chaos | **3/3** passed on Windows MSVC (`394 ms` teardown, `0` orphans) & Linux WSL2 (`84 ms`, `0` orphans) | [`crates/evitern-cli/src/chaos.rs`](crates/evitern-cli/src/chaos.rs) |
| 6-Layer Security & RustSec Audit | **26/26** audit findings closed (`SEC-01`..`SEC-26`), `RUSTSEC-2026-0459` patched (`rusqlite 0.41.1` / SQLite `3.54.1`), **38** pre-release bugs fixed | [`docs/security-audit-v040.md`](docs/security-audit-v040.md) |

Run the full local verification suite:

```sh
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace
python3 scripts/static_judge.py
```

## Research Paper and Documentation

- [v0.4.0 KV-Cache Architecture & Empirical Research Paper (PDF)](docs/aevitern-v040-kv-cache-research-paper.pdf) ([Typst source](docs/aevitern-v040-kv-cache-research-paper.typ))
- [v0.4.0 Full-Stack Security Audit](docs/security-audit-v040.md)
- [Architecture & KV-Cache Crossover Paper (v0.1.0-v0.2.0)](docs/aevitern-architecture-and-kv-crossover-paper.md)
- [ADR-001: Primary-Source Conflict Resolution](docs/ADR-001-reconciliation.md)
- [Asymmetric 90/10 Role Routing Guide](docs/asymmetric-role-routing.md)
- [20-Invariant Formal Audit & Counterexample Ledger](docs/invariant-ledger.md)
- [Changelog](CHANGELOG.md)

## License

MIT. See [LICENSE](LICENSE).
