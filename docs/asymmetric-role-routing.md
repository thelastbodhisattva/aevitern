# Asymmetric 90/10 Role Routing Guide (`aevitern`)

## Core Principle: Solo by Default, Asymmetric on Demand

`aevitern` defaults to **`solo` mode** (`--orchestration-mode solo`) for single-task (`K = 1`) execution. One primary writer runs inside a single SQLite WAL timeline and byte-deterministic KV prefix (`96%–99.5%` warm KV reuse, lossless `tools.zoom`, zero edit conflicts, zero coordinator indirection tax).

Activate **`asymmetric` mode** (`--orchestration-mode asymmetric` or `evitern.toml` `[orchestration] mode = "asymmetric"`) when delegating multi-file exploration, parallel analysis, or independent read/write workstreams.

## Why 90/10 Pairing Works (MiniMax Code Section 4.4)

Across multi-step delegated runs, **workers consume ~90% of total tokens** while the **coordinator and reviewer consume ~10%** yet govern constraint fidelity, architecture decisions, and final acceptance:

- **Frontier Coordinator + Frontier Reviewer + Fast Flash Worker:** Retains near-frontier accuracy while reducing API price-weighted cost by **55%–77%**.
- **Anti-Inversion Rule (NEVER invert):** Pairing a weak/flash coordinator over expensive frontier workers routes >94% of tokens to the expensive model while degrading constraint fidelity and increasing total cost (>1.08x). `evitern` explicitly warns whenever configured worker per-token pricing exceeds coordinator pricing or when capability tiers are inverted.

## Role Bindings (Zero Hardcoded Models)

`aevitern` ships with **zero hardcoded default models or providers**. Configure roles explicitly via `evitern init`, `evitern.toml`, TUI `/roles`, or CLI flags:

- `--coordinator-{provider,model,effort}`: Primary planner, writer, and delegator.
- `--reviewer-{provider,model,effort}`: Clean-context Stage-B reviewer (defaults to the configured coordinator binding when omitted).
- `--worker-{provider,model,effort}`: High-throughput flash model for depth-1 read-only fan-out and opt-in disjoint write-swarms.
- `--system1-{provider,model}`: Fast semaphore-bounded triage model exposed strictly inside `codemode` as `models.classify` / `models.extract` (filtering `20+` noisy grep hits or clustering `> 8 KB` test failure logs; **never** used as a final code verifier).

## Safety Invariants Enforced by the Host

1. **Strict Depth-1 Cap:** Delegated workers cannot spawn further sub-agents.
2. **Cross-Model Reasoning Isolation:** Opaque/encrypted reasoning blocks and provider signatures are scoped strictly to `(provider, model)` and stripped automatically across role boundaries.
3. **Bounded Worker Reports:** Every worker returns `{ worker_id, status, goal, done_when, artifact_paths, final_reply, transcript_ref }` capped at `<= 4,000` tokens (head `800` + tail `800` + lossless `tools.zoom` pointer).
4. **Two-Stage Execution-Backed Verification:** Stage A runs deterministic host compile/tests at `$0.00` and auto-rejects failures; Stage B invokes the fresh reviewer strictly from stored SQLite/git state (`problem_statement`, `working_ledger`, `git diff`, `artifact_paths`, raw Stage-A output), never from builder prose.
