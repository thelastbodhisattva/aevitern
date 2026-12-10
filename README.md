# aevitern (`evitern`)

`aevitern` is a single-binary Rust terminal coding-agent harness designed for KV-cache prefix invariance, single-commit crash durability, zero-self-hypnosis verification, and cost-efficient asymmetric model routing.

The workspace compiles three crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) into one standalone **`4.63 MiB`** stripped Linux x64 `evitern` binary (`6,600` non-blank non-test production Rust lines, `146` active Linux/macOS/Windows-x64 crates / `209` total `Cargo.lock` packages across all 6 release targets, zero external `libssl`/`libcrypto`/`libsqlite3` dynamic dependencies, zero `Mutex::lock` double-lock hazards, zero hardcoded default models, providers, or API keys).

## Core Architecture

- **Single-Commit Crash Durability (`crates/evitern-core/src/ledger.rs`):** Unifies step state, tool-effect replay guards (`safe` vs. `unsafe` transitioning to non-replayable `uncertain` on crash), BLAKE3 content-addressed file snapshots, fail-closed `write_paths` allowlists, `ConflictPolicy::Refuse` CAS branch commits, lossless transcript logging, and an append-only `<= 500`-token `working_ledger` inside one SQLite WAL database (`synchronous = FULL`, `busy_timeout = 5000`).
- **Prefix-Frozen KV-Cache Physics (`crates/evitern-core/src/kv_cache.rs`, `optchat.rs`, `mcp.rs`):** Serializes prompts strictly as `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]`. Mid-window memory updates, MCP tool/skill additions, role edits, and `/ste` output-style toggles emit trailing user-message notices and fold into `[system]` only at compaction/reset boundaries. Includes immutable `(session_id, prefix_epoch_hash)` sticky cache keys, online supermajority GCD page-size detection, and deferred BM25 `tool_search`.
- **Sandboxed QuickJS `codemode` (`crates/evitern-runtime/src/codemode.rs`):** Exposes one fixed `codemode` tool schema running JavaScript over `tools.*` (`read_file`, `write_file`, `run_cmd`, `search_tools`, `compact_now`, `zoom`) and semaphore-bounded System-1 triage (`models.classify`, `models.extract`). Every host binding returns `{ ok: true, data } | { ok: false, error }` without throwing.
- **Built-In ~80% ASD-STE100 Runtime Contract & Opt-In `/ste` (`crates/evitern-core/src/prompt.rs`):** Ships a 238-word (`~366`-token) model-agnostic `[system]` contract. Internal machine-to-machine handoffs (subagent workers, Stage-B reviewer, `working_ledger` guidance) always enforce compact ~80% ASD-STE100 formatting; user-facing replies remain natural prose unless the user opts in via `evitern.toml` (`output_style = "ste80"`), `--output-style ste80`, or the KV-safe TUI `/ste [on|off]` toggle.
- **Two-Stage Execution-Backed Verifier (`crates/evitern-runtime/src/verifier.rs`):** Stage A runs host compilation and tests deterministically (`$0.00`) and auto-rejects any failing exit code. Stage B runs a clean-context independent diff review strictly over stored SQLite and `git diff` state only after Stage A exits `0`.
- **Four-Tier Orchestration (`crates/evitern-core/src/orchestrator.rs`):** Defaults to `solo` mode on single-task `K = 1` runs. Supports opt-in `asymmetric` 90/10 routing (frontier coordinator + parallel prefix-shared flash workers under single-flight prefix warmup, depth-1 cap, and disjoint `write_paths`), plus Unix process-group (`setpgid`/`killpg`) deadline teardown.
- **Minimalist Ratatui HUD (`crates/evitern-cli/src/tui.rs`):** Displays provider/model, role mode, warm KV hit %, KV efficiency %, detected GCD page size, cumulative cost, `[STE]` badge when active, context gauge, read-only thinking steps, and slash commands (`/roles`, `/ste [on|off]`, `/dream`, `/memory`, `/compact`, `/think`, `/quit`).

## Build and Test

Requires Rust `1.88+` (edition 2024).

```bash
# Format, strict clippy, and unified workspace tests
cargo fmt --all -- --check
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace

# Build single release binary
cargo build --offline --release

# Run static LoC / lock / hardcoded-default gate
python3 scripts/static_judge.py
```

## Quickstart

`evitern` ships with zero hardcoded default models or providers. Configure your own endpoint and role bindings interactively or via flags:

```bash
# Interactive setup wizard (writes evitern.toml)
evitern init

# Non-interactive Solo configuration with live connectivity verification
evitern init --non-interactive \
  --mode solo \
  --provider my-provider \
  --protocol openai \
  --base-url https://api.example.com/v1 \
  --api-key-env MY_API_KEY \
  --coordinator-model my-model \
  --verify

# Launch TUI HUD (optional --output-style ste80)
evitern tui --db .evitern/ledger.sqlite

# Inspect role routing and anti-inversion warnings
evitern roles
evitern roles --guide

# Run Stage-A / Stage-B verifier on a workspace repository
evitern verify --repo . --test-cmd "cargo test --offline" --problem "Fix parser edge case"
```

### Example `evitern.toml`

```toml
output_style = "default" # "default" | "ste80"

[orchestration]
mode = "solo"            # "solo" | "asymmetric"
soft_water_ratio = 0.6
working_ledger_max_tokens = 500
max_host_cmd_timeout_s = 86400
allow_disjoint_write_swarm = false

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

## v0.2.0 Footprint & Hot-Path Benchmarks

Replacing `reqwest`, `regex`, `chrono`, `uuid`, `thiserror`, `flate2`, `h2`, and default `rquickjs/bindgen` with direct `hyper` + `hyper-rustls` HTTP/1.1 keep-alive and redesigned core data structures reduced binary size by **55.4%** and accelerated hot paths by up to **136.5x** (measured with the counting-allocator harness `cargo run --release --example hotpath_bench`):

![Evitern v0.1.0 vs. v0.2.0 Hot-Path Performance and Release Footprint](figures/delusional_before_after.svg)

| Metric / Hot Path | v0.1.0 | v0.2.0 | Improvement |
| --- | ---: | ---: | ---: |
| Stripped Linux x64 binary (`target/release/evitern`) | 10.38 MiB | **4.63 MiB** | **-55.4%** (`0` OpenSSL/SQLite dyn deps) |
| Active crates (Linux/macOS/Win-x64) / `Cargo.lock` total | 368 / 368 | **146 / 209** | **-60.3%** active / **-43.2%** lockfile |
| Production Rust LoC (`static_judge.py`, default `rustfmt`) | 8,125 | **6,600** | **-18.8%** |
| `mcp_bm25_search_256` (FNV-1a postings + `select_nth_unstable_by`) | 1,272.3 µs (11,069 allocs) | **9.32 µs (41 allocs)** | **136.5x faster / 270x fewer allocs** |
| `optchat_push_200_msgs` (flat level/index vectors + ASCII fast-path) | 4,115.7 µs (37,966 allocs) | **68.49 µs (434 allocs)** | **60.1x faster / 87.5x fewer allocs** |
| `scrubber_clean_64k` (zero-regex token-jumping LUT scanner) | 430.9 µs (1,413 allocs) | **110.0 µs (1 alloc; 0 via `scrub_cow`)** | **3.92x faster / 1,413x fewer allocs** |
| `sse_frame_1000_events` (single-buffer lazy compaction) | 148.4 µs (3,002 allocs, 100 KB) | **65.04 µs (2 allocs, 192 B)** | **2.28x faster / 1,501x fewer allocs / 522x less heap** |
| `prefix_sha256_16k` (streaming SHA-256 + stack hex) | 86.7 µs (47.2 KB) | **82.50 µs (64 B)** | **734x less heap** |
| `ledger_effect_disk_full_fsync` (WAL `synchronous = FULL`) | 65.7 µs | **68.28 µs** | Bounded by `16.4 µs` raw POSIX 4 KiB `fsync` floor |

## Verification and Benchmark Summary

| Gate / Benchmark | Measured Outcome | Reference |
| --- | --- | --- |
| Static & LoC Judge | `6,600` prod LoC (`<= 8,500`), `0` clippy warnings, `55/55` tests (`>160,000` seeded property cases), `0` double locks, `0` hardcoded defaults, `2` audited `unsafe` blocks | `scripts/static_judge.py`, `docs/invariant-ledger.md` |
| TLA+ / TLC Model Checking | `10/10` specs verified (6 core + 4 hardened specs: `126,537` generated / `31,724` distinct states, `0` violations) | `results/delusional/tlc_all_10_after.json` |
| OS Crash & Deadline Chaos | `500/500` real `SIGKILL` cycles (`0` duplicate effects, `0` SQLite integrity failures); `85 ms` grandchild teardown (`0` orphans); `100%` window-freeze prefix identity | `results/delusional/chaos_*_after.json` |
| Live Wire KV-Cache Probes | Direct `hyper` + `hyper-rustls` HTTP/1.1 verified live (`99.40%` warm KV hit / `99.48%` KV efficiency on `deepseek-v4.1-flash`; `99.91%` seeded warm KV hit at `107K` tokens & `99.97%` 3-worker swarm hit in Phase 3) | `results/delusional/live_hyper_wire_probe.json`, `results/probes/` |
| Stage-A/B Verifier Injection | `0 / 6` false approvals on injected failing-test patches (`100%` rejected at Stage A, `$0.00`), plus BLAKE3 tree-hash TOCTOU and empty-diff rejection | `results/eval/benchmark-report.json` |
| Solo vs. 90/10 Crossover | `Solo` wins on cold compact 2-file tasks (`0.87x` asym/solo). Under warm prefix-shared KV caching (`97.6%–99.6%` KV hit), asymmetric 90/10 overtakes `Solo` at `~8K` tokens (`1.76x`), peaks at `8 files / ~61K` (`2.98x`, `4/4`), and reaches `3.63x` (`4/4`, faster wall time) on clean turn-1 `12 files / ~74K` runs | `results/crossover/`, `docs/aevitern-architecture-and-kv-crossover-paper.md` |

## Documentation

- [Architecture & KV-Cache Crossover Research Paper](docs/aevitern-architecture-and-kv-crossover-paper.md)
- [ADR-001: Primary-Source Conflict Resolution](docs/ADR-001-reconciliation.md)
- [Asymmetric 90/10 Role Routing Guide](docs/asymmetric-role-routing.md)
- [20-Invariant Formal Audit & Counterexample Ledger](docs/invariant-ledger.md)
- [Independent Phase 2 Code Audit](docs/phase2-code-audit.md)
- [Changelog](CHANGELOG.md)

## License

MIT
