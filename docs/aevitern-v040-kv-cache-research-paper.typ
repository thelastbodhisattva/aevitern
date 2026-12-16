#set document(
  title: "aevitern v0.4.0: Persistent ~99% KV-Cache Architecture, Multi-Model Live Evaluation, and Hardened Single-Binary Execution",
  author: "aevitern Contributors",
)

#set page(
  paper: "us-letter",
  margin: (x: 0.72in, y: 0.78in),
  header: context {
    if counter(page).get().first() > 1 [
      #set text(size: 8pt, fill: rgb("#64748b"))
      #grid(
        columns: (1fr, auto),
        [aevitern v0.4.0 — KV-Cache Persistence Architecture & Empirical Evaluation],
        [Technical Research Report],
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
      [Verified Artifacts: `results/v040/` · `results/v030/` · `docs/security-audit-v040.md`],
      [Page #counter(page).display("1 of 1", both: true)],
    )
  },
)

#set text(font: "New Computer Modern", size: 9.8pt, fill: rgb("#0f172a"))
#set par(justify: true, leading: 0.62em, spacing: 0.85em)
#set heading(numbering: "1.1")

#show heading.where(level: 1): it => {
  v(0.75em)
  set text(size: 12.5pt, weight: "bold", fill: rgb("#0f172a"))
  block(below: 0.45em)[
    #it
    #v(-4pt)
    #line(length: 100%, stroke: 0.8pt + rgb("#0284c7"))
  ]
}

#show heading.where(level: 2): it => {
  v(0.55em)
  set text(size: 10.6pt, weight: "bold", fill: rgb("#1e3a5f"))
  block(below: 0.35em, it)
}

#show raw.where(block: false): it => box(
  fill: rgb("#f1f5f9"),
  inset: (x: 2.5pt, y: 0.5pt),
  outset: (y: 1.5pt),
  radius: 2pt,
  text(size: 8.6pt, fill: rgb("#0f172a"), it),
)

#show table.cell.where(y: 0): set text(weight: "bold", size: 8.4pt, fill: rgb("#0f172a"))
#set table(
  stroke: (x, y) => (
    top: if y == 0 { 1.0pt + rgb("#0f172a") } else if y == 1 { 0.7pt + rgb("#475569") } else { 0.3pt + rgb("#e2e8f0") },
    bottom: 0.7pt + rgb("#0f172a"),
    left: none,
    right: none,
  ),
  fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else if calc.odd(y) { white } else { rgb("#f8fafc") },
  inset: (x: 5pt, y: 4pt),
)

#let callout(title, accent: rgb("#0284c7"), bg: rgb("#f0f9ff"), body) = block(
  width: 100%,
  fill: bg,
  stroke: (left: 3pt + accent, rest: 0.5pt + rgb("#cbd5e1")),
  radius: (right: 3pt),
  inset: (x: 9pt, y: 7pt),
  breakable: false,
)[
  #text(weight: "bold", size: 9.2pt, fill: accent)[#title]
  #v(2pt)
  #set text(size: 9.1pt)
  #body
]

// ==================== TITLE BLOCK ====================
#align(center)[
  #text(size: 16.5pt, weight: "bold", fill: rgb("#0f172a"))[
    aevitern v0.4.0: Achieving Persistent \~99% KV-Cache Reuse, Multi-Model Cost Reduction, and Hardened Execution in a Single-Binary Rust Harness
  ]
  #v(6pt)
  #text(size: 10pt, fill: rgb("#334155"))[
    *aevitern Contributors* — Technical Research & Empirical Verification Report
  ]
  #v(2pt)
  #text(size: 8.8pt, fill: rgb("#64748b"))[
    Release `v0.4.0` · December 17, 2026 · Rust 1.88+ (Edition 2024) · Windows MSVC & Linux x64 WSL2 Verified
  ]
]

#v(6pt)

#callout(
  "Abstract",
  accent: rgb("#0f172a"),
  bg: rgb("#f8fafc"),
)[
  Prompt-prefix key-value (KV) caching discounts repeated prefill tokens by 10x–50x on modern LLM inference engines, yet coding-agent harnesses routinely forfeit this discount through mid-session system-prompt mutations, staircase file reads, idle TTL evictions, and concurrent replica spills. We present the *aevitern v0.4.0* KV-cache persistence architecture (`6,708` production Rust LoC across three crates compiling to a `4.79 MiB` stripped Linux x64 binary with zero OpenSSL or system SQLite dynamic dependencies). `aevitern` combines seven cooperating mechanisms: (1) an epoch-frozen `PromptEnvelope` verified in `119 ns` (`0` allocs) by `IncrementalPrefixHasher`; (2) immutable `StickyKeyPool` keys bound to single-socket HTTP/1.1 LRU affinity pools; (3) Turn-1 System-1-guided batch file ingestion (`read_files_batch`); (4) differential-delta online `GcdDetector` page-size locking; (5) break-even-gated idle heartbeats (`KvKeepAliveScheduler` + `send_kv_keepalive`); (6) `KvSpillDetector` paired with closed-loop `AdaptiveSwarmThrottle::next_wave` dynamic per-wave re-slicing; and (7) native `ProtocolFormat::SystemOne` (`jev-1.14`) routing with `CostOptimalRouter` escalation.

  To prevent conflating synthetic microbenchmarks with real inference economics, we explicitly classify every evaluation in this paper as *Live Wire-Protocol*, *Real OS / Host*, *Formal Proof*, or *Offline / Synthetic*. Across *live HTTPS empirical benchmarks* over real `aevitern` Rust source files (`180,773 B` / `~50K–56K` tokens) with deterministic exact-symbol grading, `aevitern v0.4.0` achieved *-87.10% cost per verified success* (`$0.003494` vs. `$0.027082`) and *-62.60% wire bytes per success* (`77.6 KB` vs. `207.6 KB`) at *8/8 pass* vs. naive uncached frontier. In a *5-model heavy live gauntlet* (`~5.1M` live prompt tokens through the compiled Rust runtime across `jev-1.14`, `deepseek-v4.1-flash`, `glm-5.3-flash`, `subq-savant-1.4-free`, and `muse-ember-1.1`), all four System-2 models sustained *98.81%–99.73% warm KV hit* (`98.87%–99.77%` efficiency, *0 spills*) across 16 turns including a 32-second mid-session idle pause, with *100% deterministic symbol-audit accuracy* across every phase. We also report honest failure modes observed live—specifically single-worker replica spills on wide multi-replica Flash pools during concurrent HTTP/1.1 fan-out—and verify the full system via *13 TLA+ specs (`343,430` generated states, `0` violations)*, *26 remediated security audit findings*, *38 pre-release bug fixes*, and *117 Windows / 118 Linux* passing tests.
]

= Introduction: Why Coding Agents Lose Their KV Cache

In multi-turn software engineering sessions, 85%–98% of total prompt tokens are repeated repository context, tool definitions, and conversation history. While inference providers expose automatic or keyed prefix caching at 90%–98% input-token discounts, four common harness behaviors destroy KV-cache reuse in practice:

+ *Mid-window prefix mutation:* Updating memory blocks, registering MCP tools, or toggling output instructions inside `[system]` alters early prefix bytes and invalidates every downstream KV page.
+ *Staircase context ingestion:* Reading one repository file per turn forces cold prefill on every new file across turns 1–$N$, capping cumulative KV hit rates around 80%–86% even when prefix invariance holds.
+ *Idle TTL eviction:* Pausing for user review or long host builds allows backend KV pages to expire, forcing a full 50K-token cold prefill on the next turn.
+ *Multi-worker replica spills:* Launching $M$ concurrent subagent workers simultaneously over fresh TCP connections scatters requests across cold backend replicas before KV blocks propagate.

`aevitern v0.4.0` treats KV-cache persistence as a first-class systems invariant enforced across the core state machine, HTTP transport, sandboxed tool runtime, and terminal UI—while preserving zero hardcoded default models, providers, or API keys.

= KV-Cache Persistence Architecture (`v0.4.0`)

Figure 0 (below) illustrates the seven-layer KV-cache persistence pipeline implemented across `evitern-core`, `evitern-runtime`, and `evitern-cli`.

#block(
  width: 100%,
  fill: rgb("#f8fafc"),
  stroke: 0.7pt + rgb("#94a3b8"),
  radius: 4pt,
  inset: 8pt,
  breakable: false,
)[
  #align(center)[#text(size: 8.6pt, weight: "bold", fill: rgb("#1e3a5f"))[aevitern v0.4.0 — Seven-Layer KV-Cache Persistence & Cost-Optimal Routing Pipeline]]
  #v(5pt)
  #grid(
    columns: (1fr, auto, 1fr, auto, 1fr),
    gutter: 4pt,
    align: center + horizon,
    box(fill: rgb("#e0f2fe"), stroke: 0.7pt + rgb("#0284c7"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[1. System-1 Triage]\
      #text(size: 7.2pt)[`jev-1.14` (`SystemOne`)\ file + difficulty router]
    ],
    text(size: 10pt, weight: "bold", fill: rgb("#475569"))[→],
    box(fill: rgb("#e0f2fe"), stroke: 0.7pt + rgb("#0284c7"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[2. Turn-1 Batch Ingest]\
      #text(size: 7.2pt)[`read_files_batch`\ canonical dedup + scrub]
    ],
    text(size: 10pt, weight: "bold", fill: rgb("#475569"))[→],
    box(fill: rgb("#dcfce7"), stroke: 0.7pt + rgb("#059669"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[3. Frozen Prefix Envelope]\
      #text(size: 7.2pt)[`PromptEnvelope` +\ `IncrementalPrefixHasher`]
    ],
  )
  #v(4pt)
  #align(center)[#text(size: 9pt, weight: "bold", fill: rgb("#475569"))[↓]]
  #v(4pt)
  #grid(
    columns: (1fr, auto, 1fr, auto, 1fr),
    gutter: 4pt,
    align: center + horizon,
    box(fill: rgb("#fef3c7"), stroke: 0.7pt + rgb("#d97706"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[6. Closed-Loop Swarm]\
      #text(size: 6.8pt)[`KvSpillDetector` +\ `AdaptiveSwarmThrottle::next_wave`]
    ],
    text(size: 10pt, weight: "bold", fill: rgb("#475569"))[←],
    box(fill: rgb("#fef3c7"), stroke: 0.7pt + rgb("#d97706"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[5. Idle Keep-Alive & GCD]\
      #text(size: 7.2pt)[`KvKeepAliveScheduler` +\ differential `GcdDetector`]
    ],
    text(size: 10pt, weight: "bold", fill: rgb("#475569"))[←],
    box(fill: rgb("#dcfce7"), stroke: 0.7pt + rgb("#059669"), radius: 3pt, inset: 5pt, width: 100%)[
      #text(size: 7.8pt, weight: "bold")[4. Sticky Socket Affinity]\
      #text(size: 7.2pt)[`StickyKeyPool` + HTTP/1.1\ per-session LRU pool]
    ],
  )
  #v(4pt)
  #align(center)[
    #box(fill: rgb("#f3e8ff"), stroke: 0.7pt + rgb("#7c3aed"), radius: 3pt, inset: (x: 10pt, y: 4pt))[
      #text(size: 7.8pt, weight: "bold")[7. Lockstep Epoch Compaction & Durable SQLite WAL:]
      #text(size: 7.2pt)[ `EpochCoordinator::advance_all` swaps `OptChatEngine`, `MemoryEpochState`, `McpRegistry`, `OutputStyleEpochState`, `StickyKeyPool`, and `GcdDetector` atomically at turn boundaries.]
    ]
  ]
]

== Byte-Identical Frozen Prefix & Incremental Hashing
Every request within a compaction epoch serializes strictly in the order `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]` (`crates/evitern-core/src/kv_cache.rs`). `PrefixInvarianceGuard::verify` rejects any mid-epoch header drift or sealed-block shrinkage. To eliminate $O(N)$ SHA-256 rehashing on every turn, `IncrementalPrefixHasher` clones a pre-hashed `Sha256` state and hashes only newly sealed blocks into a 64-byte stack buffer (`digest_hex_buf`: `119 ns`, `0` heap allocations). Mid-window mutations—memory promotions, MCP tool/skill updates, role edits, and `/ste` output-style toggles—never touch `[system]`; they append as trailing user-message notices and fold into the frozen header only at explicit lockstep epoch boundaries (`EpochCoordinator::advance_all`).

== Immutable Sticky Keys & Single-Socket HTTP/1.1 Affinity
Rotating `prompt_cache_key` after a cache miss causes thrashing. `StickyKeyPool` derives a deterministic 24-hex key from `(session_id, epoch_id, header_sha256)` that remains strictly immutable across misses within an epoch. At the transport layer (`crates/evitern-runtime/src/transport.rs`), `LlmTransport` maps each active `prompt_cache_key` to a dedicated single-socket HTTP/1.1 keep-alive client (`pool_max_idle_per_host = 1`, `pool_idle_timeout = 300 s`, TCP keep-alive `30 s`, `TCP_NODELAY`) managed by a bounded true-LRU map (`MAX_AFFINITY_CLIENTS = 16`). Reusing one TCP socket preserves L4/L7 upstream replica stickiness across multi-turn sessions.

== Turn-1 Batch Ingestion, Differential GCD, and Idle Keep-Alive
- *Turn-1 Batch Ingestion:* `CodemodeEngine::read_files_batch_confined` (`tools.read_files_batch`) loads, canonically deduplicates, confines, and scrubs all S1-identified files in Turn 1, paying a single cold prefill and locking Turns 2–$N$ onto a ~99% warm plateau instead of a staircase.
- *Differential-Delta GCD Page-Size Lock:* Providers align KV cache hits to fixed page multiples (e.g., 32 or 128 tokens) sometimes shifted by a constant hidden system-prompt offset. `GcdDetector` computes pairwise GCDs over *differences* $|c_i - c_0|$ and $|c_i - c_{i-1}|$ with a 70% supermajority threshold, locking `page_size = 128` on `deepseek-v4.1-flash`, `muse-ember-1.1`, and `subq-savant-1.4-free` and `page_size = 32` on `glm-5.3-flash` without flapping.
- *Break-Even Idle Keep-Alive:* `KvKeepAliveScheduler` triggers a 1-token `LlmTransport::send_kv_keepalive` heartbeat only when idle time exceeds `kv_keepalive_interval_s`, `prompt_tokens >= 256`, `pings_sent < max_pings_per_idle`, and `cached_rate < uncached_rate` (positive break-even).

== Spill Detection & Closed-Loop Swarm Throttling
When fanning out read-only subagent workers, `WarmupState` enforces a single-flight leader (`cold_prefill_calls == 1`). `KvSpillDetector` classifies each turn into `Cold`, `WarmHit`, `PartialDrop` (`> 20` percentage-point drop), or `ReplicaSpill` (`cached_tokens == 0` on a previously warmed prompt `>= 256` tokens), surfacing `[SPILL xN]` in the Ratatui HUD. In `v0.4.0`, `AdaptiveSwarmThrottle::next_wave(next_worker_idx, total_workers, stagger_ms)` makes wave dispatch *closed-loop*: worker `0` runs solo, each subsequent wave dynamically slices `min(current_concurrency(), remaining)` workers staggered by `stagger_ms`, stepping concurrency down immediately on any `ReplicaSpill` and recovering `+1` only after three consecutive `>= 90%` warm hits.

== Native System-1 Routing & Cost-Optimal Escalation
`LlmTransport::send_systemone` implements `ProtocolFormat::SystemOne` directly over `/v1/systemone` structured decision payloads (`choice`, `score`, `noul`). `CostOptimalRouter::route` sends S1-classified `Simple` tasks to a single-file Flash fast path (`FlashFastPath`) verified deterministically; only `Complex` tasks (`FrontierPrimary`) or failed fast-path checks (`FrontierEscalation`) invoke a frozen-KV frontier model.

= Methodology: Synthetic vs. Live Empirical Validation

A core engineering principle of `aevitern` is *zero conflation between offline/synthetic tests and live inference measurements*. Table 1 explicitly classifies every evaluation artifact in the repository.

#table(
  columns: (1.55fr, 0.95fr, 1.9fr, 1.2fr),
  [Evaluation Suite], [Category], [What Is Measured & How], [Primary Artifact],
  [`hotpath_bench` (Windows & Linux WSL2)], [*Offline / Synthetic*], [Counting `#[global_allocator]` microbenchmarks over synthetic 64K/16K buffers, 256 MCP tools, 200 OptChat msgs, 1,000 SSE events, 120x40 HUD.], [`results/v040/linux_wsl2/hotpath_linux_wsl2.json`],
  [TLA+ / TLC Model Checking], [*Formal Proof*], [Exhaustive state-space verification across 13 TLA+ specs (19 bounded configs) using `tla2tools.jar`.], [`results/v040/final/tlc_final.json`],
  [Property & Unit Test Suites], [*Offline / Seeded*], [117 Windows + 118 Linux Rust tests (`>200,000` seeded property cases) covering invariants, security, and 38 bug regressions.], [`crates/*/tests/`],
  [OS Chaos Harnesses (`sigkill`, `deadline`, `window-freeze`)], [*Real OS / Host*], [Real `SIGKILL` crashes on SQLite WAL, real nested child-process tree deadline teardown, and 12-turn prefix replay on Windows & Linux.], [`crates/evitern-cli/src/chaos.rs`],
  [KV Persistence A/B (`Exps A, B, C`)], [*Live Wire-Protocol*], [Real HTTPS SSE streams to 4 live S2 models + `jev-1.14` over 6 real Rust files; control vs. treatment head-to-head.], [`results/v030/kv_persist_ab/ab_live_*.json`],
  [3-Way Cost-Per-Success Hillclimb], [*Live Wire-Protocol*], [Real HTTPS 8-task coding audit over 6 real Rust files; deterministic exact-symbol grading across Naive, v0.3.0, and v0.4.0.], [`results/v040/final/live_cost_per_success.json`],
  [5-Model Heavy Live Gauntlet], [*Live Wire-Protocol*], [Compiled Rust `evitern-core` + `evitern-runtime` (`~5.1M` live prompt tokens over 8 real Rust files, `180,773 B`) across all 5 models.], [`results/v040/final/live_heavy_5model_gauntlet.json`],
)

*Grading & Pricing Protocol (Live Tests):* Every live coding-audit task is graded deterministically against verbatim Rust symbol/constant names required in visible `resp.text` (hidden `reasoning_content` never counts toward pass rate). Dollar costs use transparent reference rates per 1M tokens: System-1 (`jev-1.14`: `$0.05` in / `$0.005` cached / `$0.10` out), Flash tier (`deepseek-v4.1-flash`, `glm-5.3-flash`: `$0.10` / `$0.01` / `$0.30`), and Frontier tier (`muse-ember-1.1`, `subq-savant-1.4-free`: `$0.50` / `$0.05` / `$1.50`).

= Live Multi-Model Empirical Evaluation

== Five-Model Heavy Live Gauntlet (Compiled Rust Stack)
To verify the production Rust codebase end-to-end after all 28 Wave-1 bug fixes, we executed `crates/evitern-cli/examples/live_heavy_gauntlet.rs` live over *8 real `aevitern` Rust source files* (`scrubber.rs`, `ledger.rs`, `optchat.rs`, `mcp.rs`, `kv_cache.rs`, `orchestrator.rs`, `transport.rs`, `codemode.rs`; `180,773 B` / `~50K–56K` tokens) loaded through QuickJS `tools.read_files_batch` (Phase 0).

- *Phase 1 (`jev-1.14` Native System-1):* Executed 16 joint `(target_file, difficulty)` decisions via `System1Client::decide` achieving *16/16 (100.0%) file routing* and *16/16 (100.0%) difficulty classification* (`p50 = 432 ms`, `p95 = 2,054 ms`, `36,929` prompt / `1,935` output tokens extracted via `parse_systemone_response`), plus a 24-item `System1Client::classify` call in `669 ms`.
- *Phase 2 (16-Turn Heavy Frozen-KV + 32s Mid-Session Idle Keep-Alive):* Each of the four System-2 models ran 16 growing multi-turn symbol audits on a dedicated `StickyKeyPool` HTTP/1.1 socket, with a 22s idle pause, `send_kv_keepalive` ping, and 10s wait injected between Turns 8 and 9. Every model scored *16/16 (100%)* with *0 replica spills* and *98.81%–99.73% warm KV hit* (Table 2, Figure 1).

#table(
  columns: (1.45fr, 0.55fr, 0.72fr, 0.72fr, 0.52fr, 0.52fr, 0.72fr, 0.72fr, 0.75fr),
  [Model (Phase 2)], [Pass], [Warm KV], [KV Eff.], [GCD], [Spills], [Post-Idle T9], [Savings], [\$/Pass],
  [`deepseek-v4.1-flash`], [16/16], [*99.73%*], [99.77%], [128], [0], [99.73%], [-83.88%], [`$0.000883`],
  [`glm-5.3-flash`], [16/16], [*98.81%*], [98.87%], [32], [0], [98.28%], [-83.12%], [`$0.000849`],
  [`subq-savant-1.4-free`], [16/16], [*99.65%*], [99.69%], [128], [0], [99.63%], [-83.56%], [`$0.004536`],
  [`muse-ember-1.1`], [16/16], [*99.72%*], [99.72%], [128], [0], [99.81%], [-83.26%], [`$0.004253`],
)

#figure(
  image("../figures/v040_kv_turn_trajectory.png", width: 98%),
  caption: [Live Phase 2 16-turn KV-cache hit trajectory across all four System-2 models (\~50K–56K prompt tokens/turn). All models hold 98.81%–99.73% warm KV hit across the 32s mid-session idle + keep-alive bridge with 0 spills.],
)

== Head-to-Head KV Persistence A/B & 5-Worker Swarm Fan-Out
In our controlled live A/B benchmark (`results/v030/kv_persist_ab/`), replacing staircase 1-file/turn loading with Turn-1 S1-guided batch ingestion raised warm KV hit from `87.16% -> 99.74%` on `muse-ember-1.1`, `87.11% -> 99.33%` on `deepseek-v4.1-flash`, and `80.59% -> 97.79%` on `glm-5.3-flash`, while idle keep-alive heartbeats (25s → 1-token ping → 25s → follow-up) held *99.56%–99.84%* across all four models (`9.5x–9.88x` cold-prefill-to-ping breakeven ratio).

In Phase 3 of the 5-model gauntlet (1 single-flight warmup + 5 staggered read-only audit workers), *Frontier* pools (`subq-savant-1.4-free`: `99.79%` avg, `10.80%` of cold; `muse-ember-1.1`: `99.68%` avg, `11.24%` of cold) achieved *0 spills* and *5/5 pass*, whereas *Flash* pools (`deepseek-v4.1-flash`: `79.83%` avg; `glm-5.3-flash`: `79.67%` avg) each experienced *1 replica spill* (4 workers at `99.6%–99.8%` + 1 worker at `0.00%`), raising swarm cost to `~28.5%` of cold (Figure 2).

#figure(
  image("../figures/v040_swarm_and_ab.png", width: 98%),
  caption: [Left: Live A/B warm KV hit (Staircase Control vs. Turn-1 Batch Treatment). Right: Phase 3 5-worker swarm fan-out contrasting Frontier pools (0 spills, \~11% of cold cost) with wide multi-replica Flash pools (1 spill, \~28.5% of cold cost).],
)

== Three-Way Cost-Per-Success & Wire-Bytes Hillclimb
On the live 8-task coding-audit workload over 6 real Rust files (`results/v040/final/live_cost_per_success.json`), combining native `jev-1.14` routing, single-file `deepseek-v4.1-flash` fast-path execution, deterministic verification, and frozen-KV `muse-ember-1.1` escalation cut cost per verified success by *87.10%* and wire bytes per success by *62.60%* relative to naive uncached frontier execution—while also improving pass rate from `6/8` to `8/8` and cutting p95 wall latency from `4,789 ms` to `3,362 ms` (Figure 3).

#figure(
  image("../figures/v040_cost_wire_hillclimb.png", width: 96%),
  caption: [Live 3-way end-to-end Cost per Success and Wire Bytes per Success hillclimb over 6 real Rust files (`live_cost_per_success.json`).],
)

== Honest Failure Modes & Distributed-Serving Findings
Reporting live anomalies candidly is essential for engineering reliability:
+ *Flash Multi-Replica Swarm Spills:* Under HTTP/1.1, a single socket carries one in-flight request at a time; concurrent Wave-2 workers open fresh TCP/TLS connections that can land on cold replicas in wide Flash serving pools. We addressed this at the harness layer by adding closed-loop `AdaptiveSwarmThrottle::next_wave` (re-slicing remaining workers immediately after any spill) and recommending S1 single-file routing (`5K–13K` tokens) for Flash workers rather than 50K-token shared prefixes.
+ *Non-Streaming Keep-Alive Telemetry Quirk:* In Phase 2, non-streaming `send_kv_keepalive` (`stream: false, max_tokens: 1`) returned `0` in its own `cached_tokens` field on 3/4 models (`98.38%` on `glm-5.3-flash`), yet streaming Turn 9 immediately afterward hit `99.63%–99.81%`. Auditing `transport.rs::parse_non_stream` confirmed it invokes the exact same `parse_oai_usage` helper as `stream_response`; the `0` reading is upstream gateway telemetry behavior for `stream: false / max_tokens: 1`.
+ *Dual-Frontier Cold-Prefill Amortization:* In Phase 4 (all 5 models collaborating: *16/16 pass*, *0 escalations*, `-80.77%` vs. uncached frontier), splitting complex tasks across *two* separate frontier models (`muse-ember-1.1` + `subq-savant-1.4-free`) paid two 50K-token cold prefills (`$0.004885`/pass vs. `$0.004253`/pass on a single warm frontier). In production, complex/escalation tasks should target a single frontier pool to amortize one cold prefill.

= Offline Microbenchmarks, Formal Proofs & OS Chaos

== Synthetic Hot-Path Microbenchmarks (Linux x64 WSL2)
Using the counting-allocator harness (`cargo run --release --example hotpath_bench`), `aevitern v0.4.0` eliminates heap allocations across its critical prefix, search, scrubbing, and TUI paths (Figure 4). Deferred MCP tool schemas reduce 256-tool wire overhead by *99.62%* (`234 B` vs. `60,965 B`).

#figure(
  image("../figures/v040_hotpath_speedups.png", width: 96%),
  caption: [Offline / synthetic hot-path microbenchmark speedups on Linux x64 WSL2 (`hotpath_linux_wsl2.json`, v0.4.0 vs. v0.1.0 baseline).],
)

== Formal Verification (TLA+ / TLC) & Dual-Platform OS Chaos
All *13 TLA+ specifications* (6 core specs in baseline + expanded bounds, 4 hardened specs, and 3 v0.3.0/v0.4.0 specs: `IncrementalPrefixCache`, `CompressedCasRoundTrip`, `TuiEpochLockstep`) passed exhaustive TLC checking across *19 runs* (`343,430` generated states, `98,895` distinct states, *`0` violations*).

#table(
  columns: (1.5fr, 1.45fr, 1.45fr),
  [Verification Gate], [Windows MSVC], [Linux x64 WSL2],
  [`cargo clippy --all-targets -D warnings`], [*PASS* (`0` warnings)], [*PASS* (`0` warnings)],
  [`cargo test --offline --workspace`], [*117/117 PASS*], [*118/118 PASS* (+1 Unix symlink test)],
  [`evitern chaos deadline`], [*PASS* (`394 ms`, `0` orphans, PowerShell tree)], [*PASS* (`84 ms`, `0` orphans, POSIX PGID)],
  [`evitern chaos window-freeze`], [*PASS* (`100.0%` prefix, `128` GCD)], [*PASS* (`100.0%` prefix, `128` GCD)],
  [`evitern chaos sigkill --iterations 50`], [*PASS* (`0` dupes, `0` corrupt, `3.58 s`)], [*PASS* (`0` dupes, `0` corrupt, `1.70 s`)],
  [Release Footprint & Static Judge], [`6,708` prod LoC (`<= 8,500`), `0` double locks], [`5,022,816 B` (`4.79 MiB`), `0` OpenSSL/SQLite dyn deps],
)

= Security Hardening & Pre-Release Bug Hunts

Before tagging `v0.4.0`, `aevitern` underwent a *6-layer security audit* (`docs/security-audit-v040.md`) and *two adversarial swarm bug-hunt passes*:
- *Security Audit (`26/26` closed):* Remediated `2` Critical (`SEC-04` restricted `run_cmd` deletions & `.git` tampering; `SEC-05` child-process env secret exfiltration), `13` High (QuickJS IIFE lockdown & `Object.freeze`, console/file/batch/pipe/SSE/HTTP body OOM caps, Windows reserved device/ADS paths, HTTPS-only credentials, Stage-B prompt-injection delimiters, `release.yml` workflow injection), `8` Medium, and `3` Low findings (`rustsec/audit-check@v2`).
- *Two-Pass Pre-Release Bug Hunts (`38` bugs fixed):* Closed `28` Pass-1 bugs (`BUG-C01..C08`, `BUG-R01..R10`, `BUG-U01..U11`, including critical `scripts/install.sh` newline check & tar member path fixes) and `10` Pass-2 bugs (`BUG2-C01..C05`, `BUG2-R01..R03`, `BUG2-U01..U02`, including `OptChatEngine` merged-leaf overwrite, URL port/IPv6 validation, `AdaptiveSwarmThrottle` malformed-serde clamping, non-finite sampling-param filtering, `git -c core.quotePath=false status -z` non-ASCII TOCTOU hashing, `System1Client` deadline-aware semaphore acquire, `release.yml` tag regex + `env:` isolation, and cross-platform Windows/macOS/Linux `chaos deadline`).

= Conclusion & Reproducible Artifact Index

`aevitern v0.4.0` demonstrates that persistent *98.8%–99.8% warm KV-cache reuse* and *-87.10% cost-per-success reductions* are achievable in a compact, auditable, model-agnostic Rust binary (`6,708` prod LoC, `4.79 MiB` stripped Linux x64) without sacrificing crash durability, sandbox isolation, or deterministic verification. All three workspace crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) are packaged at `0.4.0` for crates.io (`evitern-core` verified standalone at `67.8 KiB` compressed).

#table(
  columns: (2.1fr, 2.3fr),
  [Artifact Path], [Contents],
  [`results/v040/final/`\ `live_heavy_5model_gauntlet.json`], [Live 5-model compiled-Rust heavy gauntlet (~5.1M tokens, Phases 0–4)],
  [`results/v040/final/`\ `live_cost_per_success.json`], [Live 3-way end-to-end cost & wire-bytes hillclimb (8 tasks, 6 Rust files)],
  [`results/v030/kv_persist_ab/ab_live_*.json`], [Live head-to-head KV persistence A/B & keep-alive heartbeat across 4 models],
  [`results/v040/linux_wsl2/`\ `hotpath_linux_wsl2.json`], [Offline Linux x64 WSL2 counting-allocator hot-path microbenchmarks],
  [`results/v040/final/tlc_final.json`], [All 13 TLA+ specs / 19 TLC runs (`343,430` states, `0` violations)],
  [`docs/security-audit-v040.md`], [6-layer security audit (26 findings, all remediated & regression-tested)],
  [`scripts/plot_v040_paper_figures.py`], [Reproducible 300-DPI figure generator for Figures 1–4],
)
