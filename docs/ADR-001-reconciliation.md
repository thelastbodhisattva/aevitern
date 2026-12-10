# ADR-001: Primary-Source Dissection & Architectural Conflict Reconciliation

- **Status:** Accepted (Phase 0 Gate)
- **Project:** `aevitern` (CLI binary: `evitern`)
- **Engineering Discipline:** `rust-anything` (spec-first ground truth, zero silent defaults, deterministic ordered serialization, zero unguarded `unsafe`/`unwrap`/`todo!`, `#[expect]` lints, external-judge gating, `<= 8,500` non-blank non-test Rust LoC)

---

## 1. Primary-Source Access & Verification Audit (26 / 26 Reachable, 0 Blocked)

Every primary source specified for Phase 0 was fetched or cloned directly without fabrication. One source-content discrepancy (`arxiv.org/html/2612.05288`) is flagged explicitly below.

| # | Domain | URL | Status | Verified Local Artifact / Primary Finding |
|---|---|---|---|---|
| 1 | Codemode | `https://docs.pi.dev/latest/codemode` | OK (200) | QuickJS async sandbox, `tools.*`, `searchTools` BM25 + TS signatures, `models.classify` (4-way cap), 256 MB VM cap |
| 2 | Codemode | `https://www.philschmid.de/code-mode` | OK (200) | Single `exec(code)` over typed `declare namespace tools`, warns Node `vm` is unsafe vs QuickJS |
| 3 | Codemode | `https://tanstack.com/ai/latest/docs/harness/code-mode` | OK (200) | QuickJS/V8 drivers, lazy discovery, retained coding-tool replay, interrupted edits never auto-retried |
| 4 | Durability | `https://github.com/earendil-works/pi` (`packages/durable`) | OK (cloned) | `sources/repos/pi`: single-tx SQLite commit, `ToolTask` v4 pre-execution intent, rerun only if stored AND current `replay == "safe"` |
| 5 | Compaction | `https://gist.github.com/VictorTaelin/91837951a5ce5b38f341ec1ba1df6449` | OK (200) | `sources/uniichat-optchat-gist.md`: UTF-8 byte binary tree (`<= 512 B`), `due = (T - last) / 2^l`, 64–128 KB sawtooth, thoughts excluded from log |
| 6 | Filesystem | `https://github.com/Ephemeral-AI-Lab/layerfs` | OK (cloned) | `sources/repos/layerfs` v2.0.0-rc.2: BLAKE3 `LFSO` CAS, separate SQLite `WAL` + `synchronous=NORMAL` + `busy_timeout=0`, `Durable` disabled, no `ConflictPolicy` or `write_paths` |
| 7 | Filesystem (?) | `https://arxiv.org/html/2612.05288` | OK (200) — **Topic mismatch** | Paper is *Perdura: The Model Decides, the Runtime Keeps State* (CodeAct runtime harness, NOT LayerFS). Contributed read-before-write guard & `uncertain` no-retry ledger semantics |
| 8 | TUI | `https://ratatui.rs/installation/` | OK (200) | `ratatui = "0.30.2"` (MSRV 1.88), default `crossterm = "0.29"` (must align major version) |
| 9 | Thinking Steps | `https://github.com/rustytensor/pi-thinking-steps` | OK (cloned) | `sources/repos/pi-thinking-steps` v1.3.40: read-only parser (`DerivedThinkingStep`, 8 roles, ANSI strip), excludes signatures & redacted payloads |
| 10 | Memory | `https://hatchery.build/blog/the-bitter-lesson-for-agent-memory` | OK (200) | Immutable L2 log + SQL/FTS5 beats ingest-time compression; L0/L1/L2 hierarchy; wiki helps smaller models more than frontier |
| 11 | Memory | `https://www.letta.com/blog/is-search-all-you-need/` | OK (200) | Dreaming yields up to 1.4x quality and 1.5x lower cost vs search-only at low reasoning effort |
| 12 | Memory | `https://www.frontiermemory.com/blog/v1/` | OK (200) | 15 memory-dependent tasks, 665 trajectories; always-in-context imperative rules steer search timing |
| 13 | Memory | `https://www.letta.com/blog/context-repositories/` | OK (200) | Git-backed progressive-disclosure memory trees + concurrent worktree dreaming |
| 14 | Memory | `https://docs.letta.com/concepts/memfs` | OK (200) | Root pinned files + subdirectory progressive disclosure; tree size limits |
| 15 | Memory | `https://docs.letta.com/configuration/memory` | OK (200) | `/init`, `/remember`, `/doctor` (15–25 focused files), `/sleeptime` compaction-triggered reflection |
| 16 | Harness | `https://jaz-lang.ai/blog/harness-as-a-language/` | OK (200) | Append-only code-mode REPL preserves prefix cache while letting scripts filter/summarize |
| 17 | Repo | `https://github.com/letta-ai/letta-code` | OK (cloned) | `sources/repos/letta-code`: `memory-post-turn-sync.ts` calls `recompileAgentSystemPrompt` (KV bust hazard) |
| 18 | Repo | `https://github.com/uranid/mnem` | OK (cloned) | `sources/repos/mnem`: Rust content-addressed CID nodes, commits, `tombstone` soft-deletes, budget-transparent retrieval |
| 19 | Repo & Paper | `https://github.com/MiniMax-AI/minimax-code` | OK (cloned) | `sources/repos/minimax-code` + 53p Technical Report: ratio-of-totals $\eta$, Tool Search (285->12 tok), PTC no-throw errors, Prefix Freeze (-95.9% uncached), async `0.6 L_max` + `working_ledger` (BEAM 0.65 vs 0.47), 90/10 pairing |
| 20 | ArXiv PDF | `https://arxiv.org/pdf/2504.13171` | OK (200) | `sources/pdfs/2504.13171.pdf` (*Sleep-Time Compute*): offline $S(c) \to c'$ cuts test-time compute ~5x |
| 21 | ArXiv PDF | `https://arxiv.org/pdf/2612.02442` | OK (200) | `sources/pdfs/2612.02442.pdf` (*Freehand*): Crutch-to-Cage (+11.0 pp DiD), model-set `timeout_s`, 1-line resource footer, Appendix H interval-union $T_{\text{llm}}$ |
| 22 | ArXiv PDF | `https://arxiv.org/pdf/2612.06276` | OK (200) | `sources/pdfs/2612.06276.pdf` (*Ark*): sparse high-value KV retention + decayed bulk state |
| 23 | ArXiv PDF | `https://arxiv.org/pdf/2603.22325` | OK (200) | `sources/pdfs/2603.22325.pdf` (*HAM*): error-gated KV scratchpad + compressed state |
| 24 | X Post | `https://x.com/arjunkmrm/status/2128825445588308271` | OK (200) | Immutable event logs + incremental view materialization + provenance-based ACLs |
| 25 | X Post | `https://x.com/Saboo_Shubham_/status/2129267062908555589` | OK (200) | Prefix cache cliff (20x cost delta on 50K prompt when mid-session system/memory files mutate) |
| 26 | X Article | `https://x.com/Letta_AI/status/2117548210315207137/` | OK (200) | Imperative memory rules (`task.md`, `user.md`, `environment.md`), cross-model transferability |

---

## 2. Resolution of the Four Core Architectural Tensions

### Tension 1: Memory (MemFS / Context Repositories / Self-Improving Memory) vs. KV-Cache Prefix Invariance
- **Conflict:** `letta-code`'s `memory-post-turn-sync.ts` triggers `recompileAgentSystemPrompt` whenever pinned root memory files (`MEMORY.md`, `persona.md`) or the MemFS tree change. On a 150K-token history, mutating even one byte in the early system prompt invalidates the entire downstream KV cache (~120K weighted token penalty at $\alpha_c = 0.2$; 20x per-turn cost jump). Conversely, never updating memory loses cross-session learning and `/dream` consolidation.
- **Resolution:**
  1. **Strict Epoch-Frozen Prefix Wire Layout:** Requests serialize byte-deterministically via ordered maps (`BTreeMap`/`IndexMap`) as:
     `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]`
     anchored by an immutable `prompt_cache_key = hash(session_id, prefix_epoch_hash)` even when `slot_count > 1`.
  2. **Append-Only Provenance Store (`memory_entries`):** All long-term memories live in SQLite WAL with zero hard `DELETE` (`memory_promote`, `memory_tombstone`, `memory_supersede`), optionally exported to a git-versioned MemFS directory on demand.
  3. **Zero Mid-Window Prefix Mutation:** `[frozen_memory_view]` is snapshotted strictly at session start or compaction epoch boundary (`epoch_id` increment). Cooldown-gated `/dream` reflection runs asynchronously between epochs/idle boundaries and stages a `PendingSnapshot` that activates **only** at the next epoch boundary. Any urgent mid-window memory promotion/tombstone or `working_ledger` update is emitted strictly as a **trailing user-message notice** (100% byte-identical prefix, 0 mid-window KV misses).
  4. **Lossless On-Demand Recall + Compaction-Persistent `working_ledger`:** Deep episodic logs and MemFS subdirectories are pull-only via `tools.zoom({ id, n })` / `tools.memory_search`. Active constraints/corrections/open questions persist in `working_ledger` (`<= 500` tokens, append-only with `supersedes_id`/`closed_reason`, zero hard `DELETE`), rendered verbatim outside OptChat summaries at every epoch header and worker brief.

### Tension 2: `LayerFS` vs. `pi-durable` (`DurableStepLedger`)
- **Conflict:** Primary-source inspection of `layerfs` v2.0.0-rc.2 revealed three hard incompatibilities with `pi-durable`:
  1. **Split-brain & disabled durability:** `layerfs` uses a separate SQLite store hardcoded to `WAL` + `synchronous=NORMAL` + `busy_timeout=0`, explicitly disabling `Durable` (`no power-loss guarantee is claimed`), plus a disposable per-workspace SQLite overlay and an external FUSE/NFS daemon (`fusermount3`). Coordinating `layerfs` commits with `pi-durable`'s SQLite ledger cannot be atomic across two DBs + daemon RPCs.
  2. **Double-lock & busy-refusal hazard:** Combining `layerfs`'s `flock`/`publish_lane` (`busy_timeout=0`) with `pi-durable`'s commit serialization risks lock inversion and spurious `Busy`/`Unknown` failures.
  3. **Missing primitives:** Neither `ConflictPolicy` nor `write_paths` exists anywhere in `layerfs` v2.0.0-rc.2.
- **Resolution:**
  1. **Single-Database Atomic WAL Boundary:** Do **not** run a separate LayerFS SQLite store or FUSE daemon. Unify `pi-durable` and a pure-Rust LayerFS CAS substrate inside **`aevitern`'s single SQLite WAL database** (`journal_mode=WAL`, `synchronous=FULL`, `busy_timeout=5000`, single writer transaction boundary, zero nested mutexes).
  2. **Unified Transaction Scope:** Admission (`request_id` idempotency), append-only transcript entries, explicit task-phase transitions, `ToolEffect` settlement (`Pending -> Running -> Succeeded | Failed | Uncertain`), `working_ledger` appends, and `LayerFS` BLAKE3 content-addressed snapshots/branch head advances commit in **one SQLite WAL transaction**.
  3. **Host-Enforced Bare-Metal Confinement:** Implement `LayerFsStore` with BLAKE3 CAS blobs, Perdura's **read-before-write guard**, `write_paths` allowlist checks, `ConflictPolicy::Refuse` compare-and-set branch-head guards, and `SecretScrubber` (regex + high-entropy redaction) directly in the host runtime. On recovery from `SIGKILL`, `ToolEffect::Running` transitions to `Uncertain` unless **both** stored and current policy mark `replay_safe == true` (`pi-durable` v4 rule).

### Tension 3: Optional MCP Servers vs. Prefix Holding Cost ($h_c$)
- **Conflict:** MiniMax Section 3.2/5.3 proves inline MCP schemas cost ~285 tokens/tool (46K tokens for 162 tools), inflating every turn's prefix cost $N \cdot \alpha_c h_c$ and requiring ~1/18 request reuse to break even. Meanwhile, dynamically injecting or removing MCP tools mid-session destroys downstream KV cache prefixes.
- **Resolution:**
  1. **Minimal Static Core + QuickJS Codemode:** Expose ONE fixed immutable QuickJS `codemode` tool schema (plus minimal native hooks where needed) with MiniMax PTC no-throw envelopes `{ ok: true, data } | { ok: false, error: { code, message, detail? } }` and compact TypeScript signatures via `searchTools`.
  2. **Automatic Threshold-Gated Deferral:** Keep core tools inline; defer all MCP tool schemas automatically once count `> 64` OR estimated schema tokens `> min(27_500, 0.15 * context_window)`.
  3. **Window-Frozen BM25 Tool Search + Server Catalog:** Freeze `[tools][system][catalog]` (server-grouped catalog `<= 2,000` tokens; skill descriptions `<= min(2% window, 5,000)` tokens ranked by 30-day usage decay) for the entire compaction window. Provide client-side BM25 `tool_search` and host-gated `mcp_invoke` with **zero legacy argument-coercion shims**. Mid-window MCP/skill/role mutations emit strictly as trailing user-message notices (`100%` byte-identical prefix).

### Tension 4: `pi-thinking-steps` vs. Native Reasoning Effort (`low | medium | high | xhigh | max`)
- **Conflict:** `pi-thinking-steps` is a read-only TUI parser that strips provider cryptographic signatures and redacted reasoning payloads, while UniiChat proved that logging/summarizing raw thoughts into `<chat>` triggers compaction safeguard refusals. Conversely, native reasoning models require opaque/encrypted reasoning pass-through within the same `(provider, model)` and strict provider protocol guards (forbidding `temperature`/`top_p` on certain models, forbidding `thinking: disabled` or `reasoning_effort: none` on always-on adaptive models, and requiring explicit `reasoning_effort` where omission defaults to `max`).
- **Resolution:**
  1. **Strict Two-Plane Split:**
     - **Wire/WAL Plane:** Persist opaque/encrypted reasoning blocks tagged by `(provider, model)` strictly for same-model turn continuation; strip automatically across any `(provider, model)` transition (e.g., 90/10 Coordinator <-> Worker handoffs); **never** include raw thoughts in OptChat `<chat>` views or compaction inputs.
     - **TUI Presentation Plane:** Implement `pi-thinking-steps`'s deterministic parser (`DerivedThinkingStep`, 8 semantic roles, ANSI/control sanitization, `Collapsed | Summary | Expanded`, honest `Waiting` / `Redacted` / `NoThinkingSupplied` states) as a pure read-only view over streaming reasoning deltas, with lightweight structured step cues enabled *only* for non-reasoning models.
  2. **Provider Protocol Guard Table:** Enforce per-model capability guards deterministically before wire serialization (omit disallowed sampling params, guard adaptive-thinking constraints, cap completion auto-bump retries at `min(max_output_tokens, 16_384)`).

---

## 3. Minimalist Cargo Workspace Blueprint (`<= 8,500` Non-Blank Non-Test LoC)

Single binary **`evitern`** built from a 3-crate workspace with zero unnecessary crates, zero hardcoded default models/providers, and zero nested mutex locks:

1. **`crates/evitern-core`** (~3,000–3,600 LoC) — Pure deterministic domain, state machines, and SQLite WAL substrate:
   - `error.rs`, `config.rs`, `scrubber.rs`, `ledger.rs` (SQLite WAL `DurableStepLedger` + `LayerFsStore` BLAKE3 CAS + `working_ledger` + `memory_entries`), `kv_cache.rs` (byte-deterministic serializer, immutable `prompt_cache_key`, corrected discrete KV ceiling, supermajority GCD detector, throughput separator), `optchat.rs` (binary summary tree, `due = (T - last) / 2^l`, async `0.6 L_max` compaction, `compact_now`, `zoom`), `mcp.rs` (window-frozen BM25 Tool Search + catalog + trailing notices), `thinking.rs` (two-plane reasoning pass-through + `pi-thinking-steps` parser + protocol guards), `orchestrator.rs` (4-tier state machines, 90/10 role ledgers, depth-1 cap, tail telemetry meter).
2. **`crates/evitern-runtime`** (~1,600–2,200 LoC) — Async execution, QuickJS `codemode`, wire transport, process supervision, and bare-metal eval:
   - `codemode.rs` (`rquickjs` sandbox, no-throw `{ ok, data/error }`, TS signatures, semaphore-bounded System-1 `models.classify`/`models.extract`), `transport.rs` (`reqwest` HTTP/2 keep-alive + gzip + SSE + OpenAI/Anthropic wire adapters + `/v1/usage` polling + deadline cancellation), `process.rs` (model-set `timeout_s`, OS process-group/tree `SIGKILL` `< 3s`, atomic `solve.json`), `verifier.rs` (Stage-A host test gate + Stage-B stored-state reviewer), `mcp_client.rs` (stdio JSON-RPC 2.0), `eval.rs` (zero-Docker `git archive` + anti-leak + ratio-of-totals $\eta_{\text{cost}}$ + $\varepsilon=0.05$ paired bootstrap/permutation/Wilcoxon + Appendix H interval-union $T_{\text{net}} = T_{\text{llm}} + T_{\text{exec}}$).
3. **`crates/evitern-cli`** (~900–1,400 LoC) — Binary `evitern`:
   - `main.rs` (`clap` subcommands), `tui.rs` (`ratatui 0.30` + `crossterm 0.29` minimalist HUD + `/roles` + `/dream` + `/memory` + `/compact`), `wizard.rs` (provider-agnostic OAuth/API-key/custom OpenAI+Anthropic setup, Solo vs Asymmetric 90/10 wizard, anti-inversion warnings, `--verify` ping, `evitern roles --guide`).

**Explicit Non-Goals Honored:** No mutable `transcript.json` via raw shell; no `mcp_invoke` argument-coercion shims; no Mini Apps/Node sidecars/Marketplaces; default `solo` mode on `K=1`; zero hardcoded default models/providers; no simulated-user "converted attention minutes".
