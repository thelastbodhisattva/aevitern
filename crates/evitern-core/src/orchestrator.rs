use crate::canonical_rel_path;
use crate::config::OrchestrationMode;
use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

pub const SUBAGENT_REPORT_MAX_TOKENS: usize = 4_000;
pub const SUBAGENT_REPORT_EDGE_TOKENS: usize = 800;

macro_rules! decl_orch_types {
    () => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum SubagentRole { Scout, Builder, Verifier }
        impl SubagentRole { pub fn is_write_capable(self) -> bool { self == Self::Builder } }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct SubagentRequest { pub id: String, pub role: SubagentRole, pub depth: u8, pub goal: String, pub write_paths: Vec<String>, pub budget_tokens: usize, pub budget_usd: u64 }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct SubagentReport { pub id: String, pub role: SubagentRole, pub ok: bool, pub body: String, pub truncated: bool, pub estimated_tokens: usize, pub touched_files: Vec<String> }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ExecutionTier { Tier1DirectTool, Tier2Codemode, Tier3ReadOnlySwarm, Tier4DisjointWriteSwarm }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub enum VerifierState {
            Idle, StageARunning,
            StageAFailed { exit_code: i32, failing_tests: Vec<String>, stderr_tail: String },
            StageAPassed { diff_stat: String, output_hash: String },
            StageBRunning { diff_stat: String, output_hash: String },
            Approved { diff_stat: String, reviewer_note: String },
            Rejected { reason: String },
        }
        impl VerifierState {
            pub fn begin_stage_a(self) -> Result<Self> {
                match self { Self::Idle | Self::StageAFailed { .. } | Self::Rejected { .. } => Ok(Self::StageARunning), o => Err(EviternError::transition(format!("{o:?}"), "StageARunning")) }
            }
            pub fn settle_stage_a(self, exit_code: i32, diff_stat: String, output_hash: String, failing_tests: Vec<String>, stderr_tail: String) -> Result<Self> {
                if !matches!(self, Self::StageARunning) { return Err(EviternError::transition(format!("{self:?}"), "StageASettled")); }
                Ok(if exit_code == 0 { Self::StageAPassed { diff_stat, output_hash } } else { Self::StageAFailed { exit_code, failing_tests, stderr_tail } })
            }
            pub fn begin_stage_b(self) -> Result<Self> {
                match self { Self::StageAPassed { diff_stat, output_hash } => Ok(Self::StageBRunning { diff_stat, output_hash }), o => Err(EviternError::transition(format!("{o:?}"), "StageBRunning")) }
            }
            pub fn settle_stage_b(self, approved: bool, note: String) -> Result<Self> {
                match self { Self::StageBRunning { diff_stat, .. } => Ok(if approved { Self::Approved { diff_stat, reviewer_note: note } } else { Self::Rejected { reason: note } }), o => Err(EviternError::transition(format!("{o:?}"), "StageBSettled")) }
            }
            pub fn is_approved(&self) -> bool { matches!(self, Self::Approved { .. }) }
        }
    };
}
decl_orch_types!();

impl SubagentReport {
    pub fn from_raw(id: String, role: SubagentRole, ok: bool, raw: &str, touched_files: Vec<String>) -> Self {
        let est = raw.len().div_ceil(4);
        if est <= SUBAGENT_REPORT_MAX_TOKENS {
            return Self { id, role, ok, body: raw.to_owned(), truncated: false, estimated_tokens: est, touched_files };
        }
        let edge = SUBAGENT_REPORT_EDGE_TOKENS * 4;
        let head: String = raw.chars().take(edge).collect();
        let tail: String = raw.chars().rev().take(edge).collect::<Vec<_>>().into_iter().rev().collect();
        let body = format!("{head}\n\n[... {} tokens omitted by 4,000-token subagent report cap ...]\n\n{tail}", est.saturating_sub(SUBAGENT_REPORT_EDGE_TOKENS * 2));
        Self { id, role, ok, estimated_tokens: body.len().div_ceil(4), body, truncated: true, touched_files }
    }
}

pub fn select_execution_tier(mode: OrchestrationMode, k: usize, min_k: usize, needs_write: bool, needs_batch: bool) -> ExecutionTier {
    if mode == OrchestrationMode::Solo || k < min_k {
        if needs_batch { ExecutionTier::Tier2Codemode } else { ExecutionTier::Tier1DirectTool }
    } else if needs_write { ExecutionTier::Tier4DisjointWriteSwarm } else { ExecutionTier::Tier3ReadOnlySwarm }
}

pub fn validate_subagent_batch(requests: &[SubagentRequest], max_depth: u8, max_concurrent: usize) -> Result<()> {
    if requests.len() > max_concurrent {
        return Err(EviternError::ProtocolGuard(format!("batch {} exceeds max_concurrent_workers={max_concurrent}", requests.len())));
    }
    let mut owned: Vec<(String, Vec<String>)> = Vec::new();
    for r in requests {
        if r.depth > max_depth { return Err(EviternError::ProtocolGuard(format!("subagent '{}' depth {} > {max_depth}", r.id, r.depth))); }
        if !r.role.is_write_capable() {
            if !r.write_paths.is_empty() { return Err(EviternError::ProtocolGuard(format!("read-only subagent '{}' cannot hold write_paths", r.id))); }
            continue;
        }
        if r.write_paths.is_empty() { return Err(EviternError::WritePathDenied { path: format!("subagent '{}' missing write_paths", r.id) }); }
        let mut norms = Vec::with_capacity(r.write_paths.len());
        for p in &r.write_paths {
            let t = p.trim();
            norms.push(if t == "*" { "*".into() } else { canonical_rel_path(t)?.to_ascii_lowercase() });
        }
        for (other, onorms) in &owned {
            for a in &norms {
                for b in onorms {
                    if a == "*" || b == "*" || a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/")) {
                        return Err(EviternError::LayerFsConflict { path: a.clone(), detail: format!("Tier-4 write_paths overlap between '{}' and '{other}'", r.id) });
                    }
                }
            }
        }
        owned.push((r.id.clone(), norms));
    }
    Ok(())
}

pub fn format_tail_telemetry(model: &str, role: &str, kv_pct: f64, used: usize, max: usize, headroom_kb: f64, cost_usd: f64) -> String {
    let pct = if max == 0 { 0.0 } else { (used as f64 / max as f64) * 100.0 };
    format!("[{model} | {role} | KV {kv_pct:.1}% | ctx {pct:.1}% | headroom {headroom_kb:.1}KB | ${cost_usd:.4}]")
}

pub fn plan_staggered_waves(worker_count: usize, max_in_flight: usize, stagger_ms: u64) -> Vec<Vec<(usize, u64)>> {
    if worker_count == 0 { return Vec::new(); }
    let mut waves = vec![vec![(0, 0)]];
    let step = max_in_flight.max(1);
    let mut idx = 1;
    while idx < worker_count {
        let end = (idx + step).min(worker_count);
        let wave = (idx..end).enumerate().map(|(pos, worker_id)| (worker_id, (pos as u64).saturating_mul(stagger_ms))).collect();
        waves.push(wave);
        idx = end;
    }
    waves
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDifficulty {
    Simple,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingDecision {
    FlashFastPath,
    FrontierPrimary,
    FrontierEscalation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CostOptimalRouter;

impl CostOptimalRouter {
    pub fn route(difficulty: TaskDifficulty, stage_a_failed: bool, _kv_warm: bool) -> RoutingDecision {
        match difficulty {
            TaskDifficulty::Simple => {
                if stage_a_failed {
                    RoutingDecision::FrontierEscalation
                } else {
                    RoutingDecision::FlashFastPath
                }
            }
            TaskDifficulty::Complex => RoutingDecision::FrontierPrimary,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn depth_cap_rejects_nested_subagent_and_disjoint_swarm_rejects_overlap() -> Result<()> {
        let mk = |id: &str, d: u8, ps: &[&str]| SubagentRequest {
            id: id.into(), role: SubagentRole::Builder, depth: d, goal: "g".into(),
            write_paths: ps.iter().map(|s| (*s).into()).collect(), budget_tokens: 1_000, budget_usd: 1,
        };
        assert!(validate_subagent_batch(&[mk("a", 2, &["src/a.rs"])], 1, 4).is_err());
        assert!(validate_subagent_batch(&[mk("a", 1, &["src\\a.rs"]), mk("b", 1, &["src//A.rs"])], 1, 4).is_err());
        assert!(validate_subagent_batch(&[mk("a", 1, &["src/a.rs"]), mk("b", 1, &["src/b.rs"])], 1, 1).is_err());
        validate_subagent_batch(&[mk("a", 1, &["src/a.rs"]), mk("b", 1, &["src/b.rs"])], 1, 4)?;
        Ok(())
    }
    #[test]
    fn subagent_report_caps_over_4000_tokens_to_head_and_tail_800_tokens() {
        let r = SubagentReport::from_raw("r".into(), SubagentRole::Scout, true, &"a".repeat(24_000), vec![]);
        assert!(r.truncated && r.estimated_tokens < SUBAGENT_REPORT_MAX_TOKENS);
    }
    #[test]
    fn verifier_cannot_enter_stage_b_without_stage_a_exit_zero() -> Result<()> {
        let f = VerifierState::Idle.begin_stage_a()?.settle_stage_a(1, "".into(), "h".into(), vec!["t".into()], "err".into())?;
        assert!(f.begin_stage_b().is_err());
        Ok(())
    }
    #[test]
    fn tail_telemetry_matches_exact_kv_safe_format() {
        assert_eq!(format_tail_telemetry("m", "solo", 99.1, 10_000, 100_000, 12.3, 0.0421), "[m | solo | KV 99.1% | ctx 10.0% | headroom 12.3KB | $0.0421]");
    }
    #[test]
    fn plan_staggered_waves_isolates_leader_and_staggers_followers() {
        assert!(plan_staggered_waves(0, 3, 150).is_empty());
        assert_eq!(plan_staggered_waves(1, 3, 150), vec![vec![(0, 0)]]);
        assert_eq!(
            plan_staggered_waves(5, 2, 150),
            vec![vec![(0, 0)], vec![(1, 0), (2, 150)], vec![(3, 0), (4, 150)]]
        );
    }
    #[test]
    fn cost_optimal_router_routes_simple_to_flash_and_escalates_only_on_stage_a_failure() {
        assert_eq!(
            CostOptimalRouter::route(TaskDifficulty::Simple, false, false),
            RoutingDecision::FlashFastPath
        );
        assert_eq!(
            CostOptimalRouter::route(TaskDifficulty::Simple, false, true),
            RoutingDecision::FlashFastPath
        );
        assert_eq!(
            CostOptimalRouter::route(TaskDifficulty::Simple, true, true),
            RoutingDecision::FrontierEscalation
        );
        assert_eq!(
            CostOptimalRouter::route(TaskDifficulty::Complex, false, true),
            RoutingDecision::FrontierPrimary
        );
        assert_eq!(
            CostOptimalRouter::route(TaskDifficulty::Complex, true, false),
            RoutingDecision::FrontierPrimary
        );
    }
}
