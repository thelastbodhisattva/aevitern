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

#let codepath(p) = {
  set text(font: "DejaVu Sans Mono", size: 7.8pt, fill: rgb("#0f172a"))
  p.replace("/", "/" + sym.zws).replace("_", "_" + sym.zws)
}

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

  To prevent conflating synthetic microbenchmarks with real inference economics, we explicitly classify every evaluation as *Live Wire-Protocol*, *Real OS / Host*, *Formal Proof*, or *Offline / Synthetic*, and strictly separate *read-only symbol audits* from *autonomous multi-file patching*. On our primary apples-to-apples 8-task read-only symbol-audit benchmark (matched `8/8` pass over static Rust source files), `aevitern v0.4.0` reduces counterfactual normalized cost per verified success by *-49.41%* (`$0.003494` vs. `$0.006906`) and wire bytes per success by *-52.16%* (`75.8 KiB` vs. `158.5 KiB`) relative to cached `v0.3.0` (`-87.10%` cost and `-62.60%` wire bytes vs. naive uncached frontier at `6/8`, `202.7 KiB`). In a *5-model heavy live gauntlet* (`~5.1M` live prompt tokens through the compiled Rust runtime), all four System-2 models sustained *98.81%–99.73% warm KV hit* (*0 spills*) across 16 turns with *100% deterministic symbol-audit accuracy*.

  In Stage 2, we directly test the two open questions from Stage 1. First, a *48-trial negative-control TTL sweep* (`4 models × 4 idle windows × 3 arms`) proves causal idle eviction on `glm-5.3-flash` (`OFF = 0.0%` by `60 s` and at `120/600 s`, whereas streaming `ON_stream` pings hold `99.3%` across `4/4` windows), while showing `TTL > 600 s` on the other three models (`99.5%–99.9%` on `OFF` at `600 s`). Second, on *real external Multi-SWE-bench Go autonomous patching* (`N = 12` multi-file tasks across `grpc-go`, `go-zero`, and `cli/cli`), frozen KV persists across `200–275` autonomous tool turns (`89.76%–92.43%` warm hit, `0` spills) and local Stage-A/B gating prevents `100%` of false-positive fast-path passes (`0/12`), *but* miscalibrated S1 routing (`11/12` hard issues routed to `Simple`) plus `0/12` solve rate on both arms causes `v0.4.0` routing to add overhead (`+3.51%` counterfactual cost, `+16.79%` wire KiB, `2.46x` wall time). We verify the system via *13 TLA+ specs (`343,430` states, `0` violations)*, *117 Windows / 118 Linux* passing tests, and *26 security + 39 pre-release bug fixes* (Appendix A).
]

= Introduction: Why Coding Agents Lose Their KV Cache

In multi-turn software engineering sessions, 85%–98% of total prompt tokens are repeated repository context, tool definitions, and conversation history. While inference providers expose automatic or keyed prefix caching at 90%–98% input-token discounts, four common harness behaviors destroy KV-cache reuse in practice:

+ *Mid-window prefix mutation:* Updating memory blocks, registering MCP tools, or toggling output instructions inside `[system]` alters early prefix bytes and invalidates every downstream KV page.
+ *Staircase context ingestion:* Reading one repository file per turn forces cold prefill on every new file across turns 1–$N$, capping cumulative KV hit rates around 80%–86% even when prefix invariance holds.
+ *Idle TTL eviction:* Pausing for user review or long host builds allows backend KV pages to expire, forcing a full 50K-token cold prefill on the next turn.
+ *Multi-worker replica spills:* Launching $M$ concurrent subagent workers simultaneously over fresh TCP connections scatters requests across cold backend replicas before KV blocks propagate.

`aevitern v0.4.0` treats KV-cache persistence as a first-class systems invariant enforced across the core state machine, HTTP transport, sandboxed tool runtime, and terminal UI—while preserving zero hardcoded default models, providers, or API keys. Throughout this report, the research project and architecture are referred to as *aevitern*, while the Rust workspace crates (`evitern-core`, `evitern-runtime`, `evitern-cli`) and compiled CLI binary (`evitern`) use the shortened `evitern` identifier for ergonomic terminal invocation and crates.io packaging.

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
  #align(center)[#text(size: 8.6pt, weight: "bold", fill: rgb("#1e3a5f"))[Figure 0: aevitern v0.4.0 — Seven-Layer KV-Cache Persistence & Cost-Optimal Routing Pipeline]]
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
      #text(size: 7.0pt)[`KvSpillDetector` +\ `AdaptiveSwarmThrottle`\ `::next_wave` re-slicing]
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
Every request within a compaction epoch serializes strictly in the order `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]` (`crates/evitern-core/src/kv_cache.rs`). `PrefixInvarianceGuard::verify` rejects any mid-epoch header drift or sealed-block shrinkage. To eliminate $O(N)$ SHA-256 rehashing on every turn, `IncrementalPrefixHasher` clones a pre-hashed `Sha256` state and hashes only newly sealed blocks into a 64-byte stack buffer (`digest_hex_buf`: `119 ns`, `0` heap allocations). Mid-window mutations—memory promotions, MCP tool/skill updates, role edits, and `/style` output-style toggles—never touch `[system]`; they append as trailing user-message notices and fold into the frozen header only at explicit lockstep epoch boundaries (`EpochCoordinator::advance_all`).

== Immutable Sticky Keys & Single-Socket HTTP/1.1 Affinity
Rotating `prompt_cache_key` after a cache miss causes thrashing. `StickyKeyPool` derives a deterministic 24-hex key from `(session_id, epoch_id, header_sha256)` that remains strictly immutable across misses within an epoch. At the transport layer (`crates/evitern-runtime/src/transport.rs`), `LlmTransport` maps each active `prompt_cache_key` to a dedicated single-socket HTTP/1.1 keep-alive client (`pool_max_idle_per_host = 1`, `pool_idle_timeout = 300 s`, TCP keep-alive `30 s`, `TCP_NODELAY`) managed by a bounded true-LRU map (`MAX_AFFINITY_CLIENTS = 16`). Reusing one TCP socket preserves L4/L7 upstream replica stickiness across multi-turn sessions.

== Turn-1 Batch Ingestion, Differential GCD, and Idle Keep-Alive
- *Turn-1 Batch Ingestion:* `CodemodeEngine::read_files_batch_confined` (`tools.read_files_batch`) loads, canonically deduplicates, confines, and scrubs all S1-identified files in Turn 1, paying a single cold prefill and locking Turns 2–$N$ onto a ~99% warm plateau instead of a staircase.
- *Differential-Delta GCD Page-Size Lock:* Providers align KV cache hits to fixed page multiples (e.g., 32 or 128 tokens) sometimes shifted by a constant hidden system-prompt offset. `GcdDetector` computes pairwise GCDs over *differences* $|c_i - c_0|$ and $|c_i - c_(i-1)|$ with a 70% supermajority threshold, locking `page_size = 128` on `deepseek-v4.1-flash`, `muse-ember-1.1`, and `subq-savant-1.4-free` and `page_size = 32` on `glm-5.3-flash` without flapping.
- *Break-Even Idle Keep-Alive:* `KvKeepAliveScheduler` triggers a 1-token `LlmTransport::send_kv_keepalive` heartbeat only when idle time exceeds `kv_keepalive_interval_s`, `prompt_tokens >= 256`, `pings_sent < max_pings_per_idle`, and `cached_rate < uncached_rate` (positive break-even).

== Spill Detection & Closed-Loop Swarm Throttling
When fanning out read-only subagent workers, `WarmupState` enforces a single-flight leader (`cold_prefill_calls == 1`). `KvSpillDetector` classifies each turn into `Cold`, `WarmHit`, `PartialDrop` (`> 20` percentage-point drop), or `ReplicaSpill` (`cached_tokens == 0` on a previously warmed prompt `>= 256` tokens), surfacing `[SPILL xN]` in the Ratatui HUD. In `v0.4.0`, `AdaptiveSwarmThrottle::next_wave(next_worker_idx, total_workers, stagger_ms)` makes wave dispatch *closed-loop*: worker `0` runs solo, each subsequent wave dynamically slices `min(current_concurrency(), remaining)` workers staggered by `stagger_ms`, stepping concurrency down immediately on any `ReplicaSpill` and recovering `+1` only after three consecutive `>= 90%` warm hits.

== Native System-1 Routing & Cost-Optimal Escalation
`LlmTransport::send_systemone` implements `ProtocolFormat::SystemOne` directly over `/v1/systemone` structured decision payloads (`choice`, `score`, `null`). `CostOptimalRouter::route` sends S1-classified `Simple` tasks to a single-file Flash fast path (`FlashFastPath`) verified deterministically; only `Complex` tasks (`FrontierPrimary`) or failed fast-path checks (`FrontierEscalation`) invoke a frozen-KV frontier model.

= Methodology: Synthetic vs. Live Empirical Validation

A core engineering principle of `aevitern` is *zero conflation between offline/synthetic tests and live inference measurements*. Table 1 explicitly classifies every evaluation artifact in the repository.

#table(
  columns: (1.35fr, 0.90fr, 1.85fr, 1.50fr),
  table.header(repeat: true, [Evaluation Suite], [Category], [What Is Measured & How], [Primary Artifact]),
  [`hotpath_bench` (Windows & Linux WSL2)], [*Offline / Synthetic*], [Counting `#[global_allocator]` microbenchmarks over synthetic 64K/16K buffers, 256 MCP tools, 200 OptChat msgs, 1,000 SSE events, 120x40 HUD.], [#codepath("results/v040/linux_wsl2/hotpath_linux_wsl2.json")],
  [TLA+ / TLC Model Checking], [*Formal Proof*], [Exhaustive state-space verification across 13 TLA+ specs (19 bounded configs) using `tla2tools.jar`.], [#codepath("results/v040/final/tlc_final.json")],
  [Property & Unit Test Suites], [*Offline / Seeded*], [117 Windows + 118 Linux Rust tests (`>200,000` seeded property cases) covering invariants, security, and 39 bug regressions.], [#codepath("crates/*/tests/")],
  [OS Chaos Harnesses (`sigkill`, `deadline`, `window-freeze`)], [*Real OS / Host*], [Real `SIGKILL` crashes on SQLite WAL, real nested child-process tree deadline teardown, and 12-turn prefix replay on Windows & Linux.], [#codepath("crates/evitern-cli/src/chaos.rs")],
  [KV Persistence A/B (`Exps A, B, C`)], [*Live Wire-Protocol*], [Real HTTPS SSE streams to 4 live S2 models + `jev-1.14` over 6 static Rust files; control vs. treatment head-to-head.], [#codepath("results/v030/kv_persist_ab/ab_live_*.json")],
  [3-Way Cost-Per-Success Hillclimb], [*Live Wire-Protocol*], [Real HTTPS 8-task read-only symbol audit over 6 static Rust files; deterministic grading across Naive, v0.3.0, and v0.4.0.], [#codepath("results/v040/final/live_cost_per_success.json")],
  [5-Model Heavy Live Gauntlet], [*Live Wire-Protocol*], [Compiled Rust `evitern-core` + `evitern-runtime` (`~5.1M` live prompt tokens over 8 static Rust files, `180,773 B`) across all 5 models (read-only symbol audits).], [#codepath("results/v040/final/live_heavy_5model_gauntlet.json")],
  [Negative-Control TTL Sweep (48 Trials)], [*Live Wire-Protocol*], [Compiled Rust 4-model × 4-window (`60–600 s`) × 3-arm (`OFF`, `ON_nonstream`, `ON_stream`) causal eviction sweep over `208,496 B` corpus.], [#codepath("results/v040/final/live_ttl_keepalive_sweep.json")],
  [Multi-SWE-bench Go Patching (`N = 12`)], [*Live Wire-Protocol + Real OS*], [24 paired autonomous multi-file patching runs (`grpc-go`, `go-zero`, `cli/cli`) with bare-metal `go test` hidden-oracle grading (`docker_images_pulled = 0`).], [#codepath("results/v040/final/live_exp2_swe_patching.json")],
)

*Task Scope, Grading & Counterfactual Pricing Protocol:* We strictly separate *read-only symbol audits* (Sections 4.1–4.3, over static Rust source files) from *autonomous multi-file patching* (Section 4.6, real external Multi-SWE-bench Go issues with live `go test` compiler/test loops and hidden-oracle evaluation). Read-only tasks are graded deterministically against verbatim Rust symbol/constant names required in visible `resp.text` (hidden `reasoning_content` never counts toward pass rate). All wire-byte totals are reported in IEC binary *KiB* (`1 KiB = 1,024 B`). Because `subq-savant-1.4-free` and the live test endpoints bill `$0.00`, we report raw `(uncached_input, cached_input, output)` token totals alongside actual endpoint USD (`$0.00`) and a *normalized counterfactual pricing model* per 1M tokens: System-1 (`jev-1.14`: `$0.05` in / `$0.005` cached / `$0.10` out), Flash tier (`deepseek-v4.1-flash`, `glm-5.3-flash`: `$0.10` / `$0.01` / `$0.30`), and Frontier tier (`muse-ember-1.1`, `subq-savant-1.4-free`: `$0.50` / `$0.05` / `$1.50`), testing sensitivity across `2:1`–`16.7:1` Frontier-to-Flash price ratios.

= Live Multi-Model Empirical Evaluation

== Five-Model Heavy Live Gauntlet (Compiled Rust Stack)
To verify the production Rust codebase end-to-end after all 29 Pass-1 bug fixes, we executed `crates/evitern-cli/examples/live_heavy_gauntlet.rs` live over *8 static `aevitern` Rust source files* (`scrubber.rs`, `ledger.rs`, `optchat.rs`, `mcp.rs`, `kv_cache.rs`, `orchestrator.rs`, `transport.rs`, `codemode.rs`; `180,773 B` / `~50K–56K` tokens) loaded through QuickJS `tools.read_files_batch` (Phase 0).

- *Phase 1 (`jev-1.14` Native System-1):* Executed 16 joint `(target_file, difficulty)` decisions via `System1Client::decide` achieving *16/16 (100.0%) file routing* and *16/16 (100.0%) difficulty classification* (`p50 = 432 ms`, `p95 = 2,054 ms`, `36,929` prompt / `1,935` output tokens extracted via `parse_systemone_response`), plus a 24-item `System1Client::classify` call in `669 ms`.
- *Phase 2 (16-Turn Heavy Frozen-KV + 32s Mid-Session Idle Pause):* Each of the four System-2 models ran 16 growing multi-turn read-only symbol audits on a dedicated `StickyKeyPool` HTTP/1.1 socket, with a 22s idle pause, non-streaming `send_kv_keepalive` ping, and 10s wait injected between Turns 8 and 9. Every model scored *16/16 (100%)* with *0 replica spills* and *98.81%–99.73% warm KV hit* (Table 2, Figure 1). However, because Phase 2 had no matched no-ping negative control and non-streaming `send_kv_keepalive` returned `cached_tokens = 0` on 3/4 models (Section 4.4), these results show sustained warm hits across a 32s pause rather than proving heartbeat eviction prevention.

#table(
  columns: (1.45fr, 0.55fr, 0.72fr, 0.72fr, 0.52fr, 0.52fr, 0.72fr, 0.72fr, 0.75fr),
  table.header(repeat: true, [Model (Phase 2)], [Pass], [Warm KV], [KV Eff.], [GCD], [Spills], [Post-Idle T9], [Savings], [\$/Pass]),
  [`deepseek-v4.1-flash`], [16/16], [*99.73%*], [99.77%], [128], [0], [99.73%], [-83.88%], [`$0.000883`],
  [`glm-5.3-flash`], [16/16], [*98.81%*], [98.87%], [32], [0], [98.28%], [-83.12%], [`$0.000849`],
  [`subq-savant-1.4-free`], [16/16], [*99.65%*], [99.69%], [128], [0], [99.63%], [-83.56%], [`$0.004536`],
  [`muse-ember-1.1`], [16/16], [*99.72%*], [99.72%], [128], [0], [99.81%], [-83.26%], [`$0.004253`],
)

#figure(
  image("../figures/v040_kv_turn_trajectory.png", width: 98%),
  caption: [Live Phase 2 16-turn KV-cache hit trajectory across all four System-2 models (\~50K–56K prompt tokens/turn). All models hold 98.81%–99.73% warm KV hit across the 32s mid-session idle pause with 0 spills; `glm-5.3-flash` exhibits a deterministic 1,120-token write-back sawtooth (Section 4.4).],
)

== Head-to-Head KV Persistence A/B & 5-Worker Swarm Fan-Out
In our controlled live A/B benchmark (`results/v030/kv_persist_ab/`), replacing staircase 1-file/turn loading with Turn-1 S1-guided batch ingestion raised warm KV hit from `87.16% -> 99.74%` on `muse-ember-1.1`, `87.11% -> 99.33%` on `deepseek-v4.1-flash`, and `80.59% -> 97.79%` on `glm-5.3-flash`. On `subq-savant-1.4-free`, however, warm KV hit rose only modestly from `87.17% -> 88.65%` (`+1.48 pp`, Figure 2A): after Turn 1 loaded all files (`38,462` tokens), *Turn 2 suffered a single full KV cache spill* (`0.00%` hit on `38,508` tokens), even though Turns 3–10 sustained `99.37%–99.90%` (`99.70%` mean across T3–T10). That single Turn-2 miss dragged the 9-turn warm average (T2–T10) down from `99.70%` to `88.65%` and lowered cumulative hit by `-6.21 pp` (`86.03% -> 79.82%`). In Experiment C (25s idle → streaming 1-token ping → 25s idle → follow-up), all four models held *99.56%–99.84%* warm KV hit (`9.5x–9.88x` cold-prefill-to-ping breakeven ratio), though again without a matched no-ping negative control for the 50s window (TTL-eviction causality is tested directly in Section 4.5).

In Phase 3 of the 5-model gauntlet (1 single-flight warmup + 5 staggered read-only audit workers), *Frontier* pools (`subq-savant-1.4-free`: `99.79%` avg, `10.80%` of cold; `muse-ember-1.1`: `99.68%` avg, `11.24%` of cold) achieved *0 spills* and *5/5 pass*, whereas *Flash* pools (`deepseek-v4.1-flash`: `79.83%` avg; `glm-5.3-flash`: `79.67%` avg) each experienced *1 replica spill* (4 workers at `99.6%–99.8%` + 1 worker at `0.00%`), raising swarm cost to `~28.5%` of cold (Figure 2B).

#figure(
  image("../figures/v040_swarm_and_ab.png", width: 98%),
  caption: [Left: Live A/B warm KV hit (Staircase Control vs. Turn-1 Batch Treatment), including `subq-savant-1.4-free`'s single Turn-2 spill. Right: Phase 3 5-worker swarm fan-out contrasting Frontier pools (0 spills, \~11% of cold cost) with wide multi-replica Flash pools (1 spill, \~28.5% of cold cost).],
)

== Three-Way Cost-Per-Success & Wire-Bytes Hillclimb
On the live 8-task read-only symbol-audit workload over 6 static Rust files (`results/v040/final/live_cost_per_success.json`), our *primary apples-to-apples comparator* is *cached `v0.3.0` (`8/8` pass)* versus *`aevitern v0.4.0` (`8/8` pass)*, with naive uncached frontier (`6/8` pass) retained as a secondary reference (Table 3, Figure 3). Combining native `jev-1.14` routing, single-file `deepseek-v4.1-flash` fast-path execution, deterministic verification, and frozen-KV `muse-ember-1.1` escalation cut counterfactual cost per verified success by *-49.41%* (`$0.003494` vs. `$0.006906`) and wire bytes per success by *-52.16%* (`75.8 KiB` vs. `158.5 KiB`) relative to cached `v0.3.0` (and by `-87.10%` cost / `-62.60%` wire bytes relative to naive uncached frontier at `202.7 KiB/succ`, while cutting p95 wall latency from `4,789 ms` to `3,362 ms`).

For the `8/8` vs. `6/8` pass-rate difference against naive uncached frontier, a two-sided Fisher exact test yields *$p = 7/15 = 0.4667$* (not significant at $alpha = 0.05$): at $N = 8$, this benchmark has zero statistical power to claim a pass-rate gain, so we treat accuracy as matched (`8/8` vs. `8/8`) and focus on token/wire efficiency. Under our counterfactual pricing sensitivity check (scaling the Flash-tier rate across Frontier:Flash ratios at a 10x KV discount), `v0.4.0` retains substantial savings over cached `v0.3.0` across all regimes: *-38.60%* at `2:1`, *-49.41%* at `5:1` (baseline), *-53.61%* at `12:1` (Sonnet/Haiku-like), and *-54.45%* at `16.7:1` (GPT-4o/mini-like).

#table(
  columns: (1.55fr, 0.50fr, 0.85fr, 0.85fr, 0.65fr, 0.90fr, 0.90fr),
  table.header(repeat: true, [Configuration], [Pass], [Uncached In], [Cached In], [Output], [Wire / Succ], [Counterfactual \$/Succ]),
  [*`v0.4.0` Full Stack (Primary)*], [*8/8*], [93,808], [74,728], [n/a\*], [*75.8 KiB*], [*`$0.003494`* (`-49.41%`)],
  [`v0.3.0` Cached Frontier (Primary Ref.)], [8/8], [75,498], [261,548], [2,949], [158.5 KiB], [`$0.006906` (baseline)],
  [Naive Uncached Frontier (Secondary)], [6/8], [299,657], [0], [8,442], [202.7 KiB], [`$0.027082` (`-87.10%`)],
)
#text(size: 8pt, fill: rgb("#475569"))[\*Per-task output tokens were not separately logged in the `v0.4.0` JSON; counterfactual cost (`$0.027951` total = `$0.003981` Flash t1–t5 + `$0.023970` Frontier t6–t8) was computed live from full usage fields. Wire totals: `606.5 KiB` (`v0.4.0`), `1,267.9 KiB` (`v0.3.0`), `1,216.4 KiB` (naive).]

#figure(
  image("../figures/v040_cost_wire_hillclimb.png", width: 96%),
  caption: [Live 3-way end-to-end Counterfactual Cost per Success and IEC Wire Bytes (`KiB`) per Success hillclimb over 6 static Rust files (`live_cost_per_success.json`). Primary apples-to-apples comparator is cached `v0.3.0` (`8/8`) vs. `v0.4.0` (`8/8`).],
)

== Honest Failure Modes & Distributed-Serving Findings
Reporting live anomalies candidly is essential for engineering reliability:
+ *Coarse `1,120`-Token KV Write-Back Sawtooth (`glm-5.3-flash`, Figure 1B):* Forensic inspection of `live_heavy_5model_gauntlet.json` shows `glm-5.3-flash` froze `cached_tokens` at exactly `49,280` (`44 × 1,120`) across Turns 2–12 while `prompt_tokens` grew monotonically from `49,578` to `50,465`, causing linear hit-rate decay from `99.40%` (Turn 2) to `97.65%` (Turn 12). Once Turn 12 crossed `50,400`, Turn 13 snapped `cached_tokens` up by `+1,120` to `50,400` (`45 × 1,120`, restoring `99.70%` hit), after which `cached_tokens` froze again across Turns 14–16 (`99.48% -> 99.07%`). This reveals a coarse `1,120`-token backend KV write-back/commit granularity on `glm-5.3-flash`.
+ *Flash Multi-Replica Swarm Spills:* Under HTTP/1.1, a single socket carries one in-flight request at a time; concurrent Wave-2 workers open fresh TCP/TLS connections that can land on cold replicas in wide Flash serving pools. We mitigated this at the harness layer via closed-loop `AdaptiveSwarmThrottle::next_wave` and by recommending S1 single-file routing (`5K–13K` tokens) for Flash workers rather than 50K-token shared prefixes.
+ *Non-Streaming Keep-Alive Telemetry:* In Phase 2, non-streaming `send_kv_keepalive` (`stream: false, max_tokens: 1`) returned `0` in its own `cached_tokens` field on 3/4 models (`98.38%` on `glm-5.3-flash`), yet streaming Turn 9 immediately afterward hit `99.63%–99.81%`. Auditing `transport.rs::parse_non_stream` confirmed it invokes the exact same `parse_oai_usage` helper as `stream_response`; the `0` reading is upstream gateway telemetry behavior for `stream: false / max_tokens: 1`. Section 4.5 resolves keep-alive causality directly via a 48-trial negative-control TTL sweep.
+ *Dual-Frontier Cold-Prefill Amortization:* In Phase 4 (all 5 models collaborating: *16/16 pass*, *0 escalations*, `-80.77%` vs. uncached frontier), splitting complex tasks across *two* separate frontier models (`muse-ember-1.1` + `subq-savant-1.4-free`) paid two 50K-token cold prefills (`$0.004885`/pass vs. `$0.004253`/pass on a single warm frontier). In production, complex/escalation tasks should target a single frontier pool to amortize one cold prefill.

== Negative-Control Keep-Alive TTL Sweep (48 Trials)
To test whether idle keep-alive heartbeats causally prevent KV-cache eviction—and to compare `stream: false` (`send_kv_keepalive`) against `stream: true` (`max_tokens: 1`) pings—we executed a hardened 48-trial sweep (`crates/evitern-cli/examples/live_ttl_keepalive_sweep.rs`, `results/v040/final/live_ttl_keepalive_sweep.json`) across *4 models × 4 idle windows (`60 s`, `120 s`, `300 s`, `600 s`) × 3 arms (`OFF`, `ON_nonstream`, `ON_stream`)* over 8 Rust files (`208,496 B` via `CodemodeEngine::read_files_batch_confined`), with `0` errors across all 48 trials.

Each trial injected a unique `[TRIAL_SALT: ...]` prefix at the top of `[system]` and a unique `StickyKeyPool` key to isolate cold prefills. Cold prefill (`turn1_cached_tokens <= 2,048`) was confirmed on *`27/48` trials* (`deepseek-v4.1-flash`: `12/12`; `muse-ember-1.1`: `6/12`, all 4 `OFF` cold; `subq-savant-1.4-free`: `6/12`, all 4 `OFF` cold; `glm-5.3-flash`: `3/12`, `3/4` `OFF` cold), revealing that non-DeepSeek backends reuse shared corpus blocks across later arms despite distinct salted headers. Figure 4 summarizes post-idle Turn-2 KV hit rates across all four models:

- *`TTL > 600 s` on three models (keep-alive unnecessary below 10 min):* `muse-ember-1.1` (`99.9%` on `OFF` across `60–600 s`), `subq-savant-1.4-free` (`99.9%` on `OFF` across `60–600 s`), and `deepseek-v4.1-flash` (`99.9%` at `60–300 s`, `99.5%` at `600 s` on `OFF`) retained full KV warmth without any heartbeats.
- *Causal eviction proof on `glm-5.3-flash`:* Under `OFF`, `glm-5.3-flash` evicted its KV cache to *`0.0%`* by `60 s`, `120 s`, and `600 s` (retaining `99.3%` only at `300 s`). Enabling keep-alive prevented eviction: *`ON_stream` held `99.3%` across `4/4` windows* (`60/120/300/600 s`), while `ON_nonstream` held `99.3%` across `3/4` windows (dropping to `0.0%` at `300 s`).
- *Streaming vs. non-streaming ping telemetry:* Across 88 total heartbeats per arm, *`ON_stream`* (`88/88 ok`, *`99.8%`* avg ping hit, *`1,973 ms`* avg wall) strictly outperformed `ON_nonstream` (`88/88 ok`, `97.5%` avg ping hit, `2,202 ms` avg wall), with zero cold pings and `4/4` vs. `3/4` retention on `glm-5.3-flash`. When idle keep-alive is enabled, *streaming 1-token pings are strictly preferred*.

#figure(
  image("../figures/v040_ttl_keepalive_curves.png", width: 98%),
  caption: [48-trial negative-control keep-alive TTL sweep (`live_ttl_keepalive_sweep.json`). `muse-ember-1.1`, `subq-savant-1.4-free`, and `deepseek-v4.1-flash` exhibit `TTL > 600 s` (`99.5%–99.9%` on `OFF`), whereas `glm-5.3-flash` evicts to `0.0%` by `60 s` on `OFF` while `ON_stream` holds `99.3%` across all four windows.],
)

== Real External Multi-SWE-bench Autonomous Patching (`N = 12`)
To evaluate `aevitern` on real autonomous multi-file patching with compiler and test-loop mutations—strictly separated from our read-only symbol audits—we ran a paired `N = 12` benchmark (`24` autonomous runs) on real Go issues from Multi-SWE-bench (`scripts/exp2_preflight_multiswebench.py`, `scripts/exp2_run_swe_patching.py`, `results/v040/final/live_exp2_swe_patching.json`).

*Bare-Metal Oracle Pre-Flight (`$0.00` spend, `docker_images_pulled = 0`):* Using native `go1.26.5` (`windows/amd64`), we verified 12 multi-file Go tasks across 3 repositories—`grpc/grpc-go` (`4`), `zeromicro/go-zero` (`3`), and `cli/cli` (`5`)—each requiring `2–8` non-test `.go` files in its gold patch. Every task workspace was materialized via anti-leak `git archive` + fresh `git init` (stripping commit history and hidden `test_patch` diffs stored outside `D:\aevitern`), and pre-flight verified `base_clean_pass`, `base_f2p` failure, and `gold_pass` with zero hidden-oracle peeking during agent execution.

We compared *Arm A (`v0.2.0` Frozen-KV Frontier)* (`muse-ember-1.1`) against *Arm B (`v0.4.0` Routed)* (`jev-1.14` S1 triage → `deepseek-v4.1-flash` fast path with local Stage-A `go test` / Stage-B diff-review gating → `muse-ember-1.1` escalation). Table 4 and Figure 5 report every required metric verbatim:

#table(
  columns: (1.50fr, 1.35fr, 1.55fr),
  table.header(repeat: true, [Metric (`N = 12` Paired Go Tasks)], [Arm A (`v0.2.0` Frontier)], [Arm B (`v0.4.0` Routed)]),
  [Hidden-Oracle Pass (`eta_cost`)], [`0/12` (`0.0%`, `eta = 0.0`)], [`0/12` (`0.0%`, `p = 1.0000`, `eta = 0.0`)],
  [Arm B Routing & Escalations], [n/a (Frontier direct)], [`11/12` Simple, `1/12` Complex; `12/12` esc (`10` `stage_a_empty_diff`, `1` `stage_b_rejected`, `1` `s1_complex`); *`0` FP fast-path*],
  [Frozen KV Warm Hit / Eff. / Spills], [*`92.43%`* / `91.34%` / *`0`*], [*`89.76%`* / `88.23%` / *`0`*],
  [Raw Tokens (`uncached / cached / out`)], [`359,958 / 3,796,200 / 79,796`], [`570,899 / 4,278,504 / 160,764`],
  [IEC Wire Bytes (`KiB`) / Turns], [`14,904.0 KiB` (`200` turns)], [`17,406.9 KiB` (`275` turns; `1.1679x`, CI `[0.9560, 1.4052]`)],
  [Total Wall Time], [`712.9 s`], [`1,755.7 s` (`2.46x`)],
  [Actual Endpoint USD / Counterfactual `5:1`], [`$0.00` / `$0.4895`], [`$0.00` / `$0.5067` (`+3.51%`, CI `[-$0.0668, +$0.0940]`, `p = 0.6973`)],
  [Counterfactual Sensitivity (`2:1 / 12:1 / 16.7:1`)], [`$0.1958 / $1.1748 / $1.6349`], [`$0.2369 / $1.1362 / $1.5589`],
)

#figure(
  image("../figures/v040_exp2_swe_patching.png", width: 98%),
  caption: [Real external Multi-SWE-bench Go autonomous patching (`N = 12`, `live_exp2_swe_patching.json`). Frozen KV persists across `200–275` tool turns (`89.8%–92.4%`, `0` spills) and local gating prevents all false-positive fast-path leaks (`0/12`), but miscalibrated S1 routing (`11/12` Simple) plus `0/12` solve rate causes `v0.4.0` routing to add overhead (`+3.51%` cost at `5:1`, `+16.79%` wire KiB, `2.46x` wall time).],
)

*Rigorous Systems Takeaway:* This negative result is as informative as our positive read-only hillclimb. First, `aevitern`'s frozen-KV architecture *holds up under real autonomous tool-calling loops* (`89.76%–92.43%` warm KV hit, `0` replica spills across `200–275` turns with live `go test` mutations), and Stage-A/B local gating prevented *100% of false-positive fast-path leaks (`0/12`)*. Second, however, *routing is not a free lunch*: because `jev-1.14` misclassified `11/12` hard multi-file SWE issues as `Simple` and neither `deepseek-v4.1-flash` nor `muse-ember-1.1` solved any of the 12 issues (`0/12` vs. `0/12`, `p = 1.0000`), Arm B paid Flash + S1 routing overhead on 11 tasks only to escalate `12/12` to Frontier anyway—adding `+3.51%` counterfactual cost (`5:1`, `p = 0.6973`), `+16.79%` wire `KiB`, and `2.46x` wall time (only turning slightly cheaper at extreme `12:1–16.7:1` ratios). Cost-optimal routing only pays off when S1 difficulty calibration and Flash solve rate are non-trivial.

= Offline Microbenchmarks, Formal Proofs & OS Chaos

== Synthetic Hot-Path Microbenchmarks (Linux x64 WSL2)
Using the counting-allocator harness (`cargo run --release --example hotpath_bench`), `aevitern v0.4.0` eliminates heap allocations across five core algorithmic hot paths—incremental prefix SHA-256 hashing (`728.6x`, `119 ns`, `0` allocs), MCP BM25 tool search (`458.0x`, `2.78 us`, `0` allocs; deferred schemas also cut 256-tool wire overhead by `99.62%`: `234 B` vs. `60,965 B`), OptChat context indexing (`181.7x`, `22.65 us`, `6` allocs), regex secret scrubbing (`4.7x`, `92.64 us`, `0` allocs), and SSE frame parsing (`2.8x`, `52.11 us`, `2` allocs) (Figure 6). Separately, dirty-flag skipping avoids redundant Ratatui frame redraws when terminal state is unchanged.

#figure(
  image("../figures/v040_hotpath_speedups.png", width: 96%),
  caption: [Offline / synthetic algorithmic and allocation hot-path microbenchmark speedups on Linux x64 WSL2 (`hotpath_linux_wsl2.json`, v0.4.0 vs. v0.1.0 baseline).],
)

== Formal Verification (TLA+ / TLC) & Dual-Platform OS Chaos
All *13 TLA+ specifications* (6 core specs in baseline + expanded bounds, 4 hardened specs, and 3 v0.3.0/v0.4.0 specs: `IncrementalPrefixCache`, `CompressedCasRoundTrip`, `TuiEpochLockstep`) passed exhaustive TLC checking across *19 runs* (`343,430` generated states, `98,895` distinct states, *`0` violations*). Table 5 summarizes dual-platform verification gates.

#table(
  columns: (1.5fr, 1.45fr, 1.45fr),
  table.header(repeat: true, [Verification Gate], [Windows MSVC], [Linux x64 WSL2]),
  [`cargo clippy --all-targets -D warnings`], [*PASS* (`0` warnings)], [*PASS* (`0` warnings)],
  [`cargo test --offline --workspace`], [*117/117 PASS*], [*118/118 PASS* (+1 Unix symlink test)],
  [`evitern chaos deadline`], [*PASS* (`394 ms`, `0` orphans, PowerShell tree)], [*PASS* (`84 ms`, `0` orphans, POSIX PGID)],
  [`evitern chaos window-freeze`], [*PASS* (`100.0%` prefix, `128` GCD)], [*PASS* (`100.0%` prefix, `128` GCD)],
  [`evitern chaos sigkill --iterations 50`], [*PASS* (`0` dupes, `0` corrupt, `3.58 s`)], [*PASS* (`0` dupes, `0` corrupt, `1.70 s`)],
  [Release Footprint & Static Judge], [`6,708` prod LoC (`<= 8,500`), `0` double locks], [`5,022,816 B` (`4.79 MiB`), `0` OpenSSL/SQLite dyn deps],
)

= Related Work

*KV-Cache Serving & Prompt Caching:* Modern inference engines achieve high throughput by paging and sharing KV-cache blocks across requests. vLLM introduced PagedAttention (Kwon et al., 2023) and Automatic Prefix Caching (vLLM Docs), hashing fixed-size KV blocks so requests sharing an identical token prefix reuse cached prefill states. SGLang generalized prefix reuse with RadixAttention (Zheng et al., 2024), maintaining a radix tree of KV prefixes across multi-turn and branching programs. Commercial APIs expose these mechanisms via explicit cache breakpoints (Anthropic Prompt Caching) or automatic prefix matching with routing keys (OpenAI Prompt Caching). `aevitern` is complementary to server-side engines: it enforces *client-side* prefix immutability, batch ingestion, single-socket affinity, and spill-aware throttling so coding agents actually realize the 10x–50x discounts these serving stacks offer.

*Coding-Agent Harnesses & Benchmarks:* Automated software engineering agents are commonly evaluated on real-world issue-resolution benchmarks such as SWE-bench (Jimenez et al., 2024) and multilingual Multi-SWE-bench (Zan et al., 2025). Prominent open harnesses—including SWE-agent (Yang et al., 2024), OpenHands (Wang et al., 2025), and Aider (Gauthier)—focus on agent-computer interfaces, sandboxed execution, and repo-map context selection, but typically allow dynamic prompt edits or staircase file reads that degrade KV-cache reuse. `aevitern` targets the orthogonal systems layer of deterministic prefix persistence, formal TLA+ state-machine verification, and single-binary Rust execution, evaluated across both read-only symbol audits (Sections 4.1–4.3) and real Multi-SWE-bench Go autonomous patching (Section 4.6).

= Conclusion

`aevitern v0.4.0` demonstrates that persistent *98.8%–99.8% warm KV-cache reuse*, *-49.41% counterfactual cost-per-success*, and *-52.16% wire-byte reductions* (relative to cached `v0.3.0` at matched `8/8` pass on read-only symbol audits) are achievable in a compact, auditable, model-agnostic Rust binary (`6,708` prod LoC, `4.79 MiB` stripped Linux x64) without sacrificing crash durability, sandbox isolation, or formal verification. Our Stage 2 experiments sharpen the engineering boundaries of the architecture: (1) our 48-trial negative-control TTL sweep proves causal idle eviction on `glm-5.3-flash` (`OFF = 0.0%` by `60 s`, rescued to `99.3%` across `4/4` windows by streaming `ON_stream` pings) while showing `TTL > 600 s` on the other three models; and (2) on `N = 12` real Multi-SWE-bench Go autonomous patching tasks, frozen KV persists across `200–275` tool turns (`89.8%–92.4%`, `0` spills) and local Stage-A/B gating eliminates false-positive fast-path leaks (`0/12`), but miscalibrated S1 routing (`11/12` Simple) paired with `0/12` free-tier solve rate adds overhead (`+3.51%` cost, `+16.79%` wire KiB, `2.46x` wall time). Future work will focus on calibrating S1 difficulty routing for multi-file issue resolution and evaluating stronger Frontier/Flash model pairs on SWE patching.

= References

#set par(hanging-indent: 1.4em, leading: 0.55em, spacing: 0.55em)
#set text(size: 8.8pt)

- Anthropic. *Prompt Caching — Anthropic Documentation*. `https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching`.
- Gauthier, P. *Aider: AI Pair Programming in Your Terminal*. `https://github.com/Aider-AI/aider`; `https://aider.chat/docs/`.
- Jimenez, C. E., Yang, J., Wettig, A., Yao, S., Pei, K., Press, O., and Narasimhan, K. (2024). *SWE-bench: Can Language Models Resolve Real-World GitHub Issues?* ICLR 2024. `arXiv:2310.06770`.
- Kwon, W., Li, Z., Zhuang, S., Sheng, Y., Zheng, L., Yu, C. H., Gonzalez, J. E., Zhang, H., and Stoica, I. (2023). *Efficient Memory Management for Large Language Model Serving with PagedAttention*. SOSP 2023. `arXiv:2309.06180`.
- OpenAI. *Prompt Caching — OpenAI API Documentation*. `https://platform.openai.com/docs/guides/prompt-caching`.
- vLLM Project. *Automatic Prefix Caching — vLLM Documentation*. `https://docs.vllm.ai/en/stable/features/automatic_prefix_caching.html`.
- Wang, X., Li, B., et al. (2025). *OpenHands: An Open Platform for AI Software Developers as Generalist Agents*. ICLR 2025. `arXiv:2407.16741`.
- Yang, J., Jimenez, C. E., Wettig, A., Lieret, K., Yao, S., Narasimhan, K., and Press, O. (2024). *SWE-agent: Agent-Computer Interfaces Enable Automated Software Engineering*. NeurIPS 2024 (Vol. 37). `arXiv:2405.15793`.
- Zan, D., Huang, Z., Liu, W., Chen, H., Zhang, L., Xin, S., Chen, L., Liu, Q., Zhong, X., Li, A., Liu, S., Xiao, Y., Chen, L., Zhang, Y., Su, J., Liu, T., Long, R., Shen, K., and Xiang, L. (2025). *Multi-SWE-bench: A Multilingual Benchmark for Issue Resolving*. NeurIPS 2025 (Datasets and Benchmarks Track). `arXiv:2504.02605`.
- Zheng, L., Yin, L., Xie, Z., Sun, C., Huang, J., Yu, C. H., Cao, S., Kozyrakis, C., Stoica, I., Gonzalez, J. E., Barrett, C., and Sheng, Y. (2024). *SGLang: Efficient Execution of Structured Language Model Programs*. NeurIPS 2024 (Vol. 37). `arXiv:2312.07104`.

#set par(hanging-indent: 0em, leading: 0.62em, spacing: 0.85em)
#set text(size: 9.8pt)

#heading(numbering: none)[Appendix A: Release-Engineering Hardening & Artifact Index]

Before tagging `v0.4.0`, the workspace (`evitern-core`, `evitern-runtime`, `evitern-cli`; `evitern-core` verified standalone at `67.8 KiB` compressed for crates.io) completed a 6-layer security audit (`docs/security-audit-v040.md`) and two adversarial pre-release bug-hunt passes:
- *Security Audit (`26/26` closed):* Remediated `2` Critical (`SEC-04` restricted `run_cmd` deletions & `.git` tampering; `SEC-05` child-process env secret exfiltration), `13` High (QuickJS IIFE lockdown & `Object.freeze`, console/file/batch/pipe/SSE/HTTP body OOM caps, Windows reserved device/ADS paths, HTTPS-only credentials, Stage-B prompt-injection delimiters, `release.yml` workflow injection), `8` Medium, and `3` Low findings (`rustsec/audit-check@v2`).
- *Two-Pass Pre-Release Bug Hunts (`39` total bugs fixed):* Closed `29` Pass-1 bugs (`BUG-C01..C08` [8], `BUG-R01..R10` [10], `BUG-U01..U11` [11], including `scripts/install.sh` newline check & tar member path fixes) and `10` Pass-2 bugs (`BUG2-C01..C05` [5], `BUG2-R01..R03` [3], `BUG2-U01..U02` [2], including `OptChatEngine` merged-leaf overwrite, URL port/IPv6 validation, `AdaptiveSwarmThrottle` serde clamping, non-finite sampling-param filtering, `git -c core.quotePath=false status -z` non-ASCII TOCTOU hashing, `System1Client` deadline-aware semaphore acquire, `release.yml` tag regex + `env:` isolation, and cross-platform `chaos deadline`).

#table(
  columns: (2.1fr, 2.3fr),
  table.header(repeat: true, [Artifact Path], [Contents]),
  [#codepath("results/v040/final/live_heavy_5model_gauntlet.json")], [Live 5-model compiled-Rust heavy gauntlet (~5.1M tokens, Phases 0–4)],
  [#codepath("results/v040/final/live_cost_per_success.json")], [Live 3-way end-to-end cost & wire-bytes hillclimb (8 tasks, 6 Rust files)],
  [#codepath("results/v030/kv_persist_ab/ab_live_*.json")], [Live head-to-head KV persistence A/B & keep-alive heartbeat across 4 models],
  [#codepath("results/v040/linux_wsl2/hotpath_linux_wsl2.json")], [Offline Linux x64 WSL2 counting-allocator hot-path microbenchmarks],
  [#codepath("results/v040/final/tlc_final.json")], [All 13 TLA+ specs / 19 TLC runs (`343,430` states, `0` violations)],
  [#codepath("docs/security-audit-v040.md")], [6-layer security audit (26 findings, all remediated & regression-tested)],
  [#codepath("results/v040/final/live_ttl_keepalive_sweep.json")], [48-trial negative-control keep-alive TTL sweep (4 models × 4 windows × 3 arms)],
  [#codepath("results/v040/final/live_exp2_swe_patching.json")], [Real external Multi-SWE-bench Go autonomous patching (`N = 12` paired, 24 runs)],
  [#codepath("scripts/plot_v040_paper_figures.py")], [Reproducible 300-DPI figure generator for Figures 1–6],
)
