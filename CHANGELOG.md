# Changelog

All notable changes to `aevitern` (`evitern`) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.2.3] - 2026-12-30

### Fixed
- **Reasoning-Block Coverage in Live `PrefixInvarianceGuard` (`crates/evitern-runtime/src/session_engine.rs`):**
  - Updated `chat_msg_prefix_block` to serialize all 7 wire-relevant `ChatMessage.reasoning` fields (`provider`, `model`, `redacted`, `plaintext`, `opaque_signature`, `encrypted_content`, `thought_signature`), closing the reasoning-mutation/stripping blind spot.
  - Added regression test `prefix_guard_catches_reasoning_block_mutation_and_stripping` in `crates/evitern-runtime/tests/runtime_property_suite.rs`.
- **Documentation & Telemetry Integrity:**
  - Corrected Section 4.2 Direct-HTTP control rows in `docs/aevitern-kv-cache-architecture-deep-dive.md` to match `results/v120/live_subq_v15_4m_regression.json` verbatim (`241,944` / `2.31x`, `983,868` / `8.88x`, `1,967,369` / `9.98x`, `3,643,013` / `10.93x`).
  - Added explicit `66.6661%` aggregate `T1..T3` warm-hit qualification at `3.7M` in both `.md` and `.typ`, narrowed C3 to wire-compatibility and `1`-output-token overhead (SubQ TTL > `240 s`), and synced all version headers/footers to `v1.2.3`.

### Added
- **Real OS Subprocess C2 + 4-Arm C4 Fanout Ablation & Automated Anti-Drift Gate:**
  - Added `--c2-child` and `--c2-subprocess-and-c4-ablation` to `crates/evitern-cli/examples/live_rust_kv_and_swarm_bench.rs` and archived `results/v122/live_c2_subprocess_and_c4_ablation.json`:
    - **C2 (Real OS Subprocess Restart, PID `5392 -> 21904`):** `99.94%` raw / `100.0%` `B=128`, `4,134.11 ms` vs. `10,957.38 ms` lossy control (`-62.3%` first post-restart request TTFT, `0` drifts, key reconstructed solely from SQLite).
    - **C4 (4-Arm 3-Worker Ablation @ `64K`):** Full coordinated (`99.89%` sib T0, `113,309` unc, `0` spills) vs. combined warmup-and-stagger ablation (`-Leader/Stagger`: `10.85%` sib T0, `313,717` unc) vs. `-SharedKey` (`0.00%`, `338,089` unc, `2` spills) vs. `-HeaderInv` (`0.00%`, `338,149` unc, `2` spills).
  - Added `scripts/verify_doc_numbers.py` to enforce exact JSON-to-doc parity, version stamp sync, `0` em dashes, and `0` broken local links.

### Verified
- `scripts/verify_doc_numbers.py` (`version=v1.2.3`, `0` stale numbers, `0` em dashes, `0` broken links), `cargo fmt --all -- --check`, `scripts/static_judge.py` (`26,997 / 27,000` prod LoC), `cargo clippy --locked --offline` (`0` warnings), and `cargo test --locked --offline --workspace` (`100%` PASS).

## [1.2.2] - 2026-12-30

### Fixed
- **Live Per-Block `PrefixInvarianceGuard` Coverage (`crates/evitern-cli/src/tui.rs`, `crates/evitern-runtime/src/session_engine.rs`):**
  - Populated `PromptEnvelope.sealed_optchat_blocks` via `chat_msg_prefix_block` across committed turns, compaction, and fork in `tui.rs`, and wired live pre-send `PrefixInvarianceGuard::verify_detailed` inside `SessionEngine::run_until_done`.
- **Reasoning-Model Keep-Alive Compatibility (`crates/evitern-runtime/src/transport.rs`):**
  - Removed hardcoded `temperature: Some(0.0)` in `LlmTransport::send_kv_keepalive_with_tools`, fixing `HTTP 400` rejections on reasoning models (`subq-savant-1.5`, OpenAI o-series) that require default temperature.
- **Per-Turn Swarm Usage Telemetry (`crates/evitern-runtime/src/swarm_exec.rs`):**
  - Collected per-turn `SessionEvent::TurnCompleted` usages inside `run_worker` (`SwarmExecutionOutcome.worker_turn_usages`) so `KvSpillDetector` evaluates every individual worker turn rather than one summed aggregate.

### Added
- **Compiled-Rust Scenario C, 4M Transport Ladder & Mandatory 3-Worker Swarm Suite:**
  - Added `crates/evitern-cli/examples/live_rust_kv_and_swarm_bench.rs` (`--mandatory-swarm`, `--rust-kv-ladder`, `--scenario-c`), `scripts/plot_scenario_c.py`, `figures/v121_scenario_c_stress_matrix.png`, and archived live telemetry in `results/v121/` (`live_rust_mandatory_swarm.json`, `live_rust_transport_4m_ladder.json`, `live_scenario_c_stress_suite.json`).
  - Synchronized `README.md`, `docs/aevitern-kv-cache-architecture-deep-dive.{md,typ,pdf}`, and `docs/aevitern-v120-research-paper.{md,typ,pdf}` (separating direct-HTTP provider control from compiled-Rust `LlmTransport` runs and 3-wave sequential `--resume` coding from mandatory 3-worker swarm execution).

### Verified
- `cargo fmt --all -- --check`, `scripts/static_judge.py` (`26,985 / 27,000` prod LoC, `0` double locks, `0` benchmax hits), `cargo clippy --locked --offline` (default & `--no-default-features`, `0` warnings), and `cargo test --locked --offline --workspace` (`100%` PASS).

## [1.2.1] - 2026-12-30

### Added
- **Shared Wave-Prefix Caching for `spawn_agent` / `spawn_swarm` Workers (`crates/evitern-runtime/src/swarm_exec.rs`):**
  - Added `build_shared_wave_prefix(base, repo)` building a deterministic, `SecretScrubber`-sanitized, `8 KiB` UTF-8-capped `<shared_wave_context>` workspace manifest once per wave (skipping empty greenfield directories) and sharing it across every worker `system` message via `Arc<String>` while preserving the `StickyKeyPool::new_shared` epoch routing key.
  - Added unit test `shared_wave_prefix_is_byte_identical_scrubbed_and_sensitive_to_repo_changes`.

### Changed
- **Swarm Merge Confinement Hardening (`crates/evitern-runtime/src/swarm_exec.rs`):**
  - Replaced hand-rolled directory creation and canonicalization checks during swarm merge with `write_confined_file(&root, &root, rel, bytes)` and a shared `check_wr` validation helper.

### Verified
- `cargo fmt --all -- --check`, `scripts/static_judge.py` (`26,996 / 27,000` prod LoC, `0` double locks, `0` benchmax hits), `cargo clippy --locked --offline` (default & `--no-default-features`, `0` warnings), and `cargo test --locked --offline --workspace` (**`240/240`** Windows MSVC PASS + `1` ignored micro-benchmark).

## [1.2.0] - 2026-12-30

### Added
- **Blood Language Support & Sound Stage-A Verdict Cache (`crates/evitern-runtime/src/verifier.rs`, `lsp_client.rs`, `repo_map.rs`):**
  - Added `.blood` support across `LspMux` (`blood lsp`), `repo_map` (`priv`, `linear`, `service`, `layer`), and incremental `blood test` selection.
  - Added a bounded 32-entry `STAGE_A_CACHE` keyed by canonical repo path, `git rev-parse HEAD`, working-tree snapshot hash, and command (`VerdictCacheSoundness.tla` verified in TLC).
- **Four New Formal TLA+ Specifications (`specs/tla/`):**
  - Added `VerdictCacheSoundness`, `CasDiskTwoPhaseCommitAndRewind`, `MultiClientSessionAndCancellation`, and `WireProtocolSecurityAndCacheKeySoundness`, bringing formal coverage to **19 specs / 25/25 TLC runs** (`570,729` generated / `106,412` distinct states, `0` violations).
- **v1.2.0 Research Paper, Reproducible 300-DPI Figures & Telemetry Archive:**
  - Published [`docs/aevitern-v120-research-paper.md`](docs/aevitern-v120-research-paper.md), [`docs/aevitern-v120-research-paper.pdf`](docs/aevitern-v120-research-paper.pdf) ([Typst source](docs/aevitern-v120-research-paper.typ)), [`docs/security-audit-v120.md`](docs/security-audit-v120.md), `scripts/plot_v120_paper_figures.py`, and archived raw telemetry in `results/v120/`.

### Changed
- **Hot-Path Performance (`crates/evitern-core/src/lib.rs`, `ledger.rs`, `crates/evitern-runtime/src/transport.rs`, `crates/evitern-cli/src/tui.rs`):**
  - Replaced `Vec<char>` globbing with a zero-alloc ASCII byte-slice matcher with Unicode fallback (`glob_50k_us`: `37,408 µs -> 2,889 µs`, **12.95x faster**).
  - Added recursive `&serde_json::Value` byte counting (`json_byte_len`) for prompt-token estimates (`est_2k_us`: `45,783 µs -> 3,898 µs`, **11.75x faster**).
  - Scoped `check_rewind_continuity` to `session_id` with 5 new SQLite indexes (`rew_q_200_us`: `32,507 µs -> 3,681 µs`, **8.83x faster**) and enabled incremental auto-vacuum (`PRAGMA auto_vacuum = INCREMENTAL`, `PRAGMA incremental_vacuum(64)`).
  - Added a `should_compact` fast-path and removed `self.messages.clone()` in `build_swarm_invoker`.
- **Internal Compaction:**
  - Deduplicated `patch_tx.rs` (`resolve_edit_span`), `repo_map.rs` (`tokenize_bm25`, `git_status_changed_paths`), and `tui.rs` credential checks, and removed dead `prefix_guard` and `SwarmParentContext::{base_messages, wire_tools}` fields (~180 LoC reclaimed to absorb all security fixes under the `27,000` prod LoC ceiling).

### Fixed
- **Lossless Headless `evitern run --resume` Replay (`crates/evitern-cli/src/main.rs`, `tui.rs`):**
  - Shared `restore_transcript_messages`, `persist_session_messages`, and `repair_restored_tail` between TUI and headless `run`, persisting exact Turn-0 `{manifest}\n\n{prompt}`, tool calls, and tool results, and moving `append_transcript` after prior-history loading.
  - Raised 5-phase live `subq-savant-1.5` Stage 1 warm KV hit from `89.37%` to `94.33%` (`98.90%–99.02%` on warm turns at 36K–45K with `100%` 128-token block retention across `--resume`).
- **CLI Config & Init Fixes (`crates/evitern-cli/src/main.rs`):**
  - Fixed transposed `wizard::finish_init_async` arguments, enforced `cfg.validate_structure()?` in `load_cfg`, and scrubbed `--trace-jsonl` output.

### Security
- **Full 5-Layer Hardening Sweep:**
  - Blocked internal (`.git/`, `.evitern/`) and credential-store paths on `op_write_file` and `confine_write` (`codemode.rs`); returned canonical relative paths from `resolve_confined_cws`; walked ancestor symlinks before `create_dir_all` in `write_confined_file` (`process.rs`); enforced `sc.starts_with(root)` in `walk_confined_files` (`repo_map.rs`); hardened hermetic egress parsing (`\\`, interior quotes, root escapes).
  - Validated `mcp_servers` URLs/headers and added `"x-goog-api-key"` to `RESERVED_HEADERS` (`config.rs`); validated `McpHttpClient` endpoint, HTTP status, body size, timeout, and JSON-RPC `id` (`mcp_client.rs`); enforced loopback `SocketAddr` and 1 MiB / 15 s caps in `daemon.rs`; scrubbed Gemini `pt` and `tc.arguments` (`transport.rs`).
  - Bounded `match_pem` header scans to 128 B and added compound KV secret suffix rules (`scrubber.rs`); rejected leading `'-'` in `is_shell_safe_arg` and hashed repo path + `HEAD` into `STAGE_A_CACHE` (`verifier.rs`); pre-created SQLite files with `0o600` on Unix and bounded UTF-8-safe reads in `read_confined_doc` (`ledger.rs`) and `@mention` attachment (`tui.rs`).

### Verified
- `cargo fmt --all -- --check`, `cargo clippy --locked --offline` (default & `--no-default-features`, `0` warnings), `cargo test --locked --offline --workspace` (**`239/239`** Windows MSVC PASS + `1` ignored micro-benchmark), and `scripts/static_judge.py` (`26,996 / 27,000` prod LoC, `0` double locks, `0` benchmax hits).
- Formal TLA+ / TLC: **`19` specs / `25/25` TLC runs** PASS (`570,729` generated / `106,412` distinct states, `0` violations).
- Release footprint & startup: **`5.01 MiB`** (`5,251,584 B`) Windows x64 default binary, **`8.67 ms`** min / **`9.06 ms`** median `--version` cold-start (`20` runs).
- Live `subq-savant-1.5` (`https://api.subq.ai/v1`): Stage 1 (`10/10` hidden oracle, `25` turns, `126.89 s`, steady KV `94.82% -> 98.90%`, `0` disk redactions, `0` `.env` leaks), Swarm (`10/10` hidden oracle, `14` `spawn_agent` calls, `0` spills), and 4M ladder (`250K -> 3.64M`: `99.94%–100.00%` warm KV, `10.93x` TTFT speedup at `3.64M`, `0` spills).

## [1.1.0] - 2026-12-30

### Added
- **In-Process Bounded `SwarmBoard` Peer Blackboard (`crates/evitern-runtime/src/swarm_exec.rs`, `codemode.rs`, `prompt.rs`):**
  - Added `SwarmBoard` (`SWARM_BOARD_MAX_NOTES = 32`, `SWARM_BOARD_MAX_BODY_BYTES = 240`, scrubbed via `SecretScrubber`, single-lock `post` / `drain_unread` / `snapshot`) scoped per swarm wave in `execute_subagent_swarm_hermetic`, with final `board_notes` recorded on `SwarmExecutionOutcome`.
  - Exposed `"swarm_note"` host op + `tools.swarm_note(kind, text)` (`dead_end | contract | bug | note`) in `JS_PRELUDE` and `CODEMODE_TYPED_STUBS`, piggybacking unread peer notes onto the tail of sibling tool results (`"swarm_notes"`) with `0` extra chat turns and `0%` KV-prefix drift.
- **Auxiliary State-Machine `/dream` Memory Consolidation (`crates/evitern-core/src/ledger.rs`, `crates/evitern-cli/src/tui.rs`):**
  - Extracted `DurableStepLedger::active_memory_entries` and added `build_dream_consolidation_prompt` (`KNOWN -> TOOLS -> PATTERN -> OP`) + `apply_dream_ops` (`NEW`, `UPDATE` -> `MemoryAction::Consolidate`, `FORGET` -> `MemoryAction::Tombstone`, `LEAVE`, anti-hedging filter, secret scrubbing, `<= 8` ops/pass).
  - Wired TUI `/dream` to run `spawn_dream_consolidation` asynchronously on `resolve_scout_binding(cfg)` (`roles.system1 -> worker -> coordinator`) and stage `MemoryEpochState::SwapReady` on `TurnEvent::DreamDone` (preserving `0%` mid-epoch KV prefix drift, with offline synchronous fallback when unconfigured).

### Changed
- Switched CI and Release macOS runners from `macos-15` (arm64) to `macos-15-intel` to avoid hosted macOS arm64 capacity exhaustion while still cross-compiling and verifying both Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) release archives.

### Security
- **QuickJS-NG Use-After-Free Fix (`RUSTSEC-2026-0709`):** Upgraded `rquickjs` `0.9.0` -> `0.15.0` (`rquickjs-sys 0.15.0`), replacing the vulnerable vendored `quickjs-ng` snapshot and migrating pending-job draining to `Ctx::drain_jobs()`.

### Verified
- `cargo fmt --all -- --check`, `cargo clippy --locked --offline` (default & `--no-default-features`, `0` warnings), `cargo test --locked --offline --workspace` (**`235/235`** Windows MSVC PASS, including `swarm_board_bounds_scrubs_and_piggybacks_unread_peer_notes` and `dream_consolidation_applies_new_update_forget_and_filters_hedges`), and `scripts/static_judge.py` (`<= 27,000` prod LoC, `0` double locks, `0` benchmax hits).

## [1.0.0] - 2026-12-21

### Added
- **OptChat v2 (Non-Blocking Shadow Sawtooth Compaction & Lossless `recall_history` Zoom):**
  - `ShadowCompactionFsm` (`crates/evitern-core/src/optchat.rs`: `0.70` soft-water / `0.85` high-water / `8` recent turns preserved) with semantic CAS-anchored distillation prompts (zero 40-byte truncation), stale-epoch auto-clearing, and double-swap prevention.
  - Non-blocking background shadow distillation via `resolve_scout_binding` (`system1 -> worker -> coordinator`) with `optchat:shadow` / `optchat:ready` HUD badges, `0` KV-prefix mutation while `Compacting`, and `0 ms` atomic epoch swap (`apply_ready_shadow_swap`) preserving concurrent tail turns verbatim.
  - Lossless, secret-scrubbed SQLite `recall_session_history` exposed as a read-only `recall_history` tool (native wire schema + QuickJS `tools.recall_history`, auto-allowed in `Plan`, `WorkspaceWrite`, and ACP).
- **Unified `SessionEngine`, 9+1 Native Parallel Wire Tools & Atomic `tx_patch` v2:**
  - Collapsed divergent turn/tool loops across Headless CLI, Daemon, ACP, and TUI onto `SessionEngine` (`crates/evitern-runtime/src/session_engine.rs`) with `DEFAULT_SESSION_MAX_TURNS = 30`, per-turn deadline reservation, and an independent `15 s` post-loop verification/summary grace deadline.
  - Exposed 9+1 native parallel wire tools (`read_files`, `regex-lite` `grep`, streaming gitignore-aware `glob`, `tx_patch`, `lsp`, `repo_map`, `run_cmd`, `spawn_agent`, `recall_history`, `call_mcp`) plus lazy `OnceLock` QuickJS `codemode` (`default = ["codemode"]`, opt-out via `--no-default-features`).
  - Upgraded `tx_patch` v2 with atomic multi-file `op: "create" | "modify" | "delete" | "rename"`, CAS baseline tombstones (`record_baseline_commit` + `LayerFsPatch.deletes` preventing resurrection on rewind and enabling commit-#1 greenfield `Ctrl-Z` undo), CRLF/LF preservation, `min_common_indent` rebasing, bottom-to-top non-overlapping multi-hunk splicing, and `scope::name` symbol selectors.
  - Added polyglot `LspMux` (`rust-analyzer`, `gopls`, `basedpyright`/`pyright`, `vtsls`/`typescript-language-server`, `clangd`, `jdtls`) with UTF-16 column conversion, LSP 3.17 `textDocument/diagnostic` pull, and net-new `lsp_diagnostics_delta` on edit receipts.
- **Tri-Provider Wire Parity, Tier-1 Folding & `System-1 + CodeMode` `branch_and_fold`:**
  - Added `ProtocolFormat::OpenAiResponses` (`/v1/responses` with flat tool schemas, `prompt_cache_key`, and streaming/non-stream `reasoning.encrypted_content` round-trip) and `ProtocolFormat::Gemini` (`streamGenerateContent?alt=sse`, `systemInstruction`, `cachedContent`, `thoughtSignature`, coalesced `functionResponse.name`), plus Anthropic 4-slot `cache_control`, opt-in `cache_ttl_1h`, and `AnthropicThinkingMode::Adaptive`.
  - Added Tier-1 zero-LLM deterministic observation folding (`fold_stale_tool_messages`) and Tier-2 isolated `branch_and_fold` `spawn_agent` with provider-agnostic `System-1 + CodeMode` `scout_binding` wired across TUI, Headless CLI, and Daemon.
- **Safe-by-Default `WorkspaceWrite` Sandbox, Polyglot Verifier & Full-Duplex ACP/MCP/TUI:**
  - Defaulted TUI approval mode to `ApprovalMode::WorkspaceWrite` with `classify_command_escalation`, `CREDENTIAL_DENY_PATTERNS` enforcement across file read/batch/grep, Linux `LINUX_USER_TOOLCHAIN_READ_ALLOWLIST`, and macOS Seatbelt (`sandbox-exec`) wiring.
  - Added non-git greenfield verifier support, ancestor `Cargo.toml` & TS/JS (`vitest`/`jest`) incremental test selection, and Adversarial Invariant & Property Stage-B review.
  - Added full-duplex ACP `session/approve_tools` & `session/reject_tools`, Streamable-HTTP `McpHttpClient`, zero-cache-wipe `/mcp reload`, `/model`, `/effort`, `/resume <id|latest>`, `/fork <cas_id>` sliced transcript replay, `@file` auto-attach, `EnableMouseCapture` scrolling, and 1-key provider presets in `evitern init`.
- **Four New TLA+ Specifications:** `AtomicTxPatchLifecycle`, `SessionEngineLockstep`, `PrefixSafeFoldingAndThinking`, and `OptChatShadowSawtooth`.
- **v1.0.0 Architecture & Cross-Version Comparative Research Paper:** Published [`docs/aevitern-v100-architecture-research-paper.md`](docs/aevitern-v100-architecture-research-paper.md) covering the full `v0.1.0` to `v1.0.0` architectural evolution, unified `SessionEngine`, `OptChat v2`, tri-provider KV parity, `tx_patch` v2 + LSP 3.17 deltas, TLA+ proofs, and empirical comparisons.

### Changed
- Switched `hyper-rustls` from `webpki-tokio` to `native-tokio` (honoring OS/enterprise trust roots), replaced the custom TOML parser with the `toml` crate (`default-features = false, features = ["parse"]`), and added `regex-lite` for `grep`.
- Replaced 4x per-`run_cmd` full-workspace tree scans with a single post-mutation `git status --porcelain -z` delta check (`<= 25 ms` overhead on 5,000-file repos).
- Lowered `scripts/static_judge.py` ceiling to `27,000` prod LoC and added an Anti-Benchmaxxing Gate (`FORBIDDEN_BENCHMAX_STRINGS`).

### Fixed
- **P0 `SecretScrubber` Pre-Write Disk Corruption:** Removed pre-write disk scrubbing from `tx_patch`/`write_file`/shadow overlay commits (scrubbing outbound logs/telemetry only), excluded `_`/`-`/`+` identifier tokens from unprefixed high-entropy redaction (`>= 4.0` bits), and guarded unquoted `match_kv` code assignments.
- **P0 Anthropic Multi-Turn KV Cache Invalidation:** Preserved `thinking`/`redacted_thinking` blocks and signatures across all prior assistant turns (`1..N`) and matched active `thinking` fields on keep-alive pings.
- **P0 `Asymmetric` Role Inversion & QuickJS `JS_PRELUDE` Envelopes:** Bound primary TUI turns to `cfg.coordinator_binding()`, fixed `JS_PRELUDE` error envelopes to return iterable array+field objects (`0` `TypeError: value is not iterable`), fixed quote/escape-aware pipe splitting (`\|`), enabled `set -o pipefail` on bash/zsh, and enforced `.git/` & `.evitern/` internal read confinement.

### Removed
- Purged zero-activation and benchmark-overfitted subsystems (`eval.rs` tournament fanout, `driver.rs`, `turn_driver.rs`, `PhaseGateFsm`, `CasRatchet`, Go/`cli/cli`/`goctl` heuristics, agent-test stripping, `ProtocolFormat::SystemOne` proprietary wire plumbing, custom gzip/MSS padding, custom `AZ1\0` LZ77 CAS compression, `evitern probe`/`chaos` CLI subcommands, and the legacy lossy 40-byte binary-tree `OptChatEngine` replaced by `OptChat v2`).

### Security
- Enforced `is_internal_read_blocked` (`.git/`, `.evitern/`) and `is_credential_denied_path` (`.env`, `.env.*`, `.ssh`, `.aws`, `.gnupg`, `.kube`, `.netrc`, `.npmrc`, `.pypirc`) across single read, batch read, and grep.
- Added `--hermetic` air-gap enforcement for zero-egress evaluation runs.

### Verified
- **Static & Dual-OS Gates:** **`26,609`** prod Rust LoC (`<= 27,000`, `0` violations, `0` `benchmax_hits`), **`0`** clippy warnings (default & `--no-default-features`), **`233/233`** Windows MSVC + **`235/235`** Linux x64 WSL2 tests PASS.
- **Formal TLA+ / TLC (`specs/tla/tlc-results.json`):** **`15` specs / `20/20` TLC runs** PASS (`335,499` generated / `94,923` distinct states, **`0` violations**).
- **Release Footprint & Startup:** **`4.89 MiB`** (`5,128,704 B`) Windows x64 / **`4.85 MiB`** (`5,087,024 B`) Linux x64 stripped default binaries (`4.29 / 4.65 MiB` minimal `--no-default-features`); **`10.96 ms`** Windows / **`1.31 ms`** Linux median `--version` cold-start; **`50.12 ms`** TTFI; **`<= 25 ms`** 5,000-file `run_cmd` wrapper overhead.
- **Live Polyglot & Hidden-Oracle Verification (`https://api.subq.ai/v1`, `subq-savant-1.4`):** **`4/4`** unseen non-git smoke (Rust, Python, JS/Node, Go), **`4/4`** hard multi-file & chained `--resume latest` stress test, and **`8/8`** 12-file Rust 3-phase `--resume latest` `--hermetic` hidden-oracle run PASS (`21` turns, `115.05 s`, `0` tool errors, `0` disk redactions, `0` `.env` leaks, `82.72%` warm KV peaking at `99.11%`).
- **Live 4M-Context Streaming Scaling Ladder (`100K -> 3.7M` + `4.3M` Ceiling):** **`99.83%–100.00%`** warm KV hit across all 6 active tiers with **`0` spills** and verified cold `T0` (`cached_tokens = 0`); at **`3,699,810`** live tokens (`3.7M`) with `65 s` cooldowns, held **`100.00%`** warm KV, **`4.46x`** TTFT speedup (`94.23 s -> 21.14 s`), **`443.5 tok/s`** sustained unbuffered decode, **`67.48%–68.99%`** counterfactual KV savings, and clean `HTTP 400 context_length_exceeded` at the `4,194,304` ceiling.
- **Hermetic Pure-Go Multi-SWE-bench Audit (`N=12`, Zero-Cheating):** **`12/12`** forensic hygiene PASS (`0` unblocked egress, `0` secret leaks, `12/12` valid `.bundle` chains), **`88.72%`** overall / **`89.19%`** warm / **`97.23%`** `B=128` KV (`67.89%–75.84%` counterfactual savings), **`1/6`** Partition-A / **`1/12`** Pooled (`cli__cli-9938` PASS in `8` turns / `94.25 s`) without SWE-specific file pre-loaders.

## [0.6.0] - 2026-12-18

### Added
- **Hardened Systems Invariants (`INV-21`–`INV-28`, Zero New External Crates):**
  - `INV-21` Async-transparent QuickJS codemode (`(async()=>{...})()`, 2-stage compile check, tail auto-return, `CatchResultExt` stack formatting, lazy singleton `bg_rt_handle()`, `CODEMODE_TYPED_STUBS`, `tools.diagnostics` for `cargo check --message-format=json` / `tsc`, glob `list_files`, `upsert_record`/`link_records`, and positional string shims in `JS_PRELUDE`).
  - `INV-22` Native dual-channel tool calling (OpenAI `tool_calls` and Anthropic `tool_use`/`tool_result` + `input_schema` streaming/non-streaming), non-blocking `spawn_blocking` dispatch, strict `^[a-zA-Z0-9_-]{1,64}$` `server__tool` sanitization, and `McpRegistry::seal_initial_catalog()` freezing Epoch-1 startup MCP tools before Turn 0.
  - `INV-23` Real OS sandboxing: Linux Landlock with `.evitern/tmp` `TMPDIR`/`TMP`/`TEMP` confinement (blocking host `/tmp`) + `AUDIT_ARCH`-checked seccomp BPF (including `x86_64` x32 ABI rejection); Windows zero-crate `WinJobGuard` (`KILL_ON_JOB_CLOSE` for unsandboxed runs, `KILL_ON_JOB_CLOSE | ACTIVE_PROCESS(512)` for enforced sandbox runs).
  - `INV-24` Universal auto-CAS snapshots + `tool_effects` bracketing around mutating tools and exact-byte restore on disallowed `run_cmd` writes/deletions.
  - `INV-25` Lossless `--resume latest|<id>` from SQLite transcripts, autonomous daily-driver TUI loop with live `send_kv_keepalive`, mid-turn `[user_steering]`, `/mode auto|confirm|plan` inline `[y/n/a]` approvals, `/pin`/`/unpin`, `--repro-cmd`, `--branches K` (`execute_kxk_matrix`), `--no-sandbox`, and `evitern audit verify|gc`.
  - `INV-26` Deadlock-free stdio MCP client with bounded 4 KiB stderr ring, dynamic `CARGO_PKG_VERSION`, and 1x crash respawn.
  - `INV-27` Zero-crate RFC 1952 `gzip_compress` (32 KiB LZ77 + fixed-Huffman, HTTP 415 fallback), jittered `408/429/5xx/529` retry honoring `Retry-After`, and stale keep-alive eviction.
  - `INV-28` `gc_cas_and_checkpoint` (`PRAGMA optimize;` before `PRAGMA wal_checkpoint(TRUNCATE);` leaving `-wal` at `0` bytes) and `0o700`/`0o600` DB sidecar permissions.

### Fixed
- **Pre-Release 4-Way Surgical Audit Hardening (All `P0` + `P1` + `P2`):**
  - Fixed `DoomLoopGuard` wire-tool argument preservation, per-turn diff-delta observation, and real workspace diff/CAS tracking (`tui.rs`, `main.rs`).
  - Enforced `/mode confirm` approval checks across all tool calls and codemode blocks (with safe `"codemode"` prefix), plus synthetic `tool_result` emission on `Plan`/`Confirm` rejection so `assistant.tool_calls` are never orphaned.
  - Moved auto-compaction after tool settlement with clean `user`-turn boundary walking and non-starving `ToolsDone` compaction, added monotonic `turn_gen` cancellation guards on `Esc`, fixed wrapped-log bottom clipping, stream/log collision, wide-char input cursor scroll, and `cursor::Show` restoration.
  - Hardened `evitern run --branches K` (isolated worktree guard, bounded multi-turn tool loop, `git add -N -- . :(exclude).evitern`, `--repro-file` loading, concurrent waves with `AdaptiveSwarmThrottle`, `git apply` exit check, Stage-B, non-zero failure exit).
  - Fixed `load_cfg` strict config validation, `evitern init` credential inheritance for `system1`/`worker`; wired `prior_reasoning`, `<frozen_memory_view>` (no double-wrap), `--pin` validation/Turn-0 injection, `host_cmd_timeout_cap_s`, `evitern codemode` MCP/`--db`, `update_session_phase`, dual-chain `evitern audit verify`, `ThinkingMode::Expanded`, `/roles` full output, and `RequestEconomicsTracker` summary; aligned `CODEMODE_TYPED_STUBS` with `JS_PRELUDE`/`HostCtx`, `README.md`, and `HELP_MAIN`.
- **Forensically Audited `v0.6.0` Research Paper & Reproducible Figures:**
  - Research paper published in both [Markdown (`docs/aevitern-v060-kv-cache-research-paper.md`)](docs/aevitern-v060-kv-cache-research-paper.md) and [PDF (`docs/aevitern-v060-kv-cache-research-paper.pdf`)](docs/aevitern-v060-kv-cache-research-paper.pdf) ([Typst source](docs/aevitern-v060-kv-cache-research-paper.typ)).
  - Reproducible 300-DPI figure generator (`scripts/plot_v060_paper_figures.py`, zero hardcoded numbers) and raw unedited telemetry (`results/v060/live_subq_4m_full_bench.json`, `results/v060/live_subq_4m_trace.jsonl`, `results/v060/live_subq_4m_stdout.log`).
- Redirected Linux Landlock child `TMPDIR`/`TMP`/`TEMP` to `.evitern/tmp` (explicitly added to Landlock `rw` even under restricted `write_paths`) so compilers/tests/heredocs work while host `/tmp` remains fail-closed.
- Isolated single-phase/single-scenario benchmark gates to dedicated `*_gate.json` files so partial runs never overwrite full benchmark reports.

### Changed
- Bumped workspace and member crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) to `0.6.0` in `Cargo.toml` / `Cargo.lock` and replaced hardcoded `evitern/0.4.0` `user_agent` strings in `crates/evitern-cli/src/main.rs` with `concat!("evitern/", env!("CARGO_PKG_VERSION"))`.
- Upgraded `scripts/static_judge.py` to brace-scoped test skipping (`#[cfg(test)] mod` and single `#[cfg(test)] fn`) and deduplicated core UTF-8/fence/atomic-write helpers while pruning dead `CostOptimalRouter` / `format_tail_telemetry` code.

### Verified
- **Dual-Platform & Footprint:** **`8,479`** prod Rust LoC (`<= 8,500`), `0` new external crates, `0` clippy warnings, **`182/182`** Windows MSVC + **`184/184`** Linux x64 WSL2 tests PASS, **`4.48 MiB`** (`4,692,480 B`) Windows / **`4.34 MiB`** (`4,555,568 B`) Linux release binaries, **`1.185 ms`** Linux median `--version` cold-start.
- **Fresh Live `subq-savant-1.4-free` Ultra-Long Benchmark (`1,588.32 s` / `26m 28s`, Unconditionally Certified `LEGIT / VERIFIED` by Gemini 4 Carbon High):**
  - `10/10` Turn-0 calls confirmed `cached_tokens = 0` via chunk-level per-run nonce salting (`0.00` recomputation drift, `47/47` unique `text_sha256` digests).
  - Live `110.5K`-token `gzip_requests = true`: **`3.29x`** system-prompt compression (`290.7 KiB -> 88.5 KiB`, HTTP `200`, `4.17 s`).
  - Phase 1 (20 turns, `28` repository files, `6.30M` prompt tokens, `45 s` idle pause): **`99.48%`** raw warm KV hit (`99.61%` post-pause), **`100.00%`** `B = 128` prefill KV efficiency, **`0` spills**, **`0` drift**.
  - Phase 2 (Autonomous Multi-File Patching): Solved in **1 tool turn (`5.67 s`) + `DONE` (`1.63 s`)** (`stage_a = true`, `repro_gate = true`, `stage_b = true`, `0` spills).
  - Phase 3 (Scaling Ladder, 4 turns/tier up to **`3,758,740` live tokens**): **`99.61%–99.99%`** warm KV hit, **`100.0%`** `B = 128` efficiency, **`0` spills**, **`5.50x` TTFT speedup** (`98.81 s -> 17.95 s` at `3.76M` tokens), and graceful `context_length_exceeded` at the `4,194,304` ceiling.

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
