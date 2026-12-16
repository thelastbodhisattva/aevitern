# Changelog

All notable changes to `aevitern` (`evitern`) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-17

### Added
- **Persistent KV-Cache & Swarm Stability Stack (`evitern-core`, `evitern-runtime`, `evitern-cli`):**
  - `CodemodeEngine::read_files_batch_confined` (`tools.read_files_batch`) for Turn-1 S1-guided batch ingestion with canonical path deduplication, confinement, and secret scrubbing.
  - `KvSpillDetector` / `KvSpillEvent` (`Cold`, `WarmHit`, `ReplicaSpill`, `PartialDrop`) wired into the Ratatui HUD (`[SPILL xN]` indicator).
  - `AdaptiveSwarmThrottle` with closed-loop `next_wave(next_worker_idx, total_workers, stagger_ms)` dynamic per-wave re-slicing and `plan_staggered_waves`, isolating leader `0` and stepping concurrency down on replica spills before recovering after three consecutive `>= 90%` warm hits.
  - `KvKeepAliveScheduler` + `LlmTransport::send_kv_keepalive` (`orchestration.kv_keepalive_interval_s`) for break-even-gated idle keep-alive heartbeats.
  - Single-socket HTTP/1.1 per-session affinity (`affinity_clients` with true LRU eviction up to `MAX_AFFINITY_CLIENTS = 16`).
  - `RequestEconomicsTracker` (`cost_per_success_usd`, `bytes_per_success`, `p50`/`p95` latency, `kv_hit_pct`) and `CostOptimalRouter` (`FlashFastPath` / `FrontierPrimary` / `FrontierEscalation`).
- **Native System-1 Protocol (`ProtocolFormat::SystemOne`):**
  - `LlmTransport::send_systemone`, `parse_systemone_response` (with `usage.opencode.tokens.*` fallback), `System1Client::decide`, and `--system1-protocol system_one` in `evitern init`.
- **Zero-Dependency Compression & Zero-Alloc Fast Paths:**
  - Pure-Rust LZ77/RLE CAS compression (`compress_blob` / `decompress_blob` with `AZ1\0` magic framing and 64 MiB bomb cap).
  - `IncrementalPrefixHasher::digest_hex_buf` (`119 ns`, `0` allocs), `McpRegistry::tool_search_refs` / `tool_search_refs_into` (`2.78 µs`, `0` allocs), differential-delta `GcdDetector`, and TUI dirty-skip HUD rendering (`29 ns` idle).
- **Formal Verification & Reproducible Benchmarks:**
  - Three new TLA+ specifications (`IncrementalPrefixCache`, `CompressedCasRoundTrip`, `TuiEpochLockstep`), bringing formal coverage to **13 specs / 19 TLC runs (`343,430` generated / `98,895` distinct states, `0` violations)**.
  - Compiled-Rust 5-model live heavy gauntlet (`crates/evitern-cli/examples/live_heavy_gauntlet.rs`) and `v0.4.0` KV-cache research paper (`docs/aevitern-v040-kv-cache-research-paper.pdf`).

### Changed
- **crates.io `0.4.0` Workspace Readiness:** Bumped root and member crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) to `0.4.0` with `authors`, `readme`, per-crate `description`, `keywords`, `categories`, `rust-version = "1.89"`, dynamic `User-Agent` from `CARGO_PKG_VERSION`, and versioned workspace path dependencies.
- **CI & Release Workflows:** Upgraded `.github/workflows/release.yml` artifact actions to Node.js 24 (`actions/upload-artifact@v6`, `actions/download-artifact@v8`) and consolidated macOS Apple Silicon + Intel builds onto a single `macos-15` runner to avoid `macos-latest` runner queue contention.
- **Hot-Path Performance (Linux x64 WSL2, `results/v040/linux_wsl2/hotpath_linux_wsl2.json`):**
  - `prefix_sha256_16k_incremental_buf`: **`119 ns`** (`0` allocs, `0 B` heap) — **728.6x** faster than v0.1.0 full hash.
  - `mcp_bm25_search_refs_into_256`: **`2.78 µs`** (`0` allocs, `0 B`) — **458x** faster than v0.1.0.
  - `optchat_push_200_msgs`: **`22.65 µs`** (`6` allocs) — **181.7x** faster and **6,328x** fewer allocs than v0.1.0.
  - `scrubber_clean_64k_cow`: **`92.64 µs`** (`0` allocs, `0 B`) — **4.65x** faster than v0.1.0.
  - `tui_hud_dirty_skip_120x40`: **`29 ns`** (`0` allocs) — **6,763x** faster than full HUD layout (`196.1 µs`).
  - Deferred MCP schema bandwidth: **`234 B`** vs. `60,965 B` inline (**-99.62%** wire bytes).

### Security
- **Bundled SQLite Vulnerability Fix (`RUSTSEC-2026-0459` / `CVE-2026-119375`):** Upgraded `rusqlite` `0.35.0` -> `0.41.1` (`libsqlite3-sys 0.39.1`, bundled SQLite `3.54.1`), verified green in `rustsec/audit-check@v2`.
- **Full 6-Layer Security Audit (`docs/security-audit-v040.md`):** Remediated and regression-tested all **26 findings** (`2` Critical, `13` High, `8` Medium, `3` Low — `SEC-01`..`SEC-26`):
  - QuickJS IIFE global lockdown (`delete globalThis.__host_call` / `__console_log`, `Object.freeze` on `tools`/`models`/`console`), console/file/batch/pipe/SSE/HTTP body OOM caps, and `run_cmd` deletion + `.git` tampering detection.
  - Child-process environment secret scrubbing (`scrub_child_env` in `run_isolated_command` and `StdioMcpClient::connect`).
  - Windows reserved device name and NTFS Alternate Data Stream (ADS) rejection in `canonical_rel_path`.
  - HTTPS-only credential enforcement, strict URL authority/IPv6/port validation, CRLF header-injection blocking, Stage-B prompt-injection delimiter hardening, CI `rustsec/audit-check@v2`, and `release.yml` tag regex validation + `env:` isolation.

### Fixed
- **38 Bugs Closed Across Two Pre-Release Swarm Bug Hunts (`BUG-C01..C08`, `BUG-R01..R10`, `BUG-U01..U11`, `BUG2-C01..C05`, `BUG2-R01..R03`, `BUG2-U01..U02`):**
  - Fixed critical Unix `scripts/install.sh` `$(printf '\n')` check and `release.yml` `./evitern` archive member mismatch.
  - Fixed SQLite cross-process `PRAGMA data_version` CAS cache coherency, lossless `AZ1\0` raw-payload wrapping, `OptChatEngine` merged-leaf overwrite + ancestor recomputation + `zoom(id, 0)` handling, `AdaptiveSwarmThrottle` malformed-serde clamping, and negative/non-finite float sanitization in `RequestEconomicsTracker`, `KvKeepAliveScheduler`, and `ProviderProtocolGuard`.
  - Fixed OpenAI/Anthropic numeric `temperature`/`top_p` serialization, SystemOne nested `usage.opencode.tokens.*` extraction, `codemode.rs` trailing `//` comment evaluation and canonical `read_files_batch` dedup, `mcp_client.rs` oversized line draining, `verifier.rs` `git -c core.quotePath=false status --porcelain -uall -z` non-ASCII TOCTOU hashing, `System1Client` deadline-aware semaphore acquisition, and portable Windows/macOS/Linux `evitern chaos deadline`.

### Verified
- **Dual-Platform Parity:** **117/117** tests on Windows MSVC and **118/118** tests on Linux x64 WSL2 (`0` clippy warnings, `6,711` prod Rust LoC, `4.79 MiB` / `5,022,816 B` stripped Linux x64 binary with `0` OpenSSL/SQLite dyn deps, `3/3` live OS chaos suites passing on both Windows and Linux).
- **Live Multi-Model Empirical Benchmarks:**
  - 3-way Cost-Per-Success Hillclimb (`results/v040/final/live_cost_per_success.json`): **8/8 pass**, **-87.10%** `$/pass` and **-62.60%** wire bytes/pass vs. naive uncached frontier.
  - 5-Model Heavy Live Gauntlet (`results/v040/final/live_heavy_5model_gauntlet.json`): **~5.1M live prompt tokens** over 8 real Rust files (`180,773 B`) across `jev-1.14`, `deepseek-v4.1-flash`, `glm-5.3-flash`, `subq-savant-1.4-free`, and `muse-ember-1.1` — **100%** deterministic symbol-audit accuracy across all phases, **98.81%–99.73%** warm KV hit with **0** spills in 16-turn sessions.

## [0.2.0] - 2026-12-10

### Changed
- **Zero-Bloat Dependency & Binary Diet:**
  - Replaced `reqwest`, `regex`, `chrono`, `uuid`, `thiserror`, `flate2`, `h2`, `tower-http`, `serde_json/preserve_order`, and default `rquickjs/bindgen` with direct `hyper` + `hyper-rustls` HTTP/1.1 keep-alive, pure-Rust RFC3339 timestamps (`civil_from_days`), monotonic unique IDs, and prebuilt QuickJS bindings (with target-scoped `rquickjs/bindgen` retained exclusively for `aarch64-pc-windows-msvc`).
  - Stripped Linux x64 release binary reduced by **55.4%** (`10.38 MiB` → `4.63 MiB`, zero external `libssl`/`libcrypto`/`libsqlite3` dynamic dependencies); production Rust LoC reduced by **18.8%** (`8,125` → `6,600` under default `rustfmt`).
  - Removed unnecessary `libclang` installation steps from Linux/macOS/Windows-x64 CI and release workflows.
- **Hot-Path Algorithmic Redesigns:**
  - `McpRegistry` BM25 search rebuilt with FNV-1a sorted-vec postings, dense score accumulators, and `select_nth_unstable_by` top-K selection (**136.5x faster**, **270x fewer allocations**).
  - `OptChatEngine` rebuilt with flat `Vec<Vec<Option<TreeNode>>>` level/index storage and ASCII slice fast-paths (**60.1x faster**, **87.5x fewer allocations**).
  - `SecretScrubber` rebuilt as a zero-regex single-pass token-jumping scanner with a 256-byte lookup table and early-exit Shannon entropy (**3.92x faster**, **1,413x fewer allocations**, zero-alloc `Cow::Borrowed` clean fast-path).
  - `SseCursorFramer` rebuilt with single-buffer lazy `copy_within` compaction (**2.28x faster**, **1,501x fewer allocations**, **521.8x less heap**).
  - `PromptEnvelope::prefix_sha256` rebuilt with streaming SHA-256 and stack-allocated hex encoding (**734.2x less heap**).

### Fixed
- **All 13 Empirical Counterexamples from the 20-Invariant Audit (`docs/invariant-ledger.md`):**
  - Shared `canonical_rel_path` + case-folded `is_path_allowed` closing LayerFS and Tier-4 path-aliasing/prefix-spoofing bypasses (`INV-01`, `INV-13`).
  - Rejected duplicate in-flight `Unsafe` tool effects (`EffectAlreadyInFlight`) (`INV-02`).
  - Validated `supersedes_id` and memory `tombstone` referential integrity (`INV-03`).
  - Persisted `last_dream_epoch_secs` across `commit_epoch_swap` and wired TUI `/compact` atomic epoch lockstep (`INV-04`).
  - Added 64-sample ring + harmonic rejection (`<= 256` tokens) + monotonic epoch validation to `GcdDetector` (`INV-06`).
  - Replaced `.max(1.0)` frame rescaling with exact-conservation Bresenham distribution (`sum == reported_visible`) (`INV-07`).
  - Expanded `SecretScrubber` to catch JWTs, `Basic` auth headers, URL credentials, PGP private keys, and `hf_` tokens while preserving CamelCase identifiers and 64-hex hashes (`INV-08`).
  - Normalized inverted OptChat sawtooth bounds, guarded `checked_shl` shifts, and fixed multi-session index pruning (`INV-09`).
  - Namespaced MCP tools by `(server, name)`, enforced strict JSON Schema type validation, monotonic `unfreeze_at_epoch`, and bounded skill-catalog truncation (`INV-10`).
  - Made `ProviderProtocolGuard` `retry_bump` monotonic and stripped C1 + 2-byte ESC terminal sequences (`INV-12`).
  - Added SSE EOF flush, single-turn Anthropic `prior_reasoning` injection, and strict `budget_tokens < max_tokens` clamping (`INV-15`).
  - Rejected empty git diffs on offline Stage-B verification and added BLAKE3 workspace tree-hash TOCTOU checks (`INV-16`).
  - Blocked QuickJS symlink escapes via component-wise canonicalization and enforced pre/post `run_cmd` `write_paths` confinement (`INV-17`).
  - Made atomic checkpoint temp paths unique per write with parent-directory `fsync` (`INV-18`).
  - Replaced shell-interpolated git commands in `eval.rs` with direct `Command` args, `git add -N` untracked patch preservation, and NaN/Inf validation (`INV-19`).
  - Added JSON-RPC response ID correlation + 30 s timeout to `StdioMcpClient` and strict URL/token-limit validation to `Config` (`INV-20`).

### Added
- **Four Hardened TLA+ Specifications:** `DurableStepLedgerHardened`, `PathConfinementAndLayerFs`, `WindowFreezeAndEpochSync`, and `SseFramingAndProtocolGuard` — all 10 workspace specs pass TLC (`126,537` generated / `31,724` distinct states, `0` violations).
- **Zero-Dependency Bug-to-Property Test Suite:** 21 seeded property suites (`crates/evitern-core/tests/bug_property_suite.rs`, `crates/evitern-runtime/tests/runtime_property_suite.rs`) executing >160,000 cases covering all 13 counterexamples, historical audit bugs, and `scripts/install.sh` placeholder substitution (`55/55` workspace tests pass).
- **Reproducible Benchmark Harness:** `crates/evitern-cli/examples/hotpath_bench.rs` with counting `#[global_allocator]` and `scripts/plot_delusional_gains.py`.

## [0.1.0] - 2026-12-10

### Added
- **Architecture & Research Artifacts:**
  - `docs/ADR-001-reconciliation.md` resolving four architectural tensions across 26 primary sources (epoch-frozen memory vs. KV caching, unified SQLite WAL + BLAKE3 CAS vs. split stores, deferred BM25 MCP Tool Search vs. inline holding cost, and wire reasoning pass-through vs. display-only thinking steps).
  - `docs/asymmetric-role-routing.md` documenting the 90/10 frontier-coordinator / flash-worker delegation model and anti-inversion guardrails.
  - `docs/aevitern-architecture-and-kv-crossover-paper.md` presenting the full system architecture, formal verification results, live wire-protocol KV-cache probes, and zero-Docker Solo vs. 90/10 asymmetric crossover benchmark.
- **Core Crate (`crates/evitern-core`):**
  - Single-commit SQLite WAL `DurableStepLedger` (`synchronous = FULL`, `busy_timeout = 5000`) unifying tool-effect replay policies (`safe`, `unsafe`, `uncertain`), BLAKE3 content-addressed file snapshots, fail-closed `write_paths` allowlists, `ConflictPolicy::Refuse` branch commits, lossless transcripts, provenance-tracked memory snapshots, and an append-only `<= 500`-token `working_ledger`.
  - Prefix-frozen KV-cache engine (`PromptEnvelope`, immutable `StickyKeyPool`, corrected discrete ceiling `compute_kv_metrics`, and online supermajority `GcdDetector`).
  - `OptChatEngine` sawtooth compaction with Taelin `due = (T - last) / 2^l` scheduling, atomic view swap, and lossless `zoom`.
  - Deferred `McpRegistry` with window-frozen catalog, BM25 `tool_search`, and trailing mid-window notices.
  - Four-tier `WorkspaceOrchestrator` defaulting to `solo`, enforcing depth-1 delegation cap, single-flight prefix warmup (`cold_prefill_calls == 1`), propagation stagger (`1200 + 200*i` ms), and disjoint write-path validation.
  - Two-plane reasoning and display subsystem (`ProviderProtocolGuard`, `(provider, model)`-scoped `ReasoningBlock` pass-through, and ANSI-sanitized `pi-thinking-steps` rendering).
  - Built-in 238-word (`~366`-token) ~80% ASD-STE100 runtime prompt (`BUILTIN_SYSTEM_PROMPT`), always-on internal machine-to-machine STE handoff rule (`INTERNAL_STE80_HANDOFF_RULE` for subagent workers, Stage-B reviewer, and `working_ledger` schema guidance), and KV-cache-safe `OutputStyle` / `OutputStyleEpochState`.
  - Regex + Shannon-entropy `SecretScrubber` preserving 64-char hex hashes.
- **Runtime Crate (`crates/evitern-runtime`):**
  - QuickJS `CodemodeEngine` with single immutable `codemode` schema, no-throw `{ ok, data | error }` host envelopes, compact TypeScript tool signatures, and semaphore-bounded System-1 `models.classify` / `models.extract` triage client.
  - HTTP/2 keep-alive `LlmTransport` supporting OpenAI-compatible and Anthropic Messages endpoints, byte-buffered SSE parsing, strict visible-token throughput separation (`TTFT`, `Sustained Decode TPS >= 1000 visible tokens`, `End-to-End Wall TPS`), and per-role protocol guards.
  - Two-stage execution-backed verifier (`run_stage_a_gate`, `assemble_stage_b_context`, `build_stage_b_request`, `run_two_stage_verifier`) with fail-closed verdict parsing.
  - Unix process-group (`setpgid`/`killpg`) `DeadlineWatch` process isolation and atomic checkpoint writes.
  - Zero-Docker anti-leak evaluation utilities (`git archive` + fresh `git init`, interval-union `T_net = T_llm + T_exec`, ratio-of-totals `eta_cost`, paired bootstrap CI, exact sign-flip permutation, and Wilcoxon signed-rank tests).
- **CLI & TUI Crate (`crates/evitern-cli`):**
  - Single binary `evitern` with `init` (provider-agnostic setup wizard), `roles`, `tui`, `codemode`, `verify`, `probe`, and `chaos` subcommands.
  - Minimalist Ratatui HUD with `/roles`, `/ste [on|off]`, `/dream`, `/memory`, `/compact`, `/think`, `/quit`, and an opt-in `[STE]` status badge.
  - `--output-style default|ste80`, `--forbids-sampling-params`, and `--header KEY=VAL` CLI flags.
- **Formal Verification, Chaos, and Benchmark Suites:**
  - Six TLA+ specifications (`DurableStepLedger`, `OptChatSawtoothCache`, `SnapshotDreamSwap`, `StickyPoolGcd`, `WorkspaceOrchestration`, `TwoStageVerifierAndRoles`) verified by TLC across 12 baseline and expanded runs (`219,068` generated / `68,584` distinct states, `0` violations).
  - Real OS chaos harnesses (`500` `SIGKILL` iterations, grandchild process-tree deadline teardown, and window-freeze prefix replay).
  - Live protocol probes and zero-Docker anti-leak paired crossover benchmark (`scripts/run_crossover_benchmark.py`, `scripts/run_s4_2repair_test.py`, `scripts/plot_and_record_crossover.py`).

### Fixed
- **Audit Hardening (`docs/phase2-code-audit.md`):**
  - Enforced fail-closed empty `write_paths` allowlists with trailing-slash path normalization (`H-1`).
  - Wired OptChat covered-view pruning on atomic compaction swap (`H-2`).
  - Wired `prior_reasoning` round-trip and Anthropic Messages transport formatting (`H-3`).
  - Restricted `GcdDetector` pairwise GCD candidates to distinct pairs (`a != b`) to prevent false self-GCD locking (`H-4`).
  - Added ancestor/descendant prefix overlap and traversal rejection to Tier-4 disjoint write-path validation (`H-5`).
  - Made `begin_tool_effect` return `Err(UncertainEffectNoReplay)` when attempting to replay an `Uncertain` tool effect (`H-6`).
  - Subtracted hidden `reasoning_tokens` from visible token throughput calculations and switched SSE parsing to byte buffering (`H-7`).
  - Replaced `Arc<Mutex<Vec<String>>>` console capture in `codemode` with a lock-free `std::sync::mpsc` channel to guarantee `DOUBLE_LOCK == 0`.
  - Removed unused `indexmap` dependency from workspace manifest.
- **Live Protocol Compatibility:**
  - Omitted sampling parameters (`temperature`/`top_p`) when `forbids_sampling_params` is set (required by `subq-savant-1.4` and `minimax-m4`).
  - Added custom request header injection (`--header`) for session-scoped gateways (`x-opencode-session`).

### Security
- Zero hardcoded default models, providers, or credentials anywhere in the binary.
- Fail-closed `write_paths` confinement rejecting absolute paths, parent-directory traversal (`..`), and empty allowlists.
- Automatic secret redaction across file reads, command outputs, and memory entries via `SecretScrubber`.
