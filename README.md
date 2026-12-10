# aevitern (`evitern`)

`aevitern` is a single-binary Rust terminal coding-agent harness designed for KV-cache prefix invariance, single-commit crash durability, zero-self-hypnosis verification, and cost-efficient asymmetric model routing.

The workspace compiles three crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) into one standalone `evitern` binary (`8,105` non-blank non-test production Rust lines, zero `Mutex::lock` double-lock hazards, zero hardcoded default models, providers, or API keys).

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

## Verification and Benchmark Summary

| Gate / Benchmark | Measured Outcome | Reference |
| --- | --- | --- |
| Static & LoC Judge | `8,105` prod LoC (`<= 8,500`), `0` clippy warnings, `34/34` tests, `0` double locks, `0` hardcoded defaults | `scripts/static_judge.py` |
| TLA+ / TLC Model Checking | `6/6` specs verified across baseline + expanded bounds (`12` runs, `219,068` generated / `68,584` distinct states, `0` violations) | `specs/tla/tlc-results.json` |
| OS Crash & Deadline Chaos | `500/500` real `SIGKILL` cycles (`0` duplicate effects, `sqlite_integrity_ok = true`); `3 ms` grandchild teardown (`0` orphans); `100%` window-freeze prefix identity | `results/chaos-*.json` |
| Live Wire KV-Cache Probes | `99.91%` seeded warm KV hit (`107K` tokens, `subq-savant-1.4` & `deepseek-v4.1-flash`); `99.28%–99.99%` KV efficiency vs. discrete ceiling; `99.97%` 3-worker swarm warm KV hit (`cold_prefill_calls = 1`) | `results/probes/` |
| Stage-A/B Verifier Injection | `0 / 6` false approvals on injected failing-test patches (`100%` rejected at Stage A, `$0.00`) | `results/eval/benchmark-report.json` |
| Solo vs. 90/10 Crossover | `Solo` wins on cold compact 2-file tasks (`0.87x` asym/solo). Under warm prefix-shared KV caching (`97.6%–99.6%` KV hit), asymmetric 90/10 overtakes `Solo` at `~8K` tokens (`1.76x`), peaks at `8 files / ~61K` (`2.98x`, `4/4`), and reaches `3.63x` (`4/4`, faster wall time) on clean turn-1 `12 files / ~74K` runs | `results/crossover/`, `docs/aevitern-architecture-and-kv-crossover-paper.md` |

## Documentation

- [Architecture & KV-Cache Crossover Research Paper](docs/aevitern-architecture-and-kv-crossover-paper.md)
- [ADR-001: Primary-Source Conflict Resolution](docs/ADR-001-reconciliation.md)
- [Asymmetric 90/10 Role Routing Guide](docs/asymmetric-role-routing.md)
- [Independent Phase 2 Code Audit](docs/phase2-code-audit.md)
- [Changelog](CHANGELOG.md)

## License

MIT
