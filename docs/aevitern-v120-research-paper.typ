#set document(
  title: "aevitern v1.2.0: Systems Hardening, 8.8x-13.0x Hot-Path Speedups, Formal TLA+ Verification, and 3.64M-Token Live Empirical Evaluation",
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
        [aevitern v1.2.0: Systems Hardening, Formal Proof & 3.64M-Token Evaluation],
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
      [Verified Artifacts: `results/v120/` · `specs/tla/tlc-results.json` · `docs/security-audit-v120.md`],
      [Page #counter(page).display("1 of 1", both: true)],
    )
  },
)

#set text(font: "New Computer Modern", size: 9.6pt, fill: rgb("#0f172a"))
#set par(justify: true, leading: 0.62em, spacing: 0.80em)
#set heading(numbering: "1.1")

#show heading.where(level: 1): it => {
  v(0.65em)
  set text(size: 12.0pt, weight: "bold", fill: rgb("#0f172a"))
  block(below: 0.40em)[
    #it
    #v(-4pt)
    #line(length: 100%, stroke: 0.8pt + rgb("#0284c7"))
  ]
}

#show heading.where(level: 2): it => {
  v(0.45em)
  set text(size: 10.3pt, weight: "bold", fill: rgb("#1e3a5f"))
  block(below: 0.30em, it)
}

#show raw.where(block: false): it => box(
  fill: rgb("#f1f5f9"),
  inset: (x: 2.4pt, y: 0.5pt),
  outset: (y: 1.4pt),
  radius: 2pt,
  text(size: 8.4pt, fill: rgb("#0f172a"), it),
)

#show table.cell.where(y: 0): set text(weight: "bold", size: 8.2pt, fill: rgb("#0f172a"))
#set table(
  stroke: (x, y) => (
    top: if y == 0 { 1.0pt + rgb("#0f172a") } else if y == 1 { 0.7pt + rgb("#475569") } else { 0.3pt + rgb("#e2e8f0") },
    bottom: 0.7pt + rgb("#0f172a"),
    left: none,
    right: none,
  ),
  fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else if calc.odd(y) { white } else { rgb("#f8fafc") },
  inset: (x: 4.5pt, y: 3.6pt),
)

#let callout(title, accent: rgb("#0284c7"), bg: rgb("#f0f9ff"), body) = block(
  width: 100%,
  fill: bg,
  stroke: (left: 3pt + accent, rest: 0.5pt + rgb("#cbd5e1")),
  radius: (right: 3pt),
  inset: (x: 9pt, y: 7pt),
  breakable: false,
)[
  #text(weight: "bold", size: 9.1pt, fill: accent)[#title]
  #v(2pt)
  #set text(size: 8.9pt)
  #body
]

// ==================== TITLE BLOCK ====================
#align(center)[
  #text(size: 15.5pt, weight: "bold", fill: rgb("#0f172a"))[
    aevitern v1.2.0: Systems Hardening, 8.8x-13.0x Hot-Path Speedups, Formal TLA+ Verification, and 3.64M-Token Live Empirical Evaluation
  ]
  #v(5pt)
  #text(size: 9.6pt, fill: rgb("#334155"))[
    *aevitern Contributors* · Technical Research & Verified Empirical Report
  ]
  #v(2pt)
  #text(size: 8.5pt, fill: rgb("#64748b"))[
    Release `v1.2.0` · December 30, 2026 · Rust 1.89+ (Edition 2024) · `26,996` Prod LoC · `5.01 MiB` Static Binary · `19` TLA+ Specs (`25/25` TLC Runs)
  ]
]

#v(5pt)

#callout(
  "Abstract",
  accent: rgb("#0f172a"),
  bg: rgb("#f8fafc"),
)[
  Coding-agent harnesses accumulate latency, prefix-cache drift, and security gaps as they grow across protocols, sandboxes, and multi-agent workflows. `aevitern` (`evitern`) `v1.2.0` closes those gaps under a strict `27,000` production Rust LoC ceiling (`26,996` LoC across three crates, `5,251,584 B` Windows x64 stripped release binary, `8.67 ms` min / `9.06 ms` median `--version` cold-start). Between `v1.0.0` and `v1.2.0`, the harness adds an in-process bounded `SwarmBoard` peer blackboard (`0` extra chat turns, `0%` KV drift), background `system1` `/dream` memory consolidation, Blood (`.blood`) language support across LSP, repo-map, and incremental verification, a sound 32-entry Stage-A verdict cache (`STAGE_A_CACHE`), and lossless headless `evitern run --resume` transcript replay.

  Targeted profiling and zero-allocation rewrites deliver *12.95x* faster glob matching (`37,408 µs -> 2,889 µs`), *11.75x* faster prompt-token estimation (`45,783 µs -> 3,898 µs`), and *8.83x* faster SQLite rewind continuity queries (`32,507 µs -> 3,681 µs`) in `--release` builds. Four new TLA+ specifications expand formal TLC coverage to *19 specs / 25 runs (`570,729` generated / `106,412` distinct states, `0` violations)*. A full five-layer security audit closes 24 findings across filesystem confinement, hermetic egress parsing, MCP/HTTP/daemon boundaries, scrubber DoS bounds, and verifier cache keying. Live HTTPS evaluation on `subq-savant-1.5` confirms *10/10* hidden-oracle passes on both a 5-phase `--hermetic` `--resume latest` coding run (`94.16%` overall / `94.33%` aggregate warm KV, `98.90%-99.02%` on late 36K-45K turns with `100%` prior `B=128` block retention) and a 3-wave sequential `--resume` coding workload (`95.42%` / `95.55%`, `swarm_calls = 0`), *3/3* oracle passes on a mandatory 3-worker Rust swarm (`execute_subagent_swarm_hermetic`, `3/3` merged with CAS commit, `3/3` `SwarmBoard` notes, `0` spills, `2,048` Turn-0 cross-worker cached tokens), *99.97%-99.995%* warm KV at `250K-2.0M` (`0` guard drifts, `99.999%` warm hits at `3.60M` after `1` provider T1 cold miss) through compiled-Rust `LlmTransport`, and *99.94%-99.9965%* warm KV (`10.93x` TTFT speedup at `3,643,013` tokens) on the direct-HTTP Python control.
]

= Introduction & Design Goals

Production agent harnesses fail in three recurring ways: they invalidate provider KV caches on session boundaries, they leave subtle security gaps between tool sandboxes and wire protocols, and they expand in line count until maintenance stalls. `aevitern v1.2.0` enforces four hard invariants simultaneously:

1. *Zero-Drift Prefix Continuity:* Every warm turn and every `--resume` process restart replays byte-identical prefixes, keeping `B=128` KV-block retention at `100%`.
2. *Hard `27,000` Production LoC Ceiling:* `scripts/static_judge.py` enforces `prod_rust_loc <= 27,000`, `0` double-lock risks, `0` `#[rustfmt::skip]` attributes, and `0` benchmark-overfitting hits. Reclaiming ~180 LoC of internal duplication pays for every `v1.2.0` security fix (`26,996` final LoC).
3. *Formal Verification Before Shipping:* Every new concurrency, persistence, or cache-key invariant ships with a bounded TLA+ specification checked by TLC (`0` violations).
4. *Measured Before/After Proof:* Every performance claim and live KV-cache figure comes directly from version-controlled JSON artifacts in `results/v120/` with zero synthetic or extrapolated numbers.

= Architectural Evolution (`v1.0.0 -> v1.1.0 -> v1.2.0`)

#table(
  columns: (1.25fr, 1.45fr, 1.45fr, 1.85fr),
  align: (left, left, left, left),
  [Dimension], [`v1.0.0`], [`v1.1.0`], [`v1.2.0`],
  [*Multi-Agent*], [Isolated `spawn_agent` waves], [\+ Bounded `SwarmBoard` (`0` turns, `0%` KV drift)], [\+ Clone-free `build_swarm_invoker`],
  [*Memory & DB*], [OptChat v2 + `recall_history`], [\+ Background `system1` `/dream` (`SwapReady`)], [\+ Incremental auto-vacuum & Unix `0o600` DB],
  [*Polyglot & Verifier*], [6 languages, uncached Stage-A], [Unchanged], [\+ Blood (`.blood`, `blood lsp`, `blood test`) + `STAGE_A_CACHE`],
  [*Headless `--resume`*], [Partial reload (`89.37%` warm)], [Unchanged], [Byte-identical replay (`94.33%` agg, `100%` `B=128`)],
  [*Hot Paths*], [`Vec<char>` glob, `to_string` est, unscoped rewind], [Unchanged], [*12.95x* glob, *11.75x* est, *8.83x* rewind],
  [*Formal TLA+ / TLC*], [`15` specs / `20` runs (`335.5K` states)], [Unchanged], [*`19` specs / `25` runs (`570.7K` states, `0` viol.)*],
  [*Security*], [`WorkspaceWrite`, `--hermetic`, `rusqlite 0.41.1`], [\+ `rquickjs 0.15.0` (`RUSTSEC-2026-0709`)], [\+ 5-layer audit (24 findings closed)],
  [*LoC & Binary (Win)*], [`26,609` LoC, `5.13 MB`, `10.96 ms`], [`26,936` LoC, `5.25 MB`, `9.05 ms`], [`26,996` LoC, `5.25 MB`, `8.67 / 9.06 ms`],
  [*Tests (Win MSVC)*], [`233/233` PASS], [`235/235` PASS], [*`239/239` PASS* + `bench_v120_hotpaths`],
)

== `SwarmBoard` Peer Blackboard & Background `/dream` Consolidation (`v1.1.0`)
- *`SwarmBoard` (`swarm_exec.rs`, `codemode.rs`):* Scopes an in-process bounded blackboard (`SWARM_BOARD_MAX_NOTES = 32`, `SWARM_BOARD_MAX_BODY_BYTES = 240`, scrubbed via `SecretScrubber`) per swarm wave. Workers post `dead_end`, `contract`, `bug`, or `note` entries via `tools.swarm_note(kind, text)`. Unread peer notes piggyback onto the tail of sibling tool results (`"swarm_notes"`), adding `0` extra chat turns and `0%` KV-prefix drift.
- *State-Machine `/dream` Consolidation (`ledger.rs`, `tui.rs`):* Runs `spawn_dream_consolidation` asynchronously on `resolve_scout_binding(cfg)` (`roles.system1 -> worker -> coordinator`) using a `KNOWN -> TOOLS -> PATTERN -> OP` prompt (`NEW`, `UPDATE`, `FORGET`, `LEAVE`, anti-hedging filter, `<= 8` ops/pass). Stages `MemoryEpochState::SwapReady` without mutating the active epoch prefix.

== Blood Language Support & Sound Stage-A Verdict Cache (`v1.2.0`)
- *Blood (`.blood`) Polyglot Parity (`lsp_client.rs`, `repo_map.rs`, `verifier.rs`):* Adds `.blood` support across `LspMux` (`blood lsp`), `repo_map` declaration parsing (`priv`, `linear`, `service`, `layer`), and incremental `blood test` selection.
- *Sound `STAGE_A_CACHE` (`verifier.rs`):* Adds a bounded 32-entry Stage-A verdict cache keyed by `(canonical_repo_path, git_head, working_tree_snapshot_hash, cmd)`. Hashing both canonical repository path and `git rev-parse HEAD` prevents cross-repository and cross-commit collisions; non-git tree snapshots are bounded at 4 MiB.

== Lossless Headless `evitern run --resume` Replay (`v1.2.0`) & Shared Wave-Prefix Caching (`v1.2.1`)
Prior to `v1.2.0`, headless `evitern run --resume` appended the new user prompt before restoring prior history and omitted full `SessionEngine` tool-call/result turns, causing cold prefix drops on every phase boundary (`89.37%` warm KV across 5 phases). Sharing `restore_transcript_messages`, `persist_session_messages`, and `repair_restored_tail` between `tui.rs` and `main.rs` persists exact Turn-0 `{manifest}\n\n{prompt}` plus all tool calls and results, moving `append_transcript` after prior history loads. Across 5 chained `--resume latest` phases, warm turns retain *100% of all previous 128-token KV blocks*, cutting total turns from `49` to `25` and wall time from `257.16 s` to `126.89 s`. In `v1.2.1`, `swarm_exec.rs` adds `build_shared_wave_prefix` (`8 KiB` scrubbed `<shared_wave_context>` in every worker `system` prompt) and `write_confined_file` swarm-merge confinement (`240/240` tests PASS, `26,996` prod LoC).

= Hot-Path Engineering & Honest LoC Compaction

Profiling real workloads in `--release` (`bench_v120_hotpaths`) isolated three high-leverage bottlenecks (>8x wins) and skipped marginal (`<3%`) paths:
- *Zero-Alloc ASCII Glob Matcher (`evitern-core/src/lib.rs`):* Replaced `Vec<char>` allocations with `glob_match_slice` + Unicode fallback (`12.95x` faster).
- *Zero-Alloc Prompt Token Estimation (`transport.rs`):* Replaced `serde_json::to_string` with recursive `&serde_json::Value` byte counting (`json_byte_len`, `11.75x` faster).
- *Indexed Session-Scoped Rewind Queries (`ledger.rs`):* Scoped `check_rewind_continuity` to `session_id`, added 5 SQLite indexes, and enabled incremental auto-vacuum (`8.83x` faster).
- *TUI Hot-Path Clones (`tui.rs`):* Added `should_compact` fast-path when `prompt_tokens > 0` and eliminated `self.messages.clone()` in `build_swarm_invoker`.

#table(
  columns: (2.3fr, 1.1fr, 1.1fr, 1.8fr),
  align: (left, right, right, left),
  [Metric (`--release`, Windows x64)], [Before (`v1.1.0`)], [After (`v1.2.0`)], [Delta / Speedup],
  [`glob_50k_us` (50k glob matches)], [`37,408 µs`], [*`2,889 µs`*], [*12.95x faster* (-92.3%)],
  [`est_2k_us` (2k prompt estimates)], [`45,783 µs`], [*`3,898 µs`*], [*11.75x faster* (-91.5%)],
  [`rew_q_200_us` (200 rewind queries)], [`32,507 µs`], [*`3,681 µs`*], [*8.83x faster* (-88.7%)],
  [`pem_64k_us` (64 KiB PEM scrub)], [`309 µs`], [`661 µs`], [Bounded O(N) vs DoS + KV rules],
  [`evitern.exe` release binary], [`5,249,536 B`], [*`5,251,584 B`*], [+2,048 B (+0.04%, 24 fixes)],
  [Cold-start `--version` (20 runs)], [`8.88 / 9.05 ms`], [*`8.67 / 9.06 ms`*], [-0.21 ms min / flat median],
  [Production Rust LoC], [`26,998`], [*`26,996`*], [-2 net (~180 LoC deduplicated)],
)

#v(4pt)
#figure(
  image("../figures/v120_hotpath_and_tla_verification.png", width: 100%),
  caption: [Release hot-path speedups (`bench_v120_hotpaths`) and top TLA+ model-checked state spaces (`19` specs, `25/25` runs, `0` violations).],
)

= Bounded Model Checking in TLA+ / TLC

Four new TLA+ specifications were registered in `scripts/run_tlc_all.py` and checked in TLC (`specs/tla/tlc-results.json`), bringing coverage to *19 specs / 25/25 runs (`570,729` generated / `106,412` distinct abstract states, `0` violations across finite bounds; bounded model checking of abstract specs, not implementation proof)*:

#table(
  columns: (2.8fr, 0.75fr, 0.75fr, 0.55fr, 1.85fr),
  align: (left, right, right, right, left),
  [New `v1.2.0` Specification], [Generated], [Distinct], [Viol.], [Property Verified],
  [`VerdictCacheSoundness`], [`218,904`], [`10,411`], [`0`], [No stale Stage-A pass across mutations],
  [`WireProtocolSecurityAndCacheKeySoundness`], [`9,972`], [`456`], [`0`], [Reserved headers, URL & cache-key isolation],
  [`CasDiskTwoPhaseCommitAndRewind`], [`6,273`], [`592`], [`0`], [Session-scoped rewind & CAS/disk consistency],
  [`MultiClientSessionAndCancellation`], [`81`], [`30`], [`0`], [Multi-client isolation & monotonic cancel],
  [*Full Suite (19 Specs, 25 Runs)*], [*`570,729`*], [*`106,412`*], [*`0`*], [*100% PASS*],
)

= Five-Layer Security Audit & Remediations

A full five-layer audit (`docs/security-audit-v120.md`) closed 24 findings and 9 invariant counterexamples, verified by `v120_security_hardening_regression_suite`:
- *Sandbox & FS:* Blocked internal (`.git/`, `.evitern/`) and credential-store paths on `op_write_file` and `confine_write` (`codemode.rs`); returned canonical relative paths from `resolve_confined_cws`; walked ancestor symlinks before `create_dir_all` (`process.rs`); enforced `sc.starts_with(root)` in `walk_confined_files` (`repo_map.rs`).
- *Hermetic Egress:* Hardened `has_external_url` (`\\`), `cmd_token_basename` (interior quotes), and `token_is_host_escape_path` (`escapes_workspace_root` before `cws_norm`).
- *Wire, MCP, Daemon & CLI:* Added `"x-goog-api-key"` to `RESERVED_HEADERS` and validated `mcp_servers` URLs/headers (`config.rs`); validated `McpHttpClient` endpoint, status, `Limited` body cap, timeout, and JSON-RPC `id` (`mcp_client.rs`); enforced loopback `SocketAddr` and 1 MiB / 15 s caps (`daemon.rs`); scrubbed Gemini `pt`, `tc.arguments`, and `--trace-jsonl`; fixed transposed `wizard::finish_init_async` args and enforced `cfg.validate_structure()?`.
- *Verifier, Scrubber, Ledger & Dependencies:* Hashed canonical repo path + `HEAD` into `STAGE_A_CACHE`; rejected leading `'-'` in `is_shell_safe_arg`; bounded `match_pem` to 128 B + compound KV secret suffix rules; pre-created SQLite files `0o600` on Unix; bounded UTF-8-safe reads in `read_confined_doc` and `@mention`; patched `RUSTSEC-2026-0709` (`rquickjs 0.15.0`) and `RUSTSEC-2026-0459` (`rusqlite 0.41.1`).

= Live Empirical Evaluation (`subq-savant-1.5`)

Live runs executed against `https://api.subq.ai/v1` (`subq-savant-1.5`). *Binary provenance:* Stage 1 and 3-wave sequential `--resume` coding ran on `5,251,584 B` (SHA-256 `6bd617e1...`); the SubQ direct-HTTP 4M control ran via Python `HTTPSConnection` (`scripts/bench_subq_v15_4m.py`, `< 95%` script spill threshold); the mandatory 3-worker Rust swarm and compiled-Rust `LlmTransport` 4M ladder ran on `live_rust_kv_and_swarm_bench.exe` (`4,174,848 B`, SHA-256 `738eacde...`).

- *Stage 1 (5-Phase `--hermetic` `--resume latest`, 13-File Rust+Blood Repo):* *10/10 hidden oracle PASS* in `25` turns (`126.89 s`, `50.62 ms` TTFI, `0` tool errors, `0` disk redactions, `0` `.env` leaks). Fixing headless `--resume` replay cut turns from `49` to `25`, wall time from `257.16 s` to `126.89 s`, uncached tokens by `63.0%`, and reached *`94.16%` overall / `94.33%` warm* (`98.90%-99.02%` on late 36K-45K turns, `100%` prior 128-token block retention across all 4 `--resume` boundaries).
- *3-Wave Sequential `--resume` Coding (`6bd617e1...`) & Mandatory 3-Worker Rust Swarm (`738eacde...`):* The 3-wave sequential workload scored *10/10 hidden oracle PASS* (`32` turns, `151.32 s`, `95.42%` / `95.55%`, `swarm_calls = 0`). The mandatory 3-worker Rust swarm (`execute_subagent_swarm_hermetic`) verified `3/3` workers `ok`, `3/3` files merged with CAS commit, `3/3` `SwarmBoard` contract notes, `3/3` oracle PASS (`85.02 s`), `0` `KvSpillDetector` spills, `2,048` Turn-0 cross-worker cached tokens, and `89.21%` / `90.40%` KV hit.
- *Compiled-Rust `LlmTransport` 4M Ladder (`738eacde...`, `0` guard drifts):* `99.9687%` (`7.83x`) at `278K`, `99.9891%` (`9.47x`) at `965K`, `99.9954%` (`8.76x`) at `1.95M`, and `99.999%` warm hits (`11.45 s` / `10.46 s` vs `233.38 s` cold) at `3.60M` after `1` observed provider-side T1 cold miss (`166.54 s`). Table below shows the direct-HTTP control (`live_subq_v15_4m_regression.json`):

#figure(
  image("../figures/v120_stage1_resume_trajectory.png", width: 100%),
  caption: [Stage 1 5-phase `--resume latest` KV trajectory (Before vs. After) and `100%` `B=128` block retention across process restarts.],
)

#table(
  columns: (0.8fr, 1.0fr, 0.7fr, 0.9fr, 1.5fr, 0.8fr, 0.8fr, 0.6fr),
  align: (left, right, right, right, right, right, right, right),
  [Tier], [Prompt Tokens], [T0 Cached], [Warm KV], [Cold -> Warm TTFT (ms)], [Speedup], [Decode TPS], [Spills],
  [`250K`], [`241,944`], [`0`], [`99.94%`], [`6,343.31 -> 2,741.60`], [`2.31x`], [`832.5`], [`0`],
  [`1.0M`], [`983,868`], [`0`], [`99.99%`], [`34,039.07 -> 3,833.09`], [`8.88x`], [`582.1`], [`0`],
  [`2.0M`], [`1,967,369`], [`0`], [`99.99%`], [`68,490.71 -> 6,864.93`], [`9.98x`], [`284.1`], [`0`],
  [`3.7M`], [`3,643,013`], [`0`], [*`100.00%`*], [`120,451.39 -> 11,023.37`], [*`10.93x`*], [`429.5`], [`0`],
  [`4.3M`], [`~4,310,000`], [`HTTP 400`], [n/a], [`9,184.03` (reject)], [n/a], [n/a], [n/a],
)

#v(4pt)
#figure(
  image("../figures/v120_4m_scaling_ladder.png", width: 100%),
  caption: [Stage 2 4M-context scaling ladder on `subq-savant-1.5`: `10.93x` TTFT speedup and `99.94%-99.9965%` (`100.00%` rounded) warm KV hit with `0` spills (1 cold + 3 warm/tier, single trial).],
)

#v(4pt)
#figure(
  image("../figures/v121_scenario_c_stress_matrix.png", width: 100%),
  caption: [Scenario C stress matrix & 4-arm C4 ablation (`live_scenario_c_stress_suite.json`, `live_c2_subprocess_and_c4_ablation.json`, `0` guard drifts): C1 `N=3` `100.00% ± 0.00%` `B=128`; C2 real OS subprocess restart (PID `5392 -> 21904`) `100.0%` (`4,134.11 ms` TTFT) vs lossy `0.0%` (`10,957.38 ms`, `-62.3%` first post-restart request TTFT); C3 `240 s` idle keep-alive wire check (`99.98%`, SubQ TTL > `240 s`); C4 ablation Full `99.89%` sib T0 (`113.3K` unc, `0` spills) vs combined warmup-and-stagger ablation (`-Leader/Stagger`) `10.85%` (`313.7K` unc) vs `-SharedKey` `0.00%` (`338.1K` unc, `2` spills) vs `-HeaderInv` `0.00%` (`338.1K` unc, `2` spills); C5 `OptChat v2` `100.00%` `B=128` during compaction and `1,060 µs` swap.],
)
