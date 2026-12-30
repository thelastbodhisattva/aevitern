#set document(
  title: "Inside Aevitern's KV-Cache Architecture: Prefix Invariance, Tri-Provider Wire Parity, and Empirical Analysis",
  author: "aevitern Contributors",
)

#set page(
  paper: "us-letter",
  margin: (x: 0.72in, y: 0.76in),
  header: context {
    if counter(page).get().first() > 1 [
      #set text(size: 8pt, fill: rgb("#64748b"))
      #grid(
        columns: (1fr, auto),
        [Inside Aevitern's KV-Cache Architecture (v1.2.3)],
        [Technical Architecture Deep Dive],
      )
      #v(-4pt)
      #line(length: 100%, stroke: 0.4pt + rgb("#cbd5e1"))
    ]
  },
  footer: context {
    set text(size: 8pt, fill: rgb("#64748b"))
    line(length: 100%, stroke: 0.4pt + rgb("#cbd5e1"))
    v(-3pt)
    grid(
      columns: (1fr, auto),
      [Verified Artifacts: `crates/evitern-core/src/kv_cache.rs` · `results/v120/` · `results/v121/` · `results/v122/` · `specs/tla/tlc-results.json`],
      [Page #counter(page).display("1 of 1", both: true)],
    )
  },
)

#set text(font: "New Computer Modern", size: 9.5pt, fill: rgb("#0f172a"))
#set par(justify: true, leading: 0.61em, spacing: 0.78em)
#set heading(numbering: "1.1")

#show heading.where(level: 1): it => {
  v(0.62em)
  set text(size: 11.8pt, weight: "bold", fill: rgb("#0f172a"))
  block(below: 0.38em)[
    #it
    #v(-4pt)
    #line(length: 100%, stroke: 0.8pt + rgb("#059669"))
  ]
}

#show heading.where(level: 2): it => {
  v(0.42em)
  set text(size: 10.2pt, weight: "bold", fill: rgb("#1e3a5f"))
  block(below: 0.28em, it)
}

#show raw.where(block: false): it => box(
  fill: rgb("#f1f5f9"),
  inset: (x: 2.4pt, y: 0.5pt),
  outset: (y: 1.4pt),
  radius: 2pt,
  text(size: 8.3pt, fill: rgb("#0f172a"), it),
)

#show table.cell.where(y: 0): set text(weight: "bold", size: 8.1pt, fill: rgb("#0f172a"))
#set table(
  stroke: (x, y) => (
    top: if y == 0 { 1.0pt + rgb("#0f172a") } else if y == 1 { 0.7pt + rgb("#475569") } else { 0.3pt + rgb("#e2e8f0") },
    bottom: 0.7pt + rgb("#0f172a"),
    left: none,
    right: none,
  ),
  fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else if calc.odd(y) { white } else { rgb("#f8fafc") },
  inset: (x: 4.4pt, y: 3.5pt),
)

#let callout(title, accent: rgb("#059669"), bg: rgb("#ecfdf5"), body) = block(
  width: 100%,
  fill: bg,
  stroke: (left: 3pt + accent, rest: 0.5pt + rgb("#cbd5e1")),
  radius: (right: 3pt),
  inset: (x: 9pt, y: 7pt),
  breakable: false,
)[
  #text(weight: "bold", size: 9.0pt, fill: accent)[#title]
  #v(2pt)
  #set text(size: 8.8pt)
  #body
]

#align(center)[
  #text(size: 15.2pt, weight: "bold", fill: rgb("#0f172a"))[
    Inside Aevitern's KV-Cache Architecture: Prefix Invariance, Tri-Provider Wire Parity, and Empirical Analysis
  ]
  #v(5pt)
  #text(size: 9.5pt, fill: rgb("#334155"))[
    *aevitern Contributors* · Architecture Deep Dive & Source-Matched Empirical Report
  ]
  #v(2pt)
  #text(size: 8.4pt, fill: rgb("#64748b"))[
    `aevitern v1.2.3` · December 30, 2026 · Rust 1.89+ · `scripts/bench_subq_v15_4m.py` · `results/v120/` · `results/v121/` · `results/v122/`
  ]
]

#v(5pt)

#callout(
  "Abstract",
  accent: rgb("#0f172a"),
  bg: rgb("#f8fafc"),
)[
  Prefix KV-cache reuse cuts LLM prefill latency and input token cost, yet coding-agent harnesses often forfeit those gains through silent mid-session prompt mutations, replica spills, idle evictions, and lossy session resumes. This paper documents `aevitern`'s seven-layer client-side prefix-invariance stack in Rust (`kv_cache.rs`, `optchat.rs`, `transport.rs`, `thinking.rs`, `swarm_exec.rs`, `tui.rs`, `session_engine.rs`), summarizes bounded TLA+ / TLC model checking of its abstract state machines (`0` violations across finite bounds), and reports separated live telemetry on `subq-savant-1.5`: *Stage 1 `--resume` coding* (`94.16%` overall / `94.33%` warm, `98.90%-99.02%` on late 36K-45K turns, `100%` prior 128-token block retention across 4 restarts), *3-wave sequential `--resume` coding* (`95.42%` overall / `95.55%` warm on `6bd617e1...`, `151.32 s`, `swarm_calls = 0`), *mandatory 3-worker Rust swarm* (`738eacde...`, `3/3` workers `ok`, `3/3` merged with CAS commit, `3/3` `SwarmBoard` notes, `3/3` oracle PASS, `0` spills, `2,048` Turn-0 cross-worker cached tokens, `89.21%` / `90.40%`), *compiled-Rust `LlmTransport` 4M ladder* (`738eacde...`, `99.97%-99.995%` warm at `250K-2.0M`, `0` guard drifts, `99.999%` warm hits at `3.60M` after `1` provider T1 cold miss), and *SubQ direct-HTTP 4M control* (`99.94%-99.9965%` warm, `10.93x` TTFT speedup, `< 95%` script spill threshold).
]

= First Principles: Prefix-Cache Mechanics & Metric Definitions

Prefix caching is provider-specific: vLLM defaults to `16`-token blocks (configurable), OpenAI boundaries vary by model, Anthropic uses explicit `cache_control` breakpoints and TTLs, Gemini uses managed `cachedContent` resources, and SubQ (`subq-savant-1.5`) exhibits `B=128`-token cache granularity. Across prefix-hashed engines, changing a single byte at token position `k` invalidates downstream cached blocks from `k` to `T` (*the One-Byte Cliff*).

== Exact Rust Metric vs. SubQ `B=128` Telemetry Analysis
Two distinct ceiling formulas must not be conflated:
1. *In-Harness Rust Metric (`kv_cache.rs::compute_kv_metrics`):* Computes `ceil_sum += (P_{t-1} + O_{t-1}).min(P_t)` across consecutive turns `(t-1, t)` and reports `raw_warm_kv_hit_ratio`, `discrete_ceiling_ratio`, and `kv_efficiency_ratio = raw / ceil`. It does *not* apply a `128`-token floor.
2. *External SubQ `B=128` Block-Floor Analysis:* For SubQ telemetry, the maximum cacheable prefix from turn `t-1` is `floor(P_{t-1} / 128) * 128`. Denominator growth explains why retaining `100%` of prior 128-token blocks yields `98.90%` at `45.3K` tokens (`44,800 / 45,300`), `99.28%` at `137.7K`, and `99.9965%` (`100.00%` rounded) at `3.64M`.

== The Seven Real-World Cache Killers
Unoptimized coding-agent harnesses lose KV cache reuse through seven failure modes: (1) dynamic timestamps or unsorted tool maps in the system prompt, (2) mid-session memory/style/MCP mutations, (3) staircase single-file reads instead of Turn-1 batch ingestion, (4) stripping Anthropic `thinking` blocks across prior turns, (5) concurrent swarm fanout racing on a cold prefix, (6) idle TTL eviction during user think-time, and (7) lossy `--resume` reconstruction omitting tool calls and results.

= The Seven-Layer KV-Cache Invariance Architecture

#figure(
  image("../figures/kv_cache_7layer_mechanism.png", width: 100%),
  caption: [Wire-level `B=128` prefix alignment versus the one-byte cliff (Panel A) and Aevitern's seven-layer KV-cache invariance stack (Panel B).],
)

- *L1 Frozen Envelope & Live Per-Block Guard (`kv_cache.rs`, `tui.rs`, `session_engine.rs`):* `PromptEnvelope` serializes `[tools_json][system_prompt][frozen_memory_view][sealed_optchat_blocks][raw_followup]` deterministically. `PrefixInvarianceGuard` verifies every turn via `blake3::Hasher` (`hash_hdr` / `feed_blk`; legacy `*_sha256` field names emit 64-hex BLAKE3 digests) in both interactive `tui.rs` (populating `sealed_optchat_blocks` on every committed turn, compaction, and fork) and headless `SessionEngine::run_until_done`. `chat_msg_prefix_block` hashes message `role`, `content`, `tool_call_id`, `tool_calls`, and all 7 `ChatMessage.reasoning` fields (`provider`, `model`, `redacted`, `plaintext`, `opaque_signature`, `encrypted_content`, `thought_signature`), emitting `PrefixDriftBlame` on any mid-epoch drift.
- *L2 Epoch-Synchronized Rollover (`EpochCoordinator`, `mcp.rs`, `ledger.rs`):* `McpRegistry::seal_initial_catalog()` locks Epoch-1 schemas before Turn 0; `/dream`, `/mcp reload`, `/pin`, and `/ste` stage `SwapReady` and commit only at an epoch boundary (`0%` mid-epoch drift).
- *L3 Tri-Provider Wire Parity (`transport.rs`, `thinking.rs`):* Preserves intact Anthropic `thinking`/`redacted_thinking` blocks + signatures across all prior turns (`1..N`) with 4-slot `cache_control` and opt-in `cache_ttl_1h`; round-trips OpenAI `/v1/responses` `prompt_cache_key` and `reasoning.encrypted_content`; round-trips Native Gemini `cachedContent` and `thoughtSignature`.
- *L4 Transport Affinity & Spill Control (`kv_cache.rs`, `transport.rs`):* Pins sessions to HTTP/1.1 keep-alive sockets (`MAX_AFFINITY_CLIENTS = 32`) and sends immutable `StickyKeyPool` `prompt_cache_key` routing hints (providers do not guarantee hard replica pinning, so `KvSpillDetector` + `AdaptiveSwarmThrottle` handle spills reactively). Serializes Turn-0 warmup (`DEFAULT_TURN0_COMMIT_DELAY_MS = 1_500`), staggers swarm fanout (`1000 + 150 * worker_idx` ms), and sends break-even-gated `send_kv_keepalive` heartbeats.
- *L5 `OptChat v2` Shadow Sawtooth (`optchat.rs`):* Spawns background `roles.system1` distillation at `soft_water_ratio = 0.70` (`0%` KV drift while `Compacting`), executes a `0 ms` atomic swap at `high_water_ratio = 0.85` keeping `keep_recent_msgs = 8` turns verbatim, and backs older turns with lossless SQLite `recall_history`.
- *L6 Lossless `--resume` Replay (`main.rs`, `tui.rs`):* Shared `restore_transcript_messages` and `persist_session_messages` replay exact Turn-0 `{manifest}\n\n{prompt}`, tool calls, and tool results before appending the new prompt.
- *L7 Zero-Drift Multi-Agent Coordination & Shared Wave-Prefix Caching (`swarm_exec.rs`):* `branch_and_fold` subagents append bounded summaries (`<= 4,000` tokens) only to the parent tail; in `v1.2.1`, `build_shared_wave_prefix` shares a deterministic `8 KiB` scrubbed `<shared_wave_context>` manifest in every worker's `system` prompt while preserving the `StickyKeyPool::new_shared` epoch key; `SwarmBoard` piggybacks unread peer notes (`<= 32` scrubbed `240 B` notes) onto sibling tool results (`0` extra turns, `0%` prefix drift).

= Bounded Model Checking of KV-Cache Abstractions (TLA+ / TLC)

Eight of Aevitern's 19 TLA+ specifications model-check abstract KV-cache state machines in `specs/tla/tlc-results.json`. TLC checks finite abstract state spaces (e.g., `IncrementalPrefixCache.tla` checks abstract epoch/length/count invariants, not BLAKE3 digests or Rust-to-TLA+ refinement):

#table(
  columns: (2.6fr, 0.75fr, 0.75fr, 0.5fr, 2.1fr),
  align: (left, right, right, right, left),
  [TLA+ Specification], [Generated], [Distinct], [Viol.], [Modeled Abstract Invariant],
  [`StickyPoolGcd`], [`31,028`], [`7,551`], [`0`], [Immutable routing key & GCD spill control],
  [`WireProtocolSecurityAndCacheKeySoundness`], [`9,972`], [`456`], [`0`], [Reserved headers, URL & cache-key isolation],
  [`SnapshotDreamSwap`], [`8,054`], [`3,414`], [`0`], [`/dream` never mutates live epoch prefix],
  [`WindowFreezeAndEpochSync`], [`6,812`], [`2,352`], [`0`], [Mid-window MCP/config mutations stay frozen],
  [`IncrementalPrefixCache`], [`1,020`], [`372`], [`0`], [Abstract midstate epoch/count matches prefix],
  [`TuiEpochLockstep`], [`903`], [`344`], [`0`], [HUD epoch stays locked to wire prefix epoch],
  [`OptChatShadowSawtooth`], [`78`], [`38`], [`0`], [Zero prefix mutation while `Compacting`],
  [`PrefixSafeFoldingAndThinking`], [`38`], [`15`], [`0`], [Folding & thinking blocks preserve prefix],
)

= Empirical Verification Across Releases & Workloads

*Binary Provenance (`results/v120/` and `results/v121/`):* Stage 1 (`live_subq_v15_stage1_post_resume_fix.json`) and 3-wave sequential `--resume` coding (`live_subq_v15_swarm_bench.json`, `95.42%` overall / `95.55%` warm, `swarm_calls = 0`) ran on `5,251,584 B` (SHA-256 `6bd617e1...`). The direct-HTTP Python control (`live_subq_v15_4m_regression.json`, `scripts/bench_subq_v15_4m.py`, `< 95%` script spill threshold) measures SubQ's provider-side cache directly. The compiled-Rust `LlmTransport` 4M ladder (`live_rust_transport_4m_ladder.json`: `99.97%-99.995%` warm at `250K-2.0M`, `0` guard drifts, `66.6661%` aggregate `T1..T3` warm hit at `3.60M` due to `1` provider T1 cold miss and `99.999%` on `T2..T3`) and mandatory 3-worker Rust swarm (`live_rust_mandatory_swarm.json`: `3/3` workers `ok`, `3/3` merged with CAS commit, `3/3` `SwarmBoard` notes, `3/3` oracle PASS, `0` spills, `2,048` Turn-0 cross-worker cached tokens, `89.21%` / `90.40%`) ran on `live_rust_kv_and_swarm_bench.exe` (`4,174,848 B`, SHA-256 `738eacde...`). In Stage 1 (`94.16%` overall / `94.33%` warm, `10/10` hidden oracle, `25` turns, `126.89 s`), every restart retained *100% of prior SubQ 128-token blocks*:

#table(
  columns: (1.5fr, 1.0fr, 1.1fr, 1.1fr, 0.9fr),
  align: (left, right, right, right, right),
  [Phase Transition (`--resume`)], [Prior Prompt], [`B=128` Ceiling], [Actual Cached], [Blocks Lost],
  [Phase 1 -> Phase 2], [`26,521`], [`26,496`], [*`26,496`*], [*`0`*],
  [Phase 2 -> Phase 3], [`31,723`], [`31,616`], [*`31,616`*], [*`0`*],
  [Phase 3 -> Phase 4], [`35,719`], [`35,712`], [*`35,712`*], [*`0`*],
  [Phase 4 -> Phase 5], [`40,762`], [`40,704`], [*`40,704`*], [*`0`*],
  [Final Warm Turn (Phase 5, T3)], [`44,826`], [`44,800`], [*`44,800`*], [*`0`*],
)

#figure(
  image("../figures/v120_stage1_resume_trajectory.png", width: 100%),
  caption: [Stage 1 5-phase `--resume latest` trajectory (Before vs. After) and `100%` `B=128` block retention across restarts.],
)

#figure(
  image("../figures/benchmarks_cross_version_kv_scaling.png", width: 100%),
  caption: [Cross-version 4M-context KV-cache hit rates (`99.94%-99.9965%` on `v1.2.0`, `100.00%` rounded) and TTFT speedups (up to `10.93x` at `3.64M` live tokens, `0` spills; 1 cold + 3 warm/tier, single trial).],
)

#figure(
  image("../figures/v121_scenario_c_stress_matrix.png", width: 100%),
  caption: [Scenario C stress matrix & 4-arm C4 ablation (`live_scenario_c_stress_suite.json`, `live_c2_subprocess_and_c4_ablation.json`, `0` guard drifts): C1 `N=3` `100.00% ± 0.00%` `B=128`; C2 real OS subprocess restart (PID `5392 -> 21904`) `100.0%` (`4,134.11 ms` TTFT) vs lossy `0.0%` (`10,957.38 ms`, `-62.3%` first post-restart request TTFT); C3 `240 s` idle keep-alive wire check (`99.98%`, SubQ TTL > `240 s`); C4 ablation Full `99.89%` sib T0 (`113.3K` unc, `0` spills) vs combined warmup-and-stagger ablation (`-Leader/Stagger`) `10.85%` (`313.7K` unc) vs `-SharedKey` `0.00%` (`338.1K` unc, `2` spills) vs `-HeaderInv` `0.00%` (`338.1K` unc, `2` spills); C5 `OptChat v2` `100.00%` `B=128` during compaction and `1,060 µs` swap.],
)

= External Model-Side Direction (Separate from Implemented Work)

Model-side KV architectures such as LastKV (ICLR 2027) are an *external research direction* dependent on inference providers training and serving `1/L` chunked-recurrence models; Aevitern's append-only prefix does not independently enable LastKV, though it remains compatible with any chunk size (`B = 16, 64, 128, 4096`) without client changes.
