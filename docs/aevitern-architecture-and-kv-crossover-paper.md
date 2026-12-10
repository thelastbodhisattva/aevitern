---
qualia: writeup
---

# aevitern: Prefix-Frozen KV Caching, Crash-Durable Execution, and the Solo-to-Asymmetric Cost Crossover in a Minimalist Rust Coding-Agent Harness

## Abstract

Coding-agent harnesses frequently forfeit prompt-prefix key-value (KV) cache reuse through mid-session system-prompt edits, risk duplicate side effects after process crashes, and incur unnecessary frontier-model spend when delegating small tasks. We present **aevitern** (`evitern`), a single-binary Rust terminal coding-agent harness (`8,105` non-blank production lines across three crates, zero `Mutex::lock` double-lock hazards, and zero hardcoded default models or providers) [[claim:C-5502618c2389]]. Its design rests on four architectural invariants: epoch-frozen prompt serialization (`[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]`) with trailing user-message notices for mid-window state changes [[claim:C-96bf603a7242]] [[claim:C-b2b5f26a664b]]; a single-commit SQLite write-ahead log (WAL) unifying tool-effect replay guards with BLAKE3 content-addressed file snapshots [[claim:C-ce2b761cd851]]; two-stage execution-backed verification that runs host tests deterministically before invoking an independent clean-context diff reviewer; and a `solo`-by-default four-tier orchestrator with opt-in 90/10 asymmetric routing (a frontier coordinator paired with parallel prefix-shared flash workers). Exhaustive TLC model checking across six TLA+ specifications (`12` bounded configurations, `219,068` generated states, `68,584` distinct states) produced zero invariant violations, and operating-system chaos testing confirmed zero duplicate non-idempotent side effects across `500` real `SIGKILL` crash cycles, `3 ms` grandchild process-tree deadline teardown with zero orphan PIDs, and `100.0%` byte-identical prefix preservation across mid-window tool, skill, role, and output-style mutations [[claim:C-a11e425f58f5]] [[claim:C-5502618c2389]]. In live wire-protocol probes against `subq-savant-1.4`, `deepseek-v4.1-flash`, and `minimax-m4`, `aevitern` achieved `99.91%` raw warm KV cache hit rate on `107K`-token seeded sessions, `99.28%` to `99.99%` KV efficiency relative to the corrected discrete theoretical ceiling, and `99.97%` warm KV hit across three parallel workers after a single cold prefill [[claim:C-a2a682dfa95b]]. On a zero-Docker anti-leak paired benchmark sweeping cold compact tasks (`2` files, `~0.5K` tokens) through large repositories (`12` files, `~74.4K` frozen prompt tokens), `solo` outperformed asymmetric delegation on cold compact tasks (`355.41` vs. `310.48` accepted tasks per USD; non-inferiority failed) [[claim:C-197aab18bd1c]]. Under warm prefix-shared KV caching (`97.6%` to `99.6%` worker KV hit), opt-in 90/10 asymmetric routing overtook `solo` on both ratio-of-totals cost efficiency and the pre-registered $$\varepsilon = 0.05$$ non-inferiority gate starting at `2` files / `~7.8K` tokens (`1.76x`), peaking at `8` files / `~60.7K` tokens (`2.98x`, `47.98` vs. `16.09` tasks/USD, `4/4` vs. `4/4`), and reaching `3.63x` (`42.78` vs. `11.79` tasks/USD, `4/4` vs. `4/4`, faster wall time) in a clean turn-1 replication on `12` files / `~74.4K` tokens, while exposing a compound per-module reliability risk at high fan-out (`95/96 = 98.96%` combined 12-file module pass rate) [[claim:C-64d9f2b88b31]] [[claim:C-88512557fe9c]].

---

## 1. Introduction

Production coding agents spend most of their dollar cost re-reading repository context across multi-turn editing loops. Modern inference engines reduce this repeated prefill cost by caching key-value (KV) attention tensors for exact token-prefix matches, often discounting cached input tokens by 10× to 50× relative to uncached prefill. Yet agent harnesses routinely destroy this reuse from within: recompiling a memory block inside the system prompt, mutating an inline Model Context Protocol (MCP) tool list mid-session, or rotating cache-routing keys after a miss invalidates every downstream cached token. At the same time, coding agents execute side-effectful shell commands and multi-file edits where an abrupt process termination (`SIGKILL` or deadline timeout) can leave partially committed edits, orphaned grandchild processes, or replayed non-idempotent tool calls.

A second tension governs multi-agent orchestration. Delegating edits to cheaper worker models can sharply reduce token spend, but only when coordinator overhead and worker error rates do not erode accepted engineering work per dollar. Without a deterministic test-execution gate, self-reviewing agents also approve broken patches; without empirical crossover measurements across repository scales, always-on coordinator-worker indirection penalizes routine single-file tasks.

This paper describes the design and empirical evaluation of **aevitern** (`evitern`), a minimalist single-binary Rust coding-agent harness built to answer three concrete questions:

1. **Prefix-frozen KV efficiency:** Can a unified epoch-frozen prompt envelope with online page-size detection sustain $$\ge 98\%$$ of the theoretical discrete KV-cache ceiling on live long-context (`> 50K`-token) and multi-worker fan-out workloads without sacrificing mid-session memory, tool, or output-style updates?
2. **Crash durability and verification soundness:** Can a single SQLite WAL transaction layer enforce zero duplicate non-idempotent side effects under abrupt `SIGKILL` crashes while an execution-backed two-stage verifier rejects `100%` of injected failing-test patches?
3. **Solo-to-asymmetric crossover:** At what exact repository size and prompt-prefix length does opt-in 90/10 asymmetric routing (frontier coordinator + parallel prefix-shared flash workers) overtake a strong warm-cached `solo` frontier baseline on both ratio-of-totals cost efficiency and strict quality non-inferiority ($$\varepsilon = 0.05$$)?

---

## 2. System Architecture and Design Invariants

`aevitern` is structured as a three-crate Rust workspace compiling to one native binary (`evitern`, `8,105` non-blank non-test production Rust lines across `22` files under an `8,500`-line hard cap, with workspace-wide `unsafe_code = "deny"` and strict clippy `unwrap_used`/`expect_used`/`panic` denial) [[claim:C-5502618c2389]]. `evitern-core` contains pure domain state machines and SQLite persistence; `evitern-runtime` implements async HTTP/2 transport, QuickJS sandboxed code execution, process-group isolation, two-stage verification, and zero-Docker evaluation primitives; `evitern-cli` provides the CLI, setup wizard, Ratatui terminal UI, live protocol probes, and chaos harnesses.

### 2.1 Four Resolved Architectural Tensions

Primary-source analysis of `26` open-source harnesses, technical reports, and specifications (`9` execution/durability substrates [[claim:C-394200f53492]] [[claim:C-a91478c73b49]] and `17` memory/efficiency sources [[claim:C-75d1393f8b1f]] [[claim:C-1e982b8a1600]], documented in `docs/ADR-001-reconciliation.md` [[claim:C-d7a4210ca7a6]]) surfaced four direct design conflicts that shaped `aevitern`:

1. **Persistent Memory vs. KV-Cache Prefix Invariance.** Post-turn memory-file recompilation in existing harnesses mutates the system prompt mid-session [[claim:C-393e930694c3]], invalidating every downstream KV cache block [[claim:C-96bf603a7242]]. In `aevitern`, every turn inside a *compaction epoch* (the span of turns between context compactions or session resets) serializes a frozen prefix in strict byte order: `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]`. Memory promotions, tombstones, and `/dream` consolidations append strictly as trailing user-message notices during the active epoch and swap into `frozen_memory_view` only at the next epoch boundary [[claim:C-96bf603a7242]] [[claim:C-9918dd2b2905]].
2. **Filesystem Snapshotting vs. Durable Execution.** Inspecting `layerfs` v2.0.0-rc.2 revealed that it opens an independent SQLite store with `synchronous = NORMAL`, `busy_timeout = 0`, and durable execution disabled, offering no power-loss guarantee and lacking per-worker `write_paths` allowlists or `ConflictPolicy` semantics [[claim:C-2f27d8678e8b]]. Running that daemon alongside a separate step ledger creates split-brain recovery hazards. `aevitern` therefore unifies BLAKE3 content-addressed file snapshots, read-before-write guards, fail-closed `write_paths` confinement, `ConflictPolicy::Refuse` compare-and-swap branch commits, and `pi-durable`-style tool-effect replay policies (re-executing an interrupted call only when both stored and current policies are `safe`, otherwise transitioning permanently to `uncertain` [[claim:C-96dd843921ed]]) inside a single SQLite WAL `DurableStepLedger` (`synchronous = FULL`, `busy_timeout = 5000`) [[claim:C-ce2b761cd851]].
3. **Optional MCP Tools vs. Inline Schema Holding Cost.** Declaring external MCP tool schemas inline costs roughly `285` prompt tokens per tool on every turn. Deferring schemas behind a window-frozen catalog and BM25 `tool_search` lowers holding cost to roughly `12` tokens per tool and reduces break-even invocation frequency by roughly `23x` without mutating the frozen tool list [[claim:C-bd65ecc92aba]] [[claim:C-b2b5f26a664b]]. `aevitern` exposes a single fixed QuickJS `codemode` tool schema to the model; host bindings (`tools.read_file`, `tools.write_file`, `tools.run_cmd`, `tools.search_tools`, `tools.compact_now`, `tools.zoom`) return structured `{ ok: true, data } | { ok: false, error }` envelopes without throwing, and console output flows over a lock-free `std::sync::mpsc` channel to maintain zero `Mutex::lock` double-lock risks.
4. **Native Reasoning Pass-Through vs. Display-Only Thinking Steps.** Display parsers such as `pi-thinking-steps` strip provider cryptographic signatures and redacted reasoning payloads [[claim:C-f41779e38cf9]], whereas logging raw chain-of-thought into conversation history triggers compaction safeguard refusals [[claim:C-0e922e04cfc9]]. `aevitern` splits reasoning into two planes: opaque `(provider, model)`-scoped wire pass-through (automatically stripped across model boundaries) and a read-only ANSI-sanitized TUI display plane, excluding raw thoughts from compacted `OptChat` history views [[claim:C-c5e5ac209887]].

### 2.2 Context Compaction, Prompt Contract, and Verification

Context growth is bounded by an **OptChat sawtooth engine** (`crates/evitern-core/src/optchat.rs`) that organizes archived turns into a binary summary tree scheduled by the Taelin due priority $$\text{due} = (T - \text{last}) / 2^\ell$$ (where $$T$$ is the total message index, $$\text{last}$$ is the final message index covered by a candidate pair, and $$\ell$$ is the tree level), triggers asynchronous background compaction at `0.6` of the context window, swaps views atomically at epoch boundaries, and preserves lossless access to archived messages via `tools.zoom({ id, n })`. Active task constraints persist outside summaries in an append-only `working_ledger` hard-capped at `<= 500` tokens.

The built-in `[system]` runtime contract (`crates/evitern-core/src/prompt.rs`) is authored in ~80% ASD-STE100 (Simplified Technical English: active voice, one term per concept, short sentences) at `238` words (`366` estimated tokens) with zero hardcoded model or provider names [[claim:C-5502618c2389]]. Internal machine-to-machine templates (`tools.spawn_subagents` workers, the Stage-B reviewer, and `working_ledger` schema guidance) always append a one-line ~80% STE formatting rule, while user-facing replies remain natural prose by default. Opting into STE user-facing replies via `evitern.toml` (`output_style = "ste80"`), `--output-style ste80`, or the Ratatui TUI `/ste [on|off]` command updates an explicit `OutputStyleEpochState` machine that queues a trailing user-message notice mid-window and folds into `[system]` only upon `/compact`, preserving `100.0%` byte-identical prefix hashes inside every epoch [[claim:C-5502618c2389]] [[claim:C-1340d956b944]].

Patch acceptance is governed by a **two-stage execution-backed verifier** (`crates/evitern-runtime/src/verifier.rs`). **Stage A** runs host compilation and tests deterministically at `$0.00` inference cost; any non-zero exit code, timeout, or cancellation immediately rejects the patch and prevents Stage B from running. **Stage B** runs only after Stage A exits `0`, assembling a clean-context review bundle strictly from stored SQLite (`working_ledger`) and `git diff HEAD` state (never builder prose) and parsing reviewer verdicts fail-closed.

### 2.3 Four-Tier Orchestration and Asymmetric 90/10 Routing

`aevitern` defaults to **Tier 1 (`solo`)** mode on single-task `K = 1` runs, avoiding coordinator indirection on small edits. Larger tasks can opt into **Tier 2** read-only parallel fan-out, **Tier 3** two-stage verification, or **Tier 4** disjoint write swarms (enforcing a strict depth-1 delegation cap, ancestor/descendant disjoint `write_paths`, and bounded `<= 4,000`-token worker reports). To prevent cold-prefill amplification when fanning out $$M$$ workers over a shared repository snapshot, a **single-flight prefix warmup** state machine (`WarmupState`) sends exactly one warmup request (`cold_prefill_calls == 1`) before releasing parallel workers on a staggered propagation schedule ($$1{,}200 + 200 \cdot i\text{ ms}$$).

---

## 3. Formal Verification and Operating-System Chaos Validation

Every stateful subsystem in `aevitern` was audited into explicit Rust enums with exhaustive transitions, independently audited under `rust-anything` discipline (surfacing `7` HIGH-severity defects across allowlist confinement, OptChat view pruning, Anthropic/reasoning plumbing, self-GCD locking, disjoint-path overlap detection, `Uncertain` effect replay refusal, and hidden reasoning-token subtraction, all remediated with regression tests [[claim:C-4f3bb20347a3]]), and verified through both exhaustive TLA+ model checking and real OS fault injection.

### 3.1 Exhaustive TLA+ / TLC Verification

Six TLA+ specifications modeling `aevitern`'s core invariants were checked using TLC (`tla2tools.jar`) across both baseline and expanded finite bounds (`12` runs total) [[claim:C-ec8a0ee8745e]] [[claim:C-51dc1ba03de4]]:

| Specification | Profile | Finite Bounds | Generated States | Distinct States | Depth | Violations |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `DurableStepLedger` | Baseline | `Calls={c1,c2}; MaxReplays=2; MaxWalCommits=5` | 1,754 | 789 | 9 | 0 |
| `DurableStepLedger` | Expanded | `Calls={c1,c2,c3}; MaxReplays=3; MaxWalCommits=7` | 165,254 | 50,571 | 13 | 0 |
| `OptChatSawtoothCache` | Baseline | `MaxTurns=4; Soft=2; High=4; Low=2; LedgerCap=2` | 549 | 240 | 18 | 0 |
| `OptChatSawtoothCache` | Expanded | `MaxTurns=7; Soft=3; High=6; Low=3; LedgerCap=3` | 6,805 | 2,700 | 31 | 0 |
| `SnapshotDreamSwap` | Baseline | `MaxEpoch=3; MaxEntries=3` | 487 | 282 | 12 | 0 |
| `SnapshotDreamSwap` | Expanded | `MaxEpoch=5; MaxEntries=6` | 7,567 | 3,132 | 21 | 0 |
| `StickyPoolGcd` | Baseline | `SlotCount=2; MaxEpoch=2; MaxSamples=5` | 2,817 | 924 | 12 | 0 |
| `StickyPoolGcd` | Expanded | `SlotCount=4; MaxEpoch=3; MaxSamples=8` | 28,099 | 7,857 | 19 | 0 |
| `WorkspaceOrchestration` | Baseline | `Workers={w1,w2}; Files={f1,f2}; MaxHead=2` | 207 | 103 | 9 | 0 |
| `WorkspaceOrchestration` | Expanded | `Workers={w1..w3}; Files={f1..f3}; MaxHead=3` | 5,067 | 1,868 | 15 | 0 |
| `TwoStageVerifierAndRoles` | Baseline | `MaxDepth=1; MaxAttempts=2` | 136 | 65 | 10 | 0 |
| `TwoStageVerifierAndRoles` | Expanded | `MaxDepth=1; MaxAttempts=5` | 331 | 155 | 17 | 0 |
| **Total (6 specs, 12 runs)** | — | — | **219,068** | **68,584** | — | **0** |

Table: Exhaustive TLC model-checking results across all six `aevitern` state-machine specifications. [live] [[claim:C-ec8a0ee8745e]]

### 3.2 Real Operating-System Chaos and Static Gates

The compiled release binary (`evitern`) passed all static and OS-level chaos checks [[claim:C-d3b7c1ed6ed5]] [[claim:C-a11e425f58f5]] [[claim:C-5502618c2389]]:

- **Static & Test Gate:** `cargo fmt --all -- --check` clean, `cargo clippy --offline --workspace --all-targets -- -D warnings` with `0` warnings, `34 / 34` unique unit and integration tests passing with `0` skips, `8,105` non-blank production Rust lines (`<= 8,500`), `0` `Mutex::lock` double-lock risks, `0` hardcoded models or secrets, and exactly `2` audited `#[expect(unsafe_code)]` Unix process-group calls (`setpgid` and `killpg`) [[claim:C-5502618c2389]].
- **SIGKILL Crash Durability (`evitern chaos sigkill --iterations 500`):** Across `500` real child-process `SIGKILL` terminations spanning pre-commit, mid-tool, and post-effect crash points, `aevitern` recorded `0` duplicate non-idempotent side effects, `0` SQLite `PRAGMA integrity_check` failures, and `0` reopened `prefix_sha256` mismatches [[claim:C-007d19d9da58]] [[claim:C-a11e425f58f5]].
- **Grandchild Process-Tree Deadline Teardown (`evitern chaos deadline`):** Triggering a hard deadline against a spawned shell with detached grandchildren tore down the entire process group in `3 ms` (below the `3,000 ms` limit) with `0` orphan PIDs and an intact atomic `solve.json` checkpoint [[claim:C-7255b99b1853]] [[claim:C-a11e425f58f5]].
- **Window-Freeze Prefix Replay (`evitern chaos window-freeze`):** Across `12` sequential turns injecting mid-window MCP tool additions, skill upserts, role rebindings, and `/ste` output-style toggles (`48` trailing notices emitted), `100.0%` of serialized wire prefixes remained byte-identical and `StickyKeyPool::prompt_cache_key()` remained invariant [[claim:C-5502618c2389]].

---

## 4. Live Wire-Protocol KV-Cache and Throughput Measurements

### 4.1 Metrics and Online Page-Size Detection

Evaluating KV-cache reuse strictly by raw `cached_tokens / prompt_tokens` conflates cold-start turn-0 prefill with avoidable mid-session invalidations. For a session of $$T$$ turns with prompt tokens $$P_t$$, provider-reported cached tokens $$C_t$$, and output tokens $$O_t$$, the **corrected discrete theoretical ceiling** accounts for every token present in the prior turn (both prompt and generated output) plus any turn-0 cached framing:

$$\text{Ceiling}_{\text{disc}} = \min\!\left(1,\;\frac{C_0 + \sum_{t=1}^{T-1} \min(P_{t-1} + O_{t-1},\, P_t)}{\sum_{t=0}^{T-1} P_t}\right)$$

We report both **raw warm KV hit rate** (cached fraction across warm turns) and **KV efficiency** $$(\sum_t C_t / \sum_t P_t) / \text{Ceiling}_{\text{disc}}$$. To adapt compaction boundaries to heterogeneous serving stacks without hardcoding provider page sizes, `GcdDetector` inspects positive cached-token observations above a `16`-token noise floor, evaluates known page granularities (`1088, 1024, 512, 256, 128, 64, 32, 16`) alongside pairwise greatest common divisors over distinct samples ($$a \neq b$$, excluding self-GCDs), and locks only when a candidate divides $$\ge 75\%$$ of observations and the last `4` consecutive turns without mid-epoch flapping.

For streaming throughput, `aevitern` separates **time to first token (TTFT)**, **strictly visible end-to-end wall tokens/sec** (subtracting `completion_tokens_details.reasoning_tokens` from total output tokens), and **sustained decode tokens/sec** (computed over streaming frames after discarding the initial `10%` warm-up frames and reported only when strictly visible output tokens reach $$\ge 1{,}000$$).

### 4.2 Live Endpoint Results

We executed live wire probes (`evitern probe`) against three production endpoints (`subq-savant-1.4`, `deepseek-v4.1-flash`, and `minimax-m4`) using runtime-supplied credentials passed solely via environment variables [[claim:C-acab7c836602]] [[claim:C-a2a682dfa95b]]:

| Live Probe | Model | $$P_0$$ Tokens | Raw Warm KV Hit | Discrete Ceiling | KV Efficiency | Online GCD Lock / Behavior |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| Seeded 50K+ KV (6 turns) | `subq-savant-1.4` | 107,557 | **99.91%** | 83.34% | **99.91%** | Locked `1024` (`107,520` cached/turn) |
| Seeded 50K+ KV (6 turns) | `deepseek-v4.1-flash` | 107,557 | **99.91%** | 83.34% | **99.91%** | Locked `1024` (`107,520` cached/turn) |
| Seeded 50K+ KV (6 turns) | `minimax-m4` | 104,218 | 83.35% (99.97% turns 1–5) | 83.36% | **99.99%** | Unlocked (`4`-tok RadixAttention `< 16` floor) |
| Cold-Start KV (6 turns) | `deepseek-v4.1-flash` | 11,307 | **99.26%** | 83.39% | **99.28%** | Locked `1024` (`11,264` → `11,392`) |
| Swarm Fan-Out (3 workers) | `deepseek-v4.1-flash` | 107,550 | **99.97%** | 100.00% | **99.97%** | `cold_prefill_calls = 1`; `107,520 / 107,557` all 3 |
| Swarm Fan-Out (3 workers) | `subq-savant-1.4` | 107,550 | **99.97%** | 100.00% | **99.97%** | `cold_prefill_calls = 1`; `107,520 / 107,557` all 3 |

Table: Live wire-protocol KV-cache and single-flight swarm fan-out measurements across three endpoints. [live] [[claim:C-acab7c836602]]

Every seeded and cold-start probe exceeded the `98.0%` KV-efficiency target (`99.28%` to `99.99%`) [[claim:C-b353c7199c19]] [[claim:C-4173e297d09e]] [[claim:C-a2a682dfa95b]], and both `3`-worker prefix-shared swarm fan-out probes achieved `99.97%` warm KV hit with `cold_prefill_calls = 1` [[claim:C-acab7c836602]]. On `minimax-m4`, cached token counts stepped by `28` to `32` tokens (`104,216 → 104,248 → 104,276 → 104,308 → 104,340`), revealing `4`-token prefix granularity below `GcdDetector`'s `16`-token noise floor; the detector remained `Unlocked` rather than falsely locking an aliased divisor [[claim:C-acab7c836602]]. Note that `minimax-m4`'s reported `83.35%` aggregate warm hit reflects turn 0 caching `184` framing tokens (causing turn 0 to be counted as a warm turn); across turns 1–5 alone, `minimax-m4` cached `521,388 / 521,540` tokens (`99.97%`).

On the sustained-decode throughput probe (`>= 1,000` visible tokens), `minimax-m4` produced `2,486` strictly visible tokens out of `2,906` total output tokens (`420` hidden reasoning tokens excluded) [[claim:C-4a4639e0bd9d]], cleanly separating **TTFT = `7,342.2 ms`** [[claim:C-d53e261165d1]], **Sustained Decode TPS = `61.56 tok/s`** [[claim:C-5df963a0e652]], and **End-to-End Wall TPS = `52.26 tok/s`** [[claim:C-743df41a8594]]. Live probes also surfaced three real-world protocol constraints: (1) `subq-savant-1.4` rejects non-unit `temperature` (requiring `--forbids-sampling-params`) and exhausted its `3,072`-token limit inside hidden reasoning (`visible_tokens = 0`), where `aevitern`'s visible-token guard refused to report a synthetic decode TPS; (2) the OpenCode gateway requires an `x-opencode-session` header and non-default `User-Agent`; and (3) the OpenCode System-1 decision endpoint (`jev-1.14`) uses an undocumented `@ai-sdk/typesafe-ai` request envelope that returned HTTP `400`/`422` on direct JSON probes, so `evitern probe --kind system1` was verified live on `deepseek-v4.1-flash` (`2,275 ms`, identifying exact bug indices `[7, 19]` among `24` grep lines).

---

## 5. Zero-Docker Anti-Leak Evaluation and the Solo vs. 90/10 Crossover

### 5.1 Bare-Metal Anti-Leak Methodology and Statistical Protocol

All coding benchmarks ran without containers (`docker_images_pulled == 0`). For every trial, the harness created a source Git repository containing a baseline commit plus a decoy future commit (`FUTURE_CANARY.txt`), exported the baseline cleanly via `git archive <base_sha> | tar -x`, and initialized a fresh single-commit repository with zero remotes and zero tags (`anti_leak_verified == true` verified automatically on every workspace). After model edits, test paths were reset (`git checkout -- tests/...` and untracked test cleanup), raw diffs were archived under `results/eval/patches/` and `results/crossover/patches/`, and final acceptance was adjudicated by the compiled `evitern verify` two-stage verifier.

To verify the verifier itself, we injected subtle broken patches across all `6` tasks of our initial Phase 3 suite: `evitern verify` rejected **`6 / 6` (`100%`) deterministically at Stage A (`stage_b_called == false`, `$0.00` spent, `verifier_false_approvals == 0`)** [[claim:C-8d4fed49c14b]].

We compare arms using three primary metrics computed from live provider pricing (`minimax-m4`: `$0.80/1M` uncached input, `$0.05/1M` cached input, `$3.10/1M` output; `deepseek-v4.1-flash`: `$0.15/1M` uncached input, `$0.003/1M` cached input, `$0.60/1M` output):

1. **Ratio-of-totals cost efficiency:** $$\eta_{\text{cost}} = W / C_{\text{cost}}$$ (accepted tasks per USD), where failing trials contribute `0` to accepted work $$W$$ and `100%` of their spend to total cost $$C_{\text{cost}}$$.
2. **Pre-registered non-inferiority gate ($$\varepsilon = 0.05$$):** Given paired task outcomes $$q_i^{\text{asym}}, q_i^{\text{solo}} \in \{0, 1\}$$ and $$\Delta Q = \frac{1}{n}\sum_i (q_i^{\text{asym}} - q_i^{\text{solo}})$$, asymmetric routing passes non-inferiority if the lower bound of its `10,000`-resample paired bootstrap `95%` confidence interval satisfies $$\text{CI}_{95,\text{low}} \ge -0.05$$ (reported alongside exact sign-flip permutation $$p$$ and exact Wilcoxon signed-rank $$p$$).
3. **Freehand Appendix H wall-time decomposition:** $$T_{\text{net}} = T_{\text{llm}} + T_{\text{exec}}$$, where $$T_{\text{llm}}$$ is the union of overlapping API request timestamp intervals across concurrent workers (avoiding double-counting concurrent calls [[claim:C-748b6686dbb9]]) and $$T_{\text{exec}} = T_{\text{net}} - T_{\text{llm}}$$.

### 5.2 Paired Arm Design Across Five Repository-Scale Regimes

We evaluated two symmetric arms across `5` regimes spanning `2` to `12` disjoint Python algorithmic modules (covering ledger recovery, discrete KV ceilings, distinct-pair GCD detection, OptChat due/pruning, path allowlists, disjoint swarms, window-freeze registries, interval unions, ratio-of-totals efficiency, secret scrubbing, and bounded report truncation) and `~0.5K` to `~74.4K` frozen repository tokens:

- **Arm A (`solo_minimax_m4`):** `minimax-m4` operating inside a single warm KV-cached session (`2` modules per turn, `max_tokens = 4096`), followed by `evitern verify` and up to `1` targeted Stage-A repair turn inside the same cached session if tests fail.
- **Arm B (`asymmetric_90_10`):** `minimax-m4` as Coordinator receiving only the compact file manifest (`max_tokens = 800`), followed by a single-flight prefix warmup on `deepseek-v4.1-flash` (`cold_prefill_calls == 1`) over the immutable repository snapshot, parallel staggered `deepseek-v4.1-flash` workers (`1` module per worker, `max_workers <= 8`, `max_tokens = 4096`, `1,200 + 200*i` ms stagger), and the same `1`-repair Stage-A budget routed as a compact coordinator escalation strictly over failing module(s).

### 5.3 Crossover Curve Results

Figure 1 and the table below summarize all `22` paired tasks (`6` cold compact tasks from Phase 3 plus `16` warm-cached tasks across `4` controlled strata `S1`–`S4`, totaling `44` live agent runs) [[claim:C-bb30bb44dd4b]] [[claim:C-ae3dd5d79563]] [[claim:C-64d9f2b88b31]].

[[figure:C-7290786d5859]]

Figure: Cost-efficiency ratio ($$\eta_{\text{asym}} / \eta_{\text{solo}}$$, left panel, with horizontal `1.0x` parity line and hatched red bars denoting failed $$\varepsilon = 0.05$$ non-inferiority gates) and Freehand Appendix H mean net wall time $$T_{\text{net}}$$ with parallel worker warm KV hit rates (right panel) across repository scales. The leftmost `2f / ~0.5K` bar is from the Phase 3 cold compact suite (`N = 6`); the four warm-cached strata (`2f / ~8K` through `12f / ~74K`, `N = 4` each) use single-flight prefix warmup (`cold_prefill_calls = 1`).

| Regime / Stratum | Files | Frozen $$P_0$$ | Solo Pass / $$\eta_{\text{cost}}$$ | Asym 90/10 Pass / $$\eta_{\text{cost}}$$ | $$\eta_{\text{asym}} / \eta_{\text{solo}}$$ | Worker Warm KV | Worker Tok Share | Mean $$T_{\text{net}}$$ (Solo / Asym) | $$\varepsilon = 0.05$$ NI Gate |
| --- | ---: | ---: | --- | --- | ---: | ---: | ---: | --- | --- |
| Phase 3 Cold Compact (`N=6`) | 2 | ~0.5K | 100% (6/6) / **355.41** | 83.3% (5/6) / 310.48 | **0.87×** | N/A (cold) | 90.41% | 11.7 s / 22.4 s | **FAIL** ($$\Delta Q=-0.167$$, CI $$[-0.50,0]$$) |
| `S1_2f_8k` (`N=4`) | 2 | 7,843 | 100% (4/4) / 130.57 | **100% (4/4) / 229.98** | **1.76×** | **97.60%** | 95.46% | 7.0 s / 15.8 s | **PASS** ($$\Delta Q=0.00$$, CI $$[0,0]$$) |
| `S2_4f_22k` (`N=4`) | 4 | 23,276 | 100% (4/4) / 45.36 | **100% (4/4) / 115.56** | **2.55×** | **98.86%** | 98.91% | 15.3 s / 26.3 s | **PASS** ($$\Delta Q=0.00$$, CI $$[0,0]$$) |
| `S3_8f_56k` (`N=4`) | 8 | 60,671 | 100% (4/4) / 16.09 | **100% (4/4) / 47.98** | **2.98×** | **99.55%** | 99.60% | 34.1 s / 46.3 s | **PASS** ($$\Delta Q=0.00$$, CI $$[0,0]$$) |
| `S4_12f_68k` 1-Repair (`N=4`) | 12 | 74,357 | 100% (4/4) / 11.79 | 75.0% (3/4) / **26.54** | **2.25×** | **99.64%** | 99.68% | 40.2 s / 57.4 s | **FAIL** ($$\Delta Q=-0.25$$, CI $$[-0.75,0]$$) |
| Pooled `S3+S4` 1-Repair (`N=8`) | 8–12 | 67,514 | 100% (8/8) / 13.61 | 87.5% (7/8) / **35.64** | **2.62×** | **99.60%** | 99.65% | 37.1 s / 51.9 s | **FAIL** ($$\Delta Q=-0.125$$, CI $$[-0.375,0]$$) |

Table: Paired zero-Docker anti-leak benchmark results comparing `solo` (`minimax-m4`) and `asymmetric_90_10` across cold compact and warm-cached repository strata. [live] [[claim:C-ae3dd5d79563]]

Two empirical mechanisms emerge from this curve:

1. **Frozen prefix length triggers the lower crossover.** On small cold-context tasks (`~0.5K` tokens), coordinator handoff cost and duplicate file reads left asymmetric routing below parity (`0.87x` $$\eta_{\text{cost}}$$, `83.3%` vs. `100%` pass rate) [[claim:C-197aab18bd1c]]. Once a frozen repository snapshot reached **`~7.8K` tokens** (`S1`, `2` files [[claim:C-d3cb980f2a8d]]) under single-flight warmup (`cold_prefill_calls == 1`), `deepseek-v4.1-flash`'s 50× cached-input discount (`$0.003/1M` vs. `minimax-m4`'s `$0.80/1M` cold / `$0.05/1M` cached) drove asymmetric routing past `solo` on both $$\eta_{\text{cost}}$$ and $$\varepsilon = 0.05$$ non-inferiority (`1.76x` at `S1`, `2.55x` at `S2`, and `2.98x` at `S3` with `99.55%` worker warm KV hit) [[claim:C-64d9f2b88b31]].
2. **Compound per-module error scaling ($$p^K$$) at high fan-out.** Forensics on the sole failing `S4` 1-repair trial (`S4_12f_68k_v1`) showed that `11` of `12` modules passed; the single failure occurred in `pkg/m03_gcd_detector.py` (`47/48 = 97.9%` module pass rate across `S4`). Under an all-modules-must-pass gate, even a `2%` per-module residual error compounds across `K = 12` files into $$1 - 0.98^{12} \approx 21.5\%$$ task-level failure probability, failing strict task-level non-inferiority despite `2.25x` (`S4`) and `2.62x` (pooled `S3+S4`) higher $$\eta_{\text{cost}}$$ [[claim:C-64d9f2b88b31]].

### 5.4 Controlled S4 (12-File) Replication with 2-Repair Escalation

To test whether raising the targeted frontier-coordinator repair budget from `1` to `2` rounds resolves the `12`-file reliability boundary, we ran a fresh controlled 4-task `S4_12f_68k` replication (`S4_12f_68k_v0..v3`) under the same anti-leak harness and paired `solo` baseline [[claim:C-244c63a0a56c]]:

| S4 Arm (`12` Files, `~74.4K` Tokens) | Pass Rate | Total Cost | $$\eta_{\text{cost}}$$ (tasks/$) | $$\eta / \eta_{\text{solo}}$$ | Warm KV Hit | Mean $$T_{\text{net}}$$ | $$\varepsilon = 0.05$$ NI Gate |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `S4` Solo (`minimax-m4`) | 100% (4/4) | $0.3393 | 11.79 | 1.00× | 99.22% | 40.2 s | Baseline |
| `S4` Asymmetric (1-repair run) | 75% (3/4) | $0.1131 | 26.54 | 2.25× | 99.64% | 57.4 s | FAIL ($$\Delta Q=-0.25$$) |
| `S4` Asymmetric (2-repair replication) | **100% (4/4)** | **$0.0935** | **42.78** | **3.63×** | **99.64%** | **36.3 s** | **PASS** ($$\Delta Q=0.00$$, CI $$[0,0]$$) |
| Pooled `S3+S4` (`>=8f, 50K+`, 2-repair S4) | **100% (8/8)** | **$0.1769** vs. $0.5880 | **45.23** vs. 13.61 | **3.32×** | **99.60%** | 41.3 s vs. 37.1 s | **PASS** ($$\Delta Q=0.00$$, CI $$[0,0]$$) |

Table: Controlled comparison on `S4_12f_68k` (`12` files, `~74.4K` tokens) and pooled large-repo strata (`S3+S4`, `N = 8`). [live] [[claim:C-244c63a0a56c]]

In this replication, all four `S4` tasks (`48 / 48` modules) passed on turn 1 (`repairs = 0`), beating `solo` simultaneously on cost efficiency (**3.63×**, `42.78` vs. `11.79` tasks/USD [[claim:C-a08da01c13ea]]), wall time (`36.3 s` vs. `40.2 s` per task), and $$\varepsilon = 0.05$$ non-inferiority (`S4` [[claim:C-fd55024ac661]] and pooled `S3+S4` [[claim:C-770c60eb4e8d]]). Because turn-2 repair was never invoked, this replication does **not** directly establish repair-round-2 efficacy; instead, pooling both `S4` runs (`95 / 96 = 98.96%` module pass rate across `8` twelve-file tasks) shows that the earlier `m03_gcd_detector.py` miss reflects low-probability stochastic variance that nevertheless matters at high fan-out [[claim:C-88512557fe9c]].

---

## 6. Discussion, Limitations, and Scope

The combined evidence sharpens how coding-agent harnesses should schedule heterogeneous models:

- **Keep `solo` as the default for compact cold tasks.** Below `~8K` frozen prompt tokens, coordination and duplicated prompt framing erode both quality and $$\eta_{\text{cost}}$$ [[claim:C-197aab18bd1c]].
- **Enable prefix-shared 90/10 asymmetric routing on large warm-cached repositories.** Once single-flight warmup amortizes a `>= 8K`–`74K`-token prefix across parallel flash workers at `97.6%`–`99.6%` KV hit, asymmetric routing delivers `1.76x` to `3.63x` higher accepted work per dollar while matching `solo` wall time on zero-repair runs [[claim:C-64d9f2b88b31]] [[claim:C-88512557fe9c]].
- **Account for $$p^K$$ reliability scaling and repair latency.** On runs that trigger a repair turn, serial Stage-A escalation pushes aggregate asymmetric wall time above warm-cached `solo` (`46.3 s` vs. `34.1 s` on `S3`; `57.4 s` vs. `40.2 s` on `S4` 1-repair) [[claim:C-ae3dd5d79563]], and small per-module error rates compound across `>= 12` independent modules.

**Limitations.** Four boundaries delimit these conclusions: (1) per-stratum sample sizes (`N = 4`, pooled `N = 8`) yield wide discrete bootstrap steps, where a single task failure moves $$\Delta Q$$ by `-0.25` (stratum) or `-0.125` (pooled); (2) our crossover benchmark uses deterministic multi-module Python repositories with realistic frozen architecture code rather than external SWE-bench repositories with coupled cross-file refactors; (3) the fresh `S4` replication passed `4/4` on turn 1, leaving repair-round-2 recovery efficacy on hard algorithmic edge cases untested directly [[claim:C-88512557fe9c]]; and (4) live wire probes verified OpenAI-compatible endpoints (`subq-savant-1.4`, `deepseek-v4.1-flash`, `minimax-m4`), whereas the implemented Anthropic Messages transport (`cache_control` breakpoints and `thinking` round-trip) remains verified only by unit tests pending a live Anthropic key.

---

## 7. Conclusion

`aevitern` demonstrates that a minimalist single-binary Rust coding-agent harness (`8,105` production lines) can simultaneously deliver formally verified crash durability (`6/6` TLA+ specs with `0` TLC violations; `500` `SIGKILL` cycles with `0` duplicate effects), deterministic zero-false-approval Stage-A/B verification, and `99.28%`–`99.99%` live KV-cache efficiency [[claim:C-a11e425f58f5]] [[claim:C-a2a682dfa95b]] [[claim:C-5502618c2389]]. Paired zero-Docker benchmarks establish that `solo` remains optimal for compact cold-context tasks (`0.87x` asymmetric ratio), whereas warm prefix-shared 90/10 asymmetric routing overtakes `solo` starting at `~7.8K` frozen prompt tokens (`1.76x`) and scales to `2.98x`–`3.63x` higher accepted work per dollar on `8`–`12`-file `50K+`-token repositories, subject to managing compound $$p^K$$ module error variance at high fan-out [[claim:C-64d9f2b88b31]] [[claim:C-88512557fe9c]].
