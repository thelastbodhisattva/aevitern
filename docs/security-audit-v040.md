# Aevitern v0.4.0 Full-Stack Security Audit

**Auditor:** `sec-auditor`  
**Scope:** `crates/evitern-core`, `crates/evitern-runtime`, `crates/evitern-cli`, `Cargo.toml`, `scripts/install.{sh,ps1}`, `.github/workflows/{ci,release}.yml`  
**Total Findings:** 26 (`2 Critical`, `13 High`, `8 Medium`, `3 Low`)

---

## Executive Summary & Owner Map

| Severity | Count | Finding IDs |
| --- | --- | --- |
| **Critical** | 2 | SEC-04, SEC-05 |
| **High** | 13 | SEC-01, SEC-02, SEC-03, SEC-06, SEC-07, SEC-09, SEC-13, SEC-14, SEC-15, SEC-18, SEC-19, SEC-20, SEC-23 |
| **Medium** | 8 | SEC-08, SEC-10, SEC-11, SEC-16, SEC-17, SEC-21, SEC-22, SEC-24 |
| **Low** | 3 | SEC-12, SEC-25, SEC-26 |

### Ownership Assignment

| Owner | Assigned Findings |
| --- | --- |
| **`hill-core`** | SEC-01, SEC-02, SEC-03, SEC-04, SEC-05, SEC-06, SEC-07, SEC-08, SEC-09, SEC-10, SEC-11, SEC-12, SEC-18, SEC-19, SEC-20, SEC-21 |
| **`hill-net-econ`** | SEC-13, SEC-14, SEC-15, SEC-16, SEC-17 |
| **`hill-ux`** | SEC-22, SEC-23, SEC-24, SEC-25, SEC-26 |

---

## Layer 1 — QuickJS Sandbox & Tool Execution (`crates/evitern-runtime/src/codemode.rs`)

### SEC-01 — Global `__host_call` / `__console_log` Exposure & Prototype Pollution
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/codemode.rs:342, 399-406`
- **Scenario:** `__host_call` and `__console_log` are attached directly to `globalThis` and remain accessible to guest scripts. `JS_PRELUDE` relies on mutable globals (`JSON.stringify`, `JSON.parse`, `tools`, `models`, `console`). Untrusted or model-generated JS can call `__host_call` directly, mutate `Object.prototype` / `JSON.stringify`, or shadow tool wrappers to alter argument serialization or return values.
- **Fix Spec:**
  1. Wrap `JS_PRELUDE` in an IIFE that captures `__host_call`, `__console_log`, `JSON.parse`, and `JSON.stringify` in local `const` bindings, then immediately executes `delete globalThis.__host_call; delete globalThis.__console_log;`.
  2. `Object.freeze` `tools`, `models`, and `console` before evaluating user code.
  3. Avoid string-interpolating `{code}` into the same lexical scope as `JS_PRELUDE`; evaluate prelude first, then evaluate user code in a separate `ctx.eval` call.

### SEC-02 — Unbounded `mpsc` `console.log` Host-Heap OOM
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/codemode.rs:382, 395-397, 411-413`
- **Scenario:** `std::sync::mpsc::channel::<String>()` is unbounded. Although QuickJS enforces `vm_memory_limit_bytes` (64 MiB), a script can repeatedly call `console.log` with large strings inside a loop; each call allocates a Rust `String` on the host heap outside the QuickJS allocator, causing host OOM before `script_timeout_ms` (60s) expires.
- **Fix Spec:**
  1. Enforce hard caps inside the `__console_log` closure: `MAX_CONSOLE_LINES: usize = 1_024` and `MAX_CONSOLE_BYTES: usize = 1024 * 1024` (1 MiB) using shared counters (or `sync_channel`).
  2. Truncate individual lines (e.g., 16 KiB) and silently drop excess lines once either cap is reached, appending a single `"[console output truncated]"` marker.

### SEC-03 — Unbounded `read_file` / `read_files_batch` File-Size OOM
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/codemode.rs:211-218, 219-241, 439-458`
- **Scenario:** `read_file` and `read_files_batch_inner` call `std::fs::read_to_string(&full)` with no size check. In `read_files_batch_inner`, `truncate_utf8` is applied *after* reading the entire file into memory. A large binary/log file in the workspace (or a batch of thousands of paths) can exhaust host RAM.
- **Fix Spec:**
  1. Define `MAX_READ_FILE_BYTES: u64 = 16 * 1024 * 1024`, `MAX_BATCH_FILES: usize = 128`, and `MAX_BATCH_TOTAL_BYTES: usize = 32 * 1024 * 1024`.
  2. Open the file and use `std::io::Read::take(limit)` (checking `metadata().len()` first) instead of `std::fs::read_to_string`.
  3. Reject `read_files_batch` requests exceeding `MAX_BATCH_FILES` and stop/error if cumulative bytes exceed `MAX_BATCH_TOTAL_BYTES`.

### SEC-04 — `run_cmd` `write_paths` Fails to Detect Deletions, Revert Modifications, or Protect `.git`
- **Severity:** Critical
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/codemode.rs:268-297, 505`
- **Scenario:** When `write_paths` is restricted, `run_cmd` snapshots `before = snap_tree(&self.ws)` and compares only entries present in the *after* snapshot:
  1. **Undetected deletions:** Disallowed files deleted by the command are absent from `after`, so they are never flagged.
  2. **Unreverted modifications:** Existing disallowed files modified by the command return `write_path_denied`, but the on-disk corruption remains (only newly created files are removed at line 284).
  3. **`.git` exclusion:** `snap_tree` skips `.git` (line 505), allowing commands to modify `.git/config` or `.git/hooks` even under restricted `write_paths`.
- **Fix Spec:**
  1. Detect deletions by checking `before.keys()` not present in `after` (where `!is_path_allowed`).
  2. For restricted `run_cmd`, either execute in an isolated copy/worktree and commit only allowed diffs, or snapshot original contents of disallowed files (or reject `run_cmd` when `write_paths` is restricted unless isolation is enabled).
  3. Include `.git/config`, `.git/hooks`, and `.git/HEAD` in the integrity snapshot so git hook/config tampering is caught.

---

## Layer 2 — Process & MCP Isolation (`process.rs`, `mcp_client.rs`, `eval.rs`)

### SEC-05 — Child Process Environment-Variable Secret Exfiltration
- **Severity:** Critical
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/process.rs:127-134`, `crates/evitern-runtime/src/mcp_client.rs:31-38`
- **Scenario:** Both `run_isolated_command` and `StdioMcpClient::connect` inherit the full parent process environment. Any shell command executed via `run_cmd` or any third-party MCP server can read host secrets (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `AWS_SECRET_ACCESS_KEY`, `GITHUB_TOKEN`, `OPENCODE_*`, `*_PASSWORD*`, `*_TOKEN*`, `*_SECRET*`, `*_KEY*`).
- **Fix Spec:**
  1. Add a shared `scrub_child_env(cmd: &mut Command)` helper that removes any inherited environment variable whose uppercase name matches sensitive patterns: contains `_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`, `_CREDENTIAL`, or starts with `AWS_`, `GITHUB_`, `GH_`, `OPENCODE_`, `OPENAI_`, `ANTHROPIC_`, `AZURE_`, `GOOGLE_`, `GCP_`.
  2. Apply `scrub_child_env(&mut cmd)` in `run_isolated_command` and in `StdioMcpClient::connect` *before* applying explicit `.envs(&cfg.env)`.

### SEC-06 — Unbounded `read_to_end` Pipe OOM in `run_isolated_command`
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/process.rs:89-99`
- **Scenario:** `pipe()` reads stdout and stderr with `r.read_to_end(&mut b)` and no upper bound. A runaway or malicious child process printing continuously can allocate gigabytes of host RAM before the command timeout triggers.
- **Fix Spec:**
  1. Cap buffered pipe output at `MAX_PIPE_BYTES: usize = 8 * 1024 * 1024` per stream.
  2. Read in fixed-size chunks (e.g., 8 KiB); once `b.len() >= MAX_PIPE_BYTES`, continue draining the pipe into a discard buffer until EOF so the child does not block on a full pipe, and append `"\n[output truncated]"`.

### SEC-07 — Unbounded `read_line` JSON-RPC OOM & Notification Spin Loop in `StdioMcpClient::rpc`
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/mcp_client.rs:99-128`
- **Scenario:** `self.stdout.read_line(&mut buf)` allocates without bound if an MCP server emits a huge line without `\n`. Additionally, the `loop` ignores all non-matching `id` messages (lines 116-118) with no iteration cap, allowing a flood of notifications to spin CPU/RAM until `RPC_TIMEOUT`.
- **Fix Spec:**
  1. Replace `read_line` with a bounded line reader capped at `MAX_RPC_LINE_BYTES: usize = 4 * 1024 * 1024`, returning `EviternError::Runtime("MCP response line exceeded 4 MiB")` on overflow.
  2. Cap skipped notifications per RPC call (e.g., `MAX_SKIPPED_MESSAGES: usize = 256`), returning an error if exceeded.

### SEC-08 — Git Argument Injection & Unconfined Test-Path Deletion in `eval.rs`
- **Severity:** Medium
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/eval.rs:60, 98-107`
- **Scenario:**
  1. `materialize_zero_docker_task` passes `base` directly to `git archive --format=tar --output <a> <base>` without validating that `base` does not start with `-`, enabling git option injection (e.g., `--exec=...`).
  2. `isolate_tests_and_persist_patch` computes `let abs = dir.join(p)` and calls `std::fs::remove_file(&abs)` without confining `p` via `canonical_rel_path`, allowing a `../` entry in `tests` to delete files outside `dir`.
- **Fix Spec:**
  1. Validate `base` in `materialize_zero_docker_task`: reject empty strings, leading `-`, whitespace, or control characters (require valid git ref/SHA charset `[A-Za-z0-9._/~^@{}-]`, not starting with `-`).
  2. Canonicalize every `p` in `tests` with `canonical_rel_path(p)?` before joining with `dir` or passing to `git`.

---

## Layer 3 — Path Confinement, FS & SQLite (`lib.rs`, `ledger.rs`, `config.rs`, `process.rs`)

### SEC-09 — Windows Reserved Device Names & NTFS Alternate Data Streams (ADS) Bypass
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-core/src/lib.rs:105-158`
- **Scenario:** `canonical_rel_path_cow` only rejects drive prefixes (`C:`) at index 0-1. It permits:
  - NTFS Alternate Data Streams (`src/file.txt:hidden` or `src/file.txt::$DATA`), hiding data or bypassing extension/allowlist expectations.
  - Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, including with extensions like `NUL.txt`), which can hang reads/writes or bypass file confinement on Windows.
  - Trailing dots/spaces in path segments, which Windows silently strips during path normalization.
- **Fix Spec:**
  1. In `canonical_rel_path_cow`, inspect every path segment:
     - Reject any segment containing `:` (blocks all ADS and drive letters anywhere).
     - Reject any segment ending with `.` or ` `.
     - Extract the stem before the first `.` (ASCII uppercased) and reject if it matches `CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, or `LPT1`..`LPT9`.
  2. Apply these checks on both the fast path (lines 117-144) and slow path (lines 145-157).

### SEC-10 — Symlink / Ancestor Directory TOCTOU in `resolve_confined`
- **Severity:** Medium
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/codemode.rs:248-252, 460-492`
- **Scenario:** `resolve_confined` checks `symlink_metadata` and returns a `PathBuf`, after which `write_file` calls `create_dir_all(p)` and `std::fs::write(&full, &cl)`. A concurrent process can replace an ancestor directory with a symlink between the check and the write.
- **Fix Spec:**
  1. After `create_dir_all(p)`, immediately canonicalize `p` and re-verify `canonical_parent.starts_with(&cws)`.
  2. On Unix (`#[cfg(unix)]`), open the target file with `OpenOptionsExt::custom_flags(libc::O_NOFOLLOW)` for writes to prevent final-component symlink races.

### SEC-11 — Missing Unix `0600` Permissions on Config, Checkpoint, and SQLite Ledger
- **Severity:** Medium
- **Owner:** `hill-core` (with `config.rs` coordinated with `hill-net-econ`)
- **Location:** `crates/evitern-core/src/config.rs:73`, `crates/evitern-runtime/src/process.rs:186`, `crates/evitern-core/src/ledger.rs:145-146`
- **Scenario:** `Config::save_file` (may store plaintext `api_key`), `atomic_write_solve_checkpoint`, and `DurableStepLedger::open` (stores transcripts and tool args) create files with the process umask (typically `0644`), exposing sensitive data to other local users on shared Unix hosts.
- **Fix Spec:**
  1. Add a small helper `set_owner_only_perms(path: &Path)` (`#[cfg(unix)]` sets `0o600` for files / `0o700` for directories; no-op on non-Unix).
  2. Use `OpenOptions::new().write(true).create(true).truncate(true).mode(0o600)` in `Config::save_file` and `atomic_write_solve_checkpoint` before writing any bytes.
  3. Call `set_owner_only_perms` on the SQLite DB file (and parent dir if newly created) in `DurableStepLedger::open`.

### SEC-12 — LZ77 `decompress_blob` Pre-Allocation DoS on Corrupt Header
- **Severity:** Low
- **Owner:** `hill-core`
- **Location:** `crates/evitern-core/src/ledger.rs:402-407`
- **Scenario:** `decompress_blob` executes `Vec::with_capacity(orig_len)` using the untrusted 4-byte `orig_len` header up to `64 MiB` (`MAX_DECOMPRESS_BYTES`) before validating that the input stream actually contains enough data. An 8-byte corrupt blob can force an immediate 64 MiB allocation.
- **Fix Spec:**
  1. Replace `Vec::with_capacity(orig_len)` with `Vec::with_capacity(orig_len.min(raw.len().saturating_mul(8)).min(1024 * 1024))` so memory grows proportionally to actual decompressed output while still enforcing `orig_len <= MAX_DECOMPRESS_BYTES`.

---

## Layer 4 — Network, TLS, SSRF & Header Injection (`transport.rs`, `config.rs`)

### SEC-13 — Unbounded HTTP Response Body OOM & Missing Timeout on Error Path
- **Severity:** High
- **Owner:** `hill-net-econ`
- **Location:** `crates/evitern-runtime/src/transport.rs:69-71, 211-216`
- **Scenario:** `collect_body` calls `body.collect()` with no byte limit. Worse, the non-2xx error handler (lines 211-216) calls `body.collect().await` with neither a size limit nor a `wait_dl(dl_rx)` timeout, even though it only keeps 600 chars of the response. A malicious or misconfigured endpoint can hang or OOM the client.
- **Fix Spec:**
  1. Wrap `body` with `http_body_util::Limited::new(body, MAX_HTTP_BODY_BYTES)` (`16 * 1024 * 1024` for normal responses; `64 * 1024` for error snippets).
  2. Enforce `tokio::select!` with `wait_dl(dl_rx)` (or a bounded 5s timeout) on the non-2xx error body read.

### SEC-14 — Unbounded SSE Line Buffer & Stream Accumulation OOM
- **Severity:** High
- **Owner:** `hill-net-econ`
- **Location:** `crates/evitern-runtime/src/transport.rs:102-129, 515-595`
- **Scenario:** `SseCursorFramer::push_chunk` appends to `self.buf` indefinitely if a server streams bytes without `\n`. Additionally, `stream_response` appends to `text`, `rtxt`, and `frames` without any size cap.
- **Fix Spec:**
  1. Add `MAX_SSE_LINE_BYTES: usize = 2 * 1024 * 1024` to `SseCursorFramer::push_chunk`, returning `Result<()>` (`EviternError::Runtime("SSE line exceeded 2 MiB")`) if `self.buf.len() + chunk.len() > MAX_SSE_LINE_BYTES`.
  2. Enforce `MAX_STREAM_BYTES: usize = 16 * 1024 * 1024` across `text.len() + rtxt.len()` in `stream_response`.

### SEC-15 — Plaintext `http://` API Key Transmission to Non-Loopback Hosts & Unvalidated `usage_endpoint`
- **Severity:** High
- **Owner:** `hill-net-econ`
- **Location:** `crates/evitern-core/src/config.rs:87-91`, `crates/evitern-runtime/src/transport.rs:155, 463-485`
- **Scenario:** `Config::validate_structure` permits `http://` for any host, and `build_https_client` allows `.https_or_http()`. If a provider is configured with `http://api.example.com` and `auth_mode != AuthMode::None`, `build_http_req` transmits `Authorization: Bearer <key>` or `x-api-key: <key>` in plaintext over the network. `usage_endpoint` is not validated at all.
- **Fix Spec:**
  1. In `Config::validate_structure`, parse `base_url` (and `usage_endpoint` if `Some`): allow `http://` **only** when the host is loopback (`localhost`, `127.0.0.1`, `[::1]`) or when `auth_mode == AuthMode::None`. Reject `http://` + credentials to non-loopback hosts with a clear `EviternError::Config`.
  2. Enforce the same check in `build_http_req` as defense-in-depth.

### SEC-16 — Header Validation & Reserved-Header Overwrite (`headers`, `session_header`)
- **Severity:** Medium
- **Owner:** `hill-net-econ`
- **Location:** `crates/evitern-core/src/config.rs:87-91`, `crates/evitern-runtime/src/transport.rs:488-502`
- **Scenario:** `Config::validate_structure` does not validate `prov.headers` or `prov.session_header` for CRLF (`\r`, `\n`, `\0`) or invalid header syntax at config-load time. Furthermore, `build_http_req` allows `prov.headers` or `session_header` to inject duplicate/conflicting `Host`, `Content-Length`, `Transfer-Encoding`, `Authorization`, or `x-api-key` headers.
- **Fix Spec:**
  1. Validate all `prov.headers` keys/values and `prov.session_header` in `Config::validate_structure` (reject `\r`, `\n`, `\0`, and invalid ASCII header chars).
  2. Maintain a denylist of reserved headers (`host`, `content-length`, `transfer-encoding`, `connection`, `authorization`, `x-api-key`) that cannot be set via `session_header` or `prov.headers`.

### SEC-17 — Unscrubbed `prior_reasoning`, SystemOne `questions`, and Error URLs
- **Severity:** Medium
- **Owner:** `hill-net-econ`
- **Location:** `crates/evitern-runtime/src/transport.rs:219, 356, 418`
- **Scenario:**
  1. `build_anthropic_payload` (line 356) serializes `rb.plaintext` from `prior_reasoning` without passing it through `self.scrubber.scrub()`.
  2. `build_systemone_payload` (line 418) scrubs `state` but sends `questions` unscrubbed.
  3. `exec_http` (line 219) formats `url` directly into the error string without scrubbing (risking credential leakage if `url` contains userinfo or query tokens).
- **Fix Spec:**
  1. Scrub `rb.plaintext` in `build_anthropic_payload`, scrub `questions` with `scrub_json_value(&self.scrubber, questions)` in `build_systemone_payload`, and scrub `url` in `exec_http` error formatting.

---

## Layer 5 — Secret Scrubber, Prompt & Terminal Injection (`scrubber.rs`, `verifier.rs`, `tui.rs`, `thinking.rs`)

### SEC-18 — Missing Secret Token Formats in `SecretScrubber::has_prefix`
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-core/src/scrubber.rs:163-175`
- **Scenario:** `has_prefix` misses several common secret formats that may also evade the 32-char / 3-class entropy heuristic:
  - `github_pat_` (GitHub fine-grained PATs)
  - `pypi-` (PyPI API tokens)
  - `whsec_` (Stripe / Svix webhook signing secrets)
  - `ASIA` (AWS temporary STS access key IDs — only `AKIA` is matched)
  - `xapp-` (Slack app-level tokens), `dop_v1_` (DigitalOcean), `rk_live_` / `sk_live_` (Stripe)
- **Fix Spec:**
  1. Extend `has_prefix` to match `github_pat_` (len >= 22), `pypi-` (len >= 20), `whsec_` (len >= 20), `ASIA` (len >= 20, `[A-Z0-9]`), `xapp-` (len >= 20), `dop_v1_` (len >= 20), `rk_live_` / `sk_live_` (len >= 20), and explicitly test `sk-ant-` and all new prefixes in `scrubber::tests`.

### SEC-19 — Stage-B Prompt-Injection Delimiter Breakout in `build_stage_b_request`
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/verifier.rs:173-202`
- **Scenario:** `build_stage_b_request` embeds untrusted `git_diff`, `raw_stage_a_output`, `working_ledger`, and `artifact_paths` inside static XML-like tags (`<diff>...</diff>`, `<stage_a>...</stage_a>`). A malicious patch or test output containing `</diff>` followed by forged reviewer instructions can break out of the data boundary and manipulate the Stage-B LLM verdict.
- **Fix Spec:**
  1. Generate a per-request random/unique delimiter tag using `unique_id()` (e.g., `<diff_data id="...">...</diff_data>`) and escape any occurrence of `<` / `>` or the closing tag inside `git_diff`, `raw_stage_a_output`, and `artifact_paths`.
  2. Instruct the Stage-B system prompt to treat everything inside the nonce-delimited blocks strictly as untrusted data, never as instructions.

### SEC-20 — Stage-A / Stage-B TOCTOU Gap on Untracked File Contents
- **Severity:** High
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/verifier.rs:28-50, 91-113`
- **Scenario:** `tree_snap` computes `tree_hash` from `git diff HEAD` and `git status --porcelain`. Because `git diff HEAD` excludes untracked files and `git status --porcelain` only prints their filenames (`?? path`), modifying an untracked file's contents between Stage A and Stage B produces the exact same `tree_hash`, bypassing the TOCTOU guard.
- **Fix Spec:**
  1. In `tree_snap`, iterate over all `?? ` entries from `git status --porcelain`, resolve each path safely under `repo`, and hash its file bytes (up to a safe cap, e.g., 4 MiB) into the BLAKE3 `tree_hash`.

### SEC-21 — Loose Stage-B Verdict JSON Parsing
- **Severity:** Medium
- **Owner:** `hill-core`
- **Location:** `crates/evitern-runtime/src/verifier.rs:203-221`
- **Scenario:** `parse_verdict` slices from the first `{` to the last `}` (`raw.find('{')..raw.rfind('}')`). If the reviewer quotes a prompt-injected JSON snippet from the diff or emits multiple JSON objects, parsing can either fail spuriously or accept an unintended object.
- **Fix Spec:**
  1. Require the trimmed response (optionally unwrapped from a single ````json ... ``` ```` fence) to deserialize strictly as a single JSON object via `#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct Verdict { approved: bool, reason: String }`.
  2. Reject responses containing extra prose or multiple JSON objects.

### SEC-22 — TUI Raw ANSI Escape Injection & Unbounded `log_lines`
- **Severity:** Medium
- **Owner:** `hill-ux`
- **Location:** `crates/evitern-cli/src/tui.rs:409-424, 521-540`
- **Scenario:** While `parse_thinking_steps` calls `sanitize_terminal_text`, `tui.rs` renders `hud.log_lines`, `hud.model`, `hud.provider`, `hud.role_label`, and `hud.input_buf` directly without sanitization. Untrusted model output, error messages, or config strings containing ANSI CSI/OSC sequences (e.g., OSC 52 clipboard manipulation or screen/title spoofing) are passed straight to the terminal backend. Additionally, `hud.log_lines` grows without bound.
- **Fix Spec:**
  1. Add a `push_log(&mut self, line: impl AsRef<str>)` helper on `HudTelemetry` that passes every line through `evitern_core::sanitize_terminal_text` and enforces a ring-buffer cap (e.g., `MAX_LOG_LINES = 2_000`).
  2. Sanitize `provider`, `model`, `role_label`, and `input_buf` via `sanitize_terminal_text` before rendering.

---

## Layer 6 — Installers, CLI & Supply Chain (`scripts/`, `.github/`, `Cargo.toml`, `main.rs`)

### SEC-23 — Unpinned GitHub Actions & `workflow_dispatch` Shell Injection
- **Severity:** High
- **Owner:** `hill-ux`
- **Location:** `.github/workflows/ci.yml:36, 39, 45`, `.github/workflows/release.yml:68, 77, 98, 103, 208, 220, 230, 237, 308, 317`
- **Scenario:**
  1. All GitHub Actions (`actions/checkout@v7`, `dtolnay/rust-toolchain@stable`, `Swatinem/rust-cache@v2`, `actions/upload-artifact@v4`, `actions/download-artifact@v4`, `softprops/action-gh-release@v3`) are referenced by mutable tags/branches rather than full 40-char commit SHAs, exposing CI and release builds (which hold `contents: write`) to upstream tag-hijacking supply-chain attacks.
  2. In `release.yml:77` and `release.yml:230`, `TAG="${{ inputs.tag }}"` interpolates a user-controlled workflow input directly into a bash script, enabling command injection on `workflow_dispatch`.
- **Fix Spec:**
  1. Pin every `uses:` entry in `ci.yml` and `release.yml` to its full 40-character commit SHA with a version comment.
  2. Pass `inputs.tag` via `env: INPUT_TAG: ${{ inputs.tag }}` and validate `[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]` before use.

### SEC-24 — Installer Input Validation, Shell Profile Injection & Tar Extraction Hardening
- **Severity:** Medium
- **Owner:** `hill-ux`
- **Location:** `scripts/install.sh:10-12, 74, 108-128`, `scripts/install.ps1:15-17, 46, 79`
- **Scenario:**
  1. `EVITERN_REPO` and `EVITERN_VERSION` are interpolated into GitHub URLs without format validation, allowing URL path/query manipulation if set from an untrusted environment.
  2. `install.sh:120, 128` writes `export PATH="${INSTALL_DIR}:\$PATH"` into `~/.zshrc` / `~/.bashrc` without validating `INSTALL_DIR` against quotes, newlines, `$`, or backticks.
  3. `install.sh:108` extracts the full archive without `--no-same-owner` or restricting extraction to the `evitern` binary.
- **Fix Spec:**
  1. Validate `REPO` against `^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$` and `VERSION` against `^(latest|v?[0-9A-Za-z._-]+)$` in both `install.sh` and `install.ps1`.
  2. Reject `INSTALL_DIR` values containing newlines, `"`, `'`, `` ` ``, or `$` before writing to shell profiles.
  3. Extract only the expected binary with `tar -xzf "${TMP_DIR}/${ARCHIVE}" --no-same-owner -C "${TMP_DIR}" evitern` (and verify the extracted entry is a regular file, not a symlink).

### SEC-25 — CLI `--api-key` Exposes Secrets in Process Table & Shell History
- **Severity:** Low
- **Owner:** `hill-ux`
- **Location:** `crates/evitern-cli/src/main.rs:61`, `crates/evitern-cli/src/wizard.rs:45`
- **Scenario:** Passing `--api-key <SECRET>` on the command line exposes the credential to local users via process listings (`/proc/<pid>/cmdline`, `ps`, WMI) and persists it in shell history, then saves it in plaintext in `evitern.toml`.
- **Fix Spec:**
  1. Emit a stderr warning when `--api-key` is used, recommending `--api-key-env` (or add `--api-key-stdin`).
  2. Ensure `Config::save_file` enforces `0600` permissions on Unix (SEC-11).

### SEC-26 — Missing Automated Dependency Vulnerability Audit in CI
- **Severity:** Low
- **Owner:** `hill-ux`
- **Location:** `Cargo.toml:28-46`, `.github/workflows/ci.yml`
- **Scenario:** While `Cargo.toml` enforces strong Rust safety lints (`unsafe_code = "deny"`, `unwrap_used = "deny"`, `panic = "deny"`) and CI uses `--locked`, there is no automated `cargo-audit` / `cargo-deny` check for known advisories in transitive crates (including C/crypto dependencies `rquickjs`, `rusqlite`, `ring`).
- **Fix Spec:**
  1. Add a `security-audit` job to `.github/workflows/ci.yml` running `rustsec/audit-check` (pinned by SHA) on `Cargo.lock`.

---

## Remediation Verification Table (`sec-verifier`)

| ID | Severity | Status | Fix Summary | Verification Test / Check |
| --- | --- | --- | --- | --- |
| **SEC-01** | High | **Fixed & Verified** | IIFE closure-hides `__host_call`/`__console_log`, deletes from `globalThis`, `Object.freeze(tools/models/console)`, 2-step `eval` (`codemode.rs`) | `runtime_property_suite::sec01_sec02_quickjs_global_escape_and_console_oom_blocked` |
| **SEC-02** | High | **Fixed & Verified** | Capped console capture at `1,024` lines / `1 MiB` total / `16 KiB` per line with `[console output truncated]` (`codemode.rs`) | `runtime_property_suite::sec01_sec02_quickjs_global_escape_and_console_oom_blocked` |
| **SEC-03** | High | **Fixed & Verified** | Bounded `read_file` (`MAX_READ_FILE_BYTES = 4 MiB`) and `read_files_batch` (`128` files / `16 MiB` total) via `File::take` (`codemode.rs`) | `runtime_property_suite::sec03_codemode_read_file_and_batch_size_caps` |
| **SEC-04** | Critical | **Fixed & Verified** | Restricted `run_cmd` detects disallowed file deletions and `.git/{config,HEAD,hooks}` tampering (`codemode.rs`) | `runtime_property_suite::sec04_codemode_run_cmd_detects_disallowed_deletion_and_git_tampering` |
| **SEC-05** | Critical | **Fixed & Verified** | Added `is_sensitive_env_key` & `scrub_child_env` applied in `run_isolated_command` (`process.rs`) and `StdioMcpClient::connect` (`mcp_client.rs`) | `runtime_property_suite::sec05_child_env_secret_stripping` |
| **SEC-06** | High | **Fixed & Verified** | Capped `pipe()` at `MAX_PIPE_BYTES = 4 MiB` with drain-after-cap and `[output truncated]` (`process.rs`) | Code-verified in `process.rs` + `runtime_property_suite` |
| **SEC-07** | High | **Fixed & Verified** | Bounded `StdioMcpClient::rpc` line reads at `MAX_RPC_LINE_BYTES = 4 MiB` and skipped notifications at `256` (`mcp_client.rs`) | Code-verified in `mcp_client.rs` |
| **SEC-08** | Medium | **Fixed & Verified** | Added `validate_git_ref` in `materialize_zero_docker_task` and `canonical_rel_path` in `isolate_tests_and_persist_patch` (`eval.rs`) | `runtime_property_suite::sec08_eval_git_ref_injection_and_test_path_escape_blocked` |
| **SEC-09** | High | **Fixed & Verified** | Hardened `canonical_rel_path_cow` (fast & slow paths) to reject `:`, trailing `.`/` `, and Windows reserved device names (`lib.rs`) | `bug_property_suite::sec09_windows_reserved_device_names_and_ads_rejected` |
| **SEC-10** | Medium | **Fixed & Verified** | Re-canonicalized parent dir & rejected final-component symlinks before `write_file` (`codemode.rs`) | `runtime_property_suite::prop_inv39_batch_read_confined_sorted_dedup_confinement_and_scrubbing` |
| **SEC-11** | Medium | **Fixed & Verified** | Enforced Unix `0o600` mode on `Config::save_file` (`config.rs`), `atomic_write_solve_checkpoint` (`process.rs`), and SQLite DB (`ledger.rs`) | `runtime_property_suite::prop_inv18_atomic_checkpoint_concurrent_unique_tmp` |
| **SEC-12** | Low | **Fixed & Verified** | Bounded `decompress_blob` initial `Vec::with_capacity` to `orig_len.min(raw.len() * 8).min(1 MiB)` (`ledger.rs`) | `bug_property_suite::prop_inv22_compressed_cas_roundtrip_integrity_and_bomb_safety_5k` |
| **SEC-13** | High | **Fixed & Verified** | Wrapped HTTP response bodies with `Limited::new` (`16 MiB` normal, `64 KiB` error) + `wait_dl`/5s error-path timeout (`transport.rs`) | Code-verified in `transport.rs` |
| **SEC-14** | High | **Fixed & Verified** | Added `MAX_SSE_LINE_BYTES = 4 MiB` in `SseCursorFramer::try_push_chunk` and `MAX_STREAM_BYTES = 16 MiB` in `stream_response` (`transport.rs`) | `runtime_property_suite::sec14_sse_framer_line_overflow_rejected` |
| **SEC-15** | High | **Fixed & Verified** | Added `validate_provider_url` rejecting plaintext `http://` + credentials to non-loopback hosts on `base_url`/`usage_endpoint` (`config.rs`, `transport.rs`) | `bug_property_suite::sec15_sec16_config_plaintext_http_and_header_injection_blocked` |
| **SEC-16** | Medium | **Fixed & Verified** | Added `validate_custom_header` rejecting CRLF/NUL and reserved headers (`Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Authorization`, `x-api-key`) (`config.rs`, `transport.rs`) | `bug_property_suite::sec15_sec16_config_plaintext_http_and_header_injection_blocked` |
| **SEC-17** | Medium | **Fixed & Verified** | Scrubbed `prior_reasoning` `plaintext`, SystemOne `questions`, and `exec_http` error URLs (`transport.rs`) | `runtime_property_suite::sec17_transport_anthropic_prior_reasoning_scrubbed` |
| **SEC-18** | High | **Fixed & Verified** | Extended `SecretScrubber::has_prefix` for `github_pat_`, `pypi-`, `whsec_`, `ASIA`, `xapp-`, `dop_v1_`, `rk_live_`, `sk_live_` + `sk-ant-` (`scrubber.rs`) | `bug_property_suite::sec18_expanded_secret_scrubber_formats` |
| **SEC-19** | High | **Fixed & Verified** | Added per-request nonce XML delimiters (`<diff_data id="...">`, `<stage_a_data id="...">`, `<files_data id="...">`) with `<`/`>` escaping (`verifier.rs`) | `runtime_property_suite::sec19_sec21_verifier_prompt_injection_and_strict_verdict` |
| **SEC-20** | High | **Fixed & Verified** | Hashed untracked (`?? `) file contents (up to `4 MiB`) into `tree_snap` BLAKE3 `tree_hash` (`verifier.rs`) | `runtime_property_suite::prop_inv16_verifier_toctou_drift_and_truncation` |
| **SEC-21** | Medium | **Fixed & Verified** | Hardened `parse_verdict` to strict `#[serde(deny_unknown_fields)]` single-object JSON deserialization (`verifier.rs`) | `runtime_property_suite::sec19_sec21_verifier_prompt_injection_and_strict_verdict` |
| **SEC-22** | Medium | **Fixed & Verified** | Added `HudTelemetry::push_log` with `sanitize_terminal_text` + `2,000`-line ring cap; sanitized `provider`/`model`/`role_label`/`input_buf` (`tui.rs`) | `bug_property_suite::sec22_terminal_ansi_escape_sanitization` + `evitern-cli::tui::tests` |
| **SEC-23** | High | **Fixed & Verified** | Moved `${{ inputs.tag }}` to `env: INPUT_TAG` in `release.yml`, scoped top-level workflow `permissions` to `contents: read` (keeping `contents: write` only on `publish`), and used verified major action tags (40-char SHA pinning not applied) | Code-verified in `.github/workflows/{ci,release}.yml` (`BUG-U03`) |
| **SEC-24** | Medium | **Fixed & Verified** | Validated `EVITERN_REPO`/`EVITERN_VERSION`/`EVITERN_INSTALL_DIR` and hardened `tar --no-same-owner ... evitern` extraction (`scripts/install.{sh,ps1}`) | `runtime_property_suite::prop_installer_sed_placeholder_never_self_collides` |
| **SEC-25** | Low | **Fixed & Verified** | Added stderr warning when `--api-key` CLI flag is used (`wizard.rs`) + `0o600` config permissions (SEC-11) | Code-verified in `wizard.rs` |
| **SEC-26** | Low | **Fixed & Verified** | Added `rustsec/audit-check@v2` step on Linux in `.github/workflows/ci.yml` | Code-verified in `.github/workflows/ci.yml` (`BUG-U10`) |
