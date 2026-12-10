# Phase 2 Independent Rust Code Audit (`rust-anything` Discipline)

- **Scope:** `crates/evitern-core`, `crates/evitern-runtime`, `crates/evitern-cli` (21 `.rs` files)
- **Baseline Specs:** `sources/user-prompt-spec.md`, `docs/ADR-001-reconciliation.md`, `rust-anything` discipline
- **Audit Mode:** Read-only fresh-eyes inspection (zero Rust files modified)
- **Summary Counts:** **7 HIGH**, **9 MEDIUM**, **8 LOW**

---

## 1. Static Gate & Discipline Scorecard

| Check | Result | Evidence / Notes |
|---|---|---|
| `cargo fmt --check` | **FAIL** | Formatting diffs across crates (e.g., `crates/evitern-runtime/src/verifier.rs:256,277`) |
| `cargo clippy --offline --workspace --all-targets -- -D warnings` | **PASS** | 0 warnings |
| `cargo test --offline --workspace` | **PASS** | 28/28 unit tests passed, 0 failed, 0 ignored |
| Non-blank non-test Rust LoC (`<= 8,500`) | **PASS** | **7,276 LoC** (`core`: 3,195; `runtime`: 2,055; `cli`: 1,626; plus `lib.rs` exports) |
| `Mutex`/`RwLock` double-lock / deadlock hazards | **PASS** | 0 `Mutex`/`RwLock` uses across all crates |
| Hardcoded default models / providers | **PASS** | 0 hardcoded defaults in production code (`Config::default()` has empty providers & `None` roles) |
| Deterministic ordered maps (`BTreeMap`) | **PASS** | 0 `HashMap`/`HashSet` uses across all crates |
| `unsafe` discipline | **PASS** | Workspace `unsafe_code = "deny"`; only 2 isolated `#[expect(unsafe_code)]` Unix `setpgid`/`killpg` blocks in `process.rs:108,214` with `// SAFETY:` comments |

---

## 2. HIGH Severity Findings (7)

### [H-1] LayerFS `write_paths` allowlist fails open when empty and rejects trailing-slash prefixes
- **Locations:** `crates/evitern-core/src/ledger.rs:1039-1047`, `crates/evitern-runtime/src/codemode.rs:304-308`
- **Issue:** `is_path_allowed` returns `true` when `allowlist.is_empty()` (`ledger.rs:1040-1042`), and `codemode.rs:304` uses `if !allowlist.is_empty() && ...`. Creating a branch or codemode config with `write_paths: vec![]` silently grants unrestricted write access instead of failing closed. Additionally, `norm.starts_with(&format!("{a}/"))` (`ledger.rs:1045`) turns a trailing-slash directory allowlist entry such as `"src/"` into `"src//"`, rejecting legitimate writes like `"src/main.rs"`.
- **Fix:** Fail closed when `allowlist.is_empty()` (require explicit `"*"` opt-in for full-tree writes), strip trailing `/` in `normalize_rel_path`, and apply identical path-component checks in both `ledger.rs` and `codemode.rs`.

### [H-2] `OptChatEngine::apply_turn_boundary_swap` never prunes `self.view` or aligns `summary_header`
- **Locations:** `crates/evitern-core/src/optchat.rs:356-367`, `crates/evitern-core/src/optchat.rs:48-85`
- **Issue:** `apply_turn_boundary_swap` binds `_covered` and ignores it (`optchat.rs:360`), leaving all pre-compaction `ViewEntry` items in `self.view`. `render_chat_blocks()` then emits both `<epoch_summary>` and the entire uncompacted `self.view`, growing context instead of shrinking it. Likewise, `CompactionState::mark_ready` computes `aligned_tokens = align_to_kv_page(...)`, but `swap_at_turn_boundary` discards `aligned_tokens` (`..`) without aligning `summary_header`.
- **Fix:** Prune `self.view` entries whose `span_last() < covered_until_id` atomically during `apply_turn_boundary_swap`, and enforce GCD-page alignment on the swapped summary boundary.

### [H-3] `LlmTransport` drops `prior_reasoning` pass-through and omits `tools`, `reasoning_effort`/`thinking`, and `top_p` on Anthropic payloads
- **Locations:** `crates/evitern-runtime/src/transport.rs:187-246`, `crates/evitern-runtime/src/transport.rs:248-296`
- **Issue:** `evitern_core::thinking::filter_reasoning_for_wire` is never called by `LlmTransport`, and `req.prior_reasoning` is completely ignored in both `build_openai_payload` and `build_anthropic_payload`—breaking ADR-001 Tension 4 same-model encrypted/opaque reasoning pass-through. Furthermore, `build_anthropic_payload` omits `req.tools`, `guard.reasoning_effort` / Anthropic `thinking`, and `guard.top_p`.
- **Fix:** Wire `filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model)` into both payload builders and serialize `tools`, `top_p`, and Anthropic `thinking` budget/effort parameters.

### [H-4] `GcdDetector::observe` includes self-GCD `gcd(a, a) == a` as a candidate page size, causing false locks
- **Locations:** `crates/evitern-core/src/kv_cache.rs:230-241`, `crates/evitern-core/src/kv_cache.rs:274-283`
- **Issue:** The nested loop `for &a ... for &b ... gcd_u64(a, b)` evaluates `a == b`, inserting `a` itself into `candidates` whenever `16 <= a <= 4096`. Because candidates are sorted descending, 4 consecutive turns with identical `cached_tokens` (e.g., `2048` during read-only fan-out or fixed-prefix turns) falsely lock `page_size = 2048` instead of the true provider page size (`128` or `1024`). Additionally, `on_epoch_advance` retains stale `samples` when unlocked and never allows re-detection if the model/provider changes across epochs.
- **Fix:** Compute pairwise GCDs strictly over distinct pairs (`i < j` with `a != b`), require non-trivial diversity before admitting custom page sizes beyond `KNOWN_CANDIDATE_PAGES`, and reset unlocked sample history on epoch/model transitions.

### [H-5] `WorkspaceOrchestrator::plan_dispatch` only checks exact string equality for Tier 4 `write_paths` disjointness
- **Locations:** `crates/evitern-core/src/orchestrator.rs:407-426`
- **Issue:** `seen.insert(norm)` treats `"src"` (or `"src/"`) and `"src/a.rs"` as disjoint and does not reject `..` path traversal (`"src/sub/../a.rs"` vs `"src/a.rs"`), allowing Tier 4 write-swarm workers to be dispatched onto overlapping files.
- **Fix:** Reject `..` and leading `/`, canonicalize trailing slashes, and enforce full prefix/ancestor disjointness (`a == b || a.starts_with(b + "/") || b.starts_with(a + "/")`) across all worker `write_paths`.

### [H-6] `DurableStepLedger::begin_tool_effect` silently returns `Ok(existing)` for `Uncertain` effects; `UncertainEffectNoReplay` is dead code
- **Locations:** `crates/evitern-core/src/ledger.rs:591-612`, `crates/evitern-core/src/error.rs:58`
- **Issue:** If `call_id` already exists in `tool_effects` in state `ToolEffectState::Uncertain` (settled after `SIGKILL` recovery), `begin_tool_effect` returns `Ok(existing)` rather than `Err(EviternError::UncertainEffectNoReplay { .. })`. Any caller that does not manually re-check `existing.state` can accidentally re-execute a non-idempotent tool. `EviternError::UncertainEffectNoReplay` is never constructed anywhere in the workspace.
- **Fix:** Return `Err(EviternError::UncertainEffectNoReplay { tool, call_id })` directly from `begin_tool_effect` when `existing.state == ToolEffectState::Uncertain` (and clearly distinguish idempotent `Succeeded` returns from runnable `Running` intents).

### [H-7] `LlmTransport::read_sse_stream` treats total `completion_tokens` (including hidden reasoning) as `visible_tokens` and never rescales `frame_tokens`
- **Locations:** `crates/evitern-runtime/src/transport.rs:411-425`
- **Issue:** `reported_visible` uses `usage.output_tokens` (OpenAI `completion_tokens`, which includes hidden reasoning tokens) instead of strictly visible content tokens, and omits the per-frame rescaling promised by its own comment. A response with 900 reasoning tokens and 200 visible tokens (`completion_tokens = 1100 >= 1000`) falsely triggers `sustained_decode_tps` and inflates `end_to_end_wall_tps`, violating Phase 1.3 throughput separation.
- **Fix:** Subtract `completion_tokens_details.reasoning_tokens` when present (or use visible-only token counts) for `visible_tokens`, and rescale `frame_tokens` proportionally if normalizing against provider-reported visible output tokens.

---

## 3. MEDIUM Severity Findings (9)

1. **[M-1] `cargo fmt --check` fails (`rust-anything` Core Rule #1):** Formatting diffs exist across crates (e.g., `crates/evitern-runtime/src/verifier.rs:256,277`). Run `cargo fmt --all`.
2. **[M-2] Silent defaults (`unwrap_or_default` / swallowed errors, `rust-anything` Core Rule #3):**
   - `crates/evitern-cli/src/wizard.rs:60`: `Config::load_file(&params.config_path).unwrap_or_default()` silently wipes and overwrites a malformed `evitern.toml`.
   - `crates/evitern-runtime/src/process.rs:172-180`: `.ok().and_then(|r| r.ok()).unwrap_or_default()` silently swallows stdout/stderr pipe read timeouts and task panics.
   - `crates/evitern-runtime/src/transport.rs:126` (`resp.text().await.unwrap_or_default()`), `transport.rs:165` (`poll_usage_quota` swallows non-2xx statuses as `Ok(None)`), `transport.rs:340` (silently skips malformed SSE JSON frames).
   - `crates/evitern-runtime/src/mcp_client.rs:72`: `.unwrap_or_default()` silently treats missing/malformed `tools` array as 0 tools.
   - `crates/evitern-runtime/src/codemode.rs:369`: `.unwrap_or_default()` silently passes an empty `items` slice to `models.classify` when `items` is missing or non-array.
3. **[M-3] Remaining implicit state machines & unguarded state fields:**
   - `crates/evitern-core/src/orchestrator.rs:231` (`SubagentReport.status: String`) and `crates/evitern-runtime/src/process.rs:244` (`SolveCheckpoint.status: String`) should be explicit Rust enums.
   - `crates/evitern-core/src/orchestrator.rs:360-362`: `WorkspaceOrchestrator` exposes `pub warmup`, `pub verifier`, and `pub deadline` as raw public fields (allowing callers to bypass state transition methods), and `plan_dispatch` does not reject dispatches when `self.deadline != DeadlineState::Running`.
   - `crates/evitern-cli/src/main.rs:180` (`Probe --kind: String`) and `main.rs:206` (`SigkillWorker --crash-point: String`) should be `clap::ValueEnum` enums.
   - `crates/evitern-cli/src/tui.rs:100-137`: `/dream` and `/compact` mutate `epoch_id` and `mem_state` independently and silently swallow `materialize_memory_snapshot`/`stage_next_snapshot` errors via `if let Ok(...)`.
4. **[M-4] Stage-A/B verifier blind to staged/untracked files and ignores `git diff` exit codes (`crates/evitern-runtime/src/verifier.rs:46-60, 95, 143`):** `git diff` / `git diff --name-only` omits staged changes and newly created untracked files, so valid patches with new files can produce an empty diff for Stage-B; non-zero exit codes from `git diff` are silently ignored.
5. **[M-5] `ProviderProtocolGuard::validate_wire_payload` does not enforce `omits_effort_defaults_max` (`crates/evitern-core/src/thinking.rs:91-124`):** When `role.omits_effort_defaults_max == true`, a wire payload omitting `reasoning_effort` passes validation instead of returning `EviternError::ProtocolGuard`.
6. **[M-6] `OrchestrationConfig` lacks `#[serde(default)]` (`crates/evitern-core/src/config.rs:131-138`):** Any partial `[orchestration]` table in `evitern.toml` (e.g., setting only `mode = "asymmetric"`) fails TOML deserialization.
7. **[M-7] `compute_kv_metrics` closed-form ceiling inflates when prompts shrink (`crates/evitern-core/src/kv_cache.rs:373-387`):** `saturating_sub` yields `0` on compaction drops and `.max(1.0)` clamps `avg_delta` to `1.0`, inflating `P_0 / avg_delta` and artificially driving `closed_form_cold_start_ceiling` toward `1.0`.
8. **[M-8] `CodemodeEngine::eval_script` async-blocking footgun, missing `tools.zoom`, and stub `tools.compact_now` (`crates/evitern-runtime/src/codemode.rs:223, 328, 356, 370, 384, 413-420`):** `tokio::task::block_in_place` + `Handle::current().block_on` panics on single-threaded Tokio runtimes or outside Tokio and passes `deadline = None` to `run_isolated_command` and System-1 calls. `tools.zoom` is advertised in `compact_ts_signatures` (`codemode.rs:223`) but missing from JS bindings/dispatch, and `tools.compact_now` (`codemode.rs:356`) is a no-op stub.
9. **[M-9] `LlmTransport::read_sse_stream` corrupts multi-byte UTF-8 split across TCP chunks (`crates/evitern-runtime/src/transport.rs:331`):** `String::from_utf8_lossy(&chunk)` inserts U+FFFD when a multi-byte UTF-8 codepoint spans two network chunks; buffer raw `Vec<u8>` up to `\n` before UTF-8 decoding.

---

## 4. LOW Severity Findings (8)

1. **[L-1] Unused `indexmap` dependency:** Declared in `Cargo.toml:28`, `crates/evitern-core/Cargo.toml:14`, and `crates/evitern-runtime/Cargo.toml:16`, but never imported anywhere in `crates/`.
2. **[L-2] `OptChatEngine::zoom` treats `n == 0` as `n == 1` (`crates/evitern-core/src/optchat.rs:391-399`):** `if n <= 1` returns `RawMessage` for `n == 0` instead of `ZoomResult::Missing`.
3. **[L-3] `DeadlineWatch::with_timeout` leaks detached timer task (`crates/evitern-runtime/src/process.rs:23-31`) & coerces `host_cap_s == 0` (`process.rs:77`):** The background `tokio::spawn` sleep runs until `timeout` even after `cancel_now()` or drop; `host_cap_s.max(1)` silently coerces `0` to `1`.
4. **[L-4] `DurableStepLedger::read_paths` is in-memory only (`crates/evitern-core/src/ledger.rs:414`):** Lost on `SIGKILL` restart, forcing re-reads before overwriting existing LayerFS branch files.
5. **[L-5] `ThroughputMetrics::from_sse_frames` fencepost (`crates/evitern-core/src/kv_cache.rs:414-439`):** Includes `slice[0]` tokens in `toks` over `last.0 - first.0`, slightly overstating sustained decode TPS.
6. **[L-6] `Config::resolve_api_key` swallows `VarError::NotUnicode` (`crates/evitern-core/src/config.rs:261-277`):** Returns `Ok(None)` instead of surfacing non-UTF-8 environment variable errors.
7. **[L-7] Test fixture contains prefix of prompt's throwaway key (`crates/evitern-core/src/scrubber.rs:108`):** Replace `<redacted-throwaway-key-prefix>` with a purely synthetic test token.
8. **[L-8] Shell string interpolation in `eval.rs` (`crates/evitern-runtime/src/eval.rs:155, 205`):** Interpolating repo/file paths into `/bin/sh -c` strings is brittle if paths contain single quotes; use `Command::args` directly.
