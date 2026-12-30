# aevitern v1.2.0: Systems Hardening, 8.8x-13.0x Hot-Path Speedups, Formal TLA+ Verification, and 3.64M-Token Live Empirical Evaluation

**Authors:** aevitern Contributors  
**Date:** December 30, 2026  
**Release:** `v1.2.0` (`26,996` prod Rust LoC, `5.01 MiB` Windows x64 static binary, `239/239` tests PASS, `19` TLA+ specs / `25/25` TLC runs)  
**Verified Telemetry:** [`results/v120/`](../results/v120/) · **Security Audit:** [`docs/security-audit-v120.md`](security-audit-v120.md) · **PDF Edition:** [`aevitern-v120-research-paper.pdf`](aevitern-v120-research-paper.pdf)

---

## Abstract

Coding-agent harnesses accumulate latency, prefix-cache drift, and security gaps as they grow across protocols, sandboxes, and multi-agent workflows. `aevitern` (`evitern`) `v1.2.0` closes those gaps under a strict `27,000` production Rust LoC ceiling (`26,996` LoC across three crates, `5,251,584 B` Windows x64 stripped release binary, `8.67 ms` min / `9.06 ms` median `--version` cold-start). Between `v1.0.0` and `v1.2.0`, the harness adds an in-process bounded `SwarmBoard` peer blackboard (`0` extra chat turns, `0%` KV drift), background `system1` `/dream` memory consolidation, Blood (`.blood`) language support across LSP, repo-map, and incremental verification, a sound 32-entry Stage-A verdict cache (`STAGE_A_CACHE`), and lossless headless `evitern run --resume` transcript replay.

Targeted profiling and zero-allocation rewrites deliver **12.95x** faster glob matching (`37,408 µs -> 2,889 µs`), **11.75x** faster prompt-token estimation (`45,783 µs -> 3,898 µs`), and **8.83x** faster SQLite rewind continuity queries (`32,507 µs -> 3,681 µs`) in `--release` builds. Four new TLA+ specifications (`VerdictCacheSoundness`, `CasDiskTwoPhaseCommitAndRewind`, `MultiClientSessionAndCancellation`, `WireProtocolSecurityAndCacheKeySoundness`) expand formal TLC coverage to **19 specs / 25 runs (`570,729` generated / `106,412` distinct states, `0` violations)**. A full five-layer security audit closes 24 findings across filesystem confinement, hermetic egress parsing, MCP/HTTP/daemon boundaries, scrubber DoS bounds, and verifier cache keying. Live HTTPS evaluation on `subq-savant-1.5` confirms **10/10** hidden-oracle passes on both a 5-phase `--hermetic` `--resume latest` coding run (`94.16%` overall / `94.33%` aggregate warm KV, `98.90%-99.02%` on late 36K-45K turns with `100%` prior `B=128` block retention across restarts) and a 3-wave sequential `--resume` coding workload (`95.42%` / `95.55%`, `0` spills, `swarm_calls = 0`), plus **3/3** oracle passes on a mandatory 3-worker Rust swarm benchmark (`execute_subagent_swarm_hermetic`, `3/3` files merged with CAS commit, `3/3` `SwarmBoard` notes, `0` `KvSpillDetector` spills, `2,048` Turn-0 cross-worker cached tokens, `89.21%` / `90.40%`), **99.97%-99.995%** warm KV at `250K-2.0M` (`0` guard drifts, `99.999%` warm hits at `3.60M` after `1` provider T1 cold miss) through compiled-Rust `LlmTransport`, and **99.94%-99.9965%** warm KV (`10.93x` TTFT speedup at `3,643,013` tokens) on the direct-HTTP Python control.

---

## 1. Introduction & Design Goals

Production agent harnesses fail in three recurring ways: they invalidate provider KV caches on session boundaries, they leave subtle security gaps between tool sandboxes and wire protocols, and they expand in line count until maintenance stalls. `aevitern v1.2.0` enforces four hard invariants simultaneously:

1. **Zero-Drift Prefix Continuity:** Every warm turn and every `--resume` process restart replays byte-identical prefixes, keeping `B=128` KV-block retention at `100%`.
2. **Hard `27,000` Production LoC Ceiling:** `scripts/static_judge.py` enforces `prod_rust_loc <= 27,000`, `0` double-lock risks, `0` `#[rustfmt::skip]` attributes, and `0` benchmark-overfitting hits. Reclaiming ~180 LoC of internal duplication pays for every `v1.2.0` security fix (`26,996` final LoC).
3. **Formal Verification Before Shipping:** Every new concurrency, persistence, or cache-key invariant ships with a bounded TLA+ specification checked by TLC (`0` violations).
4. **Measured Before/After Proof:** Every performance claim and live KV-cache figure comes directly from version-controlled JSON artifacts in [`results/v120/`](../results/v120/) with zero synthetic or extrapolated numbers.

---

## 2. Architectural Evolution (`v1.0.0 -> v1.1.0 -> v1.2.0`)

| Dimension | `v1.0.0` | `v1.1.0` | `v1.2.0` |
| --- | --- | --- | --- |
| **Multi-Agent Coordination** | Isolated `spawn_agent` waves | + Bounded `SwarmBoard` peer notes (`0` turns, `0%` KV drift) | + Clone-free `build_swarm_invoker` dispatch |
| **Long-Term Memory** | OptChat v2 + SQLite `recall_history` | + Background `system1` `/dream` (`SwapReady`) | + Incremental auto-vacuum & Unix `0o600` DB creation |
| **Polyglot & Verifier** | 6 languages, uncached Stage-A | Unchanged | + Blood (`.blood`, `blood lsp`, `blood test`) + sound 32-entry `STAGE_A_CACHE` |
| **Headless `--resume` KV** | Partial transcript reload (`89.37%` warm) | Unchanged | Byte-identical replay (`94.33%` agg, `100%` `B=128` retention) |
| **Hot-Path Latency** | `Vec<char>` glob, `to_string` est, unscoped rewind | Unchanged | `12.95x` glob, `11.75x` est, `8.83x` rewind |
| **Formal TLA+ / TLC** | `15` specs / `20` runs (`335,499` states) | Unchanged | `19` specs / `25` runs (`570,729` states, `0` violations) |
| **Security Posture** | `WorkspaceWrite`, `--hermetic`, `rusqlite 0.41.1` | + `rquickjs 0.15.0` (`RUSTSEC-2026-0709`) | + 5-layer audit (24 findings closed) |
| **LoC & Binary (Win x64)** | `26,609` LoC, `5,128,704 B`, `10.96 ms` med | `26,936` LoC, `5,249,536 B`, `9.05 ms` med | `26,996` LoC, `5,251,584 B`, `9.06 ms` med (`8.67 ms` min) |
| **Test Suite (Win MSVC)** | `233/233` PASS | `235/235` PASS | `239/239` PASS + `bench_v120_hotpaths` |

### 2.1 `SwarmBoard` Peer Blackboard & Background `/dream` Consolidation (`v1.1.0`)
- **`SwarmBoard` (`crates/evitern-runtime/src/swarm_exec.rs`, `codemode.rs`):** Scopes an in-process bounded blackboard (`SWARM_BOARD_MAX_NOTES = 32`, `SWARM_BOARD_MAX_BODY_BYTES = 240`, scrubbed via `SecretScrubber`) per swarm wave. Workers post `dead_end`, `contract`, `bug`, or `note` entries via `tools.swarm_note(kind, text)`. Unread peer notes piggyback onto the tail of sibling tool results (`"swarm_notes"`), adding `0` extra chat turns and `0%` KV-prefix drift.
- **State-Machine `/dream` Consolidation (`crates/evitern-core/src/ledger.rs`, `tui.rs`):** Runs `spawn_dream_consolidation` asynchronously on `resolve_scout_binding(cfg)` (`roles.system1 -> worker -> coordinator`) using a `KNOWN -> TOOLS -> PATTERN -> OP` prompt (`NEW`, `UPDATE`, `FORGET`, `LEAVE`, anti-hedging filter, `<= 8` ops/pass). Stages `MemoryEpochState::SwapReady` on completion without mutating the active epoch prefix.

### 2.2 Blood Language Support & Sound Stage-A Verdict Cache (`v1.2.0`)
- **Blood (`.blood`) Polyglot Parity (`lsp_client.rs`, `repo_map.rs`, `verifier.rs`):** Adds `.blood` support across `LspMux` (`blood lsp`), `repo_map` declaration parsing (`priv`, `linear`, `service`, `layer`), and incremental `blood test` selection.
- **Sound `STAGE_A_CACHE` (`verifier.rs`):** Adds a bounded 32-entry Stage-A verdict cache keyed by `(canonical_repo_path, git_head, working_tree_snapshot_hash, cmd)`. Hashing both canonical repository path and `git rev-parse HEAD` prevents cross-repository and cross-commit collisions; non-git tree snapshots are bounded at 4 MiB. Soundness is formally verified in [`specs/tla/VerdictCacheSoundness.tla`](../specs/tla/VerdictCacheSoundness.tla).

### 2.3 Lossless Headless `evitern run --resume` Replay (`v1.2.0`) & Shared Wave-Prefix Caching (`v1.2.1`)
Prior to `v1.2.0`, headless `evitern run --resume` appended the new user prompt before restoring prior history and omitted full `SessionEngine` tool-call/result turns, causing cold prefix drops on every phase boundary (`89.37%` warm KV across 5 phases). Sharing `restore_transcript_messages`, `persist_session_messages`, and `repair_restored_tail` between `tui.rs` and `main.rs` persists exact Turn-0 `{manifest}\n\n{prompt}` plus all tool calls and results, moving `append_transcript` after prior history loads. Across 5 chained `--resume latest` phases, warm turns retain **100% of all previous 128-token KV blocks**, cutting total turns from `49` to `25` and wall time from `257.16 s` to `126.89 s`.

**`v1.2.1` Addendum (`swarm_exec.rs`):** Added `build_shared_wave_prefix` (`8 KiB` UTF-8-capped, `SecretScrubber`-sanitized `<shared_wave_context>` manifest appended once per wave to every worker `system` prompt, preserving `StickyKeyPool::new_shared` epoch routing) and replaced duplicate swarm-merge write checks with `write_confined_file` (`240/240` tests PASS, `26,996 / 27,000` prod LoC).

---

## 3. Hot-Path Engineering & Honest LoC Compaction

Profiling real workloads in `--release` (`bench_v120_hotpaths` in `crates/evitern-runtime/tests/runtime_property_suite.rs`) isolated three high-leverage bottlenecks (>8x wins) and left marginal (<3%) paths untouched:

1. **Zero-Alloc ASCII Glob Matcher (`crates/evitern-core/src/lib.rs`):** Replaced per-call `Vec<char>` allocations in `glob_match` with a zero-allocation ASCII byte-slice matcher (`glob_match_slice`) and automatic Unicode `char` fallback.
2. **Zero-Alloc Prompt Token Estimation (`crates/evitern-runtime/src/transport.rs`):** Replaced `serde_json::to_string` serialization in `estimate_request_prompt_tokens` with recursive `&serde_json::Value` byte counting (`json_byte_len`).
3. **Indexed Session-Scoped Rewind Queries & Incremental Auto-Vacuum (`crates/evitern-core/src/ledger.rs`):** Scoped `check_rewind_continuity` to `session_id`, added five B-tree indexes (`idx_wl_sid_closed`, `idx_cas_commits_sid`, `idx_audit_kind_ref`, `idx_coedits_b`, `idx_repo_symbols_name_nc`), and enabled `PRAGMA auto_vacuum = INCREMENTAL` with `PRAGMA incremental_vacuum(64)` during GC.
4. **TUI Hot-Path Clones (`crates/evitern-cli/src/tui.rs`):** Added a `should_compact` fast-path when `prompt_tokens > 0` and removed `self.messages.clone()` in `build_swarm_invoker`.

| Metric (`--release`, Windows x64) | Before (`v1.1.0`) | After (`v1.2.0`) | Delta / Speedup |
| --- | ---: | ---: | --- |
| `glob_50k_us` (50,000 glob matches) | `37,408 µs` | **`2,889 µs`** | **12.95x faster** (-92.3%) |
| `est_2k_us` (2,000 prompt-token estimates) | `45,783 µs` | **`3,898 µs`** | **11.75x faster** (-91.5%) |
| `rew_q_200_us` (200 `check_rewind_continuity`) | `32,507 µs` | **`3,681 µs`** | **8.83x faster** (-88.7%) |
| `pem_64k_us` (64 KiB PEM/secret scrub) | `309 µs` | `661 µs` | +352 µs (bounded O(N) vs PEM DoS + compound KV rules) |
| `sym_q_200_us` (200 `query_repo_symbols`) | `6,564 µs` | `6,826 µs` | Flat (`LIKE %...%` scan; exact `COLLATE NOCASE` indexed) |
| `cas_q_200_us` (200 `list_cas_commits`) | `3,267 µs` | `3,441 µs` | Flat (indexed by `session_id`) |
| `db_after_gc_bytes` (SQLite post-GC) | `888,832 B` | `974,848 B` | +86 KiB (5 new indexes + incremental vacuum 64 pages/pass) |
| `evitern.exe` release binary size | `5,249,536 B` | **`5,251,584 B`** | +2,048 B (+0.04%, absorbs all 24 security fixes) |
| Cold-start `--version` (20 runs) | `8.88 ms` min / `9.05 ms` med | **`8.67 ms` min / `9.06 ms` med** | -0.21 ms min / flat median |
| Production Rust LoC (`static_judge.py`) | `26,998` | **`26,996`** | -2 net (~180 LoC deduplicated to fund security fixes) |

**Honest LoC Compaction Limit:** A literal 50% (`-13,500` LoC) reduction is not possible without deleting core subsystems: TUI (`4,322` LoC), QuickJS `codemode` (`3,278`), SQLite ledger (`3,001`), 4-protocol LLM `transport` (`2,789`), and polyglot `repo_map` (`1,433`) alone total `14,823` LoC. Internal deduplication (`patch_tx::resolve_edit_span`, `tokenize_bm25`, `git_status_changed_paths`, dead field pruning) reclaimed ~180 LoC while keeping every feature intact.

![v1.2.0 Hot-Path Speedups and TLA+ Formal Verification](../figures/v120_hotpath_and_tla_verification.png)

---

## 4. Bounded Model Checking in TLA+ / TLC

Four new TLA+ specifications were authored, registered in [`scripts/run_tlc_all.py`](../scripts/run_tlc_all.py), and model-checked in TLC (`specs/tla/tlc-results.json`), bringing coverage to **19 specs / 25/25 runs (`570,729` generated / `106,412` distinct abstract states, `0` violations)**. TLC verifies finite abstract state-machine models within the configured bounds; it does not prove equivalence between the TLA+ models and the compiled Rust binary.

| New `v1.2.0` Specification | Profile | Generated States | Distinct States | Violations | Property Verified |
| --- | --- | ---: | ---: | ---: | --- |
| `VerdictCacheSoundness` | baseline + expanded | `218,904` | `10,411` | `0` | No stale Stage-A pass across tree/commit/repo mutations |
| `WireProtocolSecurityAndCacheKeySoundness` | `v120` | `9,972` | `456` | `0` | Reserved headers, URL validation, and cache-key isolation |
| `CasDiskTwoPhaseCommitAndRewind` | `v120` | `6,273` | `592` | `0` | Session-scoped rewind continuity and two-phase CAS/disk consistency |
| `MultiClientSessionAndCancellation` | `v120` | `81` | `30` | `0` | Multi-client session isolation and monotonic cancellation safety |
| **Full Suite (All 19 Specs, 25 Runs)** | all | **`570,729`** | **`106,412`** | **`0`** | **100% PASS** |

---

## 5. Five-Layer Security Audit & Remediations

A full five-layer audit ([`docs/security-audit-v120.md`](security-audit-v120.md)) identified 24 findings and 9 invariant counterexamples. All high-impact remediations are implemented and covered by `v120_security_hardening_regression_suite`:

- **Layer 1 (Sandbox & Filesystem Confinement):** Blocked `is_internal_read_blocked` (`.git/`, `.evitern/`) and `is_credential_denied_path` (`.env`, `.ssh`, `.aws`, `.gnupg`, `.kube`, `.netrc`, `.npmrc`, `.pypirc`) on both `op_write_file` and `confine_write` (`codemode.rs`); returned canonical relative paths from `resolve_confined_cws`; walked existing ancestor components for symlinks before `create_dir_all` in `write_confined_file` (`process.rs`); enforced `sc.starts_with(root)` in `walk_confined_files` (`repo_map.rs`).
- **Layer 2 (Hermetic Air-Gap Egress):** Hardened `has_external_url` (`\\`), `cmd_token_basename` (interior quotes), and `token_is_host_escape_path` (`escapes_workspace_root` before `cws_norm`) in `codemode.rs`.
- **Layer 3 (Wire, MCP, Daemon & CLI):** Added `"x-goog-api-key"` to `RESERVED_HEADERS` and validated `mcp_servers` URLs/headers (`config.rs`); validated `McpHttpClient` endpoint, HTTP status, `Limited` body cap, `RPC_TIMEOUT`, and JSON-RPC `id` (`mcp_client.rs`); enforced loopback `SocketAddr` and 1 MiB / 15 s caps in `daemon.rs`; scrubbed Gemini `pt` and `tc.arguments` (`transport.rs`) and `--trace-jsonl` (`main.rs`); fixed transposed `wizard::finish_init_async` arguments and enforced `cfg.validate_structure()?` in `load_cfg`.
- **Layer 4 (Verifier, Scrubber, Ledger & TUI):** Hashed canonical repo path + `git rev-parse HEAD` into `STAGE_A_CACHE` and rejected leading `'-'` in `is_shell_safe_arg` (`verifier.rs`); bounded `match_pem` header scans to 128 B (preventing O(N²) PEM DoS) and added compound KV secret suffix matching (`scrubber.rs`); pre-created SQLite files with `0o600` on Unix and bounded UTF-8-safe reads in `read_confined_doc` (`ledger.rs`) and `@mention` attachment (`tui.rs`).
- **Layer 5 (Dependency Hygiene):** Patched `RUSTSEC-2026-0709` (`rquickjs 0.15.0`) and `RUSTSEC-2026-0459` (`rusqlite 0.41.1` / SQLite `3.54.1`).

---

## 6. Live Empirical Evaluation (`subq-savant-1.5`)

Live benchmarks ran against `https://api.subq.ai/v1` (`subq-savant-1.5`, `4,194,304`-token window) using the reproducible harness [`scripts/bench_subq_v15_4m.py`](../scripts/bench_subq_v15_4m.py). **Exact binary provenance differs by run:**
- **Stage 1 (`live_subq_v15_stage1_post_resume_fix.json`):** `5,251,584 B`, SHA-256 `6bd617e1747a409a3b34f865f490eef1ad4d1f91cd1f7c03391487cdd22145c1`.
- **3-Wave Sequential `--resume` Coding Workload (`live_subq_v15_swarm_bench.json`):** `5,251,584 B`, SHA-256 `6bd617e1747a409a3b34f865f490eef1ad4d1f91cd1f7c03391487cdd22145c1`.
- **SubQ Provider-Side Direct-HTTP Control (`live_subq_v15_4m_regression.json`):** Python `http.client.HTTPSConnection` control (`scripts/bench_subq_v15_4m.py`, `< 95%` script spill threshold; Stage 1 binary `5,244,928 B`, SHA-256 `ab102c2b408e86bb4e26cf0c193722362c54aabcc9a73a1063673797f45d8c1a`).
- **Mandatory 3-Worker Rust Swarm (`results/v121/live_rust_mandatory_swarm.json`) & Compiled-Rust `LlmTransport` 4M Ladder (`results/v121/live_rust_transport_4m_ladder.json`):** `live_rust_kv_and_swarm_bench.exe` (`4,174,848 B`, SHA-256 `738eacde4c5b9ba2c30f4f84c9902075227056e94a995053b677f910f7fd23e3`).

### 6.1 Stage 1: 5-Phase `--hermetic` `--resume latest` Coding Run (Before vs. After)
A 13-file Rust+Blood repository with 5 chained `--resume latest` phases and a 10-test hidden oracle ([`live_subq_v15_stage1_post_resume_fix.json`](../results/v120/live_subq_v15_stage1_post_resume_fix.json)):
- **Oracle & Hygiene:** **`10/10` PASS**, `0` tool errors, `0` disk redactions, `0` `.env` leaks, `50.62 ms` TTFI.
- **Efficiency Gain:** Fixing headless `--resume` replay cut total turns from `49` to **`25`**, wall time from `257.16 s` to **`126.89 s`** (-50.7%), uncached tokens from `126,052` to **`46,640`** (-63.0%), and raised KV hit to **`94.16%`** overall / **`94.33%`** aggregate warm (up from `89.37%` warm; late 36K-45K turns hit **`98.90%-99.02%`** with `100%` prior 128-token block retention across all 4 `--resume` boundaries).

### 6.2 Three-Wave Sequential `--resume` Coding Workload & Mandatory 3-Worker Rust Swarm
- **3-Wave Sequential `--resume` Coding Workload ([`live_subq_v15_swarm_bench.json`](../results/v120/live_subq_v15_swarm_bench.json)):** On the 13-file hidden-oracle benchmark, `v1.2.0` (`6bd617e1...`) scored **`10/10` PASS** in `32` turns (`151.32 s`, **`95.42%`** overall / **`95.55%`** warm KV, `0` spills, `0` disk redactions, `0` `.env` leaks). The model solved all 3 waves sequentially (`swarm_calls = 0`).
- **Mandatory 3-Worker Rust Swarm ([`live_rust_mandatory_swarm.json`](../results/v121/live_rust_mandatory_swarm.json)):** Calling `execute_subagent_swarm_hermetic` with 3 parallel `Builder` workers (`worker-cache`, `worker-planner`, `worker-ledger`) on disjoint `write_paths` verified `3/3` workers `ok`, `3/3` files merged with CAS commit `18f60587b8105014-0000687c-000009`, `3/3` `SwarmBoard` contract notes, `3/3` oracle tests PASS (`85.02 s`), `0` `KvSpillDetector` spills, **`2,048`** Turn-0 cross-worker cached tokens on sibling workers (`88.39%` / `88.28%` via `build_shared_wave_prefix`), and **`89.21%`** overall / **`90.40%`** warm KV.

![Stage 1: 5-Phase Hermetic --resume Coding Run](../figures/v120_stage1_resume_trajectory.png)

### 6.3 Stage 2: 4M-Context Scaling (SubQ Direct-HTTP Control vs. Compiled-Rust `LlmTransport`)
Chunk-salted live streaming turns (`T0 cached_tokens = 0` verified on every tier, `1` cold + `3` warm turns/tier, single provider/model/trial). The table below reports the SubQ Provider-Side Direct-HTTP Control ([`live_subq_v15_4m_regression.json`](../results/v120/live_subq_v15_4m_regression.json), Python `HTTPSConnection`, `< 95%` script spill threshold); the companion Compiled-Rust `LlmTransport` 4M ladder ([`live_rust_transport_4m_ladder.json`](../results/v121/live_rust_transport_4m_ladder.json), `738eacde...`, `StickyKeyPool`, live `PrefixInvarianceGuard` with `0` drifts, `KvSpillDetector`) achieved `99.9687%` (`7.83x`) at `278,616` tokens, `99.9891%` (`9.47x`) at `964,711` tokens, `99.9954%` (`8.76x`) at `1,949,143` tokens, and `99.999%` warm hits (`11.45 s` / `10.46 s` vs `233.38 s` cold) at `3,599,351` tokens after `1` observed provider-side T1 cold miss (`166.54 s`):

| Tier | Actual Prompt Tokens | T0 Cold Cached | Warm KV Hit % | Cold -> Warm TTFT (ms) | TTFT Speedup | Unbuffered Decode TPS | Spills | Counterfactual KV Savings |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `250K` | `241,944` | `0` | `99.94%` | `6,343.31 -> 2,741.60` | `2.31x` | `832.5` | `0` | `67.30%-68.83%` |
| `1.0M` | `983,868` | `0` | `99.99%` | `34,039.07 -> 3,833.09` | `8.88x` | `582.1` | `0` | `67.46%-68.97%` |
| `2.0M` | `1,967,369` | `0` | `99.99%` | `68,490.71 -> 6,864.93` | `9.98x` | `284.1` | `0` | `67.48%-68.98%` |
| `3.7M` | `3,643,013` | `0` | **`100.00%`** | `120,451.39 -> 11,023.37` | **`10.93x`** | `429.5` | `0` | `67.49%-68.99%` |
| `4.3M` ceiling | `~4,310,000` | `HTTP 400` | n/a | `9,184.03` (reject) | n/a | n/a | n/a | `context_length_exceeded` (`4,194,304` window) |

![Stage 2: 4M-Context Streaming Scaling Ladder](../figures/v120_4m_scaling_ladder.png)

### 6.4 Scenario C: Controlled Cache Continuity Under Harness Stress (`C1-C5`)
To separate harness contributions from provider-side caching, [`live_scenario_c_stress_suite.json`](../results/v121/live_scenario_c_stress_suite.json) (`live_rust_kv_and_swarm_bench.exe --scenario-c`, SHA-256 `b18492c4...`, `389.79 s`, `0` guard drifts) evaluates compiled Rust `LlmTransport` across five controlled stress conditions:
- **C1 (`N=3` Repeated Trials @ `246K`):** `99.96% ± 0.00%` warm KV (`100.00% ± 0.00%` `B=128`), `4.94x ± 0.88x` TTFT speedup (`10.99 s -> 2.17 s`), `0` spills.
- **C2 (Real OS Subprocess Restart @ `250K`, PID `5392 -> 21904`):** Spawning a fresh OS child process reconstructing `StickyKeyPool`, `PrefixInvarianceGuard`, `LlmTransport`, and messages solely from SQLite retains `99.94%` raw / `100.0%` `B=128` (`4,134.11 ms` TTFT, `0` drifts) vs. lossy subprocess control (PID `5392 -> 36068`) `0.0%` (`10,957.38 ms` TTFT, `-62.3%` first post-restart request TTFT).
- **C3 (`240 s` Idle Wire Check @ `246K`):** `send_kv_keepalive_with_tools` sends `1`-output-token heartbeats (`99.98%` post-idle vs. `99.96%` control; SubQ TTL exceeds `240 s`, so no retention gain vs. control is claimed within `240 s`; live testing caught and fixed a hardcoded `temperature: 0.0` bug on reasoning models).
- **C4 (4-Arm 3-Worker Ablation @ `64K`, [`live_c2_subprocess_and_c4_ablation.json`](../results/v122/live_c2_subprocess_and_c4_ablation.json)):** Full coordinated (`99.89%` sib T0, `113,309` unc, `0` spills) vs. combined warmup-and-stagger ablation (`-Leader/Stagger`: `10.85%` sib T0, `313,717` unc, `0` spills) vs. `-SharedKey` (`0.00%` sib T0, `338,089` unc, `2` spills) vs. `-HeaderInv` (`0.00%` sib T0, `338,149` unc, `2` spills).
- **C5 (`OptChat v2` Live Epoch Transition @ `122K`):** `100.00%` `B=128` retention while `ShadowCompactionFsm` runs in the background, `1,060 µs` atomic `apply_ready_shadow_swap`, `99.71%` prompt reduction (`122,332 -> 351`), concurrent tail preserved verbatim (`7` SQLite archive entries), and `100.00%` `B=128` warm hit on Epoch 2.

![Scenario C: Controlled Cache Continuity Under Real Agent Harness Stress](../figures/v121_scenario_c_stress_matrix.png)

---

## 7. Reproducibility & Verification Commands

```sh
cargo fmt --all -- --check
python3 scripts/static_judge.py
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo clippy --locked --offline -p evitern-cli --no-default-features --all-targets -- -D warnings
cargo test --locked --offline --workspace
cargo test --release --locked --offline -p evitern-runtime --test runtime_property_suite bench_v120_hotpaths -- --ignored --nocapture
python3 scripts/run_tlc_all.py
python3 scripts/plot_v120_paper_figures.py
typst compile docs/aevitern-v120-research-paper.typ docs/aevitern-v120-research-paper.pdf
```
