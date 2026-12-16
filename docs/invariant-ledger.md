# Aevitern Invariant Ledger & Formal Verification Audit

- **Scope:** Full read-only audit of all 22 Rust source files under `crates/` (`evitern-core`, `evitern-runtime`, `evitern-cli`) + 4 new/strengthened TLA+ specifications under `specs/tla/`.
- **Constraint:** Zero modifications made to `crates/`. All empirical counterexamples were compiled and executed against the unmodified workspace crates via an external harness.
- **Summary:** **20 distinct invariants** extracted across 16 modules:
  - **13 `COUNTEREXAMPLE_FOUND`** (reproduced empirically against current `crates/` or verified by exact line-level trace)
  - **3 `PROVEN_TLC`** (sound in current implementation and exhaustively verified by TLC)
  - **4 `NEEDS_PROP_TEST`** (boundary/runtime/OS-level invariants requiring property-based or fault-injection tests during refactoring)
- **TLA+ / TLC Verification (New & Strengthened Specs):** All 4 new specs passed exhaustive TLC verification (`java -XX:+UseParallelGC -cp ~/tools/tla2tools.jar tlc2.TLC -deadlock`) with **0 invariant violations** across **120,587 generated states (29,321 distinct states)**, in addition to the 6 existing baseline/expanded specs.

| Spec | File | Generated States | Distinct States | Depth | Violations |
| :--- | :--- | ---: | ---: | ---: | ---: |
| `DurableStepLedgerHardened` | `specs/tla/DurableStepLedgerHardened.tla` | 53,062 | 13,569 | 19 | 0 |
| `PathConfinementAndLayerFs` | `specs/tla/PathConfinementAndLayerFs.tla` | 577 | 128 | 15 | 0 |
| `WindowFreezeAndEpochSync` | `specs/tla/WindowFreezeAndEpochSync.tla` | 6,812 | 2,352 | 18 | 0 |
| `SseFramingAndProtocolGuard` | `specs/tla/SseFramingAndProtocolGuard.tla` | 60,136 | 13,272 | 12 | 0 |

---

## Invariant Catalog & Minimal Counterexamples

### `INV-01` — LayerFS Canonical Path Normalization & Perdura Read-Before-Write Guard
- **Module:** `crates/evitern-core/src/ledger.rs:1061-1122`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened model proven in `PathConfinementAndLayerFs.tla`, 577 generated / 128 distinct states, 0 violations)
- **Statement:** Every path written via `commit_branch_cas` must normalize canonically (collapsing `//`, `/./`, `\`, trailing `/`) before allowlist and Perdura read-before-write checks, and valid filenames containing `..` (e.g. `src/foo..bar.rs`) must not be falsely rejected.
- **Exact Defect (`ledger.rs:1061-1066, 1107-1117`):**
  - `normalize_rel_path` runs `trim_start_matches("./")` *before* `.replace('\\', "/")`, does not collapse `//` or `/./`, and is invoked once in `commit_layerfs_tx` (`ledger.rs:1107`) and a second time inside `is_path_allowed` (`ledger.rs:1072`).
  - `if rel.contains("..")` (`ledger.rs:1108`) checks substring containment rather than path components.
- **Minimal Counterexample (Empirically Verified):**
  1. Create branch `"main"` with `write_paths = ["src"]` and commit `"src/a.rs" -> b"v1"`.
  2. Overwriting `"src/a.rs"` without `mark_path_read` returns `Err(ReadBeforeWriteViolation)` (`direct_err=true`).
  3. Committing `"src//a.rs" -> b"v2_bypass"` returns `Ok(...)` (`alias_ok=true`): `is_path_allowed("src//a.rs", &["src"])` is `true`, while `existing_files.contains_key("src//a.rs")` is `false`, completely bypassing the Perdura read-before-write guard and creating aliased tree keys.
  4. Committing `".\\src/b.rs"` normalizes once to `"./src/b.rs"` (stored in `next_tree`) and twice inside `is_path_allowed` to `"src/b.rs"`, causing the same aliasing bypass.
  5. Committing valid file `"src/foo..bar.rs"` is falsely rejected with `Err(WritePathDenied)` (`valid_double_dot_filename_rejected=true`).
- **Fix Guidance:** Implement a single shared canonical relative-path parser using `std::path::Component` (rejecting `Prefix`, `RootDir`, `ParentDir`, dropping `CurDir`, joining `Normal` segments with `/`).

---

### `INV-02` — Single-Execution Guarantee for `Unsafe` Tool Effects Across Duplicate `begin_tool_effect`
- **Module:** `crates/evitern-core/src/ledger.rs:629-670`, `crates/evitern-cli/src/chaos.rs:42`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened model proven in `DurableStepLedgerHardened.tla`, 53,062 generated / 13,569 distinct states, 0 violations)
- **Statement:** An `Unsafe` (non-idempotent) tool call `call_id` may execute at most once; re-invoking `begin_tool_effect` while an existing effect is `Running` must never be indistinguishable from a fresh `Pending -> Running` transition.
- **Exact Defect (`ledger.rs:638-647`):**
  - When `load_effect_tx` finds an existing row whose state is `ToolEffectState::Running`, `begin_tool_effect` returns `Ok(existing)` with `state == ToolEffectState::Running`.
  - Callers such as `chaos.rs:42` gate side-effect execution on `if eff.state == ToolEffectState::Running`, so any duplicate/concurrent `begin_tool_effect` before `recover_interrupted_effects` executes the non-idempotent side effect a second time.
- **Minimal Counterexample (Empirically Verified):**
  - Call `ledger.begin_tool_effect("s1", "c1", "charge_card", "{}", ReplayPolicy::Unsafe)` twice in sequence.
  - Both calls return `Ok(ToolEffect { state: Running, .. })` with `e1 == e2` (`duplicate_begin_returns_running=true`).
- **Fix Guidance:** Return a distinct enum (e.g. `BeginOutcome::Started(ToolEffect)` vs `BeginOutcome::AlreadyRunning(ToolEffect)`) or return `Err(EffectAlreadyInFlight)` when an existing `Running` row is found.

---

### `INV-03` — Working Ledger 500-Token Cap & Append-Only Provenance Integrity
- **Module:** `crates/evitern-core/src/ledger.rs:861-918, 953-988`
- **Status:** `NEEDS_PROP_TEST` (Abstractly checked in `OptChatSawtoothCache.tla`, 6,805 generated states)
- **Statement:** Active `working_ledger` entries must never exceed `min(max_tokens, 500)` estimated tokens, and every `supersedes_id` / `MemoryEntry.target_id` must reference an existing active row in the same scope.
- **Defect / Risk:**
  - `append_working_ledger` (`ledger.rs:861-918`) enforces the token cap, but does not verify that `supersedes_id` exists in `working_ledger` for `session_id` (nor does it reject self-supersession or superseding an already-closed entry).
  - `record_memory` (`ledger.rs:953-988`) permits `MemoryAction::Tombstone` or `Supersede` with `target_id: None`, silently appending a no-op tombstone row.
- **Fix Guidance:** Validate foreign/active target existence inside the `Immediate` SQLite transaction and add property tests over random promote/supersede/tombstone/close sequences.

---

### `INV-04` — Cooldown-Gated `/dream` Reflection & Cross-Component Epoch Lockstep
- **Module:** `crates/evitern-core/src/ledger.rs:342-406`, `crates/evitern-cli/src/tui.rs:124-166`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened model proven in `WindowFreezeAndEpochSync.tla`, 6,812 generated / 2,352 distinct states, 0 violations)
- **Statement:** `/dream` reflection must not re-enter `Dreaming` before `cooldown_until_unix` has elapsed, and every `/compact` epoch boundary must advance `hud.epoch_id`, `McpRegistry`, `OutputStyleEpochState`, `StickyKeyPool`, and `MemoryEpochState` in strict lockstep.
- **Exact Defect:**
  - `MemoryEpochState::start_dream` (`ledger.rs:342-357`) stores `cooldown_until_unix = now_unix + cooldown_secs` on `Dreaming`, then `stage_next_snapshot` (`ledger.rs:363-376`) and `apply_boundary_swap` (`ledger.rs:384-406`) drop `cooldown_until_unix` completely.
  - `tui.rs:156-166` increments `self.epoch_id` and advances `style_state`, but only advances `mem_state` if it is currently `StagedSwap`, silently discarding errors (`let _ = self.style_state.advance_epoch(...)`).
- **Minimal Counterexample (Empirically Verified):**
  - `Frozen(ep=1).start_dream(1000, 300)` (cooldown until `1300`) -> `stage_next_snapshot` -> `apply_boundary_swap()` -> `start_dream(1001, 300)` returns `Ok(Dreaming)` 299 seconds early (`dream_cooldown_bypassed=true`).
  - Running `/compact` twice in TUI without `/dream` yields `hud.epoch_id == 3`, `style_state.epoch_id() == 3`, `mem_state.active_epoch() == 1`.
- **Fix Guidance:** Persist `cooldown_until_unix` in `MemoryEpochState::Frozen` and enforce `now_unix >= cooldown_until_unix` in `start_dream`; introduce a single `EpochCoordinator` struct that advances all four epoch-bearing components atomically.

---

### `INV-05` — `StickyKeyPool` Immutability Across Cache Misses & Epoch Monotonicity
- **Module:** `crates/evitern-core/src/kv_cache.rs:103-171`
- **Status:** `PROVEN_TLC` (`StickyPoolGcd.tla` expanded: 28,099 generated / 7,857 distinct states, 0 violations)
- **Statement:** `StickyKeyPool::prompt_cache_key()` remains invariant across arbitrary `record_miss()` calls (even when `slot_count > 1`) and changes only on strictly monotonic `advance_epoch(next_epoch > current_epoch)`.
- **Audit Note:** Verified sound in `kv_cache.rs:137-159`. One minor hardening recommendation: validate `epoch_hash` does not contain `:` (or length-prefix `session_id` and `epoch_hash` in `derive_immutable_key` at `kv_cache.rs:163-171`) to prevent cross-field hash collision `("a:b","c") == ("a","b:c")`.

---

### `INV-06` — `GcdDetector` Supermajority Page Inference, Harmonic Anti-Lock & Epoch Monotonicity
- **Module:** `crates/evitern-core/src/kv_cache.rs:190-290`
- **Status:** `COUNTEREXAMPLE_FOUND` (`StickyPoolGcd.tla` only modeled 2 fixed pages `{128, 1088}` without harmonic divisors)
- **Statement:** `GcdDetector` must infer the provider's true KV page size without falsely locking on coincidental multiples/harmonics, must allow re-calibration if locked on a wrong page, and must enforce monotonic epoch progression.
- **Exact Defects (`kv_cache.rs:219-289`):**
  1. Descending candidate scan (`kv_cache.rs:240`) locks the *largest* common divisor of the first 4 observations, and `on_epoch_advance` (`kv_cache.rs:279-289`) preserves `Locked` forever.
  2. Pairwise GCD filter `if a == b { continue; }` (`kv_cache.rs:230`) is bypassed by any harmonic pair `(2048, 4096)`.
  3. `on_epoch_advance` (`kv_cache.rs:279`) does not reject `next_epoch <= self.current_epoch`.
- **Minimal Counterexamples (Empirically Verified):**
  - Arithmetic progression `[1024, 1536, 2048, 2560]` on a true 128-token provider locks `Locked { page_size: 512, locked_epoch: 1 }` and stays stuck at `512` across epoch 2 (`stuck_ep2=Locked { page_size: 512, locked_epoch: 2 }`).
  - Calling `det.on_epoch_advance(0)` regresses state to `Locked { page_size: 512, locked_epoch: 0 }`.
  - Sequence `[2048, 2048, 2048, 4096]` bypasses the H-4 self-GCD fix and locks `Locked { page_size: 2048, locked_epoch: 1 }`.
- **Fix Guidance:** Prefer known provider page sizes or require observing non-multiple steps before locking > 1088, allow unlock/re-evaluation across epoch boundaries when post-lock alignment drops below 75%, enforce `next_epoch > self.current_epoch`, and cap `self.samples` to a bounded ring buffer. Also replace `.sum()` in `compute_kv_metrics` (`kv_cache.rs:321-322`) with `saturating_add`.

---

### `INV-07` — Visible-Token Throughput Conservation Under SSE Frame Rescaling
- **Module:** `crates/evitern-runtime/src/transport.rs:503-508`, `crates/evitern-core/src/kv_cache.rs:395-434`
- **Status:** `COUNTEREXAMPLE_FOUND`
- **Statement:** Rescaling per-frame token estimates to match provider-reported `reported_visible` must conserve total visible tokens (`sum(frame_tokens) == reported_visible`) so `sustained_decode_tps` is never artificially inflated.
- **Exact Defect (`transport.rs:503-508`):**
  ```rust
  let scale = reported_visible as f64 / visible_tokens_est as f64;
  for (_, tok) in &mut frame_tokens {
      *tok = ((*tok as f64) * scale).round().max(1.0) as u64;
  }
  ```
  The `.max(1.0)` floor prevents any frame from scaling below `1`.
- **Minimal Counterexample (Empirically Verified):**
  - 2,000 SSE frames with 1 estimated token each (`visible_tokens_est = 2000`), spanning `10.0s`, with provider-reported `reported_visible = 1000` (`scale = 0.5`).
  - Every frame clamps back to `1`, so `sum(frame_tokens) = 2000` instead of `1000`, inflating `sustained_decode_tps` to `200.0` TPS (2.0x true decode rate `100.0` TPS, while `end_to_end_wall_tps = 99.01`).
- **Fix Guidance:** Distribute `reported_visible` across frames using deterministic cumulative rounding (Bresenham / largest-remainder allocation) or compute `sustained_decode_tps` using fractional `f64` scaled token sum `sum(tok_i) * scale / dt` without per-frame `.max(1.0)`.

---

### `INV-08` — `SecretScrubber` Zero-Leak & Zero-Identifier-Corruption Invariant
- **Module:** `crates/evitern-core/src/scrubber.rs:19-84`
- **Status:** `COUNTEREXAMPLE_FOUND`
- **Statement:** `SecretScrubber::scrub` must redact all standard credential formats (JWTs, Basic auth, URL credentials, provider tokens, private keys) before disk/wire persistence without corrupting ordinary source code identifiers or hashes.
- **Minimal Counterexamples (Empirically Verified):**
  - **False Negatives (leaked verbatim):**
    1. JWT: `eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c` — dots split `token_word`, leaving payload `< 28` chars (`jwt_leaked=true`).
    2. HTTP Basic Auth: `Authorization: Basic dXNlcjpwYXNzd29yZDEyMw==` — regex only matches `Bearer` (`basic_leaked=true`).
    3. URL Credentials: `postgres://admin:S3cr3tP@ssw0rd!@db.internal:5432/prod` — punctuation splits `token_word` (`url_cred_leaked=true`).
    4. Lowercase HuggingFace token: `hf_abcdefghijklmnopqrstuvwxyz123456` — lacks uppercase so fails `has_upper` (`hf_lower_leaked=true`).
    5. PGP Private Key: `-----BEGIN PGP PRIVATE KEY BLOCK-----\n...\n-----END PGP PRIVATE KEY BLOCK-----` — regex requires `PRIVATE KEY-----` (`pgp_leaked=true`).
  - **False Positive (corrupts code):**
    6. Ordinary Rust identifier `DurableStepLedgerV2Phase3AuditCheck` (35 chars, Shannon entropy `4.343 >= 4.3`) is overwritten with `[REDACTED_SECRET]` (`rust_ident_corrupted=true`).
- **Fix Guidance:** Add explicit regexes for JWT (`eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}`), `Basic <b64>`, `scheme://user:pass@host`, `hf_[A-Za-z0-9]{20,}`, `npm_`, `pypi-`, `whsec_`, `xapp-`, and `BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----`; tighten entropy heuristic to require higher entropy (`>= 4.6`) or non-word-boundary/key-value context to avoid corrupting CamelCase identifiers.

---

### `INV-09` — `OptChatEngine` Sawtooth Bounds, Compaction Pruning & Shift Safety
- **Module:** `crates/evitern-core/src/optchat.rs:101-106, 174-178, 224-244, 302-327`
- **Status:** `COUNTEREXAMPLE_FOUND` (`OptChatSawtoothCache.tla` checked abstract `viewSize` only)
- **Statement:** Sawtooth merges must enforce `low_water_bytes <= high_water_bytes` and shrink `view_bytes()`, `apply_turn_boundary_swap` must prune exactly the summarized message indices, and tree level arithmetic must never overflow.
- **Minimal Counterexamples (Empirically Verified):**
  1. **Multi-session ID-space mismatch (`optchat.rs:314-319`):** `apply_turn_boundary_swap` compares 1-based SQLite `covered_until_id` against 0-based `node.span_last()`. Passing `covered_until_id = 101` (session 2's first SQLite row ID) wipes all 5 messages (`remaining_view_len = 0`, expected `4`).
  2. **Off-by-one at `covered_until_id = 0` (`optchat.rs:318`):** `node.span_last() >= covered_u64` evaluates `0 >= 0` as `true`, failing to prune message 0 (`remaining_view_len = 1`, expected `0`).
  3. **Unvalidated sawtooth bounds (`optchat.rs:174-178, 224-244`):** `with_sawtooth_bounds(100_000, 100)` (`low > high`) executes 0 merges even when `view_bytes() = 610 > 100` (`merges = 0`).
  4. **Shift overflow (`optchat.rs:102, 106`):** `1u64 << self.level` panics in debug / wraps in release when `level >= 64`.
- **Fix Guidance:** Separate 0-based `covered_until_msg_index` from SQLite `TranscriptEntry.id` and prune `node.span_last() <= covered_until_msg_index`; validate `low_water_bytes <= high_water_bytes` returning `Result`; use `1u64.checked_shl(self.level)`.

---

### `INV-10` — `McpRegistry` Window-Freeze Immutability, Namespaced Tools & Strict Schema Validation
- **Module:** `crates/evitern-core/src/mcp.rs:141, 171-174, 195-209, 255-268`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened epoch lockstep proven in `WindowFreezeAndEpochSync.tla`, 6,812 generated states, 0 violations)
- **Statement:** Frozen prefix bytes must never change within an epoch, tools from distinct MCP servers must not collide, and `validate_invoke` must enforce `input_schema`.
- **Minimal Counterexamples (Empirically Verified):**
  1. **Mid-epoch prefix mutation (`mcp.rs:171-174`):** `reg.unfreeze_for_next_epoch(1)` (same epoch!) succeeds and mutates `frozen_prefix_sha256` (`same_epoch_mutated=true, hash_changed=true`).
  2. **Cross-server tool collision (`mcp.rs:141`):** Registering `srvA/search` then `srvB/search` silently overwrites `srvA/search` (`collision_overwrote_srvA=true`).
  3. **Schema validation bypass (`mcp.rs:195-209`):** `validate_invoke("search", &json!({}))` returns `Ok(...)` despite `"required": ["query"]` in `input_schema` (`schema_bypass_ok=true`).
  4. **Catalog blank-out (`mcp.rs:260-264`):** A single server whose tool-name list exceeds 8,000 bytes causes `render_server_catalog` to break on line 1, emitting an empty truncated catalog.
- **Fix Guidance:** Enforce `next_epoch > self.epoch_id` in `unfreeze_for_next_epoch`; key `live_tools` by `(server, name)` (or reject duplicate names); validate required keys and JSON types in `validate_invoke`; truncate per-server tool lists gracefully.

---

### `INV-11` — `OutputStyleEpochState` Zero Mid-Window Prefix Mutation
- **Module:** `crates/evitern-core/src/prompt.rs:79-156`
- **Status:** `PROVEN_TLC` (`WindowFreezeAndEpochSync.tla`: 6,812 generated / 2,352 distinct states, 0 violations)
- **Statement:** Mid-window `/ste` toggles update `active_style` and queue trailing notices without altering `frozen_system_prompt()`, folding into `[system]` strictly on monotonic `advance_epoch(next_epoch > epoch_id)`.
- **Audit Note:** Sound in `prompt.rs:79-156`. Must be coordinated with `McpRegistry` and `MemoryEpochState` (see `INV-04`).

---

### `INV-12` — `ProviderProtocolGuard` Monotonic `retry_bump` & Complete ANSI Sanitization
- **Module:** `crates/evitern-core/src/thinking.rs:48-127, 230-264`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened protocol proven in `SseFramingAndProtocolGuard.tla`, 60,136 generated / 13,272 distinct states, 0 violations)
- **Statement:** `retry_bump = true` must never shrink `max_completion_tokens` below the non-retry value, `validate_wire_payload` must reject `budget_tokens == 0` on always-on adaptive models, and `sanitize_thinking_text` must strip all CSI/OSC/DCS/C1 escape sequences.
- **Minimal Counterexample (Empirically Verified):**
  - Role with `max_output_tokens = Some(32_000)` and `requested_max_tokens = 24_000`:
    - `retry_bump = false` -> `max_completion_tokens = 24_000`.
    - `retry_bump = true` -> `max_completion_tokens = 16_384` (`retry_bump_shrank no_bump=24000 with_bump=16384`).
  - `sanitize_thinking_text("\u{009B}31mhello\x1b(B")` leaves `"31mhello(B"` in display output.
- **Fix Guidance:** Compute `let retry_cap = model_cap.min(16_384).max(max_tokens);` so `retry_bump` never reduces `max_tokens`; handle 8-bit C1 CSI (`\u{009B}`) and 2-byte/DCS ESC sequences in `sanitize_thinking_text`.

---

### `INV-13` — Tier-4 Disjoint Write-Swarm Canonical Disjointness & Concurrency Cap
- **Module:** `crates/evitern-core/src/orchestrator.rs:381-445`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened model proven in `PathConfinementAndLayerFs.tla`, 577 generated / 128 distinct states, 0 violations)
- **Statement:** Tier-4 write-swarm dispatch must reject any two workers whose `write_paths` resolve to the same file or ancestor/descendant after canonical normalization, and must enforce `max_concurrent_tokens`.
- **Minimal Counterexamples (Empirically Verified):**
  1. `w1.write_paths = ["src/a.rs"]`, `w2.write_paths = [".\\src/a.rs"]` -> `plan_dispatch` returns `Ok(Tier4DisjointWriteSwarm { worker_count: 2 })` (`Tier4_bypass_backslash_ok=true`).
  2. `w1.write_paths = ["src/a.rs"]`, `w2.write_paths = ["src//a.rs"]` -> `plan_dispatch` returns `Ok(Tier4DisjointWriteSwarm { worker_count: 2 })` (`Tier4_bypass_double_slash_ok=true`).
  3. On case-insensitive filesystems (macOS/Windows), `"src/A.rs"` vs `"src/a.rs"` also bypasses disjointness.
  4. `orchestrator.rs:441-443` returns `worker_count: requests.len()` without applying the `max_concurrent_tokens` cap used in Tier 2 (`orchestrator.rs:397`).
- **Fix Guidance:** Use the same canonical relative-path normalizer as `INV-01` (plus case-folded comparison) and apply `max_concurrent_tokens` cap to Tier 4.

---

### `INV-14` — Strict Depth-1 Delegation Cap & Single-Flight Warmup
- **Module:** `crates/evitern-core/src/orchestrator.rs:10-72`
- **Status:** `PROVEN_TLC` (`WorkspaceOrchestration.tla` expanded: 5,067 generated / 1,868 distinct states; `TwoStageVerifierAndRoles.tla` expanded: 331 generated / 155 distinct states; 0 violations)
- **Statement:** Workers at `DelegationDepth::WorkerDepth1` can never spawn nested subagents, and `WarmupState` allows strictly `cold_prefill_calls == 1` transition from `Cold -> Warming -> Warm`.
- **Audit Note:** Verified sound in both code (`orchestrator.rs:16-67`) and exhaustive TLC proofs.

---

### `INV-15` — SSE Arbitrary Chunk Framing, EOF Flush & Per-Turn Anthropic Reasoning Scoping
- **Module:** `crates/evitern-runtime/src/transport.rs:288-355, 395-479`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened model proven in `SseFramingAndProtocolGuard.tla`, 60,136 generated / 13,272 distinct states, 0 violations)
- **Statement:** SSE stream parsing must preserve multi-byte UTF-8 across chunk splits and flush any trailing unterminated `data:` frame at EOF; Anthropic payloads must attach each reasoning block only to its originating assistant turn and ensure `budget_tokens < max_tokens`.
- **Exact Defects (Code Trace):**
  1. **Dropped final SSE frame (`transport.rs:395-402`):** On `chunk_opt == None`, `read_sse_stream` breaks without parsing remaining `byte_buf`. Any final `data: {"usage": ...}` frame without a trailing `\n` is silently lost.
  2. **Multi-turn reasoning duplication (`transport.rs:288-315`):** `else if m.role == "assistant" && !kept_reasoning.is_empty()` injects the *entire* `kept_reasoning` slice into *every* assistant message in `req.messages`.
  3. **Invalid Anthropic thinking budget (`transport.rs:348`):** When `max_tokens <= 1024` (e.g. `512`), `guard.max_completion_tokens.saturating_sub(256).max(1_024)` sets `budget_tokens = 1024 >= max_tokens = 512`, causing HTTP 400.
- **Fix Guidance:** Flush `byte_buf` on EOF; associate `reasoning_blocks` per `ChatMessage` (not flat on `LlmRequest`); clamp `budget_tokens <= max_tokens.saturating_sub(1)` or disable thinking when `max_tokens <= 1024`.

---

### `INV-16` — Two-Stage Verifier Zero-False-Approval & Stage-A/Stage-B Consistency
- **Module:** `crates/evitern-runtime/src/verifier.rs:43-252`
- **Status:** `COUNTEREXAMPLE_FOUND` (`TwoStageVerifierAndRoles.tla` verified state-machine transitions only)
- **Statement:** Stage B must never approve an empty/no-op patch, must review the exact repository state verified by Stage A (no TOCTOU drift), and must not silently drop diff hunks past 12,000 characters.
- **Minimal Counterexample (Empirically Verified):**
  - Clean git repo with passing baseline test `python3 a.py`.
  - Agent creates a single stray untracked file `junk.txt` with zero tracked changes (`git diff HEAD` is empty).
  - `run_two_stage_verifier(..., reviewer = None, ...)` returns `approved = true` (`empty_diff_approved_via_untracked_junk=true, diff_stat_empty=true`) because `verifier.rs:174` checks `!ctx.git_diff.trim().is_empty() || !ctx.artifact_paths.is_empty()`.
  - Additionally, `run_stage_a_gate` (`verifier.rs:50`) captures `diff_stat` *before* running `test_command`, while `assemble_stage_b_context` (`verifier.rs:106`) captures `git diff HEAD` *after* `test_command` with no tree-hash equality check.
- **Fix Guidance:** Require non-empty `git_diff` (or tracked/allowlisted new source files) for offline approval; compute a `git diff HEAD` + untracked tree hash both before Stage A and before Stage B and reject on mismatch; flag truncation explicitly when `git_diff.len() > 12_000`.

---

### `INV-17` — QuickJS `codemode` Workspace & `write_paths` Confinement
- **Module:** `crates/evitern-runtime/src/codemode.rs:348-424`
- **Status:** `COUNTEREXAMPLE_FOUND` (Hardened canonical confinement proven in `PathConfinementAndLayerFs.tla`, 577 generated / 128 distinct states, 0 violations)
- **Statement:** `tools.read_file`, `tools.write_file`, and `tools.run_cmd` inside `CodemodeEngine` must never read or write outside `workspace_root` or `write_paths`.
- **Minimal Counterexamples (Empirically Verified):**
  1. **Symlink read escape (`codemode.rs:348-365`):** Symlink `workspace/src/escape_link -> /tmp/ce_outside.txt`. `tools.read_file({ path: "src/escape_link" })` returns `ok: true` with `TOP_SECRET_OUTSIDE_WORKSPACE` (`symlink_read_ok=true, symlink_read_leaked=true`).
  2. **Symlink write escape (`codemode.rs:367-401`):** With `write_paths = ["src"]`, `tools.write_file({ path: "src/escape_link", content: "OVERWRITTEN_OUTSIDE" })` overwrites `/tmp/ce_outside.txt` outside the workspace (`symlink_write_ok=true, outside_overwritten=true`).
  3. **`run_cmd` allowlist bypass (`codemode.rs:403-424`):** With `write_paths = ["src"]`, `tools.run_cmd({ command: "echo PWNED > outside_allowlist.txt" })` creates `workspace/outside_allowlist.txt` outside `write_paths` (`run_cmd_bypass_write_paths=true`).
- **Fix Guidance:** Canonicalize `workspace_root` and target paths (resolving existing ancestor for new files) and reject if `!canonical_target.starts_with(&canonical_workspace)` or if any path component is a symlink escaping root; enforce read-only / filesystem sandbox or post-command diff check on `run_cmd` when `write_paths != ["*"]`.

---

### `INV-18` — Hard Deadline Process-Tree Teardown & Collision-Free Atomic Checkpoint
- **Module:** `crates/evitern-runtime/src/process.rs:116-127, 200-213, 251-265`
- **Status:** `NEEDS_PROP_TEST` (Abstractly verified in `TwoStageVerifierAndRoles.tla`, 331 generated states)
- **Statement:** Deadline cancellation must terminate all descendants with 0 orphan PIDs even under session/group changes, and `atomic_write_solve_checkpoint` must be concurrency-safe and crash-durable.
- **Defects / Risks:**
  1. `kill_process_tree` (`process.rs:200-213`) relies solely on `killpg(pgid, SIGKILL)`. A grandchild invoking `setsid` escapes the process group and survives as an orphan.
  2. `atomic_write_solve_checkpoint` (`process.rs:256`) uses `path.with_extension("json.tmp")`, causing concurrent writers to race on the same temp file, and omits parent-directory `fsync` after `rename`.
- **Fix Guidance:** Use unique temp filenames (`<stem>.<uuid>.tmp`) + parent-dir `File::open(parent)?.sync_all()`; on Linux, consider cgroup v2 or `PR_SET_CHILD_SUBREAPER` + `/proc` descendant reaping for `setsid`-hardened teardown.

---

### `INV-19` — Zero-Docker Test Isolation, Patch Completeness & NaN-Safe Non-Inferiority Gate
- **Module:** `crates/evitern-runtime/src/eval.rs:197-215, 230-296`
- **Status:** `NEEDS_PROP_TEST`
- **Statement:** `isolate_tests_and_persist_patch` must reset only declared `test_patch_paths` without destroying production files or dropping new untracked production files, and `compute_non_inferiority` must reject non-finite inputs and negative `epsilon`.
- **Defects / Risks:**
  1. `eval.rs:201` builds shell command `git checkout -- '{}'` with `p.replace('\'', "")` (corrupts paths with `'` and vulnerable to leading `-` flags).
  2. `eval.rs:206` runs `git clean -fd -- '*test*' 'tests/'`, deleting newly created production files whose names contain `test` (e.g. `src/latest.rs`, `src/attestation.rs`).
  3. `eval.rs:212` runs `git diff`, which omits newly created untracked production files from the persisted `.patch`.
  4. `eval.rs:230-296` does not validate `epsilon.is_finite() && epsilon >= 0.0` or that all scores are finite (`f64::NAN` corrupts bootstrap quantiles).
- **Fix Guidance:** Invoke `Command::new("git").args(["checkout", "--", p])` directly without shell; track pre-existing untracked files instead of wildcard `git clean`; stage new production files with `git add -N` before `git diff`; validate finiteness in `compute_non_inferiority`.

---

### `INV-20` — JSON-RPC 2.0 Response ID Correlation & Config/Anti-Inversion Completeness
- **Module:** `crates/evitern-runtime/src/mcp_client.rs:119-149`, `crates/evitern-core/src/config.rs:170-217, 265-296`
- **Status:** `NEEDS_PROP_TEST`
- **Statement:** `StdioMcpClient::rpc` must match JSON-RPC response `id` against the pending request ID (skipping server notifications) with a bounded timeout; `Config::validate_structure` must reject invalid URLs and zero token limits, and `anti_inversion_warnings` must check output costs too.
- **Defects / Risks:**
  1. `StdioMcpClient::rpc` (`mcp_client.rs:133-147`) reads one line from stdout without checking `parsed["id"] == id`. Any server notification (e.g. `notifications/tools/list_changed`) is misread as the RPC reply and permanently desynchronizes all subsequent requests; no read timeout exists.
  2. `Config::validate_structure` (`config.rs:170-217`) allows empty `base_url` and `max_output_tokens = Some(0)` (producing `max_tokens: 0` on the wire).
  3. `anti_inversion_warnings` (`config.rs:277-285`) compares only `input_cost_per_million`, missing inverted `output_cost_per_million` or `cached_input_cost_per_million`.
- **Fix Guidance:** Loop reading JSON-RPC lines until `parsed.get("id") == Some(&json!(id))` under `tokio::time::timeout`; validate non-empty `base_url` and `max_output_tokens >= Some(1)`; include output/cached cost ratios in `anti_inversion_warnings`.


---

## v0.3.0 Implicit Invariants (`INV-21` .. `INV-29`)

Audited across `evitern-core`, `evitern-runtime`, and `evitern-cli` for the v0.3.0 optimization pass (incremental hashing, CAS compression, SWAR scrubbing/SSE, arena OptChat, cache breakpoints, break-even compaction, TUI dirty-flag/scroll/lockstep, and Windows+Unix parity).

### `INV-21` — Incremental SHA-256 Midstate Equivalence
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`PromptEnvelope`, `IncrementalPrefixHasher`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv21_incremental_prefix_hasher_equivalence_and_guard_5k`, 5,000 seeded cases; TLA+ spec: `specs/tla/IncrementalPrefixCache.tla`)
- **Statement:** Any cached/incremental SHA-256 midstate over `(tools_json, system_prompt, frozen_memory_view, sealed_optchat_blocks[..k])` must produce the exact same 64-hex digest as a fresh full `PromptEnvelope::prefix_sha256()` after any sequence of sealed-block appends, mid-window trailing-notice additions (`raw_followup`), or epoch transitions.

### `INV-22` — Compressed CAS Lossless Round-Trip, BLAKE3 Integrity & Bomb Safety
- **Module:** `crates/evitern-core/src/ledger.rs` (`compress_blob`, `decompress_blob`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv22_compressed_cas_roundtrip_integrity_and_bomb_safety_5k`, 5,000 seeded cases + 128 MiB bomb + truncated header; TLA+ spec: `specs/tla/CompressedCasRoundTrip.tla`). **Iteration 1 counterexample caught & fixed in Iteration 2:** `decompress_blob(b"AZ1\0\x01")` previously fell through to raw uncompressed bytes instead of returning `Err`.
- **Statement:** Compressed CAS blobs must round-trip losslessly (`decompress(compress(b)) == b`), verify BLAKE3 content-address integrity on read, reject corrupted/truncated frames deterministically, and enforce a hard decompressed-size cap to prevent decompression bombs.

### `INV-23` — SWAR Scrubber Bit-for-Bit Equivalence Across UTF-8, Overlapping Secrets & 64-Hex Hashes
- **Module:** `crates/evitern-core/src/scrubber.rs` (`SecretScrubber`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv23_swar_scrubber_utf8_and_64hex_safety_5k`, 5,000 seeded cases)
- **Statement:** Any SWAR/SIMD-accelerated `SecretScrubber::scrub_cow` must match the scalar reference byte-for-byte across arbitrary multi-byte UTF-8 strings, adjacent/overlapping secret patterns (JWT, Basic/Bearer, URL creds, PEM, KV, provider prefixes), and 64-hex SHA-256/BLAKE3 hashes (never corrupting 64-hex digests or ordinary identifiers).

### `INV-24` — SWAR SSE Arbitrary Chunk-Split Invariance
- **Module:** `crates/evitern-runtime/src/transport.rs` (`SseCursorFramer`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv24_swar_sse_utf8_crlf_and_all_chunk_sizes`, exhaustive `1..=N` chunk sizes + UTF-8 + CRLF/LF + EOF)
- **Statement:** `SseCursorFramer` with SWAR newline scanning must emit the exact same sequence of `data:` payloads across every chunk size `1..=N`, mixed `\r\n`/`\n` line endings, multi-byte UTF-8 sequences split across chunk boundaries, `[DONE]` sentinels, and unterminated trailing EOF frames.

### `INV-25` — Arena `OptChatEngine` Span & UTF-8 Bounds Safety
- **Module:** `crates/evitern-core/src/optchat.rs` (`OptChatEngine`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv25_arena_optchat_utf8_and_span_bounds_5k`, 500 random UTF-8 trees + sawtooth merges)
- **Statement:** Arena-backed `OptChatEngine` nodes must preserve valid UTF-8 char-boundary truncation (`<= MAX_NODE_BYTES`), monotonic non-overlapping view spans (`span_start <= span_last`), exact `view_bytes()` accounting, and zero out-of-bounds arena indices across arbitrary `push_message`, sawtooth merge, zoom, and epoch-swap sequences.

### `INV-26` — Cache Breakpoint Monotonicity & Prefix-Invariance Guard
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`PrefixInvarianceGuard`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv21_incremental_prefix_hasher_equivalence_and_guard_5k`; TLA+ spec: `specs/tla/IncrementalPrefixCache.tla`)
- **Statement:** Prompt cache breakpoints must be strictly monotonic in block/message index, capped at provider limits (e.g. `<= 4`), and must never mutate frozen prefix bytes within an epoch.

### `INV-27` — Break-Even Compaction Monotonicity
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`should_compact_for_cost`), `crates/evitern-core/src/optchat.rs`
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv27_break_even_compaction_monotonicity_10k`, 10,000 seeded cases)
- **Statement:** Break-even compaction decisions must be monotonic with respect to context length and expected remaining turns, never triggering compaction below `low_water_bytes` or when projected KV-cache rebuild cost exceeds projected savings.

### `INV-28` — TUI Dirty-Flag, Scroll Bounds & `EpochCoordinator` Lockstep
- **Module:** `crates/evitern-cli/src/tui.rs`, `crates/evitern-core/src/kv_cache.rs` (`EpochCoordinator`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv28_epoch_coordinator_lockstep`; TLA+ spec: `specs/tla/TuiEpochLockstep.tla`). **Iteration 1 counterexample caught & fixed in Iteration 2:** `EpochCoordinator::advance_all` previously left `MemoryEpochState::Frozen` at epoch 1 instead of calling `advance_epoch_lockstep(next_epoch)`.
- **Statement:** TUI dirty-flag coalescing must mark dirty on every input/log/telemetry/resize mutation so no visible frame is dropped; scroll offset must always stay clamped within `0..=max_scroll` (even when `log_lines` shrinks or terminal resizes); `/compact` must advance all epoch-bearing components atomically.

### `INV-29` — Cross-Platform Windows + Unix Path & Process-Tree Parity
- **Module:** `crates/evitern-core/src/ledger.rs`, `crates/evitern-runtime/src/process.rs`
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv01_path_confinement_and_layerfs_aliasing_10k`, `prop_inv18_atomic_checkpoint_concurrent_unique_tmp`, `process::tests::deadline_kills_grandchild_process_tree_under_3s_with_zero_orphans`). **Iteration 2 Windows counterexample caught & fixed:** `atomic_write_solve_checkpoint` now retries Windows NTFS `ERROR_ACCESS_DENIED` on concurrent `fs::rename` and cleans up `.tmp` on error.
- **Statement:** `canonical_rel_path` must reject Windows drive prefixes (`C:\`), UNC/device paths (`\\?\`), NUL bytes, and `..` components identically on Windows and Unix; `run_isolated_command` deadline cancellation must terminate all descendant processes with zero orphans on both platforms.

### `INV-30` — Differential Delta-GCD Constant-Offset Lock & Harmonic Anti-Lock
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`GcdDetector`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv30_differential_delta_gcd_constant_offset_and_anti_harmonic_5k`, 5,000 seeded constant-offset streams + concrete `[244, 372, 1140, 3828]` live trace)
- **Statement:** `GcdDetector` must lock `page_size = 128` on constant-offset provider streams (`offset + k * 128`, e.g. `[244, 372, 1140, 3828]`) via differential Delta-GCD while refusing to false-lock harmonics `> 256` on 512/1024-step progressions.

### `INV-31` — `known_blobs` Dedup Cache & 512-Slot LZ77 Round-Trip / Bomb Safety
- **Module:** `crates/evitern-core/src/ledger.rs` (`DurableStepLedger`, `compress_blob`, `decompress_blob`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv31_known_blobs_dedup_and_lz77_512_roundtrip_10k`, 10,000 seeded round-trip cases + 100 dedup CAS commits + bomb/truncation rejection)
- **Statement:** The 1 KiB 512-slot LZ77 compressor with skip acceleration must round-trip losslessly across arbitrary repetitive, semi-repetitive, and random payloads; `known_blobs` dedup must preserve exact BLAKE3 content hashes and readable payloads; decompression bombs (`> 64 MiB`) and truncated headers must be rejected.

### `INV-32` — Lazy-Head `SseCursorFramer` Chunk-Split & >4 KiB Compaction Invariance
- **Module:** `crates/evitern-runtime/src/transport.rs` (`SseCursorFramer`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv32_lazy_head_sse_framer_compaction_and_chunk_invariance`, >10 KiB wire stream across 22 boundary chunk sizes including `4095/4096/4097` + 500 seeded random splits)
- **Statement:** `SseCursorFramer` with lazy `head` cursor and `>= 4096` byte compaction must emit the exact same sequence of `data:` payloads across all fixed and variable chunk splits, CRLF/LF endings, multi-byte UTF-8, `[DONE]` sentinels, and unterminated EOF frames.

### `INV-33` — `tool_search_refs` Exact Parity & Streaming `canonical_json_string` Determinism
- **Module:** `crates/evitern-core/src/mcp.rs` (`McpRegistry::tool_search_refs`), `crates/evitern-core/src/kv_cache.rs` (`canonical_json_string`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv33_tool_search_refs_exact_parity_2k` + `prop_inv33_streaming_canonical_json_determinism_2k`, 2,000 seeded cases each)
- **Statement:** `tool_search_refs` must match `tool_search` identically in result length, `(name, server)` ordering, and exact `f64` bit-level BM25 scores; streaming `canonical_json_string` must be byte-for-byte deterministic and idempotent across arbitrary nested JSON key permutations.

### `INV-34` — `OptChatEngine` Incremental `cur_view_bytes` Exact Parity
- **Module:** `crates/evitern-core/src/optchat.rs` (`OptChatEngine::view_bytes`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv34_optchat_incremental_view_bytes_exact_parity_5k`, 500 seeded random push/merge/swap sequences)
- **Statement:** `OptChatEngine::view_bytes()` (maintained incrementally in O(1) via `cur_view_bytes`) must equal the full recomputed sum `sum(node.len() + 16)` over `self.view` after every `push_message`, `maybe_sawtooth_merge`, and `swap_at_turn_boundary`.

### `INV-35` — Fused 8-Byte SWAR `SecretScrubber` Parity Across 20,000 Cases
- **Module:** `crates/evitern-core/src/scrubber.rs` (`SecretScrubber::scrub_cow`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv35_fused_swar_scrubber_20k`, 20,000 seeded cases, 0 counterexamples)
- **Statement:** Single-pass fused 8-byte SWAR (`as_chunks::<8>()`) secret scrubbing must redact JWTs, Basic auth, URL credentials, PGP private key blocks, and OpenAI/GitHub provider tokens across arbitrary multi-byte UTF-8 prefixes while never falsely redacting 64-hex hashes or CamelCase identifiers, and must be idempotent (`scrub(scrub(s)) == scrub(s)`).

### `INV-36` — `cas_head_cache` Rollback Consistency & Idempotent Identical-Hash Rewrite Parity
- **Module:** `crates/evitern-core/src/ledger.rs` (`DurableStepLedger::commit_layerfs_patch`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv36_cas_head_cache_rollback_and_idempotent_rewrite_2k`, 2,000 seeded commit/rollback/rewrite steps, 0 counterexamples)
- **Statement:** Failed transactions (`ReadBeforeWrite`, `ConflictPolicy::Refuse` on stale base hashes, `WritePathDenied`) must never poison `cas_head_cache`; idempotent identical-hash rewrites must still enforce `ReadBeforeWrite` and `ConflictPolicy::Refuse` accurately while preserving byte-for-byte parity with SQLite CAS storage.

### `INV-37` — Zero-Copy Incoming-Chunk `SseCursorFramer` Chunk-Size Invariance
- **Module:** `crates/evitern-runtime/src/transport.rs` (`SseCursorFramer::push_chunk`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv37_zero_copy_sse_framer_all_chunk_sizes_and_multiline_splits`, exhaustive `1..=N` chunk sizes + 2,000 seeded random variable-chunk splits, 0 counterexamples)
- **Statement:** Zero-copy incoming-chunk framing (appending only up to first `\n` when `buf` is non-empty, then slicing `chunk` directly without `copy_within`) must emit the exact same sequence of `data:` payloads across every chunk size `1..=N`, mixed CRLF/LF endings, multi-byte UTF-8, `[DONE]` sentinels, partial-line splits spanning multiple chunks, and unterminated EOF frames.

### `INV-38` — Flat-Tree `OptChatEngine`, `tool_search_refs_into`, `digest_hex_buf` & `GcdDetector::detected_offset` Parity
- **Module:** `crates/evitern-core/src/{optchat.rs, mcp.rs, kv_cache.rs}`
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv38_flat_tree_optchat_and_tool_search_refs_into_2k` + `prop_inv38_incremental_prefix_digest_buf_and_gcd_offset_5k`, 0 counterexamples)
- **Statement:** Flat-tree `OptChatEngine` with O(N) tombstone+retain sawtooth merge must maintain valid node lookups and exact `view_bytes()`; `tool_search_refs_into` must match `tool_search` identically in length, ordering, and `f64` score bits across buffer reuse; `IncrementalPrefixHasher::digest_hex_buf` must match `digest_hex` bit-for-bit; `GcdDetector::detected_offset` must return `None` before locking and exact `Some(offset)` once locked (e.g. `Some(116)` on `[244, 372, 1140, 3828]`).

### `INV-39` — Confined Batch-Read Canonical Order, Dedup, Confinement (`INV-17`) & Secret Scrubbing (`INV-08`)
- **Module:** `crates/evitern-runtime/src/codemode.rs` (`CodemodeEngine::read_files_batch_confined`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv39_batch_read_confined_sorted_dedup_confinement_and_scrubbing`, 200 seeded alias/truncation cases + path/symlink escape rejection, 0 counterexamples)
- **Statement:** `read_files_batch_confined` must return canonicalized, deduplicated relative paths in deterministic sorted order, enforce workspace confinement and symlink/escape rejection (`INV-17`), scrub secrets via `SecretScrubber` (`INV-08`), and truncate at valid UTF-8 char boundaries `<= max_bytes_per_file`.

### `INV-40` — `AdaptiveSwarmThrottle` & `plan_staggered_waves` Concurrency Cap & Coverage
- **Module:** `crates/evitern-core/src/{kv_cache.rs, orchestrator.rs}` (`AdaptiveSwarmThrottle`, `plan_staggered_waves`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv40_adaptive_throttle_and_staggered_waves_5k`, 2,000 throttle timelines + 3,000 wave plans, 0 counterexamples)
- **Statement:** `AdaptiveSwarmThrottle` must clamp initial concurrency to `1..=DEFAULT_REPLICA_SAFE_CONCURRENCY` (`3`), step down monotonically on `ReplicaSpill` (min `1`), and recover by `+1` only after 3 consecutive `WarmHit` turns with `hit_pct >= 90.0`; `plan_staggered_waves` must place single-flight leader `[(0, 0)]` in Wave 0, bound subsequent waves by `max_in_flight.max(1)` with exact intra-wave stagger `(pos as u64) * stagger_ms`, and cover `0..worker_count` exactly once.

### `INV-41` — `KvKeepAliveScheduler` Break-Even Math, Cadence & Hard Ping Cap
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`KvKeepAliveScheduler`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv41_kv_keepalive_scheduler_5k`, 5,000 seeded random timelines, 0 counterexamples)
- **Statement:** `KvKeepAliveScheduler::should_ping` must return `true` if and only if `interval_s > 0`, `pings_sent_this_idle() < max_pings_per_idle`, elapsed idle time `>= interval_s`, `prompt_tokens >= 256`, and break-even holds (`prompt_tokens * cached_m < prompt_tokens * in_m`).

### `INV-42` — `KvSpillDetector` Accurate `Cold` / `WarmHit` / `ReplicaSpill` / `PartialDrop` Classification
- **Module:** `crates/evitern-core/src/kv_cache.rs` (`KvSpillDetector`, `KvSpillEvent`)
- **Status:** `VERIFIED_PROP_TEST` (`prop_inv42_kv_spill_detector_classification_5k`, 5,000 seeded random turn sequences, 0 counterexamples)
- **Statement:** `KvSpillDetector::observe_turn` must classify Turn 1 (or `prev_prompt == 0`) as `Cold`, warm turns (`prompt_tokens >= 256` after prior warm turn) with `cached_tokens == 0` as `ReplicaSpill` (incrementing `spill_count` and `consecutive_spills`), warm turns with `hit_pct + 20.0 < prev_hit_pct` as `PartialDrop` (resetting `consecutive_spills`), and all other turns as `WarmHit { hit_pct }` (resetting `consecutive_spills`).
