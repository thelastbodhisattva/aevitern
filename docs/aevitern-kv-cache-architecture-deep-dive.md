# Inside Aevitern's KV-Cache Architecture: Prefix Invariance, Tri-Provider Wire Parity, and Empirical Analysis

**Authors:** aevitern Contributors  
**Date:** December 30, 2026  
**Codebase:** `aevitern v1.2.3` (`evitern-core`, `evitern-runtime`, `evitern-cli`)  
**PDF Edition:** [`aevitern-kv-cache-architecture-deep-dive.pdf`](aevitern-kv-cache-architecture-deep-dive.pdf) · **Verified Telemetry:** [`results/v120/`](../results/v120/) · **Reproducible Harness:** [`scripts/bench_subq_v15_4m.py`](../scripts/bench_subq_v15_4m.py)

---

## Abstract

Prefix KV-cache reuse cuts LLM prefill latency and input token cost, yet coding-agent harnesses often forfeit those gains through silent mid-session prompt mutations, replica spills, idle evictions, and lossy session resumes. This paper documents how `aevitern` (`evitern`) structures client-side prefix invariance across seven Rust layers (`kv_cache.rs`, `optchat.rs`, `transport.rs`, `thinking.rs`, `swarm_exec.rs`, `tui.rs`, `main.rs`), summarizes bounded TLA+ / TLC model checking of its abstract state machines (`0` violations across finite bounds), and reports separated live telemetry on `subq-savant-1.5`:
- **Stage 1 (`--hermetic` 5-phase `--resume`, `1.4K -> 45.3K` context):** **`94.16%`** overall cached tokens / **`94.33%`** aggregate warm-turn cached tokens (`98.90%-99.02%` on late 36K-45K turns, `100%` retention of prior SubQ 128-token blocks across 4 restarts, `10/10` hidden oracle).
- **3-Wave Sequential `--resume` Coding Workload (`live_subq_v15_swarm_bench.json`, `6bd617e1...`):** **`95.42%`** overall / **`95.55%`** warm (`151.32 s`, `0` spills, `10/10` hidden oracle; model solved sequentially with `swarm_calls = 0`).
- **Mandatory 3-Worker Rust Swarm Benchmark (`results/v121/live_rust_mandatory_swarm.json`, `738eacde...`):** **`3/3`** parallel `Builder` workers (`execute_subagent_swarm_hermetic`), **`3/3`** files merged with CAS commit, **`3/3`** `SwarmBoard` contract notes, **`3/3`** oracle tests PASS, `0` `KvSpillDetector` spills, **`2,048`** Turn-0 cross-worker cached tokens via `build_shared_wave_prefix`, **`89.21%`** overall / **`90.40%`** warm KV (`85.02 s`).
- **Compiled-Rust `LlmTransport` 4M Scaling Ladder (`results/v121/live_rust_transport_4m_ladder.json`, `738eacde...`):** **`99.97%-99.995%`** warm KV (`100.0%` `B=128` retention) at `250K-2.0M` (`7.83x-9.47x` TTFT speedup, `0` guard drifts, `4` dedicated `StickyKeyPool` affinity clients) and **`99.999%`** warm hits (`11.45 s` / `10.46 s` vs `233.38 s` cold) at `3.60M` after `1` observed provider-side T1 cold miss (`166.54 s`).
- **SubQ Provider-Side Direct-HTTP Control (`results/v120/live_subq_v15_4m_regression.json`, `scripts/bench_subq_v15_4m.py`):** **`99.94%-99.9965%`** warm KV (`100.00%` rounded at `3,643,013` tokens, **`10.93x`** TTFT speedup, `0` `< 95%` script-threshold spills; direct Python `HTTPSConnection` control, 1 cold + 3 warm turns/tier, single trial).
- **`v0.6.0` Phase 1 (20-turn `300K -> 330K` stress):** **`99.48%`** raw warm KV hit (`0` spills).

---

## 1. First Principles: Prefix-Cache Mechanics & Metric Definitions

Prefix caching is provider-specific: vLLM defaults to `16`-token blocks (configurable per deployment), OpenAI cache boundaries vary by model, Anthropic uses explicit `cache_control` breakpoints and TTLs, Gemini uses managed `cachedContent` resources, and SubQ (`subq-savant-1.5`) exhibits `B=128`-token cache granularity. Across all prefix-hashed engines, changing a single byte at token position `k` invalidates downstream cached blocks from `k` to `T` (**the One-Byte Cliff**).

### 1.1 Exact Rust Metric vs. SubQ `B=128` Telemetry Analysis

Two distinct ceiling formulas are used and must not be conflated:

1. **In-Harness Rust Metric (`crates/evitern-core/src/kv_cache.rs::compute_kv_metrics`):** Computes the reusable token ceiling across consecutive turns `(t-1, t)` as `min(P_t, P_{t-1} + O_{t-1})` (previous prompt plus output tokens, capped by the next prompt length), returning `raw_warm_kv_hit_ratio`, `discrete_ceiling_ratio`, and `kv_efficiency_ratio = raw / ceil`. It does **not** apply a `128`-token floor.
2. **External SubQ `B=128` Block-Floor Analysis:** For SubQ telemetry specifically, the maximum cacheable prefix on turn `t` from prior turn `t-1` is `floor(P_{t-1} / 128) * 128`. Denominator growth explains why retaining `100%` of prior 128-token blocks yields `98.90%` at `45.3K` tokens (`44,800 / 45,300`), `99.28%` at `137.7K` tokens (`136,704 / 137,700`), and `99.9965%` (`100.00%` rounded) at `3.64M` tokens.

### 1.2 The Seven Real-World Cache Killers

Unoptimized coding-agent harnesses lose KV cache reuse when they trigger one or more of seven failure modes:

1. **Dynamic Header Drift:** Injecting wall-clock timestamps, changing working directories, or unsorted MCP tool maps into the system prompt.
2. **Mid-Session State Mutations:** Updating memory notes, toggling output styles, or reloading MCP schemas inside an active epoch.
3. **Staircase File Reads:** Reading one small file per turn instead of batch-ingesting relevant files on Turn 1.
4. **Reasoning-Block Stripping:** Dropping or rewriting Anthropic `thinking`/`redacted_thinking` blocks on prior turns (`1..N`).
5. **Cold-Prefix Swarm Races:** Launching `K` parallel workers simultaneously against a cold prefix, causing `K` independent prefills and replica spills.
6. **Idle TTL Eviction:** Letting provider caches expire during 5-10 minute user think-time pauses.
7. **Lossy `--resume` Reconstruction:** Replaying only user/assistant text on restart while omitting Turn-0 manifests, tool calls, and tool results.

---

## 2. The Seven-Layer KV-Cache Invariance Architecture

Aevitern eliminates all seven cache killers through seven cooperating layers enforced in Rust.

![Aevitern Seven-Layer KV-Cache Invariance Stack](../figures/kv_cache_7layer_mechanism.png)

### Layer 1: Canonical Frozen Envelope & Live Per-Block `PrefixInvarianceGuard` (`kv_cache.rs`, `tui.rs`, `session_engine.rs`)
Every prompt serializes deterministically as `[tools_json][system_prompt][frozen_memory_view][sealed_optchat_blocks][raw_followup]` inside `PromptEnvelope`. `PrefixInvarianceGuard` verifies every turn against `expected_header_sha256` and per-block hashes computed with **`blake3::Hasher`** (`hash_hdr` and `feed_blk`; legacy `*_sha256` field/method names emit 64-character lowercase hex BLAKE3 digests). `chat_msg_prefix_block` hashes message `role`, `content`, `tool_call_id`, `tool_calls`, and all 7 wire-relevant `ChatMessage.reasoning` fields (`provider`, `model`, `redacted`, `plaintext`, `opaque_signature`, `encrypted_content`, `thought_signature`), catching reasoning-block mutation or stripping. Both interactive `tui.rs` (populating `sealed_optchat_blocks` on every committed turn, compaction, and fork) and headless `SessionEngine::run_until_done` invoke `verify_detailed` before every `LlmTransport::send` call, aborting with `PrefixDriftBlame` (segment + block index) if any mid-epoch mutation occurs.

### Layer 2: Epoch-Synchronized State Rollover (`EpochCoordinator`, `mcp.rs`, `ledger.rs`)
Mid-epoch mutations never touch the live prefix:
- `McpRegistry::seal_initial_catalog()` freezes Epoch-1 MCP tool schemas before Turn 0; `/mcp reload` refreshes deferred `tool_search` metadata without wiping the active prefix.
- `/dream` memory consolidation and `/pin` write to SQLite and stage `MemoryEpochState::SwapReady`, committing only at the next epoch boundary.
- `/ste [on|off]` toggles `OutputStyleEpochState` without mutating the frozen system header.

### Layer 3: Tri-Provider Wire Parity (`transport.rs`, `thinking.rs`)
Each inference protocol has distinct cache-key and reasoning-continuity rules:

| Protocol (`ProtocolFormat`) | Cache Key / Breakpoint Mechanism | Reasoning Continuity | Keep-Alive Parity |
| --- | --- | --- | --- |
| **OpenAI Chat** (`open_ai_compatible`) | Byte-identical prefix (provider-specific cache boundaries) + `prompt_cache_key` | Preserved in message sequence | Minimal 1-token append |
| **SubQ Savant** (`open_ai_compatible`) | Byte-identical prefix (observed `B=128` block hashing) + `prompt_cache_key` | Preserved in message sequence | Minimal 1-token append |
| **OpenAI Responses** (`open_ai_responses`) | Flat deterministic tool schemas + `prompt_cache_key` | Round-trips `reasoning.encrypted_content` | Exact header match |
| **Anthropic Messages** (`anthropic_compatible`) | 4-slot `cache_control` breakpoints + opt-in `cache_ttl_1h` (`ttl: "1h"`) | Preserves `thinking`/`redacted_thinking` + signatures across ALL prior turns (`1..N`) | Matches active `thinking` fields |
| **Native Gemini** (`gemini`) | `systemInstruction` + `cachedContent` | Round-trips `thoughtSignature` + coalesced `functionResponse.name` | Exact instruction match |

### Layer 4: Transport Affinity, Spill Control & Idle Keep-Alive (`kv_cache.rs`, `transport.rs`)
- **Socket Affinity & Routing Hints:** `LlmTransport` pins each session to a dedicated HTTP/1.1 keep-alive connection (`affinity_clients`, LRU cap `MAX_AFFINITY_CLIENTS = 32`). `StickyKeyPool` derives an immutable deterministic `prompt_cache_key` routing hint across misses to improve routing consistency. Providers (including OpenAI) treat `prompt_cache_key` as a routing hint rather than a hard replica guarantee, so `KvSpillDetector` and `AdaptiveSwarmThrottle` handle replica spills reactively.
- **Single-Flight Warmup & `AdaptiveSwarmThrottle`:** `WarmupState` (`Cold -> Warming { leader_id } -> Warm`) serializes Turn 0 (`DEFAULT_TURN0_COMMIT_DELAY_MS = 1_500`) and staggers worker fanout (`1000 + 150 * worker_idx` ms). `KvSpillDetector` classifies `ReplicaSpill` events; `AdaptiveSwarmThrottle` steps concurrency down on spills and recovers after three consecutive `>= 90%` warm hits.
- **Break-Even Idle Keep-Alive:** `KvKeepAliveScheduler` triggers `LlmTransport::send_kv_keepalive` (`orchestration.kv_keepalive_interval_s`) only when the cost of a 1-token heartbeat is cheaper than re-prefilling the cached prefix.

### Layer 5: `OptChat v2` Non-Blocking Shadow Sawtooth (`optchat.rs`, `ledger.rs`)
When context reaches `soft_water_ratio = 0.70`, `ShadowCompactionFsm` transitions `Idle -> Compacting` and spawns a background `roles.system1` distillation task off the critical path. Live turns continue with **0% KV prefix mutation** while `Compacting`. At `high_water_ratio = 0.85` (or `/compact`), `apply_ready_shadow_swap` executes a **0 ms atomic epoch swap**, preserving `keep_recent_msgs = 8` recent turns verbatim while archiving full transcripts in SQLite for lossless, secret-scrubbed `recall_history` zoom.

### Layer 6: Lossless `--resume` Transcript Replay (`main.rs`, `tui.rs`)
Headless `evitern run --resume` and TUI `/resume` share `restore_transcript_messages`, `persist_session_messages`, and `repair_restored_tail`. Exact Turn-0 `{manifest}\n\n{prompt}`, assistant `tool_calls`, and `tool` result messages are restored from SQLite before appending the new user turn. This eliminates the cold-prefix drop at process restart boundaries.

### Layer 7: Zero-Drift Multi-Agent Coordination & Shared Wave-Prefix Caching (`swarm_exec.rs`)
Isolated `branch_and_fold` subagents execute in separate contexts and return bounded summaries (`<= 4,000` tokens, head+tail `800` tokens) appended only to the parent tail. In `v1.2.1`, `build_shared_wave_prefix` computes a deterministic, `SecretScrubber`-sanitized, `8 KiB` UTF-8-capped `<shared_wave_context>` workspace manifest once per wave (omitted on empty greenfield directories) and appends it to every worker's `system` prompt via `Arc<String>` while preserving the `StickyKeyPool::new_shared` epoch routing key. Peer workers in a wave also share `dead_end`/`contract`/`bug` notes through an in-process bounded `SwarmBoard` (`<= 32` scrubbed `240 B` notes) piggybacked onto sibling tool outputs (`0` extra turns, `0%` prefix drift).

---

## 3. Bounded Model Checking of KV-Cache Abstractions (TLA+ / TLC)

Eight of Aevitern's 19 TLA+ specifications model-check abstract KV-cache state machines in [`specs/tla/tlc-results.json`](../specs/tla/tlc-results.json). TLC performs **bounded model checking over finite abstract state spaces** (for example, `IncrementalPrefixCache.tla` checks abstract epoch/length/count invariants `midstateValid`, `midstateEpoch = headerVer`, and `midstateCount = Len(sealedBlocks)` rather than cryptographic BLAKE3 digests or Rust-to-TLA+ refinement). Zero violations confirm the modeled protocol invariants hold within the explored bounds; they do not by themselves prove the compiled Rust binary bug-free.

| TLA+ Specification | Generated States | Distinct States | Violations | Modeled Abstract Invariant |
| --- | ---: | ---: | ---: | --- |
| `StickyPoolGcd` (baseline + expanded) | `31,028` | `7,551` | `0` | Immutable routing key across misses; GCD spill control |
| `WireProtocolSecurityAndCacheKeySoundness` | `9,972` | `456` | `0` | Reserved headers, URL validation, and cache-key isolation |
| `SnapshotDreamSwap` (baseline + expanded) | `8,054` | `3,414` | `0` | `/dream` consolidation never mutates live epoch prefix |
| `WindowFreezeAndEpochSync` | `6,812` | `2,352` | `0` | Mid-window MCP/config mutations stay frozen until rollover |
| `IncrementalPrefixCache` | `1,020` | `372` | `0` | Abstract midstate epoch/block count stays locked to sealed prefix |
| `TuiEpochLockstep` | `903` | `344` | `0` | TUI HUD epoch stays locked to wire prefix epoch |
| `OptChatShadowSawtooth` | `78` | `38` | `0` | Zero prefix mutation during `Compacting`; no double swap |
| `PrefixSafeFoldingAndThinking` | `38` | `15` | `0` | Tier-1 folding and Anthropic thinking blocks preserve prefix |

---

## 4. Empirical Verification Across Releases & Workloads

All numbers below read verbatim from version-controlled JSON artifacts in `results/v040/`, `results/v060/`, `results/v100/`, and `results/v120/`, with chunk-salted cold `T0` (`cached_tokens = 0`) verified on every scaling tier. The live `subq-savant-1.5` runs are reproducible via [`scripts/bench_subq_v15_4m.py`](../scripts/bench_subq_v15_4m.py).

**Exact Binary Provenance (`results/v120/` and `results/v121/`):**
- Stage 1 `--resume` coding ([`live_subq_v15_stage1_post_resume_fix.json`](../results/v120/live_subq_v15_stage1_post_resume_fix.json)): `5,251,584 B`, SHA-256 `6bd617e1747a409a3b34f865f490eef1ad4d1f91cd1f7c03391487cdd22145c1`.
- 3-Wave Sequential `--resume` Coding Workload ([`live_subq_v15_swarm_bench.json`](../results/v120/live_subq_v15_swarm_bench.json)): `5,251,584 B`, SHA-256 `6bd617e1747a409a3b34f865f490eef1ad4d1f91cd1f7c03391487cdd22145c1` (`95.42%` overall / `95.55%` warm, `151.32 s`, `0` spills, `10/10` hidden oracle, `swarm_calls = 0`).
- SubQ Provider-Side Direct-HTTP Control ([`live_subq_v15_4m_regression.json`](../results/v120/live_subq_v15_4m_regression.json)): Python `http.client.HTTPSConnection` control (`scripts/bench_subq_v15_4m.py`, `< 95%` script spill threshold; Stage 1 binary recorded as `5,244,928 B`, SHA-256 `ab102c2b...`).
- Mandatory 3-Worker Rust Swarm Benchmark ([`live_rust_mandatory_swarm.json`](../results/v121/live_rust_mandatory_swarm.json)) and Compiled-Rust `LlmTransport` 4M Scaling Ladder ([`live_rust_transport_4m_ladder.json`](../results/v121/live_rust_transport_4m_ladder.json)): compiled release binary `live_rust_kv_and_swarm_bench.exe` (`4,174,848 B`, SHA-256 `738eacde4c5b9ba2c30f4f84c9902075227056e94a995053b677f910f7fd23e3`).

### 4.1 Stage 1: 5-Phase `--resume` Block Retention (`94.16%` Overall / `94.33%` Warm)

In [`live_subq_v15_stage1_post_resume_fix.json`](../results/v120/live_subq_v15_stage1_post_resume_fix.json) (`10/10` hidden oracle, `25` turns, `126.89 s`, `94.16%` overall cached tokens, `94.33%` aggregate warm-turn cached tokens, `98.90%-99.02%` on late 36K-45K turns), every process restart retained `100%` of prior SubQ 128-token blocks:

| Phase Transition (`--resume latest`) | Prior Turn Prompt Tokens | Theoretical `B=128` Ceiling | Next Turn Actual Cached Tokens | Prefix Blocks Lost |
| --- | ---: | ---: | ---: | ---: |
| Phase 1 -> Phase 2 | `26,521` | `26,496` | **`26,496`** | **`0`** |
| Phase 2 -> Phase 3 | `31,723` | `31,616` | **`31,616`** | **`0`** |
| Phase 3 -> Phase 4 | `35,719` | `35,712` | **`35,712`** | **`0`** |
| Phase 4 -> Phase 5 | `40,762` | `40,704` | **`40,704`** | **`0`** |
| Final Warm Turn (Phase 5, T3) | `44,826` | `44,800` | **`44,800`** | **`0`** |

![Stage 1: 5-Phase Hermetic --resume Coding Run](../figures/v120_stage1_resume_trajectory.png)

### 4.2 Stage 2: 4M-Context Scaling (Compiled-Rust `LlmTransport` vs. Direct-HTTP Control)

**Scope & Attribution:** The earlier `results/v120/live_subq_v15_4m_regression.json` run sends direct Python `http.client.HTTPSConnection` requests (`scripts/bench_subq_v15_4m.py`) without `LlmTransport` or `prompt_cache_key`, measuring SubQ's provider-side prefix cache directly (`< 95%` script spill threshold). The new `results/v121/live_rust_transport_4m_ladder.json` run executes the full compiled-Rust `evitern_runtime::LlmTransport` + `StickyKeyPool` + live `PrefixInvarianceGuard` (`0` drifts across all 16 turns) + `KvSpillDetector` stack up to `3,599,351` tokens:

| Tier | Compiled-Rust `LlmTransport` (`live_rust_transport_4m_ladder.json`) | Direct-HTTP Control (`live_subq_v15_4m_regression.json`) |
| --- | --- | --- |
| **`250K`** | `278,616` cold; **`99.9687%`** warm (`100.0%` `B=128`); `24.39 s -> 3.11 s` (**`7.83x`**); `0` drifts | `241,944` cold; `99.94%` warm; `6.34 s -> 2.74 s` (`2.31x`) |
| **`1.0M`** | `964,711` cold; **`99.9891%`** warm (`100.0%` `B=128`); `27.25 s -> 2.88 s` (**`9.47x`**); `0` drifts | `983,868` cold; `99.99%` warm; `34.04 s -> 3.83 s` (`8.88x`) |
| **`2.0M`** | `1,949,143` cold; **`99.9954%`** warm (`100.0%` `B=128`); `53.39 s -> 6.10 s` (**`8.76x`**); `0` drifts | `1,967,369` cold; `99.99%` warm; `68.49 s -> 6.86 s` (`9.98x`) |
| **`3.7M`** | `3,599,351` cold (`233.38 s`); T1 provider cold miss (`0` cached, `166.54 s`, `66.6661%` aggregate `T1..T3` warm hit); T2-T3 warm **`99.999%`** (`100.0%` `B=128`, `11.45 s` / `10.46 s` = **`21.3x`** vs cold); `0` drifts | `3,643,013` cold (`120.45 s`); T1-T3 warm **`99.9965%`** (`100.00%` rounded, `11.02 s` mean = **`10.93x`**) |

### 4.3 Mandatory 3-Worker Rust Swarm Benchmark (`live_rust_mandatory_swarm.json`)

Executing `execute_subagent_swarm_hermetic` with 3 parallel `SubagentRole::Builder` workers (`worker-cache`, `worker-planner`, `worker-ledger`) on disjoint `write_paths` (`src/cache.rs`, `src/planner.rs`, `src/ledger.rs`) verified:
- `3/3` workers `ok`, `3/3` files merged atomically with CAS commit `18f60587b8105014-0000687c-000009`, `3/3` `SwarmBoard` contract notes posted, `3/3` oracle tests PASS (`85.02 s`), `0` `KvSpillDetector` spills.
- Shared Wave-Prefix Caching (`build_shared_wave_prefix` + `StickyKeyPool::new_shared`): `worker-cache` primed T0 (`2,316` prompt / `0` cached), and sibling workers `worker-planner` (`2,317` prompt / `2,048` cached, **`88.39%`**) and `worker-ledger` (`2,320` prompt / `2,048` cached, **`88.28%`**) hit cache on Turn 0. Aggregate KV hit: **`89.21%`** overall (`163,072 / 182,802`), **`90.40%`** warm.

![Cross-Version 4M-Context KV-Cache Compilation](../figures/benchmarks_cross_version_kv_scaling.png)

### 4.4 Scenario C: Controlled Cache Continuity Under Real Agent Stress (`C1-C5`)

To isolate harness contributions from provider-side caching, [`live_scenario_c_stress_suite.json`](../results/v121/live_scenario_c_stress_suite.json) (`b18492c4...`, `389.79 s`, `0` drifts) and [`live_c2_subprocess_and_c4_ablation.json`](../results/v122/live_c2_subprocess_and_c4_ablation.json) (`6361263b...`, `99.20 s`, `0` drifts) test Aevitern's compiled Rust stack across repeated trials, real OS subprocess restarts, `240 s` idle keep-alive wire verification, a 4-arm 3-worker ablation (with Arm 2 as a combined warmup-and-stagger ablation), and live `OptChat v2` shadow compaction:

| Experiment | Aevitern (Compiled Rust) | Control Arm | Measured Result |
| --- | --- | --- | --- |
| **C1: Repeated Trials (`N=3`, `246K`)** | `99.96% ± 0.00%` warm (`100.00% ± 0.00%` `B=128`), `4.94x ± 0.88x` TTFT, `0` spills | Single-trial baseline | Zero variance in `B=128` retention across repeated runs |
| **C2: Real OS Subprocess Restart (`250K`, PID `5392 -> 21904`)** | `99.94%` raw / `100.0%` `B=128`, `4,134.11 ms` TTFT, key reconstructed from SQLite (`0` drifts) | PID `5392 -> 36068` lossy restart: `0.0%` raw / `0.0%` `B=128`, `10,957.38 ms` TTFT | **`+100.0 pp`** `B=128` retention, **`-62.3%`** first post-restart request TTFT across a true OS process boundary |
| **C3: `240 s` Idle Wire Check (`246K`)** | `99.98%` raw / `100.0%` `B=128` (`1.89 s`), 2x `1`-tok pings | `99.96%` raw / `100.0%` `B=128` (`1.34 s`) | Verifies `send_kv_keepalive_with_tools` wire compatibility (`1` output token/ping) on reasoning models; SubQ TTL exceeds `240 s`, so no retention gain vs. control is claimed within `240 s` |
| **C4: 4-Arm Fanout Ablation (`64K`, 3 workers)** | Full coordinated: **`99.89%`** sibling T0, `83.24%` overall, `113,309` uncached, `0` spills | Combined warmup-and-stagger ablation (`-Leader/Stagger`): `10.85%` sib T0 (`313,717` unc); `-SharedKey`: `0.00%` (`338,089` unc, `2` spills); `-HeaderInv`: `0.00%` (`338,149` unc, `2` spills) | Removing combined warmup+stagger, `StickyKeyPool::new_shared`, or header invariance collapses sibling T0 from `99.89%` to `0.00%-10.85%` |
| **C5: `OptChat v2` Epoch Swap (`122K`)** | `100.00%` `B=128` while `Compacting`, `1,060 µs` swap, `99.71%` shrink (`122K -> 351`), `100.00%` E2 warm | Synchronous compaction mutates live prefix | **`0%`** mid-epoch KV penalty during background distillation; `7` lossless SQLite archive entries |

![Scenario C: Controlled Cache Continuity Under Real Agent Harness Stress](../figures/v121_scenario_c_stress_matrix.png)

---

## 5. External Model-Side Direction (Separate from Implemented Work)

Model-side KV architectures such as LastKV (ICLR 2027) are an **external research direction** that depends on inference providers training and serving `1/L` chunked-recurrence models; Aevitern's client-side prefix design does not independently enable LastKV. If providers adopt chunk-finalized `1/L` models, Aevitern's strictly append-only prefix remains compatible with any chunk size (`B = 16, 64, 128, 4096`) without client changes.
