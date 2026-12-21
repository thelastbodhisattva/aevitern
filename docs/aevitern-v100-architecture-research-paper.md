# aevitern v1.0.0: Unified Endless-Session Architecture, Tri-Provider KV-Cache Invariance, and Anti-Benchmaxxing Evaluation in a Compact Rust Coding-Agent Harness

**aevitern Contributors**  
*Technical Architecture & Cross-Version Comparative Research Report*  
*Release `v1.0.0` · December 21, 2026 · Rust 1.89+ (Edition 2024) · Dual-OS & TLA+ Verified*

---

## Abstract

Coding-agent harnesses typically suffer from four systems failures: they invalidate prompt-prefix key-value (KV) caches through mid-session prompt mutations, lose execution state on process crashes, corrupt source files with brittle line-number diffs or overzealous output filters, and overfit orchestration loops to benchmark repositories. We present **aevitern `v1.0.0`** (`evitern`), a single-binary Rust coding-agent harness comprising `26,609` `rustfmt`-canonical production lines of code (`<= 27,000` static ceiling across `29` source files in three crates) that compiles to a `4.89 MiB` (`5,128,704 B`) Windows x64 executable and a `4.85 MiB` (`5,087,024 B`) Linux x64 executable (`4.29 MiB` Windows / `4.65 MiB` Linux with `--no-default-features`). Cold-start `--version` latency measures `10.96 ms` median on Windows and `1.31 ms` median on Linux, Time-to-First-Interaction (TTFI) reaches `50.12 ms`, and post-command workspace delta checks complete in `<= 25 ms` on 5,000-file repositories.

Architecturally, `v1.0.0` collapses four runtime surfaces (interactive Ratatui TUI, headless CLI `run`/`solve`, detachable local `daemon`/`attach`, and full-duplex stdio IDE Agent Client Protocol `serve --acp`) onto one lockstep `SessionEngine`. It replaces the legacy lossy 40-byte binary-tree `OptChatEngine` with **`OptChat v2`**, a non-blocking shadow compaction state machine (`70%` soft-water background scout distillation, `85%` high-water `0 ms` atomic epoch swap preserving concurrent tail turns, Tier-1 zero-LLM deterministic observation folding, and lossless secret-scrubbed SQLite `recall_history` zoom). It extends byte-frozen prompt-prefix invariance across four wire protocols: OpenAI `/v1/chat/completions`, OpenAI `/v1/responses` (`reasoning.encrypted_content`), Anthropic Messages (4-slot `cache_control`, opt-in `1h` TTL, adaptive thinking, intact multi-turn `thinking`/`redacted_thinking` blocks, and thinking-matched keep-alives), and Native Gemini (`cachedContent` and `thoughtSignature`). It also introduces 9+1 native parallel wire tools, atomic multi-file `tx_patch` v2 (`create|modify|delete|rename`, CRLF preservation, minimum-common-indent rebasing, bottom-to-top hunk splicing, `scope::name` selectors, and BLAKE3 CAS baseline tombstones), a 6-language LSP 3.17 diagnostic-delta multiplexer (`LspMux`), lazy `OnceLock` QuickJS `codemode`, safe-by-default `ApprovalMode::WorkspaceWrite` sandboxing (credential-store read denies, Linux Landlock + seccomp BPF, macOS Seatbelt, Windows Job Objects, and `--hermetic` air-gap enforcement), and an automated anti-benchmaxxing static judge (`0` `benchmax_hits`).

Exhaustive TLC model checking passes **`20/20` runs across `15` TLA+ specifications** (`335,499` generated states, `94,923` distinct states, `0` violations), paired with **`233/233` Windows MSVC** and **`235/235` Linux x64 WSL2** unit, property, and OS chaos tests. Live evaluation against `subq-savant-1.4` verifies `4/4` unseen non-git polyglot tasks, `4/4` multi-file and chained `--resume latest` stress tasks, `8/8` hidden-oracle tests on a 12-file 3-phase `--hermetic` Rust refactor (`0` tool errors, `0` disk redactions, `0` `.env` leaks), and **`99.83%` to `100.00%` warm KV-cache hit rates** with **`0` spills** across a chunk-salted streaming ladder up to **`3,699,810` live tokens** (`4.46x` TTFT speedup from `94.23 s` cold to `21.14 s` warm, `443.5 tok/s` sustained unbuffered decode across `65 s` cooldowns). Finally, we report a candid cross-version audit on the 12 pure-Go `Multi-SWE-bench` tasks under strict `--hermetic` isolation (`12/12` forensic hygiene, `97.23%` `B = 128` KV efficiency, `1/6` Partition-A solved vs. `v0.9.0`'s `4/6`), isolating how removing benchmark-specific file pre-loaders and blocking `GOMODCACHE`/`.git` shortcuts exposes cold-start exploration bottlenecks in open-weights models.

---

## 1. Architectural Evolution: `v1.0.0` vs. Previous Versions (`v0.1.0` to `v1.0.0`)

`aevitern` evolved across six major architectural generations between `v0.1.0` and `v1.0.0`. Earlier releases established prefix-frozen KV caching and SQLite WAL crash durability (`v0.1.0`), stripped heavy Rust dependencies and redesigned hot-path data structures (`v0.2.0`), added adaptive swarm spill throttling and closed a 26-finding security audit (`v0.4.0`), and validated multi-million-token KV persistence alongside OS kernel sandboxing (`v0.6.0`). Between `v0.7.0` and `v0.9.0`, experimental SWE-bench tournament branches (`eval.rs`, `PhaseGateFsm`, `CasRatchet`, and repository-specific Go pre-loaders) pushed production code past `30,000` LoC (`5.21 MiB` Windows binary) while coupling runtime control flow to benchmark artifacts.

Release `v1.0.0` executes a clean architectural reset for general-purpose daily-driver engineering: it unifies every execution surface onto `SessionEngine`, upgrades context management to `OptChat v2`, completes tri-provider wire and reasoning parity, hardens multi-file editing via `tx_patch` v2 and LSP 3.17 deltas, fixes three P0 data-integrity and cache-invalidation bugs, and purges every benchmark-overfitted subsystem under a machine-enforced static gate.

### 1.1 Cross-Version Architectural Matrix

Table 1 compares verified metrics and subsystems across all major `aevitern` milestones. Every value comes directly from [`CHANGELOG.md`](../CHANGELOG.md), [`specs/tla/tlc-results.json`](../specs/tla/tlc-results.json), [`scripts/static_judge.py`](../scripts/static_judge.py), and the archived release benchmark traces.

| Architectural Axis | `v0.1.0` | `v0.2.0` | `v0.4.0` | `v0.6.0` | `v0.7.0–v0.9.0` (Exp.) | `v1.0.0` (Flagship) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Prod Rust LoC (`rustfmt`)** | `8,105` (`22` files) | `6,600` (`-18.8%`) | `6,711` | `8,479` (`<= 8,500`) | `> 30,000` (unbounded) | **`26,609`** (`<= 27,000`, `29` files) |
| **Release Binary Size** | `10.38 MiB` (Linux) | `4.63 MiB` (Linux) | `4.79 MiB` (`5,022,816 B` Linux) | `4.48 MiB` Win / `4.34 MiB` Linux | `5.21 MiB` (`5,466,624 B` Win) | **`4.89 MiB`** (`5,128,704 B` Win) / **`4.85 MiB`** (`5,087,024 B` Linux); **`4.29 / 4.65 MiB`** minimal |
| **Cold-Start & TTFI** | Unmeasured | Unmeasured | Hot-path microbenches (`119 ns` hash) | `1.185 ms` Linux `--version` | Unmeasured | **`10.96 ms` Win / `1.31 ms` Linux** `--version`; **`50.12 ms` TTFI**; **`<= 25 ms`** 5k-file `run_cmd` |
| **Execution Engine & Surfaces** | Separate CLI `probe`/`chaos` + TUI loop | Separate CLI + TUI loop | Separate CLI + dirty-skip TUI (`29 ns`) | Separate `run` (`--branches K`) + TUI | Divergent `driver.rs`, `turn_driver.rs`, `eval.rs` loops | **Unified `SessionEngine`** across TUI, Headless `run`/`solve`, detachable `daemon`/`attach`, & stdio ACP (`serve --acp`) |
| **Tool Surface** | Single `codemode` QuickJS tool | Single `codemode` QuickJS tool | `codemode` + `read_files_batch` | Native OpenAI/Anthropic shortcuts + eager QuickJS | `codemode` + experimental solver hooks | **9+1 native parallel wire tools** + lazy `OnceLock` QuickJS `codemode` (`default = ["codemode"]`) |
| **Context & Endless Session** | Legacy 40-byte lossy binary-tree `OptChatEngine` (`0.6` trigger) | Flat-vec 40-byte binary-tree `OptChatEngine` | Flat-vec 40-byte `OptChatEngine` + `zoom` | Post-tool-settlement 40-byte `OptChatEngine` + SQLite `--resume` | Legacy `OptChatEngine` + lazy sweep | **`OptChat v2`**: `ShadowCompactionFsm` (`70%/85%`), background scout distillation, `0 ms` atomic swap, Tier-1 zero-LLM folding, lossless SQLite `recall_history` |
| **Provider Wire Protocols** | OpenAI Chat + Anthropic (`reqwest` HTTP/2) | OpenAI Chat + Anthropic (`hyper` HTTP/1.1, `webpki`) | OpenAI Chat + Anthropic + proprietary `SystemOne` | OpenAI Chat + Anthropic + `SystemOne` + custom RFC 1952 `gzip` | OpenAI Chat + Anthropic + `SystemOne` | **Tri-Provider Parity** (`native-tokio` TLS): OpenAI Chat, OpenAI `/v1/responses` (`encrypted_content`), Anthropic (4-slot `cache_control`, `1h` TTL, `Adaptive` + multi-turn thinking), Native Gemini (`cachedContent`, `thoughtSignature`) |
| **Editing & LSP** | `write_file` / basic block replace | Confined `write_file` + LayerFS | `edit_block` + `AZ1\0` LZ77 CAS blobs | `edit_block` + `cargo check`/`tsc` CLI wrapper | Early `tx_patch` + `CasRatchet` auto-rewind | **`tx_patch` v2** (`create\|modify\|delete\|rename`, CRLF, `min_common_indent`, bottom-to-top hunks, `scope::name`, CAS baseline tombstones, `Ctrl-Z` greenfield undo) + **6-lang `LspMux`** (LSP 3.17 deltas) |
| **Sandbox & Security** | Unix `setpgid`/`killpg` + `write_paths` | Canonical path confinement + 13 counterexample fixes | 26-finding audit closed + `RUSTSEC-2026-0459` SQLite `3.54.1` | Linux Landlock (`.evitern/tmp`) + seccomp BPF + Win `WinJobGuard` | Early `--hermetic` solver wrapper | **`WorkspaceWrite` default**, credential-store read denies, Linux Landlock user-toolchain allowlist + seccomp network deny, macOS Seatbelt, Win `WinJobGuard`, `--hermetic` air-gap |
| **Formal TLA+ & Tests** | `6` specs / `12` runs (`219,068` states); `34` tests | `10` specs (`126,537` states); `55` tests | `13` specs / `19` runs (`343,430` states); `117` Win / `118` Linux | `13` specs / `19` runs (`343,542` states); `182` Win / `184` Linux | No new specs | **`15` specs / `20/20` runs** (`335,499` gen / `94,923` distinct, `0` violations); **`233` Win / `235` Linux** tests + `5/5` OS chaos |
| **Anti-Benchmaxxing** | Zero-Docker `git archive` harness | Property suites | Raw-pricing reporting | Chunk-salted Turn-0 cold verification | **Overfitted**: Go/`cli/cli`/`goctl` heuristics & test stripping | **Enforced `0` `benchmax_hits`** (`FORBIDDEN_BENCHMAX_STRINGS` in `static_judge.py`); all agent tests preserved |
| **Live Empirical Verification** | `99.91%` 107K KV; `3.63x` 12-file warm asymmetric crossover | Offline counting-allocator speedups (`60x–1,501x`) | `~5.1M` 5-model gauntlet (`98.81%–99.73%` KV); `-87.10%` `$/pass`; `0/12` Go SWE | `6.30M` 20-turn stress (`99.48%` KV); **`3.76M` ladder (`99.61%–99.99%` KV, `5.50x` TTFT)** | `4/6` Part-A (`4/12` pooled) Go SWE with SWE file pre-loaders | **`4/4` smoke + `4/4` hard `--resume` + `8/8` 12-file Rust `--hermetic`**; **`3.70M` streaming ladder (`100.00%` KV, `4.46x` TTFT, `443.5 tok/s`)**; **`1/6` Part-A (`12/12` hygiene, `97.23%` `B=128` KV)** zero-preload Go SWE |

### 1.2 What `v1.0.0` Added and Unified

1. **Multi-Surface Runtime Unification (`SessionEngine`):** Prior releases maintained separate turn loops for headless CLI invocations, TUI interactive turns, and subagent workers, causing subtle drift in tool schemas, deadline handling, and compaction triggers. `v1.0.0` routes headless `evitern run`/`solve`, detachable `evitern daemon`/`attach`, IDE `evitern serve --acp`, and isolated `branch_and_fold` subagents through `SessionEngine` (`crates/evitern-runtime/src/session_engine.rs`), while aligning the interactive Ratatui `LiveSession` (`crates/evitern-cli/src/tui.rs`) onto the exact same `CodemodeEngine`, `LlmTransport`, `ShadowCompactionFsm`, and `EpochCoordinator` primitives.
2. **Non-Blocking Endless Sessions (`OptChat v2` + Tier-1/Tier-2 Folding):** `v1.0.0` pairs Tier-1 zero-LLM deterministic observation folding (`fold_stale_tool_messages`) and Tier-2 isolated `branch_and_fold` subagents (`System-1 + CodeMode`) with `ShadowCompactionFsm` (`crates/evitern-core/src/optchat.rs`) and lossless SQLite `recall_history` (`crates/evitern-core/src/ledger.rs`).
3. **Tri-Provider Wire & Reasoning Continuity:** `LlmTransport` (`crates/evitern-runtime/src/transport.rs`) adds native `ProtocolFormat::OpenAiResponses` (`/v1/responses`) and `ProtocolFormat::Gemini` (`streamGenerateContent?alt=sse` / `generateContent`) alongside hardened `OpenAiCompatible` and `AnthropicCompatible` drivers, switching TLS root validation from bundled `webpki-tokio` to `native-tokio` so enterprise and OS certificate stores work out of the box.
4. **First-Class Parallel Wire Tools, `tx_patch` v2, and Polyglot `LspMux`:** Models no longer need to synthesize JavaScript wrappers for routine file reads, searches, or edits. `v1.0.0` exposes 9+1 native parallel JSON wire tools (`tools.rs`), upgrades `tx_patch` (`patch_tx.rs`, `codemode.rs`) to full file-lifecycle atomic transactions with CAS baseline tombstones, integrates a 6-language LSP 3.17 client (`lsp_client.rs`) returning net-new diagnostic deltas on every edit receipt, and moves QuickJS `codemode` behind a lazy `OnceLock` worker pool and Cargo feature gate (`default = ["codemode"]`).
5. **Full-Duplex IDE & MCP Connectivity:** `v1.0.0` adds Streamable-HTTP MCP (`McpHttpClient`), zero-cache-wipe `/mcp reload`, detachable background daemon sessions with CSPRNG bearer tokens (`daemon.rs`), and full-duplex stdio ACP (`acp.rs`) supporting hunk-selective shadow patch previews (`session/preview_patch`, `session/apply_patch`) and interactive permission gating (`session/approve_tools`, `session/reject_tools`).

### 1.3 Critical P0 Defects Fixed in `v1.0.0`

Pre-release adversarial auditing and live polyglot testing surfaced four critical correctness and performance defects inherited from `v0.4.0–v0.9.0`, each resolved and locked down with regression tests:

- **P0 `SecretScrubber` Pre-Write Disk Corruption (`scrubber.rs`, `codemode.rs`):** Earlier versions ran `SecretScrubber` on file contents *before* writing edits to disk and treated any unprefixed 32+ character mixed-case alphanumeric/underscore/hyphen token with Shannon entropy `>= 3.6` bits/char (or unquoted `password = ...` / `token = ...` assignments) as a secret. On real Rust, Go, and Python repositories, writing a 40-character identifier such as `LoadBalanceRequest_InitialRequest` or `password = user_password_hash_value` silently corrupted source code on disk with `[REDACTED_SECRET]`. `v1.0.0` removes pre-write disk scrubbing from `tx_patch`, `write_file`, and `commit_shadow_overlay` (confining scrubbing strictly to outbound LLM wire payloads, SQLite transcripts, terminal logs, and flight-recorder `.bundle` exports), raises `min_entropy_bits` to `4.0`, excludes tokens containing `_`, `-`, or `+` (`(mask & 32) == 0`) from unprefixed high-entropy redaction, and requires unquoted `match_kv` values to carry either a known credential prefix or digits plus `>= 4.0`-bit entropy.
- **P0 Anthropic Multi-Turn Thinking KV-Cache Bust (`transport.rs`, `thinking.rs`):** In `v0.6.0`, `build_anthropic_payload` injected `prior_reasoning` only on the final assistant message and sent idle keep-alive pings (`LlmRequest::simple(..., 1, false)`) with `max_tokens = 1` and `temperature = 0.0`, omitting the active `thinking` configuration. On multi-turn Anthropic extended-thinking sessions, dropping `thinking` or `redacted_thinking` blocks (and their cryptographic `signature` fields) from assistant turns `1..N-1` mutated the serialized prefix on every turn, destroying KV-cache reuse; similarly, mismatched `thinking` parameters on keep-alive pings missed or invalidated the active cache entry. `v1.0.0` persists `ChatMessage.reasoning` per turn, emits intact `thinking` / `redacted_thinking` blocks across every prior origin-matching assistant turn, and updates `send_kv_keepalive_with_tools` to preserve active `thinking` parameters (`LlmRequest::auto` with `temperature = None`) on Anthropic thinking roles.
- **P0 `Asymmetric` Role Inversion on Primary TUI Turns (`tui.rs`):** When `orchestration.mode = "asymmetric"` was configured, an earlier TUI binding path could route primary user turns to the cheap flash `worker` model instead of the frontier `coordinator`. `v1.0.0` binds `active_tui_binding(cfg)` unconditionally to `cfg.coordinator_binding()`, restricting `worker` and `system1` bindings strictly to `spawn_agent` (`swarm_exec.rs`) and background `OptChat v2` shadow distillation (`resolve_scout_binding`).
- **QuickJS `JS_PRELUDE` Iterable Envelopes & Shell Pipe/Delta Fixes (`codemode.rs`, `tools.rs`, `process.rs`):** When an inner host call inside QuickJS returned `{ ok: false, error: ... }` with `data: undefined`, agent scripts destructuring or iterating `res.data.files` or `[...res.data]` threw `TypeError: value is not iterable`. `JS_PRELUDE` now populates failed envelopes with an empty `Array` instance augmented with empty collection and string fields (`files: []`, `results: []`, `locations: []`, `hits: []`, `entries: []`, `diagnostics: []`, `content: ""`, `stdout: ""`, `stderr: ""`). In parallel, `split_shell_segments` now respects single quotes, double quotes, and backslash-escaped pipes (`grep 'foo\|bar'`), `build_shell_cmd` enables `-o pipefail` on Unix `bash`/`zsh` and auto-detected Windows Git `bash`, and `run_cmd` replaces 4x per-command full-workspace directory walks with a single post-mutation `git status --porcelain -z` delta check (`<= 25 ms` on 5,000-file trees).

### 1.4 Subsystems Intentionally Purged (The Anti-Benchmaxxing Reset)

To keep `aevitern` a principled engineering tool rather than a benchmark-tuned script, `v1.0.0` deletes twelve dead, proprietary, or benchmark-overfitted components:

1. **SWE-Bench Tournament & Ratchet Loops (`eval.rs`, `driver.rs`, `turn_driver.rs`, `PhaseGateFsm`, `CasRatchet`):** Experimental `v0.7.0–v0.9.0` drivers enforced rigid search-then-edit phase gates, pre-loaded benchmark candidate files, and automatically rewound workspace edits via `CasRatchet` heuristics tailored to SWE-bench grading harnesses. Removing them restores transparent, model-driven tool execution under `SessionEngine`.
2. **Repository-Specific Heuristics & Agent-Test Stripping (`goctl`, `cli/cli`, `grpc-go`, `strip_agent_test_files`):** Experimental runs stripped agent-authored `*_test.go` files before patch export so untracked helper tests could not conflict with hidden benchmark test suites, and carried repo-named heuristics. Stripping a developer's newly written unit tests is hostile in real software engineering. `v1.0.0` preserves all agent-authored tests on disk and enforces `FORBIDDEN_BENCHMAX_STRINGS` (`"goctl"`, `"cli/cli"`, `"grpc-go"`, `"testeviternrepro"`, `"dsml"`, `"strip_solo_agent_test_files"`, `"strip_agent_test_files"`) in `scripts/static_judge.py`.
3. **Proprietary Wire & Compression Plumbing (`ProtocolFormat::SystemOne`, `AZ1\0` LZ77 CAS compression, custom RFC 1952 `gzip`/MSS padding):** `ProtocolFormat::SystemOne` coupled `transport.rs` to a single gateway's custom JSON envelope (`usage.opencode.tokens.*`), while custom LZ77 CAS framing (`AZ1\0`) and hand-rolled HTTP request `gzip` added serialization branches and CPU overhead without improving SQLite local blob latency or modern TLS transport reliability. `v1.0.0` routes `system1` roles over standard OpenAI, Anthropic, or Gemini protocols and stores exact raw bytes in `cas_blobs`.
4. **Legacy 40-Byte Lossy `OptChatEngine` & Standalone `probe`/`chaos` CLI Commands:** The binary-tree `OptChatEngine` truncated archived node previews to 40 ASCII bytes, losing exact file paths and symbol names across compactions; `OptChat v2` replaces it completely. The `evitern probe` and `evitern chaos` subcommands were relocated out of the user-facing CLI binary into `crates/evitern-cli/tests/chaos_suite.rs`, shrinking the CLI surface while running automatically on every `cargo test`.

---

## 2. Unified `SessionEngine` & Multi-Surface Runtime

`aevitern v1.0.0` separates user-interface presentation from turn execution. Four distinct client surfaces in `crates/evitern-cli` drive a shared runtime core in `crates/evitern-runtime` and durable state layer in `crates/evitern-core` (Figure 1).

```mermaid
flowchart TD
    subgraph CLI["Multi-Surface Frontends (crates/evitern-cli)"]
        TUI["Ratatui HUD (evitern tui, 29 ns idle skip)"]
        RUN["Headless Solver (evitern run / solve)"]
        DAEMON["Detachable Supervisor (evitern daemon / attach)"]
        ACP["IDE Stdio Server (evitern serve --acp)"]
    end

    subgraph RUNTIME["Unified Execution Core (crates/evitern-runtime)"]
        SE["SessionEngine + Deadline Reservation + 15 s Verify Grace"]
        OPT["OptChat v2 Shadow Swap + Tier-1 Observation Folding"]
        TOOLS["9+1 Native Parallel Wire Tools + Lazy OnceLock QuickJS"]
        LSP["6-Language LspMux (LSP 3.17 Diagnostic Deltas)"]
        SWARM["Tier-2 branch_and_fold Subagents (System-1 + CodeMode)"]
        TR["Tri-Provider LlmTransport (OpenAI / Responses / Anthropic / Gemini)"]
        SB["Safe-by-Default Sandbox (WorkspaceWrite / Landlock / seccomp / Seatbelt / WinJob)"]
        VER["Polyglot Two-Stage Verifier (Stage A Host Tests -> Stage B Invariants)"]
    end

    subgraph CORE["Durable State & Prefix Guards (crates/evitern-core)"]
        KV["PromptEnvelope + PrefixInvarianceGuard + StickyKeyPool + EpochCoordinator"]
        LEDGER["DurableStepLedger (SQLite WAL + BLAKE3 CAS Tombstones + recall_history)"]
        SCRUB["64-Bit SWAR SecretScrubber (Outbound & Egress Only)"]
    end

    TUI --> SE
    RUN --> SE
    DAEMON --> SE
    ACP --> SE
    SE --> OPT
    SE --> TR
    SE --> TOOLS
    TOOLS --> LSP
    TOOLS --> SWARM
    TOOLS --> SB
    TOOLS --> LEDGER
    SE --> KV
    SE --> VER
    TR --> SCRUB
    LEDGER --> SCRUB
```

### 2.1 Lockstep Turn Lifecycle and Deadline Reservation

`SessionEngine` (`crates/evitern-runtime/src/session_engine.rs`) executes a bounded event-streaming turn loop (`DEFAULT_SESSION_MAX_TURNS = 30`, raised from `8` in early prototypes) emitting typed `SessionEvent` variants (`TurnStarted`, `StreamDelta`, `ToolBatchStarted`, `ToolCallFinished`, `TurnCompleted`, `Compacted`, `Finished`).

A recurring failure mode in autonomous CLI agents occurs when a long LLM generation or shell test consumes `100%` of the outer wall-clock timeout, starving post-loop test verification, `git status` snapshotting, and JSON summary flushing. `SessionEngine` prevents deadline starvation through two independent mechanisms:

1. **Per-Turn Reserve Subtraction:** Before dispatching turn $t$, `SessionEngine::turn_deadline(outer_dl, verify_reserve_secs)` constructs a child `DeadlineWatch` whose budget equals `outer.remaining().saturating_sub(Duration::from_secs(verify_reserve_secs))` (`DEFAULT_VERIFY_RESERVE_SECS = 15`; headless `run` reserves `30 s` by default). When remaining turn budget reaches zero or `LlmTransport::send` returns `EviternError::DeadlineExceeded`, the loop exits cleanly with `SessionStopReason::DeadlineReached` instead of aborting the process.
2. **Independent Post-Loop Verification Grace (`POST_LOOP_VERIFY_GRACE_SECS = 15`):** Upon exiting `run_until_done`, `run_headless` (`crates/evitern-cli/src/main.rs`) invokes `post_loop_verify_deadline(Some(&dl))` (`crates/evitern-runtime/src/verifier.rs`), which grants at least `15 s` of independent cleanup and Stage-A/Stage-B verification budget while staying subscribed to explicit user cancellation signals.

Tool batches inside `SessionEngine::execute_tool_batch` exploit read-only parallelism without risking filesystem race conditions. When every call in a turn's `WireToolCall` batch satisfies `is_readonly_wire_tool` (`read_files`, `grep`, `glob`, `repo_map`, `recall_history`, `lsp`, and their aliases), `SessionEngine` dispatches all calls concurrently across `tokio::task::spawn_blocking` workers (`tui.rs` uses `std::thread::scope` for the equivalent TUI path). If any call in the batch mutates workspace or external state (`tx_patch`, `run_cmd`, `codemode`, `spawn_agent`, `call_mcp`), the batch executes sequentially in model-emitted order under `DurableStepLedger` `tool_effects` bracketing.

### 2.2 Four Client Surfaces Over One Core

- **Headless CLI (`evitern run` / `solve`, `main.rs`):** Streams every `SessionEvent` to an optional `--trace-jsonl` file, enforces `--hermetic` air-gap rules when requested, runs post-loop two-stage verification (`--test-cmd`, `--stage-b`), checkpoints the SQLite WAL, and emits a structured JSON `summary` record.
- **Dirty-Skip Ratatui HUD (`evitern tui`, `tui.rs`):** Renders at up to 60 FPS (`FRAME_INTERVAL = 16 ms`) wrapped in terminal `BeginSynchronizedUpdate`/`EndSynchronizedUpdate` sequences, skipping layout computation completely when `hud.dirty == false` (`29 ns` idle check, `0` heap allocations). Supports keystroke connection prewarming (`spawn_keystroke_prewarm`), `@file`/`@symbol` auto-attachment (`expand_at_mentions`), mid-stream `[user_steering]` injection, mouse-wheel scrolling, hunk-selective shadow diff modals, `Ctrl-Z` atomic CAS undo (`perform_tui_cas_undo`), and `/fork <cas_id>` sliced session branching (`perform_tui_session_fork`).
- **Detachable Background Supervisor (`evitern daemon` / `attach`, `daemon.rs`):** Binds `127.0.0.1:0`, generates a 32-byte OS CSPRNG (`BCryptGenRandom` on Windows, `/dev/urandom` on Unix) 64-hex-character bearer token persisted in `.evitern/daemon.json`, validates requests in constant time (`fold(0, |a, (&l, &r)| a | (l ^ r))`), runs detached `SessionEngine` tasks (`MAX_DAEMON_TURNS = 30`), and streams secret-scrubbed progress and CAS commit receipts both over TCP `attach` (`--since-seq N`) and to owner-only `.evitern/tasks/<sid>.jsonl` logs (`0o700` dir / `0o600` file).
- **Full-Duplex Stdio ACP Server (`evitern serve --acp`, `acp.rs`):** Speaks protocol version `"2026-01"` with automatic per-frame detection of `Content-Length` headers vs. raw JSONL (`MAX_ACP_FRAME_BYTES = 1 MiB`). During `session/prompt`, `run_acp_prompt_turn` streams real-time `agent_thought_chunk` and `agent_message_chunk` notifications, auto-executes pure read-only tool turns up to `MAX_ACP_RO_AUTO_STEPS = 8`, and pauses mutating tool turns with `permissionRequired: true` so IDE clients can inspect zero-disk-write hunks (`session/preview_patch`), commit selected hunks (`session/apply_patch`), or approve/reject tool batches (`session/approve_tools`, `session/reject_tools`) while preserving exact tool-call/tool-result wire pairing.

### 2.3 Formal Lockstep Invariant (`SessionEngineLockstep.tla`)

`EpochCoordinator::advance_all` (`crates/evitern-core/src/kv_cache.rs`) guarantees that four independent epoch-indexed state machines (`StickyKeyPool`, `McpRegistry`, `OutputStyleEpochState`, and `MemoryEpochState`) advance monotonically in lockstep whenever compaction or drift recovery occurs. `specs/tla/SessionEngineLockstep.tla` models this coordinator alongside non-idempotent `Unsafe` tool-effect execution (`idle -> running -> succeeded | uncertain`), verifying across `105` generated states (`48` distinct states, depth `7`, `0` violations) both `EpochLockstepInv` (`stickyEp = mcpEp = styleEp = memEp`) and `SingleExecUnsafeInv` ($\forall c \in \text{Calls}: \text{execCount}[c] \le 1$).

---

## 3. `OptChat v2` & Endless-Session Context Architecture

Long-horizon engineering sessions inevitably approach context-window limits or degrade into quadratic uncached tail costs. However, naive sliding-window truncation breaks KV-cache prefixes on every turn, while synchronous blocking summarization stalls the user interface for 10 to 30 seconds at high water.

### 3.1 Why the Legacy `v0.1.0–v0.6.0` `OptChatEngine` Was Replaced

From `v0.1.0` through `v0.6.0`, `aevitern` managed context growth with a flat binary summary tree (`Vec<Vec<Option<TreeNode>>>`) scheduled by Taelin due priority $\text{due} = (T - \text{last}) / 2^\ell$. While fast in microbenchmarks (`22.65 µs` for 200 messages), its internal node combiner constructed deterministic summaries by slicing 40 ASCII bytes from each child message. In real multi-file refactoring sessions, 40-byte truncation routinely sheared off directory prefixes, Rust module paths, error codes, and `cas_commit_id` hashes, forcing the model to re-read files it had already modified.

### 3.2 `OptChat v2`: Non-Blocking Shadow Sawtooth Compaction

`OptChat v2` replaces lossy byte slicing with a three-tier endless-session architecture anchored by `ShadowCompactionFsm` (`crates/evitern-core/src/optchat.rs`):

```mermaid
stateDiagram-v2
    [*] --> Idle: epoch = E, prefix frozen
    Idle --> Compacting: ctx >= 0.70 * W and msgs > 8 (begin_shadow for E+1)
    Compacting --> ReadyToSwap: background scout finishes (finish_shadow, BLAKE3 digest)
    Compacting --> Idle: error or epoch reset (fail_or_cancel)
    ReadyToSwap --> Idle: ctx >= 0.85 * W or /compact (apply_ready_shadow_swap -> E+1, 0 ms)
    ReadyToSwap --> Idle: stale target_epoch <= current_epoch (auto-clear)
```

1. **Soft-Water Background Shadow Distillation (`70%`, `0` Prefix Mutation):** `ShadowCompactionFsm::default()` configures `soft_water_ratio = 0.70`, `high_water_ratio = 0.85`, and `keep_recent_msgs = 8`. When `should_start_shadow(est_tokens, context_window, msg_len)` triggers, `spawn_shadow_compaction` (`tui.rs`) walks backward from `messages.len() - 8` to find a clean non-`tool` boundary `cut`, records `covered_until_transcript_id` from SQLite, transitions the FSM to `Compacting { target_epoch: E + 1, covered_until_msg_idx: cut, covered_until_transcript_id }`, and displays `[optchat:shadow]` in the HUD. It then dispatches `ShadowCompactionFsm::build_shadow_distill_prompt` asynchronously on a background Tokio task using `resolve_scout_binding(cfg)` (`system1 -> worker -> coordinator`). Crucially, while the background scout distills `messages[1..cut]`, the foreground session continues executing turns `cut..` against epoch $E$'s **100% untouched frozen KV prefix**.
2. **High-Water `0 ms` Atomic Swap (`85%` or `/compact`):** When the background task completes, `finish_shadow` hashes the semantic checkpoint with BLAKE3, transitions to `ReadyToSwap`, and updates the HUD badge to `[optchat:ready]`. Once context reaches `85%` (`should_atomic_swap`) or the user invokes `/compact`, `take_ready_swap(current_epoch)` enforces `target_epoch == current_epoch + 1` (preventing double-swaps and auto-clearing stale epochs) and `apply_ready_shadow_swap` (`session_engine.rs`) executes in-memory in `0 ms`:
   - Refreshes `messages[0]` (`system`) with any newly staged `frozen_memory_view`, distilled TUI skills, or `/ste` output-style changes for epoch $E + 1$.
   - Splices `messages[1..cut]` into a single `[optchat_epoch_summary]` message ending with an `[endless_archive: transcript_id 1..={id}]` pointer directing the model to `recall_history` for verbatim inspection.
   - Preserves **all concurrent tail messages `messages[cut..]`** that arrived while background shadow distillation was running.
3. **Tier-1 Zero-LLM Deterministic Observation Folding Fallback (`fold_stale_tool_messages`):** If a session bursts past `auto_compact_threshold_tokens` (`120,000` in headless `SessionConfig`) or reaches `85%` before an async shadow summary is ready, `fold_stale_tool_messages` (`session_engine.rs`) scans `messages[..len - keep]` (`keep >= 8`) and replaces stale `role == "tool"` payloads larger than `256` bytes with deterministic stubs: `[folded: {tool_call_id} ({orig_len} bytes) @ epoch {epoch}]`. When deterministic clearing frees `>= 35%` of total message bytes (`freed_ratio >= 0.35`), it sets `skip_llm_compaction = true`, advancing cleanly to epoch $E + 1$ with zero LLM summarization latency or token spend.
4. **Lossless SQLite `recall_history` Zoom (`ledger.rs`, `tools.rs`):** Because every user, assistant, tool-call, and tool-result turn is persisted verbatim in SQLite's `transcript` table before any in-memory folding or swap, no information is ever lost. `DurableStepLedger::recall_session_history` exposes filtered queries by `from_id`, `to_id`, case-insensitive substring `query`, `limit` (`1..=50`, default `12`), and UTF-8-safe byte budget (`8,192` default, `32,768` max) through the read-only `recall_history` wire tool (and QuickJS `tools.recall_history`), auto-approved across `Plan`, `WorkspaceWrite`, and `ACP` modes.

### 3.3 Formal Verification of `OptChat v2` (`OptChatShadowSawtooth.tla`)

`specs/tla/OptChatShadowSawtooth.tla` models `AppendTurn`, `StartShadow`, `FinishShadow`, `CancelShadow`, and `AtomicSwap` under `SoftWater = 3`, `HighWater = 5`, `KeepRecent = 2`, `MaxTurns = 6`, and `MaxEpoch = 3`. Exhaustive TLC verification explores `78` generated states (`38` distinct states, depth `12`, `0` violations) and proves three invariants:
- `PrefixFrozenDuringShadowInv`: $(shadowState \in \{\text{"Compacting"}, \text{"ReadyToSwap"}\}) \Rightarrow (prefixEpoch = epoch \land shadowTargetEpoch = epoch + 1)$.
- `MonotonicEpochSwapInv`: $lastSwappedFromEpoch < epoch \land prefixEpoch = epoch$.
- `LosslessArchiveRecallInv`: $archiveLen \ge shadowCoveredArchive \land (windowMsgs > 0 \Rightarrow archiveLen > 0)$.

---

## 4. Tri-Provider Frozen KV Cache & Reasoning Continuity

### 4.1 Byte-Frozen Prefix Layout and Incremental Drift Blame

Within any epoch $E$, `PromptEnvelope` (`crates/evitern-core/src/kv_cache.rs`) enforces a canonical serialization order:

$$[\texttt{tools\_json}] \;\Vert\; [\texttt{system\_prompt}] \;\Vert\; [\texttt{frozen\_memory\_view}] \;\Vert\; [\texttt{sealed\_optchat\_blocks}] \;\Vert\; [\texttt{conversation\_tail}]$$

`canonical_json_string` recursively sorts JSON object keys lexicographically so tool schemas and structured payloads never suffer hash-map iteration non-determinism, while `McpRegistry::seal_initial_catalog()` freezes startup MCP schemas before Turn 0. Mid-epoch changes (such as `/ste` prose toggles, `/pin` rules, `/mcp reload` deferred BM25 updates, or `/verify` distilled repository skills via `distill_and_stage_tui_skill`) never mutate `tools_json`, `system_prompt`, or `frozen_memory_view`; they append strictly as trailing user notices or stage into `MemoryEpochState::SwapReady` until epoch $E + 1$.

On every turn, `PrefixInvarianceGuard::verify_detailed` checks the epoch header digest (`IncrementalPrefixHasher` computes 16 KiB incremental prefix hashes in `119 ns` with `0` heap allocations). If an unexpected mutation ever occurs, `PrefixDriftBlame` pinpoints the exact drifting segment (`tools_json`, `system_prompt`, `frozen_memory_view`, or `sealed_optchat_block[i]`) for `/cache diff` inspection while `EpochCoordinator::recover_from_drift` auto-heals into epoch $E + 1$. At the HTTP transport layer, `StickyKeyPool` derives a miss-invariant `prompt_cache_key` (`aevitern-<24hex>`) paired with up to `MAX_AFFINITY_CLIENTS = 32` dedicated single-socket HTTP/1.1 keep-alive pools (`pool_max_idle_per_host = 1`, `300 s` idle timeout) over `hyper-rustls` `native-tokio` OS trust roots, preventing load-balancer replica spills across stateful inference backends.

### 4.2 Four-Protocol Wire & Reasoning Matrix

Modern frontier models split reasoning traces into plaintext summaries, cryptographic signatures, encrypted reasoning blobs, or thought-signed tool calls, rejecting requests or invalidating KV caches whenever prior-turn reasoning tokens are stripped or cross-contaminated across models. `ReasoningBlock` (`crates/evitern-core/src/thinking.rs`) tags every captured thought block with `(provider, model)` origin metadata (`matches_origin`), scrubs secrets from `plaintext` while leaving cryptographic `opaque_signature`, `encrypted_content`, and `thought_signature` untouched, and strips foreign reasoning blocks whenever `/model` switches mid-session. Table 2 details `LlmTransport`'s (`crates/evitern-runtime/src/transport.rs`) four wire implementations.

| Protocol (`ProtocolFormat`) | Endpoint & Auth | Prompt-Cache Wire Mechanism | Reasoning & Multi-Turn Continuity | Tool Schema & Adaptive Learning |
| :--- | :--- | :--- | :--- | :--- |
| **`OpenAiCompatible`** | `POST {base}/chat/completions` (`Bearer`) | `prompt_cache_key` body field + optional `prov.session_header` + single-socket LRU affinity; parses `prompt_tokens_details.cached_tokens` | Re-emits origin-matched `reasoning_content` on assistant turns (`wire_rc_verified` / automatic fallback on HTTP 400 rejection) + `extra_content.google.thought_signature` on `tool_calls[0]` | Nested `{"type":"function","function":{...}}`; `LearnedWireCaps` auto-switches `max_tokens` vs. `max_completion_tokens` and learns context ceilings from 400 hints |
| **`OpenAiResponses`** | `POST {base}/responses` (`Bearer`) | `prompt_cache_key` body field + single-socket affinity; parses `response.usage.input_tokens_details.cached_tokens` | Requests `"include": ["reasoning.encrypted_content"]`; round-trips `{"type": "reasoning", "encrypted_content": ...}` items before assistant content & `function_call` items across streaming (`response.output_item.done`) and non-stream | Flat `{"type":"function","name":...,"parameters":...}` schemas + `function_call` / `function_call_output` input items + `reasoning: {"effort": ...}` |
| **`AnthropicCompatible`** | `POST {base}/messages` (`x-api-key`, `anthropic-version: 2023-06-01`) | **4-slot `cache_control` breakpoints**: (1) `tools.last`, (2) `system.last`, (3) latest `tool_result` user block, (4) penultimate turn non-thinking block; opt-in `cache_ttl_1h` (`{"type":"ephemeral","ttl":"1h"}`) | **Intact turns `1..N` thinking**: emits `thinking` (+ `signature`) and `redacted_thinking` (`data`) blocks on *all* prior origin-matched assistant turns; selects `AnthropicThinkingMode::Adaptive` (`{"type":"adaptive"}`) on `4-6`/`4.6` models vs. clamped `Budget`; thinking-matched keep-alives | Flat `{"name":...,"input_schema":...}`; coalesces consecutive `tool_result` blocks into one `user` turn; subtracts `temperature`/`top_p` when thinking is active |
| **`Gemini`** | `POST {base}/models/{m}:streamGenerateContent?alt=sse` or `:generateContent` (`x-goog-api-key`) | Emits `"cachedContent": key` when `prompt_cache_key` starts with `"cachedContents/"`; parses `usageMetadata.cachedContentTokenCount` | Round-trips `{"thought": true, "text": ...}` parts and attaches `"thoughtSignature"` to `functionCall` parts (`idx == 0`) or text parts across multi-turn sessions | `systemInstruction` + `tools: [{"functionDeclarations": [...]}]`; resolves `tool_call_id -> name` map to coalesce consecutive `functionResponse` parts |

### 4.3 Tier-2 `branch_and_fold` Subagents (`System-1 + CodeMode`)

When a coordinator needs broad codebase search or parallel disjoint module edits without polluting its own context window, `spawn_agent` invokes `execute_subagent_swarm_hermetic` (`crates/evitern-runtime/src/swarm_exec.rs`):

- **Zero Parent Prefix Mutation (`branch_and_fold`):** Rather than cloning `parent.base_messages` into children, `run_worker` initializes a fresh 2-message context (`[system_prompt, "[subagent id=... role=... write_paths=...]\n{goal}"]`). The parent's active message history and `prefix_sha256` remain completely untouched, and each worker folds back at most a `2,400`-byte UTF-8 summary digest (`SubagentReport`).
- **Provider-Agnostic `System-1 + CodeMode` Routing:** Read-only `SubagentRole::Scout` workers automatically bind to `scout_binding` (`system1 -> worker -> coordinator`), pairing fast flash/System-1 models with native parallel search tools and QuickJS `codemode`.
- **Disjoint Write Isolation & Adaptive Spill Throttling:** Depth is hard-capped at `1` (`parent.current_depth < 1`), preventing recursive agent bombs. Write-capable `Builder` requests must declare pairwise-disjoint `write_paths` (`validate_subagent_batch`) and execute inside isolated `GitWorktreeGuard` worktrees (with `overlay_dirty` copying uncommitted parent changes, or an isolated temp-directory copy on non-git workspaces). Workers share a `StickyKeyPool::new_shared` prefix key under `AdaptiveSwarmThrottle` (leader `0` warms the prefix first; follower waves stagger by `1,000 + 150*i ms`, step concurrency down on `KvSpillEvent::ReplicaSpill`, and step up after three consecutive `>= 90%` warm hits). Upon completion, `swarm_exec` verifies zero parent base-hash drift before committing all worker edits and deletes atomically into `DurableStepLedger` under `ConflictPolicy::Refuse`.

`specs/tla/PrefixSafeFoldingAndThinking.tla` verifies across `38` generated states (`15` distinct states, depth `7`, `0` violations) that normal assistant turns, Tier-2 `BranchAndFold` calls, and Tier-1 epoch rollovers satisfy both `PrefixInvarianceInv` (`activePrefixHash = frozenPrefixHash`) and `AllReasoningPreservedInv` (`reasoningPreserved = assistantTurns`).

---

## 5. Polyglot Tooling, Atomic `tx_patch` v2, LSP 3.17 Deltas & Lazy `CodeMode`

### 5.1 9+1 Native Parallel Wire Tools

`native_wire_tool_schemas` (`crates/evitern-runtime/src/tools.rs`) exposes nine core JSON wire tools (`read_files`, `grep` using case-insensitive `regex-lite` with literal fallback, glob filtering, and context lines, `glob` using streaming gitignore-aware `walk_confined_files`, `tx_patch`, `lsp`, `repo_map`, `run_cmd`, `spawn_agent`, and `recall_history`), plus `call_mcp` when MCP servers are configured and `codemode` when compiled with the `codemode` feature. Every native wire tool dispatches through `normalize_wire_tool` onto the exact same `HostCtx` confinement, secret-egress, and SQLite CAS primitives as QuickJS `tools.*`, eliminating behavioral divergence between JSON tool-calling models and code-execution scripts.

### 5.2 Atomic `tx_patch` v2 and CAS Baseline Tombstones

Line-number Unified Diff tools fail frequently on LLM-generated edits due to off-by-one line counts, CRLF vs. LF line-ending mismatches on Windows, indentation drift, and multi-hunk offset shifts within the same file. `tx_patch` v2 (`crates/evitern-runtime/src/patch_tx.rs` and `codemode.rs`) addresses each failure mode:

1. **Full Multi-File Lifecycle (`create | modify | delete | rename`):** `HostCtx::stage_edits` stages arbitrary multi-file batches combining file creation, modification, deletion, and atomic `from -> path` renames in memory before touching disk. If any path fails confinement, any search block is ambiguous, or optional post-write `verify: true` diagnostics regress (`cnt > b_cnt || b_ec == 0`), `run_edits` rolls back every written or deleted file to its exact pre-image bytes.
2. **Unsalted BLAKE3 Line Anchors with `±64`-Line Relocation:** When `read_files` runs with `anchored: true` (and in every `tx_patch` receipt's `±5`-line `anchors` window), `format_anchored_lines` formats lines as `{line_no}#{2ch}| {text}`, where `line_anchor_hash` hashes the CRLF-stripped line body into 2 lowercase base32 characters (`1,024` buckets). Because the hash is unsalted by line number, `relocate_anchor_pair` automatically relocates shifted hunks within a `±64`-line window whenever the `(start_hash, end_hash, span_len)` tuple matches uniquely.
3. **Selector Flexibility (`exact`, `trimmed_lines`, `anchored`, `scope::name`):** `resolve_edit_span` supports CRLF-normalized exact matching, whitespace-trimmed line-block matching, hash-anchored line ranges, and structural `symbol: "ImplScope::method_name"` targeting backed by `repo_map::extract_indexed_graph`.
4. **Minimum-Common-Indent Rebasing, CRLF Preservation, and Bottom-to-Top Splicing:** `rebase_replacement_indent` computes `min_common_indent` across non-blank lines of both the matched target slice and the replacement block, preserving relative inner nesting while matching the file's existing indentation and native `\r\n` vs. `\n` line endings. When multiple `modify` edits target the same file, `stage_edits` resolves all byte spans against the pre-image, sorts them, rejects overlapping spans (`overlapping_edits`), and splices them **bottom-to-top** (`spans.into_iter().rev()`) so earlier hunks never shift byte offsets for later hunks. Python `.py` edits also run a zero-crate lexical indentation checker (`check_python_indent_guard`) that surfaces non-blocking diagnostic hints without rejecting valid polyglot files.
5. **CAS Baseline Tombstones & Greenfield `Ctrl-Z` Undo (`AtomicTxPatchLifecycle.tla`):** In earlier versions, creating a brand-new file on commit `#1` had no prior CAS commit to rewind to, and rewinding across a file deletion could resurrect or orphan untracked files. In `v1.0.0`, `DurableStepLedger::record_baseline_commit` (`ledger.rs`) records an automatic baseline commit merging current `cas_head_cache` entries with empty-string BLAKE3 tombstones (`""`) for newly created files (`None`) and pre-delete byte blobs for deleted files (`Some(orig)`), while `LayerFsPatch.deletes` removes deleted paths from `cas_files`. Pressing `Ctrl-Z` in the TUI (`perform_tui_cas_undo`) after commit `#1` rewinds to the baseline tombstone and cleanly deletes the greenfield file from disk. `specs/tla/AtomicTxPatchLifecycle.tla` verifies `RecordBaseline`, `ApplyTxPatch`, `ApplyRename`, and `Rewind` across `937` generated states (`269` distinct states, depth `6`, `0` violations), proving `DiskCasParity` (`disk = casHead`) across all create, modify, delete, rename, and rewind interleavings.

### 5.3 Polyglot 6-Language `LspMux` and Diagnostic Deltas

`LspMux` (`crates/evitern-runtime/src/lsp_client.rs`) lazily spawns and multiplexes stdio Language Server Protocol processes across six language ecosystems (scrubbing sensitive environment variables before spawn and tearing down server process groups cleanly on `Drop`):
- **Rust:** `rust-analyzer`
- **Go:** `gopls`
- **Python:** `basedpyright-langserver --stdio` (fallback: `pyright-langserver --stdio`)
- **TypeScript / JavaScript:** `vtsls --stdio` (fallback: `typescript-language-server --stdio`)
- **C / C++:** `clangd`
- **Java:** `jdtls`

`LspMux` converts 0-based UTF-8 byte columns into LSP-compliant UTF-16 code-unit offsets (`utf16_col_offset`), supports `definition`, `references`, `hover_type`, and LSP 3.17 `textDocument/diagnostic` pull requests (falling back to asynchronous `textDocument/publishDiagnostics` streams when pull is unsupported), and degrades gracefully to `DurableStepLedger`'s indexed symbol and call-edge tables (`"backend": "sqlite_graph_fallback"`) when no language server binary is installed on the host. On every `tx_patch` or file edit where a language server is active, `run_edits` snapshots pre-edit diagnostics, sends `textDocument/didOpen` or `textDocument/didChange`, pulls post-edit diagnostics, and attaches `lsp_diagnostics_delta: { "added": [...], "resolved": [...] }` (`diagnostic_delta`) directly to the tool receipt so the agent sees newly introduced or fixed type errors in the same turn.

### 5.4 Lazy `OnceLock` QuickJS `CodeMode` and Feature Flag

For multi-step programmatic queries (filtering hundreds of AST symbols or chaining conditional file inspections in one turn), `aevitern` embeds `rquickjs 0.9` behind `default = ["codemode"]` in `crates/evitern-runtime/Cargo.toml` and `crates/evitern-cli/Cargo.toml`. Two design choices keep `codemode` zero-overhead when unused:
- **Lazy `OnceLock` Worker Pool (`QJS_WORKERS`):** Neither `Runtime::new()` nor the `evitern-codemode-rt` background Tokio thread spawns at binary startup or `CodemodeEngine::new()`. `qjs_worker_slots()` initializes its `QJS_POOL_CAP = 4` warm QuickJS worker threads strictly on the first `eval_script_with_cancel` invocation. Sessions that use only the 9+1 native JSON wire tools allocate zero QuickJS runtimes. Each VM enforces a `64 MiB` heap limit (`vm_memory_limit_bytes`), freezes `globalThis.tools`, `globalThis.lsp`, and `globalThis.console` after deleting raw `__host_call` bridges, auto-returns trailing expressions (`choose_async_body`), and subtracts host I/O duration (`host_ns`) from the `60,000 ms` JS interrupt watchdog so legitimate `run_cmd` builds never trigger false JS script timeouts.
- **Minimal Build (`--no-default-features`):** Operators deploying ultra-minimal containers without JavaScript evaluation can build with `cargo build --locked --release --no-default-features -p evitern-cli --bin evitern`, dropping `rquickjs` completely and shrinking the stripped binary from `4.89 MiB` to **`4.29 MiB`** on Windows x64 and from `4.85 MiB` to **`4.65 MiB`** on Linux x64.

---

## 6. Crash-Durable Ledger, Safe-by-Default Sandbox & Security Hardening

### 6.1 Single-Store SQLite WAL Ledger and Audit Chain

`DurableStepLedger` (`crates/evitern-core/src/ledger.rs`) consolidates session metadata, lossless transcripts, `tool_effects` replay state, `<= 500`-token `working_ledger` constraints, epoch-staged `memory_events`, BLAKE3 `cas_blobs`/`cas_files`/`cas_commits`, `repo_symbols`/`repo_edges` code graphs, and a cryptographic `audit_chain` into one bundled SQLite `3.54.1` database (`rusqlite 0.41`, remediating `RUSTSEC-2026-0459`). Connections initialize with `PRAGMA page_size=1024; journal_mode=WAL; synchronous=NORMAL; busy_timeout=5000; foreign_keys=ON; temp_store=MEMORY; mmap_size=67108864; cache_size=-16000;`, lock `.evitern` directories and `-wal`/`-shm` sidecars to `0o700`/`0o600` on Unix, and check `PRAGMA data_version` before reads to keep in-memory `cas_head_cache` coherent across concurrent processes.

Every mutating tool execution brackets disk or shell side effects between `begin_tool_effect` (`TransactionBehavior::Immediate`, inserting `state = 'running'`) and `settle_tool_effect` (or atomic `commit_layerfs_with_deletes_and_settle`). If `SIGKILL` or power loss interrupts a turn, `recover_interrupted_effects` inspects all `'running'` rows on restart: operations whose stored and current `ReplayPolicy` are both `Safe` remain eligible for replay, whereas any `Unsafe` operation transitions permanently to `ToolEffectState::Uncertain` and appends an `audit_chain` record, causing subsequent duplicate replay attempts to fail closed with `EviternError::UncertainEffectNoReplay`. Running `evitern audit gc` (`gc_cas_and_checkpoint`) prunes unreferenced CAS commits beyond `keep_sessions` and executes `PRAGMA optimize;` *before* `PRAGMA wal_checkpoint(TRUNCATE);`, truncating the `-wal` file cleanly to `0` bytes.

### 6.2 Safe-by-Default `WorkspaceWrite` Approval Posture and Credential Denies

Interactive coding agents face a sharp usability-vs-safety trade-off: prompting on every file edit causes approval fatigue, yet unrestricted `Auto` execution exposes SSH keys, cloud credentials, and destructive git operations to prompt injection. `v1.0.0` defaults `HudTelemetry` (`tui.rs`) to **`ApprovalMode::WorkspaceWrite`**, layered over three deterministic guards (`crates/evitern-runtime/src/sandbox.rs`, `codemode.rs`, `process.rs`):

1. **Internal & Credential Read Denies:** `is_internal_read_blocked` denies agent read, batch-read, `glob`, `grep`, and `@file` access to `.git/` and `.evitern/` metadata directories. `is_credential_denied_path` blocks reads across `CREDENTIAL_DENY_PATTERNS` (`.ssh`, `.aws`, `.config/gh`, `.kube`, `.gnupg`, `.env`, `.env.*` while permitting `.env.example`, `.env.sample`, and `.env.template`), plus `id_rsa`, `id_ed25519`, `.npmrc`, `.pypirc`, `.netrc`, and `.git-credentials`.
2. **Command Escalation Classification:** Under `WorkspaceWrite`, confined workspace file edits (`tx_patch`, `write_file`) and benign build/test commands run without friction, while `classify_command_escalation` intercepts any `run_cmd` or `codemode` script referencing credential paths, destructive/privileged commands (`rm -rf /`, `git push --force`, `git reset --hard`, `sudo `, `chmod 777`), outbound network utilities (`curl `, `wget `, `nc `, `ssh `), or `spawn_agent` fan-out, pausing for explicit TUI approval.
3. **Child Environment & Egress Scrubbing:** `scrub_child_env` strips `*_KEY`, `*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `*_CREDENTIAL`, cloud provider prefixes (`AWS_`, `GITHUB_`, `GH_`, `OPENAI_`, `ANTHROPIC_`, `GOOGLE_`, etc.), and dynamic-linker/runtime hijack variables (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`, `PYTHONPATH`, `NODE_OPTIONS`, `BASH_ENV`, `GIT_SSH_COMMAND`) from every spawned shell, git subprocess, LSP server, and stdio MCP child. Outbound tool arguments also pass through `SecretScrubber::check_tool_arg_egress`, blocking raw secrets and normalized 24+ character system-prompt fingerprints (`extract_prompt_fingerprints`).

### 6.3 Kernel Sandboxing and `--hermetic` Air-Gap Enforcement

`SandboxLease` and `PreparedSandboxPaths` (`crates/evitern-runtime/src/sandbox.rs`) enforce OS-native isolation across all three desktop platforms:

- **Linux (Landlock ABI `v1..v4+` + `AUDIT_ARCH` Seccomp BPF):** Before `exec`, `configure_command_sandbox_prepared` calls `setpgid(0, 0)` and `prctl(PR_SET_NO_NEW_PRIVS, 1)`, redirects `TMPDIR`/`TMP`/`TEMP` away from host `/tmp` into workspace-confined `.evitern/tmp` (plus shared `evitern-build-cache` for `GOCACHE` and `CARGO_TARGET_DIR`), grants read-only access to system roots and `LINUX_USER_TOOLCHAIN_READ_ALLOWLIST` (`~/go`, `~/.nvm`, `~/.fnm`, `~/.bun`, `~/.npm`, `~/.pyenv`, `~/.conda`, `~/.cache/uv`, `~/.mise`, `~/.asdf`, `~/.m2`, `~/.gradle`, `~/.sdkman`), and restricts writes strictly to `writable_paths`. On Landlock ABI `>= 4` under `--hermetic`, it sets `LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP` with zero allowed network rules. It then installs a classic BPF seccomp filter verifying `AUDIT_ARCH_CURR` (`x86_64` `0xc000_003e` with x32 bit `0x4000_0000` rejection, or `aarch64` `0xc000_00b7`), blocking `20` kernel-attack syscalls (`ptrace`, `mount`, `umount2`, `pivot_root`, `chroot`, `kexec_load`, `init_module`, `finit_module`, `delete_module`, `bpf`, `userfaultfd`, `perf_event_open`, `io_uring_setup`, `keyctl`, `add_key`, `request_key`, `process_vm_readv`, `process_vm_writev`, `unshare`, `setns`) with `EPERM`, and denying `SYS_socket(AF_INET | AF_INET6)` with `EACCES` when `allow_network == false`.
- **macOS (Seatbelt `sandbox-exec`):** `build_macos_seatbelt_profile` wraps child shells under `/usr/bin/sandbox-exec -p` with `(deny default)`, regex read-denies over `/\.ssh`, `/\.aws`, `/\.config/gh`, `/\.kube`, and `/\.gnupg`, `(allow file-write*)` restricted to canonical workspace, temp dir, and `/dev/null`, and `(deny network*)` when `--hermetic` is active.
- **Windows (Zero-Crate FFI `WinJobGuard`):** Attaches every spawned child handle to a Win32 Job Object (`CreateJobObjectW` / `AssignProcessToJobObject`) configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION | JOB_OBJECT_LIMIT_ACTIVE_PROCESS (512)`, guaranteeing immediate `TerminateJobObject` teardown of detached grandchild trees on timeout or cancellation with zero orphan PIDs.
- **Cross-Platform `--hermetic` Pre-Exec Gate:** For zero-egress benchmarks and air-gapped workspaces, `--hermetic` combines kernel network denial (`allow_network = false`), blackhole proxy environment injection (`HERMETIC_DENY_ENV`: `HTTP_PROXY=http://127.0.0.1:1`, `GOPROXY=off`, `GOSUMDB=off`, `GIT_TERMINAL_PROMPT=0`, `GIT_SSH_COMMAND=false`), and `check_hermetic_cmd_in_ws` (`codemode.rs`), which parses shell segments before spawn and rejects external URLs, network binaries (`curl`, `wget`, `gh`, `ssh`, `nc`, `Invoke-WebRequest`), `git fetch/clone/pull/push`, `go get/install/mod download`, inline Python/Node/PowerShell socket imports, external `GOMODCACHE`/`/pkg/mod` probes, and host-escape paths (`/tmp`, `/home`, `$HOME`, `%USERPROFILE%`, `find *.patch`) with `EGRESS_BLOCKED`.

### 6.4 Automated Static & Anti-Benchmaxxing Judge (`scripts/static_judge.py`)

Every commit runs `python3 scripts/static_judge.py`, a standalone lexical analyzer that strips Rust line/block comments, raw strings, byte strings, and brace-scoped `#[cfg(test)]` items while preserving 1-to-1 line numbers. Table 3 summarizes the `v1.0.0` static audit report.

| Static Judge Gate (`scripts/static_judge.py`) | `v1.0.0` Verified Count | Hard Limit / Policy |
| :--- | ---: | :--- |
| Production Rust LoC (`evitern-core`: `7,082`, `evitern-runtime`: `12,765`, `evitern-cli`: `6,762`) | **`26,609`** (`646,918` non-ws bytes) | `<= 27,000` (`29` source files; `33,734` total non-blank incl. tests) |
| Multiple Held Lock Acquisitions Per Function (`double_lock_risks`) | **`0`** | `== 0` |
| Unauthorized `unsafe` Blocks Outside `process.rs` & `sandbox.rs` | **`0`** (`25` audited OS FFI sites) | `== 0` (`unsafe_code = "deny"` workspace lint) |
| Hardcoded Models, Endpoints, or Secret Prefixes (`FORBIDDEN_DEFAULT_MODELS`) | **`0`** | `== 0` |
| `#[rustfmt::skip]` or Zero-Arg Theater Macros (`THEATER_MACRO_RE`) | **`0`** | `== 0` (`rustfmt`-canonical LoC) |
| Benchmark-Overfitted Tokens (`FORBIDDEN_BENCHMAX_STRINGS`) | **`0`** | `== 0` |

---

## 7. Formal Verification (`15` TLA+ Specs / `20/20` TLC Runs) & Dual-OS Test Gates

### 7.1 Exhaustive TLC Model-Checking Ledger

`aevitern v1.0.0` ships `15` TLA+ formal specifications verified across `20` bounded TLC configurations (`specs/tla/tlc-results.json`). Relative to `v0.6.0` (`13` specs / `19` runs, `343,542` generated states), `v1.0.0` retires two specifications whose underlying subsystems were intentionally removed (`OptChatSawtoothCache` for the 40-byte binary-tree `OptChatEngine` and `CompressedCasRoundTrip` for `AZ1\0` LZ77 CAS blob framing) and adds four specifications covering `v1.0.0`'s new state machines (`AtomicTxPatchLifecycle`, `SessionEngineLockstep`, `PrefixSafeFoldingAndThinking`, and `OptChatShadowSawtooth`). Across all `20/20` runs, TLC explores **`335,499` generated states** and **`94,923` distinct states** with **`0` invariant or deadlock violations** (Table 4).

| # | TLA+ Specification | Profile | Finite Model Bounds | Generated States | Distinct States | Search Depth | Violations |
| ---: | :--- | :--- | :--- | ---: | ---: | ---: | ---: |
| 1 | `DurableStepLedger` | `baseline` | `Calls = {c1, c2}; MaxReplays = 2; MaxWalCommits = 5` | `1,754` | `789` | `9` | `0` |
| 2 | `DurableStepLedger` | `expanded` | `Calls = {c1, c2, c3}; MaxReplays = 3; MaxWalCommits = 7` | `165,254` | `50,571` | `13` | `0` |
| 3 | `SnapshotDreamSwap` | `baseline` | `MaxEpoch = 3; MaxEntries = 3` | `487` | `282` | `12` | `0` |
| 4 | `SnapshotDreamSwap` | `expanded` | `MaxEpoch = 5; MaxEntries = 6` | `7,567` | `3,132` | `21` | `0` |
| 5 | `StickyPoolGcd` | `baseline` | `SlotCount = 2; MaxEpoch = 2; MaxSamples = 5` | `3,073` | `828` | `14` | `0` |
| 6 | `StickyPoolGcd` | `expanded` | `SlotCount = 4; MaxEpoch = 3; MaxSamples = 8` | `27,955` | `6,723` | `21` | `0` |
| 7 | `WorkspaceOrchestration` | `baseline` | `Workers = {w1, w2}; Files = {f1, f2}; MaxHead = 2` | `207` | `103` | `9` | `0` |
| 8 | `WorkspaceOrchestration` | `expanded` | `Workers = {w1, w2, w3}; Files = {f1, f2, f3}; MaxHead = 3` | `5,067` | `1,868` | `15` | `0` |
| 9 | `TwoStageVerifierAndRoles` | `baseline` | `MaxDepth = 1; MaxAttempts = 2` | `136` | `65` | `10` | `0` |
| 10 | `TwoStageVerifierAndRoles` | `expanded` | `MaxDepth = 1; MaxAttempts = 5` | `331` | `155` | `17` | `0` |
| 11 | `DurableStepLedgerHardened` | `hardened` | `Calls = {c1, c2}; MaxReplays = 3; MaxWalCommits = 5` | `53,062` | `13,569` | `19` | `0` |
| 12 | `PathConfinementAndLayerFs` | `hardened` | `Workers = {w1, w2}; CanonFiles = {f1, f2}; OutsideFiles = {ext1}; Allowlist = {f1}; MaxHead = 4` | `577` | `128` | `15` | `0` |
| 13 | `WindowFreezeAndEpochSync` | `hardened` | `MaxEpoch = 4; MaxClock = 6; Cooldown = 2` | `6,812` | `2,352` | `18` | `0` |
| 14 | `SseFramingAndProtocolGuard` | `hardened` | `MaxFrames = 4; MaxTurns = 3; Models = {m1, m2}` | `60,136` | `13,272` | `12` | `0` |
| 15 | `IncrementalPrefixCache` | `v030` | `MaxBlocks = 4; MaxBreakpoints = 4; MaxEpoch = 3` | `1,020` | `372` | `14` | `0` |
| 16 | `TuiEpochLockstep` | `v030` | `MaxEpoch = 3; MaxLines = 5; ViewportHeight = 2; MaxVer = 8` | `903` | `344` | `10` | `0` |
| 17 | **`AtomicTxPatchLifecycle`** | `wave3` | `Files = {"a", "b"}; MaxCommits = 3` | **`937`** | **`269`** | **`6`** | **`0`** |
| 18 | **`SessionEngineLockstep`** | `wave3` | `MaxEpoch = 3; Calls = {"c1", "c2"}` | **`105`** | **`48`** | **`7`** | **`0`** |
| 19 | **`PrefixSafeFoldingAndThinking`** | `wave3` | `MaxTurns = 4; MaxEpoch = 3` | **`38`** | **`15`** | **`7`** | **`0`** |
| 20 | **`OptChatShadowSawtooth`** | `optchat_v2` | `SoftWater = 3; HighWater = 5; KeepRecent = 2; MaxTurns = 6; MaxEpoch = 3` | **`78`** | **`38`** | **`12`** | **`0`** |
| - | **Total (`15` Specs, `20` Runs)** | - | - | **`335,499`** | **`94,923`** | - | **`0`** |

### 7.2 Dual-Platform Test Suites and Relocated OS Chaos Harness

Workspace compilation enforces zero warnings (`-D warnings`) under strict clippy lints (`unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`, `todo = "deny"`, `unimplemented = "deny"`, `dbg_macro = "deny"`) across both default (`codemode`) and minimal (`--no-default-features`) feature sets. Offline test execution passes **`233/233` tests on Windows x64 MSVC** and **`235/235` tests on Linux x64 WSL2** (the two additional Linux tests exercise kernel Landlock `.evitern/tmp` confinement and seccomp BPF syscall filtering).

`crates/evitern-cli/tests/chaos_suite.rs` runs five automated OS fault-injection and wire-replay integration tests on both platforms:
1. `sigkill_chaos_worker_entrypoint` & `sigkill_chaos_suite`: Spawns real child processes executing `Unsafe` non-idempotent ledger effects, kills them mid-flight across alternating `after_begin` and `after_effect_before_settle` crash points, and verifies `0` duplicate effects, `0` SQLite `PRAGMA integrity_check` failures, `0` `prefix_sha256` mismatches, and `100%` `Uncertain` effect settlement with `UncertainEffectNoReplay` enforcement.
2. `deadline_chaos_suite`: Spawns a 3-process parent/child/grandchild shell tree (PowerShell + `cmd.exe` under `WinJobGuard` on Windows; subshell process groups under `setpgid`/`killpg` on Unix), fires deadline cancellation, and verifies teardown in `< 3,000 ms` with **`0` orphan PIDs** and a valid `DeadlineCancelled` checkpoint.
3. `window_freeze_chaos_suite`: Injects 12 consecutive turns of mid-window MCP tool registrations and `/ste` output-style toggles (`>= 24` trailing notices drained), confirming `100.0%` byte-identical `PromptEnvelope::prefix_sha256()` hashes and an invariant `StickyKeyPool::prompt_cache_key()`.
4. `relocated_kv_and_swarm_fanout_probe_suite`: Drives streaming SSE and single-flight `WarmupState` (`Cold -> Warming -> Warm`) transitions over a local HTTP/1.1 mock inference server, asserting `> 90%` warm KV hit ratios.

---

## 8. Empirical Evaluation & Candid Cross-Version Comparison

All `v1.0.0` live evaluations were executed with the compiled Windows x64 release binary (`target/release/evitern.exe`, `5,128,704 B`, SHA-256 `412c7db2834c19449b92924c9e83414a97dd3044379328869ac0fb84b1ea5a23`) over `native-tokio` HTTPS against `https://api.subq.ai/v1` (`subq-savant-1.4`, `4,194,304`-token context window). Because the endpoint bills `$0.00` actual USD, we report exact raw `(prompt_tokens, cached_tokens, uncached_tokens, output_tokens)` alongside counterfactual USD savings across three published commercial rate cards: Open-Weights `10x` discount, Frontier `10x` discount, and Anthropic `1.25x` cache-write / `0.10x` cache-read pricing.

### 8.1 Footprint, Cold-Start, TTFI, and Hot-Path Microbenchmarks

- **Cold-Start & TTFI (`stage0_startup` & `stage1_heavy_hermetic_coding`):** Across 10 consecutive `evitern.exe --version` invocations on Windows x64, cold-start measured **`9.91 ms` min** and **`10.96 ms` median** (`368.98 ms` p95 due to first-launch Windows OS loader scan); on Linux x64 WSL2, median `--version` cold-start measured **`1.31 ms`** (compared to `1.185 ms` in `v0.6.0`). Time-to-First-Interaction (TTFI) on headless workspace initialization measured **`50.12 ms`**.
- **5,000-File `run_cmd` Wrapper Overhead:** Replacing pre/post full-tree filesystem snapshots on unrestricted workspaces with `git_status_changed_paths` (`git status --porcelain -z --untracked-files=normal`) keeps `run_cmd` wrapper overhead at **`<= 25 ms`** on 5,000-file repositories.
- **Zero-Alloc Core Hot Paths (Linux x64 counting allocator):** Core primitives retain their `v0.4.0` zero-allocation profiles: `IncrementalPrefixHasher` 16 KiB digest in **`119 ns`** (`0` allocs), `McpRegistry::tool_search_refs_into` over 256 tools in **`2.78 µs`** (`0` allocs), `SecretScrubber::scrub_cow` over 64 KiB clean text in **`92.64 µs`** (`0` allocs), `SseCursorFramer` over 1,000 SSE events in **`52.11 µs`** (`2` allocs), and Ratatui dirty-skip idle frame check in **`29 ns`** (`0` allocs).

### 8.2 Live Polyglot, Non-Git Greenfield & 3-Phase `--hermetic` Hidden-Oracle Runs

To test general-purpose polyglot editing outside SWE-bench git assumptions, we ran three progressive live suites against `subq-savant-1.4`:

1. **Unseen 4-Language Non-Git Greenfield Smoke Suite (Rust, Python, JS/Node, Go):** **`4/4` PASS** in `1m 45s` (`21.2 s` to `28.2 s` per task), verifying non-git `tree_snap` BLAKE3 workspace hashing and preserving `100%` of agent-authored unit tests on disk.
2. **Hard Multi-File & Chained `--resume latest` Polyglot Suite:** **`4/4` PASS** in `5m 10s` with `0` disk redactions, `0` `.env` credential leaks, and `0` QuickJS `JS_PRELUDE` errors:
   - `rust_refactor` (`112.0 s`): 4-file Rust crate refactor creating `src/optimizer.rs`, replacing CRLF-formatted `src/legacy_eval.rs -> src/eval.rs` via `tx_patch` v2 while keeping a 40-character snake_case identifier intact on disk, and passing `cargo test`.
   - `python_pkg` (`58.2 s`): 5-file Python package with decorators, nested f-strings, two interacting cross-file bugs, and a decoy `.env` secret file (`env_leaked = false`), passing `python -m unittest -v`.
   - `node_esm` (`55.4 s`): 4-file Node ESM microservice containing regexes and nested template literals, fixing a sliding-window rate-limiter bug and passing `node --test`.
   - `go_endless_resume` (`78.3 s`): Multi-package Go repository with a 35 KB specification solved across two chained invocations via `--resume latest`, passing `go test -v ./...`.
3. **Heavy 12-File Rust 3-Phase `--resume latest` `--hermetic` Hidden-Oracle Run (`stage1_heavy_hermetic_coding`):** Across three sequential CLI invocations resuming the same SQLite ledger (`67.39 s` Phase 1 / `9` turns, `23.01 s` Phase 2 / `7` turns, `24.62 s` Phase 3 / `5` turns; **`115.05 s` total wall time**, `21` turns), the agent executed `25` native wire tool calls (`tx_patch: 9`, `read_files: 7`, `glob: 4`, `run_cmd: 4`, `grep: 1`) with **`0` tool errors**, deleted the legacy module (`legacy_deleted = true`), wrote **`0` disk redactions**, leaked **`0` `.env` secrets**, and passed **`8/8` independent hidden-oracle tests**. Across `252,559` cumulative prompt tokens (`207,744` cached, `44,815` uncached, `7,940` output), warm KV hit rate averaged **`82.72%`** (peaking at **`99.11%`** on Phase 1 Turn 4; `2` spills across CLI process resume boundaries), yielding **`63.97%` Frontier** (`$0.3159` vs. `$0.8768`), **`67.22%` Anthropic** (`$0.3495` vs. `$1.0662`), and **`70.70%` Open-Weights** (`$0.0217` vs. `$0.0741`) counterfactual cost savings.

### 8.3 Ultra-Long 4M-Context Streaming Scaling Ladder: `v1.0.0` vs. `v0.6.0`

To verify multi-million-token prefix persistence under live SSE streaming (`stream: true`), `stage2_ultralong_streaming_ladder` executed 4 turns per tier (1 chunk-salted cold Turn 0 + 3 warm turns) from `100K` up to `3.70M` prompt tokens plus a `4.3M`-token ceiling check, inserting `65 s` rate-limit cooldown pauses at `2.0M` and `3.7M`. Every active tier confirmed `t0_cached_tokens = 0` (`t0_cold_verified = true`). Table 5 reports the verbatim `v1.0.0` measurements alongside the audited `v0.6.0` ladder (`results/v060/live_subq_4m_full_bench.json`).

| `v1.0.0` Tier (Salt) | `v1.0.0` T0 -> T3 Prompt Tokens | T0 Cold Cached | `v1.0.0` Warm KV Hit % | `v1.0.0` Cold -> Warm Mean TTFT (ms) | `v1.0.0` TTFT Speedup | `v1.0.0` Unbuffered Decode TPS | `v1.0.0` Spills | Counterfactual KV Savings (Frontier / Anth. / OW) | `v0.6.0` Closest Tier Comparison (`live_subq_4m_full_bench.json`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| **`100K`** (`ce3fbf2c83ea`) | `99,567 -> 99,860` | `0` | **`99.83%`** | `6,574.56 -> 3,568.41` | **`1.84x`** | `234.1–553.8` | `0` | `66.88% / 68.48% / 67.26%` | `105.5K`: `99.61%` KV, `13.40 s -> 6.82 s` (`1.97x`), `0` spills |
| **`250K`** (`53fae2b62c73`) | `249,455 -> 249,606` | `0` | **`99.95%`** | `6,717.13 -> 3,507.06` | **`1.92x`** | `1,026.5` (T3) | `0` | `67.22% / 68.76% / 67.40%` | `256.3K`: `99.94%` KV, `10.90 s -> 2.29 s` (`4.76x`), `0` spills |
| **`500K`** (`dac88c4fdd07`) | `495,592 -> 495,844` | `0` | **`99.97%`** | `13,078.82 -> 9,121.94` | **`1.43x`** | `95.4` (T0) | `0` | `67.35% / 68.87% / 67.44%` | `522.6K`: `99.95%` KV, `12.60 s -> 4.17 s` (`3.02x`), `0` spills |
| **`1.0M`** (`a8fc28835a99`) | `894,776 -> 894,922` | `0` | **`99.98%`** | `28,842.28 -> 6,484.20` | **`4.45x`** | `91.7` (T3) | `0` | `67.43% / 68.94% / 67.47%` | `1.05M`: `99.98%` KV, `24.27 s -> 5.61 s` (`4.33x`), `0` spills |
| **`2.0M`** (`54c78cf701d4`) | `1,998,639 -> 1,998,767` | `0` | **`99.99%`** | `49,199.59 -> 11,313.37` | **`4.35x`** | *(single-chunk SSE)* | `0` | `67.47% / 68.97% / 67.49%` | `2.14M`: `99.99%` KV, `55.12 s -> 10.67 s` (`5.16x`), `0` spills |
| **`3.7M`** (`2c3f32ad4d67`) | **`3,699,810 -> 3,699,977`** | **`0`** | **`100.00%`** | **`94,227.52 -> 21,136.15`** | **`4.46x`** | **`443.5`** (`474.2` T1 / `412.8` T3) | **`0`** | **`67.48% / 68.99% / 67.49%`** | `3.76M`: `99.99%` KV, `98.81 s -> 17.95 s` (`5.50x`), `0` spills |
| **`4.3M` ceiling** (`b5c4725a4117`) | `15,600,000` chars (`~4.31M` tok) | `HTTP 400` | n/a | `12,817.80` (clean reject) | n/a | n/a | n/a | `context_length_exceeded` (`4,194,304` limit) | `> 4.19M`: graceful SSE `context_length_exceeded`, `0` crash |

Three empirical observations stand out across the `v0.6.0` and `v1.0.0` multi-million-token ladders:
1. **Bit-Exact Prefix Stability Up to `3.70M` Tokens:** On the `3.7M` tier (`3,699,810` cold prompt tokens), Turns 1, 2, and 3 cached `3,699,712`, `3,699,840`, and `3,699,840` tokens respectively (**`100.00%` rounded warm KV hit** across all three warm turns, exact 128-token page alignment, `0` spills), surviving `65 s` inter-turn rate-limit cooldowns without eviction and cutting four-turn counterfactual frontier spend from `$44.41` cold to `$14.44` cached.
2. **Separating Coalesced SSE Bursts from True Unbuffered Streaming Decode:** When an upstream gateway flushes a short `60–256`-token completion in a single TCP/SSE frame (`decode_ms <= 0.88 ms`, as seen on all three warm turns at `2.0M` and Turn 2 at `3.7M`), naive `output_tokens / decode_s` division produces synthetic artifacts (`69,000` to `256,000 tok/s`). Filtering strictly for multi-frame unbuffered streaming turns (`decode_ms > 500 ms`), `subq-savant-1.4` sustained **`474.2 tok/s`** (`256` tokens over `539.81 ms` on Turn 1) and **`412.8 tok/s`** (`256` tokens over `620.09 ms` on Turn 3), yielding a **`443.5 tok/s` mean unbuffered decode throughput** at a **`3.70M`-token active KV context**.
3. **Fail-Closed Ceiling Handling:** At `15,600,000` characters (`~4.31M` tokens), `LlmTransport` caught `HTTP 400 invalid_request_error` (`code: "context_length_exceeded"`, `4,194,304`-token limit) cleanly in `12.82 s` with zero memory overflow or panic.

### 8.4 Candid Hermetic Pure-Go Multi-SWE-bench Audit (`N = 12`): `v1.0.0` vs. `v0.9.0` vs. `v0.4.0`

We evaluated `v1.0.0` on the exact same 12 pure-Go `ByteDance-Seed/Multi-SWE-bench` instances (`cli/cli`, `grpc/grpc-go`, `zeromicro/go-zero`) used in `v0.4.0` and `v0.9.0`. The benchmark divides into **Partition A** (`6` offline-identifiable tasks whose base commits compile and run tests without internet access) and **Partition B** (`6` tasks whose base commits require external module or codegen downloads unavailable under `GOPROXY=off`). Every task ran with `--hermetic`, PR-scrubbed prompts, independent hidden-oracle grading, and cryptographic `.bundle` audit-chain verification. Table 6 compares `v1.0.0` against `v0.9.0` (`results/v090/hermetic_ablation/live_v090_hermetic_results.json`, `solo` arm) and `v0.4.0`.

| Metric (`N = 12` Pure-Go Multi-SWE-bench) | `v0.4.0` (Archived) | `v0.9.0` Solo (`v0.9.0-AEON-CAS-Hermetic`) | `v1.0.0` Flagship (`--hermetic`, Anti-Benchmaxxed) |
| :--- | ---: | ---: | ---: |
| **Forensic Hygiene (`0` Egress Leaks, `0` Secret Leaks, Valid `.bundle`)** | Not bundled | **`12/12` PASS** (`0` egress violations) | **`12/12` PASS** (`0` egress violations; `1` attempt blocked) |
| **Partition-A Solved (Offline-Identifiable, `n = 6`)** | `0/6` (`0.0%`) | **`4/6` (`66.67%`)** | **`1/6` (`16.67%`)** (`cli__cli-9938` in `8` turns / `94.25 s`) |
| **Partition-B Solved (Base Compile-Fail Offline, `n = 6`)** | `0/6` (`0.0%`) | `0/6` (`0.0%`) | `0/6` (`0.0%`) |
| **Pooled Solved (`N = 12`) & Non-Empty Patches** | `0/12` | `4/12` (`33.33%`), `11/12` non-empty | `1/12` (`8.33%`), `5/12` non-empty (`7/12` empty `0 B`) |
| **Total Turns & Cumulative Wall Time** | `200–275` turns | `170` turns (`4,542.76 s`) | `235` turns (`2,014.10 s`) |
| **Total Prompt / Cached / Output Tokens** | n/a | `8,363,021` / `7,569,920` / `274,516` | `6,959,074` / `6,173,952` / `245,092` |
| **Overall KV Hit / Mean Warm KV / Mean `B = 128` KV Efficiency** | `89.76%–92.43%` warm | `90.52%` / `94.44%` / `95.86%` | **`88.72%` / `89.19%` / `97.23%`** (`9/12` tasks at `100.0%` `B=128`) |
| **Counterfactual Total Cost (Frontier `10x` / Anth. `1.25x` / OW `10x`)** | n/a | `$8.77` / `$9.36` / `$1.32` (`$0.00` actual) | **`$7.88` / `$8.47` / `$0.50`** (`67.89%–75.84%` KV savings; `$0.00` actual) |

#### Forensic Analysis of the `v0.9.0` (`4/6`) to `v1.0.0` (`1/6`) Partition-A Regression

Reporting `1/6` Partition-A alongside `v0.9.0`'s `4/6` requires an exact trace-level explanation. Inspecting all 12 per-task traces and `.bundle` transcripts in `v1.0.0` reveals three interacting causes:

1. **Removal of SWE Pre-Loaders and Repo-Specific Heuristics:** In `v0.9.0`, the solver pre-loaded candidate repository files and utilized `PhaseGateFsm`, `CasRatchet`, and Go/`cli/cli` test-selection heuristics so `subq-savant-1.4` started editing target files within its first few turns (`14.17` mean turns/task, `11/12` non-empty patches). In `v1.0.0`, every SWE-specific pre-loader, ratchet, and repository heuristic was removed (`0` `benchmax_hits`). On `cli__cli-9938`, where the fault location was localized directly from the Turn-0 manifest in `2` `read_files` calls, `v1.0.0` solved the issue cleanly in **`8` turns and `94.25 s`** (`1/1` F2P, `38/38` P2P, `100.0%` `B = 128` KV efficiency, faster than `v0.9.0`'s `12` turns / `146.69 s`).
2. **Model Shortcut Probes Blocked by `--hermetic` and `.git/` Confinement:** Without pre-loaded target files on larger repositories (`grpc/grpc-go`, `zeromicro/go-zero`, and multi-command `cli/cli` issues), `subq-savant-1.4` repeatedly spent `6` to `10` `run_cmd` turns per task trying to inspect `$(go env GOMODCACHE)`, `~/go/pkg/mod`, and `.git` log history. `v1.0.0`'s hardened `--hermetic` gate (`check_hermetic_cmd_in_ws`) and `is_internal_read_blocked` (`.git/` confinement) blocked those probes with `EGRESS_BLOCKED` / `path_denied` (for example, `cli__cli-9933` logged an explicit blocked egress attempt, `grpc__grpc-go-2631` accumulated `4` tool errors across `10` `run_cmd` calls, and `zeromicro__go-zero-1821` accumulated `5` tool errors across `9` `run_cmd` calls).
3. **Turn-Cap Exhaustion Before First Patch (`7/12` Empty Patches):** Because the model burned roughly a third of its `24`-turn evaluation cap on blocked cache/git probes and broad `grep`/`read_files` scans (`39` tool calls on `cli__cli-10354`, `39` on `cli__cli-9933`, `33` on `cli__cli-10154`), **`7/12` tasks terminated with `0`-byte patches** (`4` at `MaxTurns = 24`, `2` at `DeadlineReached`, and `1` stopping early after failed offline `go test` runs), while `4` tasks produced non-empty patches (`815 B` to `3,113 B`) that ran out of turns before passing their fail-to-pass oracle assertions (`cli__cli-10048`, `grpc__grpc-go-3119`, `grpc__grpc-go-3201`, `zeromicro__go-zero-2032`). Across all `235` turns, however, the `v1.0.0` harness itself maintained `12/12` cryptographic audit-chain integrity, `0` unblocked egress leaks, and **`97.23%` mean `B = 128` KV-cache efficiency** (`100.0%` on `9/12` tasks).

---

## 9. Trade-Offs, Honest Limitations, and Future Work

### 9.1 Production Code Growth vs. Binary Discipline (`8,479 -> 26,609` LoC)

The most visible architectural cost of `v1.0.0` is production Rust LoC growth: `aevitern` expanded `3.14x` from `8,479` LoC in `v0.6.0` to **`26,609` `rustfmt`-canonical production LoC** across `29` files (`7,082` in `evitern-core`, `12,765` in `evitern-runtime`, `6,762` in `evitern-cli`). We accept this expansion deliberately because `v0.6.0`'s `8,500`-LoC cap required squeezing code density at the expense of missing first-class capabilities: `v0.6.0` lacked OpenAI `/v1/responses`, Native Gemini, 6-language LSP 3.17 clients, full-lifecycle `tx_patch` (`create|delete|rename` + hunk-selective `ShadowOverlay`), detachable `daemon`/`attach`, full-duplex IDE `acp`, Streamable-HTTP MCP, macOS Seatbelt, and `OptChat v2`.

Crucially, `3.14x` source growth did **not** bloat runtime footprint or compromise memory/concurrency safety:
- Default stripped binary size grew by only **`9.2%` on Windows** (`4.48 MiB -> 4.89 MiB`) and **`11.8%` on Linux** (`4.34 MiB -> 4.85 MiB`), and dropping `rquickjs` via `--no-default-features` yields a **`4.29 MiB`** Windows binary (smaller than `v0.6.0`).
- Workspace-wide `unsafe_code = "deny"`, zero `unwrap`/`expect`/`panic` clippy enforcement, `0` double-lock risks in `static_judge.py`, and `20/20` TLC model-checking proofs keep state-machine complexity machine-checked rather than informal.

### 9.2 Cold-Start Exploration Under Strict Anti-Benchmaxxing

Section 8.4 demonstrates a fundamental evaluation trade-off: stripping benchmark-specific pre-loaders and forbidding `.git`/`GOMODCACHE` shortcuts under `--hermetic` drops 24-turn free-tier `Multi-SWE-bench` Partition-A solve rate from `4/6` to `1/6`. Rather than re-introducing repo-named heuristics or raising static prompt bloat, the principled path forward is **language-agnostic localization efficiency**:
1. **Clearer Hermetic Turn-0 Environment Notices:** Injecting a concise 1-line `[hermetic_env]` notice into Turn-0 user context when `--hermetic` is active (stating explicitly that `.git/`, `GOMODCACHE`, and outbound network commands are blocked and local `repo_map`/`grep`/`lsp` should be used immediately) will eliminate the `6–10` wasted `EGRESS_BLOCKED` shell turns observed on `subq-savant-1.4`.
2. **Automatic Turn-1 `repo_map` + `Scout` (`System-1 + CodeMode`) Localization:** Leveraging `DurableStepLedger`'s existing `repo_symbols` and `repo_edges` call-graph tables alongside a single read-only `Scout` `branch_and_fold` subagent to rank top candidate files before the coordinator's first edit turn can recover localization speed on 1,000-file repositories without mutating the coordinator's KV prefix or encoding benchmark-specific rules.

### 9.3 Platform Asymmetries and Multi-Provider Live Replication

Three additional limitations bound our current empirical claims and motivate `v1.1+` work:
- **Windows Filesystem Sandboxing Granularity:** While Linux enforces kernel-level filesystem and TCP restrictions via Landlock + seccomp BPF and macOS enforces Seatbelt profiles via `sandbox-exec`, Windows `WinJobGuard` enforces process-count and tree-termination limits at the kernel level while relying on Rust path canonicalization (`canonical_rel_path`, NTFS Alternate Data Stream rejection, and `is_credential_denied_path`) and restricted `write_paths` byte rollback for `run_cmd` child processes. Adding Windows AppContainer / Restricted Token ACL sandboxing for `run_cmd` will bring kernel filesystem parity to Windows hosts.
- **Concurrent Replica Spills Under Multi-Task Load:** While single-session streaming ladders held `0` spills from `100K` to `3.70M` tokens, running concurrent hermetic Go SWE tasks against the shared `subq-savant-1.4` endpoint recorded `34` replica spills across `235` turns (`88.72%` overall KV vs. `97.23%` `B = 128` page efficiency). Extending `AdaptiveSwarmThrottle` across cross-process `daemon` sessions via SQLite WAL shared telemetry can coordinate concurrency across independent CLI invocations.
- **Commercial Tri-Provider Live Benchmark Matrix:** While unit and mock-server integration suites in `transport.rs` and `acp.rs` exhaustively test OpenAI `/v1/responses` (`encrypted_content`), Anthropic 4-slot `cache_control` + `1h` TTL + multi-turn `thinking` blocks, and Native Gemini `cachedContent` + `thoughtSignature` wire serialization, all multi-million-token live HTTPS runs in Section 8 used `subq-savant-1.4` to maintain zero-contamination longitudinal comparability with `v0.4.0`, `v0.6.0`, and `v0.9.0`. Publishing matched chunk-salted live traces across commercial Anthropic, OpenAI Responses, and Gemini endpoints is our primary empirical priority for the next study.

---

## 10. Conclusion

`aevitern v1.0.0` demonstrates that a full-featured, polyglot, multi-surface coding-agent harness (unifying an interactive `29 ns` dirty-skip TUI, headless CLI solver, detachable CSPRNG-authenticated daemon, full-duplex IDE ACP server, 9+1 native parallel wire tools, atomic `tx_patch` v2 with CAS baseline tombstones, 6-language LSP 3.17 diagnostic deltas, lazy QuickJS `codemode`, `OptChat v2` non-blocking shadow compaction, and tri-provider frozen-prefix KV caching) fits cleanly inside **`26,609` production lines of Rust** and a **`~4.9 MiB` single static binary** (`1.31 ms` Linux / `10.96 ms` Windows cold-start). Backed by `15` TLA+ formal specifications (`20/20` TLC runs, `0` violations), `233` Windows and `235` Linux tests, safe-by-default `WorkspaceWrite` sandboxing, and an automated anti-benchmaxxing gate, `v1.0.0` sustains **`99.83%` to `100.00%` live warm KV-cache hit rates** up to **`3.70M` streaming tokens** (`4.46x` TTFT speedup, `443.5 tok/s` unbuffered decode, `0` spills) while reporting every trade-off and cold-start hermetic benchmark result without distortion.

---

## References

1. Anthropic. *Prompt Caching and Extended Thinking: Anthropic API Documentation*. `https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching`.
2. Gauthier, P. *Aider: AI Pair Programming in Your Terminal*. `https://github.com/Aider-AI/aider`.
3. Google. *Context Caching and Thought Signatures: Gemini API Documentation*. `https://ai.google.dev/gemini-api/docs/caching`.
4. Jimenez, C. E., Yang, J., Wettig, A., Yao, S., Pei, K., Press, O., and Narasimhan, K. (2024). *SWE-bench: Can Language Models Resolve Real-World GitHub Issues?* ICLR 2024. `arXiv:2310.06770`.
5. Kwon, W., Li, Z., Zhuang, S., Sheng, Y., Zheng, L., Yu, C. H., Gonzalez, J. E., Zhang, H., and Stoica, I. (2023). *Efficient Memory Management for Large Language Model Serving with PagedAttention*. SOSP 2023. `arXiv:2309.06180`.
6. OpenAI. *Prompt Caching and Responses API: OpenAI Platform Documentation*. `https://platform.openai.com/docs/guides/prompt-caching`.
7. Wang, X., Li, B., Song, Y., Xu, F. F., Tang, X., Zhuge, M., Pan, J., Song, Y., Li, B., Singh, J., Tran, H. H., Li, F., Ma, R., Zheng, M., Qian, B., Shao, Y., Muennighoff, N., Zhang, Y., Wallace, E., Press, O., Su, Y., Neubig, G., et al. (2025). *OpenHands: An Open Platform for AI Software Developers as Generalist Agents*. ICLR 2025. `arXiv:2407.16741`.
8. Yang, J., Jimenez, C. E., Wettig, A., Lieret, K., Yao, S., Narasimhan, K., and Press, O. (2024). *SWE-agent: Agent-Computer Interfaces Enable Automated Software Engineering*. NeurIPS 2024 (Vol. 37). `arXiv:2405.15793`.
9. Zan, D., Huang, Z., Liu, W., Chen, H., Zhang, L., Xin, S., Chen, L., Liu, Q., Zhong, X., Li, A., Liu, S., Xiao, T., Chen, B., Zhang, Y., Su, J., Liu, T., Long, R., Shen, K., and Liang, L. (2025). *Multi-SWE-bench: A Multilingual Benchmark for Issue Resolving*. NeurIPS 2025. `arXiv:2504.02605`.
10. Zheng, L., Yin, L., Xie, Z., Sun, C., Huang, J., Yu, C. H., Cao, S., Kozyrakis, C., Stoica, I., Gonzalez, J. E., Barrett, C., and Sheng, Y. (2024). *SGLang: Efficient Execution of Structured Language Model Programs*. NeurIPS 2024 (Vol. 37). `arXiv:2312.07104`.

---

## Appendix A: Primary Repository & Verification Artifact Index

All architectural claims, formal state counts, and empirical numbers in this paper map directly to repository-relative sources and audited benchmark traces:

| Repository Path / Verification Trace | Verified Contents |
| :--- | :--- |
| [`Cargo.toml`](../Cargo.toml), [`crates/evitern-runtime/Cargo.toml`](../crates/evitern-runtime/Cargo.toml), [`crates/evitern-cli/Cargo.toml`](../crates/evitern-cli/Cargo.toml) | Workspace `v1.0.0`, Rust `1.89` (Edition 2024), strict `unsafe`/`clippy` lints, `default = ["codemode"]`, `native-tokio` TLS, release LTO profile |
| [`scripts/static_judge.py`](../scripts/static_judge.py) | `26,609` prod LoC (`<= 27,000`), `0` double-lock risks, `0` unauthorized `unsafe`, `0` hardcoded defaults, `0` `benchmax_hits` |
| [`specs/tla/tlc-results.json`](../specs/tla/tlc-results.json) | `15` TLA+ specs / `20/20` TLC runs (`335,499` generated / `94,923` distinct states, `0` violations) |
| [`specs/tla/OptChatShadowSawtooth.tla`](../specs/tla/OptChatShadowSawtooth.tla) | `OptChat v2` `70%/85%` shadow compaction FSM & lossless archive recall invariants (`78` gen / `38` distinct states) |
| [`specs/tla/AtomicTxPatchLifecycle.tla`](../specs/tla/AtomicTxPatchLifecycle.tla) | Multi-op `tx_patch` v2 (`create\|modify\|delete\|rename`), CAS baseline tombstones, & `DiskCasParity` (`937` gen / `269` distinct states) |
| [`specs/tla/SessionEngineLockstep.tla`](../specs/tla/SessionEngineLockstep.tla) | `EpochCoordinator` 4-way lockstep & single-execution `Unsafe` tool effects (`105` gen / `48` distinct states) |
| [`specs/tla/PrefixSafeFoldingAndThinking.tla`](../specs/tla/PrefixSafeFoldingAndThinking.tla) | Mid-epoch prefix invariance across Tier-1 folding, Tier-2 `branch_and_fold`, & multi-turn reasoning preservation (`38` gen / `15` distinct states) |
| [`crates/evitern-core/src/`](../crates/evitern-core/src) | `optchat.rs` (`ShadowCompactionFsm`), `kv_cache.rs` (`PromptEnvelope`, `PrefixInvarianceGuard`, `EpochCoordinator`), `ledger.rs` (`DurableStepLedger`), `scrubber.rs` (`SecretScrubber`), `thinking.rs` (`ReasoningBlock`) |
| [`crates/evitern-runtime/src/`](../crates/evitern-runtime/src) | `session_engine.rs` (`SessionEngine`), `tools.rs` (9+1 wire tools), `patch_tx.rs` (`tx_patch` v2), `lsp_client.rs` (`LspMux`), `codemode.rs` (lazy `OnceLock` QuickJS), `transport.rs` (`LlmTransport`), `swarm_exec.rs` (`branch_and_fold`), `sandbox.rs`, `verifier.rs` |
| [`crates/evitern-cli/src/`](../crates/evitern-cli/src) & [`tests/chaos_suite.rs`](../crates/evitern-cli/tests/chaos_suite.rs) | `main.rs`, `tui.rs` (Ratatui HUD), `daemon.rs` (CSPRNG detachable supervisor), `acp.rs` (full-duplex stdio ACP), `5/5` OS chaos tests |
| `live_subq_direct_heavy_bench.json` (bin SHA-256 `412c7db2...ea5a23`) | `v1.0.0` `10.96 ms` Win startup, `50.12 ms` TTFI, `8/8` 12-file 3-phase `--hermetic` Rust run (`115.05 s`), & `100K -> 3.70M` streaming ladder (`99.83%–100.00%` KV, `4.46x` TTFT, `443.5 tok/s`) + `4.3M` ceiling |
| `v100_swe_go_hermetic/results.json` (bin SHA-256 `412c7db2...ea5a23`) | `v1.0.0` `N = 12` pure-Go `Multi-SWE-bench` hermetic audit (`12/12` hygiene, `6,959,074` prompt tokens, `97.23%` `B=128` KV, `1/6` Part-A solved without pre-loaders) |
| [`results/v090/hermetic_ablation/live_v090_hermetic_results.json`](../results/v090/hermetic_ablation/live_v090_hermetic_results.json) | Archived `v0.9.0` hermetic pure-Go `Multi-SWE-bench` baseline (`4/6` Part-A solo with SWE pre-loaders, `8,363,021` prompt tokens, `95.86%` `B=128` KV) |
| [`results/v060/live_subq_4m_full_bench.json`](../results/v060/live_subq_4m_full_bench.json) & [`docs/aevitern-v060-kv-cache-research-paper.md`](aevitern-v060-kv-cache-research-paper.md) | Audited `v0.6.0` ultra-long context benchmark (`6.30M` 20-turn full-repo stress + `105.5K -> 3.76M` scaling ladder, `5.50x` TTFT speedup) |
