use serde::{Deserialize, Serialize};

use crate::config::OrchestrationMode;
use crate::error::{EviternError, Result};

pub const SUBAGENT_REPORT_MAX_TOKENS: usize = 4_000;
pub const SUBAGENT_REPORT_EDGE_TOKENS: usize = 800;

/// Strict depth-1 delegation guard. Workers at `Depth1` cannot spawn nested subagents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DelegationDepth {
    Coordinator,
    WorkerDepth1,
}

impl DelegationDepth {
    pub fn spawn_child(self) -> Result<Self> {
        match self {
            Self::Coordinator => Ok(Self::WorkerDepth1),
            Self::WorkerDepth1 => Err(EviternError::DepthCapExceeded { depth: 2 }),
        }
    }
}

/// Single-flight prefix warmup state machine for Tier 2 read-only fan-out (`cold_prefill_calls == 1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmupState {
    Cold,
    Warming {
        owner_worker: String,
        cold_prefill_calls: u32,
    },
    Warm {
        prefix_sha256: String,
        cold_prefill_calls: u32,
    },
}

impl WarmupState {
    pub fn start_single_flight(self, owner_worker: String) -> Result<Self> {
        match self {
            Self::Cold => Ok(Self::Warming {
                owner_worker,
                cold_prefill_calls: 1,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "WarmupState",
                from: format!("{other:?}"),
                to: "Warming".to_owned(),
            }),
        }
    }

    pub fn complete_warmup(self, prefix_sha256: String) -> Result<Self> {
        match self {
            Self::Warming {
                cold_prefill_calls, ..
            } => Ok(Self::Warm {
                prefix_sha256,
                cold_prefill_calls,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "WarmupState",
                from: format!("{other:?}"),
                to: "Warm".to_owned(),
            }),
        }
    }

    /// Propagation stagger schedule: `1,200 ms + 200 ms * idx`.
    pub fn propagation_stagger_ms(worker_index: usize) -> u64 {
        1_200u64.saturating_add(200u64.saturating_mul(worker_index as u64))
    }
}

/// Explicit state machine for Two-Stage Execution-Backed Verifier (Zero Self-Hypnosis).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerifierState {
    Idle,
    StageARunning,
    StageARejected {
        failing_tests: Vec<String>,
        stderr_tail: String,
    },
    StageAPassed {
        diff_stat: String,
        output_hash: String,
    },
    StageBRunning {
        diff_stat: String,
        output_hash: String,
    },
    Approved {
        review_summary: String,
    },
    StageBRejected {
        reason: String,
    },
}

impl VerifierState {
    pub fn begin_stage_a(self) -> Result<Self> {
        match self {
            Self::Idle | Self::StageARejected { .. } | Self::StageBRejected { .. } => {
                Ok(Self::StageARunning)
            }
            other => Err(EviternError::InvalidTransition {
                machine: "VerifierState",
                from: format!("{other:?}"),
                to: "StageARunning".to_owned(),
            }),
        }
    }

    pub fn settle_stage_a(
        self,
        exit_code: i32,
        diff_stat: String,
        output_hash: String,
        failing_tests: Vec<String>,
        stderr_tail: String,
    ) -> Result<Self> {
        match self {
            Self::StageARunning => {
                if exit_code == 0 {
                    Ok(Self::StageAPassed {
                        diff_stat,
                        output_hash,
                    })
                } else {
                    Ok(Self::StageARejected {
                        failing_tests,
                        stderr_tail,
                    })
                }
            }
            other => Err(EviternError::InvalidTransition {
                machine: "VerifierState",
                from: format!("{other:?}"),
                to: "StageA(settled)".to_owned(),
            }),
        }
    }

    /// Stage B is strictly unreachable unless Stage A exited 0 (`StageAPassed`).
    pub fn begin_stage_b(self) -> Result<Self> {
        match self {
            Self::StageAPassed {
                diff_stat,
                output_hash,
            } => Ok(Self::StageBRunning {
                diff_stat,
                output_hash,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "VerifierState",
                from: format!("{other:?}"),
                to: "StageBRunning".to_owned(),
            }),
        }
    }

    pub fn settle_stage_b(self, approved: bool, message: String) -> Result<Self> {
        match self {
            Self::StageBRunning { .. } => {
                if approved {
                    Ok(Self::Approved {
                        review_summary: message,
                    })
                } else {
                    Ok(Self::StageBRejected { reason: message })
                }
            }
            other => Err(EviternError::InvalidTransition {
                machine: "VerifierState",
                from: format!("{other:?}"),
                to: "StageB(settled)".to_owned(),
            }),
        }
    }
}

/// Explicit state machine for hard deadline cancellation & process-tree teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeadlineState {
    Running,
    Cancelling,
    Terminated,
}

impl DeadlineState {
    pub fn trigger_cancel(self) -> Result<Self> {
        match self {
            Self::Running => Ok(Self::Cancelling),
            other => Err(EviternError::InvalidTransition {
                machine: "DeadlineState",
                from: format!("{other:?}"),
                to: "Cancelling".to_owned(),
            }),
        }
    }

    pub fn finish_teardown(self) -> Result<Self> {
        match self {
            Self::Cancelling => Ok(Self::Terminated),
            other => Err(EviternError::InvalidTransition {
                machine: "DeadlineState",
                from: format!("{other:?}"),
                to: "Terminated".to_owned(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRequest {
    pub worker_id: String,
    pub goal: String,
    pub done_when: String,
    pub read_only: bool,
    pub write_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Ok,
    Failed,
    TimedOut,
    Cancelled,
}

/// MiniMax fixed subagent return schema with automatic `<= 4,000`-token report capping
/// (truncating longer replies to first `800` + last `800` tokens + `tools.zoom` pointer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentReport {
    pub worker_id: String,
    pub status: SubagentStatus,
    pub goal: String,
    pub done_when: String,
    pub artifact_paths: Vec<String>,
    pub final_reply: String,
    pub transcript_ref: String,
    pub truncated: bool,
}

impl SubagentReport {
    pub fn bounded(
        worker_id: String,
        status: SubagentStatus,
        goal: String,
        done_when: String,
        artifact_paths: Vec<String>,
        raw_reply: &str,
        transcript_ref: String,
    ) -> Self {
        let est_tokens = raw_reply.len().div_ceil(4);
        let (final_reply, truncated) = if est_tokens > SUBAGENT_REPORT_MAX_TOKENS {
            let edge_bytes = SUBAGENT_REPORT_EDGE_TOKENS * 4;
            let head = slice_utf8_prefix(raw_reply, edge_bytes);
            let tail = slice_utf8_suffix(raw_reply, edge_bytes);
            (
                format!(
                    "{head}\n\n...[truncated {est_tokens} tok -> 800+800 tok; call tools.zoom(\"{transcript_ref}\") for full lossless log]...\n\n{tail}"
                ),
                true,
            )
        } else {
            (raw_reply.to_owned(), false)
        };
        Self {
            worker_id,
            status,
            goal,
            done_when,
            artifact_paths,
            final_reply,
            transcript_ref,
            truncated,
        }
    }
}

fn slice_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn slice_utf8_suffix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TierDecision {
    Tier1SoloPrimary,
    Tier2ReadOnlyFanOut {
        worker_count: usize,
        stagger_ms: Vec<u64>,
    },
    Tier3TwoStageVerifier,
    Tier4DisjointWriteSwarm {
        worker_count: usize,
    },
}

/// Per-role 90/10 token/USD/% ledger.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoleStats {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub calls: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoleLedger {
    pub coordinator: RoleStats,
    pub reviewer: RoleStats,
    pub worker: RoleStats,
    pub system1: RoleStats,
}

impl RoleLedger {
    pub fn total_tokens(&self) -> u64 {
        let sum = |s: &RoleStats| s.input_tokens + s.output_tokens;
        sum(&self.coordinator) + sum(&self.reviewer) + sum(&self.worker) + sum(&self.system1)
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.coordinator.cost_usd
            + self.reviewer.cost_usd
            + self.worker.cost_usd
            + self.system1.cost_usd
    }

    pub fn worker_token_share_pct(&self) -> f64 {
        let total = self.total_tokens();
        if total == 0 {
            0.0
        } else {
            ((self.worker.input_tokens + self.worker.output_tokens) as f64 / total as f64) * 100.0
        }
    }
}

/// Four-tier orchestration controller enforcing default `solo` mode, depth-1 cap,
/// single-flight warmup, token-weighted concurrency caps, and disjoint write-path validation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceOrchestrator {
    pub mode: OrchestrationMode,
    pub allow_disjoint_write_swarm: bool,
    pub depth: DelegationDepth,
    pub warmup: WarmupState,
    pub verifier: VerifierState,
    pub deadline: DeadlineState,
    pub role_ledger: RoleLedger,
}

impl WorkspaceOrchestrator {
    pub fn new(mode: OrchestrationMode, allow_disjoint_write_swarm: bool) -> Self {
        Self {
            mode,
            allow_disjoint_write_swarm,
            depth: DelegationDepth::Coordinator,
            warmup: WarmupState::Cold,
            verifier: VerifierState::Idle,
            deadline: DeadlineState::Running,
            role_ledger: RoleLedger::default(),
        }
    }

    /// Evaluates whether a batch of subagent requests routes to Tier 1, Tier 2, or Tier 4.
    pub fn plan_dispatch(
        &self,
        requests: &[SubagentRequest],
        touched_file_count: usize,
        context_tokens_per_worker: usize,
        max_concurrent_tokens: usize,
    ) -> Result<TierDecision> {
        if self.deadline != DeadlineState::Running {
            return Err(EviternError::DeadlineExceeded(
                "cannot dispatch workers while deadline state is cancelling/terminated".to_owned(),
            ));
        }
        // Depth-1 cap check
        let _child = self.depth.spawn_child()?;
        if requests.is_empty() || (self.mode == OrchestrationMode::Solo && touched_file_count < 5) {
            return Ok(TierDecision::Tier1SoloPrimary);
        }
        let all_read_only = requests.iter().all(|r| r.read_only);
        if all_read_only {
            let cap = (max_concurrent_tokens / context_tokens_per_worker.max(1)).clamp(1, 8);
            let count = requests.len().min(cap);
            let stagger_ms = (0..count)
                .map(WarmupState::propagation_stagger_ms)
                .collect();
            return Ok(TierDecision::Tier2ReadOnlyFanOut {
                worker_count: count,
                stagger_ms,
            });
        }
        if !self.allow_disjoint_write_swarm {
            return Err(EviternError::Config(
                "Tier 4 disjoint write-swarms require explicit opt-in (`allow_disjoint_write_swarm = true`)"
                    .to_owned(),
            ));
        }
        // Prove write_paths are strictly disjoint across workers (including ancestor/descendant prefixes and traversal rejection).
        let mut seen: Vec<String> = Vec::new();
        for req in requests {
            if req.write_paths.is_empty() {
                return Err(EviternError::WritePathDenied {
                    path: format!("worker '{}' declared empty write_paths", req.worker_id),
                });
            }
            for p in &req.write_paths {
                let norm = p
                    .trim_start_matches("./")
                    .replace('\\', "/")
                    .trim_end_matches('/')
                    .to_owned();
                if norm.is_empty()
                    || norm.starts_with('/')
                    || norm.split('/').any(|seg| seg == "..")
                {
                    return Err(EviternError::WritePathDenied { path: p.clone() });
                }
                if let Some(conflict) = seen.iter().find(|existing| {
                    **existing == norm
                        || norm.starts_with(&format!("{existing}/"))
                        || existing.starts_with(&format!("{norm}/"))
                }) {
                    return Err(EviternError::BranchConflictRefused {
                        branch: req.worker_id.clone(),
                        expected: Some("disjoint write_paths".to_owned()),
                        actual: Some(format!("path '{norm}' overlaps '{conflict}'")),
                    });
                }
                seen.push(norm);
            }
        }
        Ok(TierDecision::Tier4DisjointWriteSwarm {
            worker_count: requests.len(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TailTelemetryInput {
    pub turn: u32,
    pub max_turns: u32,
    pub wall_rem_s: u64,
    pub ctx_tokens: usize,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub sawtooth_headroom_kb: f64,
    pub cumulative_cost_usd: f64,
}

/// KV-safe one-line tail telemetry meter appended strictly AFTER tool output (Item 14).
pub fn format_tail_telemetry(t: TailTelemetryInput) -> String {
    let kv_pct = if t.input_tokens == 0 {
        0.0
    } else {
        (t.cached_tokens as f64 / t.input_tokens as f64) * 100.0
    };
    format!(
        "[evitern] turn {}/{} | wall_rem {}s | ctx {} tok | in {} (cached {}, {:.1}%) out {} | sawtooth_headroom {:.1} KB | ${:.4}",
        t.turn,
        t.max_turns,
        t.wall_rem_s,
        t.ctx_tokens,
        t.input_tokens,
        t.cached_tokens,
        kv_pct,
        t.output_tokens,
        t.sawtooth_headroom_kb,
        t.cumulative_cost_usd
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_cannot_enter_stage_b_without_stage_a_exit_zero() -> Result<()> {
        let v = VerifierState::Idle.begin_stage_a()?;
        let rejected = v.settle_stage_a(
            1,
            "1 file changed".to_owned(),
            "h".to_owned(),
            vec!["test_foo".to_owned()],
            "assertion failed".to_owned(),
        )?;
        assert!(rejected.begin_stage_b().is_err());

        let passed = VerifierState::Idle.begin_stage_a()?.settle_stage_a(
            0,
            "1 file".to_owned(),
            "h".to_owned(),
            vec![],
            String::new(),
        )?;
        let stage_b = passed.begin_stage_b()?;
        let approved = stage_b.settle_stage_b(true, "clean".to_owned())?;
        assert!(matches!(approved, VerifierState::Approved { .. }));
        Ok(())
    }

    #[test]
    fn subagent_report_caps_over_4000_tokens_to_head_and_tail_800_tokens() {
        let huge = format!("HEAD_MARKER_{}_TAIL_MARKER", "a".repeat(25_000));
        let rep = SubagentReport::bounded(
            "w1".to_owned(),
            SubagentStatus::Ok,
            "scan".to_owned(),
            "done".to_owned(),
            vec!["src/lib.rs".to_owned()],
            &huge,
            "worker:w1".to_owned(),
        );
        assert!(rep.truncated);
        assert!(rep.final_reply.contains("HEAD_MARKER"));
        assert!(rep.final_reply.contains("TAIL_MARKER"));
        assert!(rep.final_reply.contains("tools.zoom(\"worker:w1\")"));
    }

    #[test]
    fn depth_cap_rejects_nested_subagent_and_disjoint_swarm_rejects_overlap() {
        assert!(DelegationDepth::WorkerDepth1.spawn_child().is_err());
        let orch = WorkspaceOrchestrator::new(OrchestrationMode::Asymmetric, true);
        let reqs = vec![
            SubagentRequest {
                worker_id: "w1".to_owned(),
                goal: "g1".to_owned(),
                done_when: "d1".to_owned(),
                read_only: false,
                write_paths: vec!["src/a.rs".to_owned()],
            },
            SubagentRequest {
                worker_id: "w2".to_owned(),
                goal: "g2".to_owned(),
                done_when: "d2".to_owned(),
                read_only: false,
                write_paths: vec!["src/a.rs".to_owned()],
            },
        ];
        assert!(matches!(
            orch.plan_dispatch(&reqs, 6, 10_000, 80_000),
            Err(EviternError::BranchConflictRefused { .. })
        ));
        // H-5 regression: ancestor/descendant ("src/" vs "src/a.rs") MUST be rejected as overlapping
        let nested = vec![
            SubagentRequest {
                worker_id: "w1".to_owned(),
                goal: "g1".to_owned(),
                done_when: "d1".to_owned(),
                read_only: false,
                write_paths: vec!["src/".to_owned()],
            },
            SubagentRequest {
                worker_id: "w2".to_owned(),
                goal: "g2".to_owned(),
                done_when: "d2".to_owned(),
                read_only: false,
                write_paths: vec!["src/a.rs".to_owned()],
            },
        ];
        assert!(matches!(
            orch.plan_dispatch(&nested, 6, 10_000, 80_000),
            Err(EviternError::BranchConflictRefused { .. })
        ));
    }

    #[test]
    fn tail_telemetry_matches_exact_kv_safe_format() {
        let line = format_tail_telemetry(TailTelemetryInput {
            turn: 3,
            max_turns: 20,
            wall_rem_s: 120,
            ctx_tokens: 45_000,
            input_tokens: 50_000,
            cached_tokens: 49_500,
            output_tokens: 600,
            sawtooth_headroom_kb: 42.5,
            cumulative_cost_usd: 0.0412,
        });
        assert_eq!(
            line,
            "[evitern] turn 3/20 | wall_rem 120s | ctx 45000 tok | in 50000 (cached 49500, 99.0%) out 600 | sawtooth_headroom 42.5 KB | $0.0412"
        );
    }
}
