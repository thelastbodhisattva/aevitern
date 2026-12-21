use crate::canonical_rel_path;
use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const SUBAGENT_REPORT_MAX_TOKENS: usize = 4_000;
pub const SUBAGENT_REPORT_EDGE_TOKENS: usize = 800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentRole {
    Scout,
    Builder,
    Verifier,
}

impl SubagentRole {
    pub fn is_write_capable(self) -> bool {
        self == Self::Builder
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRequest {
    pub id: String,
    pub role: SubagentRole,
    pub depth: u8,
    pub goal: String,
    pub write_paths: Vec<String>,
    pub budget_tokens: usize,
    pub budget_usd: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentReport {
    pub id: String,
    pub role: SubagentRole,
    pub ok: bool,
    pub body: String,
    pub truncated: bool,
    pub estimated_tokens: usize,
    pub touched_files: Vec<String>,
}

impl SubagentReport {
    pub fn from_raw(
        id: String,
        role: SubagentRole,
        ok: bool,
        raw: &str,
        touched_files: Vec<String>,
    ) -> Self {
        let est = raw.len().div_ceil(4);
        if est <= SUBAGENT_REPORT_MAX_TOKENS {
            return Self {
                id,
                role,
                ok,
                body: raw.to_owned(),
                truncated: false,
                estimated_tokens: est,
                touched_files,
            };
        }
        let edge = SUBAGENT_REPORT_EDGE_TOKENS * 4;
        let head = &raw[..crate::floor_utf8(raw, edge)];
        let tail = &raw[crate::ceil_utf8(raw, raw.len().saturating_sub(edge))..];
        let body = format!(
            "{head}\n\n[... {} tokens omitted by 4,000-token subagent report cap ...]\n\n{tail}",
            est.saturating_sub(SUBAGENT_REPORT_EDGE_TOKENS * 2)
        );
        Self {
            id,
            role,
            ok,
            estimated_tokens: body.len().div_ceil(4),
            body,
            truncated: true,
            touched_files,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerifierState {
    Idle,
    StageARunning,
    StageAFailed {
        exit_code: i32,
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
        diff_stat: String,
        reviewer_note: String,
    },
    Rejected {
        reason: String,
    },
}

impl VerifierState {
    pub fn begin_stage_a(self) -> Result<Self> {
        match self {
            Self::Idle | Self::StageAFailed { .. } | Self::Rejected { .. } => {
                Ok(Self::StageARunning)
            }
            o => Err(EviternError::transition(format!("{o:?}"), "StageARunning")),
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
        if !matches!(self, Self::StageARunning) {
            return Err(EviternError::transition(
                format!("{self:?}"),
                "StageASettled",
            ));
        }
        Ok(if exit_code == 0 {
            Self::StageAPassed {
                diff_stat,
                output_hash,
            }
        } else {
            Self::StageAFailed {
                exit_code,
                failing_tests,
                stderr_tail,
            }
        })
    }

    pub fn begin_stage_b(self) -> Result<Self> {
        match self {
            Self::StageAPassed {
                diff_stat,
                output_hash,
            } => Ok(Self::StageBRunning {
                diff_stat,
                output_hash,
            }),
            o => Err(EviternError::transition(format!("{o:?}"), "StageBRunning")),
        }
    }

    pub fn settle_stage_b(self, approved: bool, note: String) -> Result<Self> {
        match self {
            Self::StageBRunning { diff_stat, .. } => Ok(if approved {
                Self::Approved {
                    diff_stat,
                    reviewer_note: note,
                }
            } else {
                Self::Rejected { reason: note }
            }),
            o => Err(EviternError::transition(format!("{o:?}"), "StageBSettled")),
        }
    }

    pub fn is_approved(&self) -> bool {
        matches!(self, Self::Approved { .. })
    }
}

pub fn validate_subagent_batch(
    requests: &[SubagentRequest],
    max_depth: u8,
    max_concurrent: usize,
) -> Result<()> {
    if requests.len() > max_concurrent {
        return Err(EviternError::ProtocolGuard(format!(
            "batch {} exceeds max_concurrent_workers={max_concurrent}",
            requests.len()
        )));
    }
    let mut owned: Vec<(String, Vec<String>)> = Vec::new();
    for r in requests {
        if r.depth > max_depth {
            return Err(EviternError::ProtocolGuard(format!(
                "subagent '{}' depth {} > {max_depth}",
                r.id, r.depth
            )));
        }
        if !r.role.is_write_capable() {
            if !r.write_paths.is_empty() {
                return Err(EviternError::ProtocolGuard(format!(
                    "read-only subagent '{}' cannot hold write_paths",
                    r.id
                )));
            }
            continue;
        }
        if r.write_paths.is_empty() {
            return Err(EviternError::WritePathDenied {
                path: format!("subagent '{}' missing write_paths", r.id),
            });
        }
        let mut norms = Vec::with_capacity(r.write_paths.len());
        for p in &r.write_paths {
            let t = p.trim();
            norms.push(if t == "*" {
                "*".into()
            } else {
                canonical_rel_path(t)?.to_ascii_lowercase()
            });
        }
        for (other, onorms) in &owned {
            for a in &norms {
                for b in onorms {
                    if a == "*"
                        || b == "*"
                        || a == b
                        || a.starts_with(&format!("{b}/"))
                        || b.starts_with(&format!("{a}/"))
                    {
                        return Err(EviternError::LayerFsConflict {
                            path: a.clone(),
                            detail: format!(
                                "Tier-4 write_paths overlap between '{}' and '{other}'",
                                r.id
                            ),
                        });
                    }
                }
            }
        }
        owned.push((r.id.clone(), norms));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoomLoopAction {
    Continue,
    Pivot(String),
    Halt(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoomLoopConfig {
    pub window_size: usize,
    pub repeat_threshold: usize,
    pub zero_diff_stall_threshold: usize,
}

impl Default for DoomLoopConfig {
    fn default() -> Self {
        Self {
            window_size: 12,
            repeat_threshold: 3,
            zero_diff_stall_threshold: 4,
        }
    }
}

pub fn normalize_stderr_sig(stderr: &str) -> String {
    let (mut out, bs, mut i, mut prev_ws) = (
        String::with_capacity(stderr.len().min(512)),
        stderr.as_bytes(),
        0usize,
        true,
    );
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    while i < bs.len() && out.len() < 512 {
        if bs[i].is_ascii_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
            i += 1;
            continue;
        }
        let prev_w = i > 0 && is_word(bs[i - 1]);
        if !prev_w
            && i + 2 < bs.len()
            && bs[i] == b'0'
            && matches!(bs[i + 1], b'x' | b'X')
            && bs[i + 2].is_ascii_hexdigit()
        {
            let mut j = i + 2;
            while j < bs.len() && bs[j].is_ascii_hexdigit() {
                j += 1;
            }
            out.push_str("<N>");
            prev_ws = false;
            i = j;
            continue;
        }
        if !prev_w && bs[i].is_ascii_digit() {
            let mut j = i;
            while j < bs.len() && bs[j].is_ascii_digit() {
                j += 1;
            }
            if j == bs.len() || !is_word(bs[j]) {
                out.push_str("<N>");
                prev_ws = false;
                i = j;
                continue;
            }
        }
        if let Some(ch) = stderr[i..].chars().next() {
            if out.len() + ch.len_utf8() > 512 {
                break;
            }
            out.push(ch);
            prev_ws = false;
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    while out.len() > 512 {
        out.pop();
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub fn canonical_tool_sig(tool: &str, args_json: &str, stderr: &str) -> [u8; 32] {
    let canon = serde_json::from_str::<serde_json::Value>(args_json)
        .and_then(|v| serde_json::to_string(&v))
        .unwrap_or_else(|_| args_json.trim().to_owned());
    let norm_err = normalize_stderr_sig(stderr);
    let mut h = blake3::Hasher::new();
    for p in [
        tool.as_bytes(),
        b"\0",
        canon.as_bytes(),
        b"\0",
        norm_err.as_bytes(),
    ] {
        h.update(p);
    }
    *h.finalize().as_bytes()
}

#[derive(Debug, Clone)]
pub struct DoomLoopGuard {
    recent: VecDeque<[u8; 32]>,
    cfg: DoomLoopConfig,
    zero_diff_turns: usize,
    pivots_emitted: usize,
}

impl DoomLoopGuard {
    pub fn new(cfg: DoomLoopConfig) -> Self {
        let cfg = DoomLoopConfig {
            window_size: cfg.window_size.max(1),
            repeat_threshold: cfg.repeat_threshold.max(2),
            zero_diff_stall_threshold: cfg.zero_diff_stall_threshold.max(2),
        };
        Self {
            recent: VecDeque::with_capacity(cfg.window_size),
            cfg,
            zero_diff_turns: 0,
            pivots_emitted: 0,
        }
    }

    fn record_sig(&mut self, sig: [u8; 32]) -> (bool, usize) {
        let seen = self.recent.contains(&sig);
        if self.recent.len() >= self.cfg.window_size {
            self.recent.pop_front();
        }
        self.recent.push_back(sig);
        (seen, self.recent.iter().filter(|&&s| s == sig).count())
    }

    pub fn observe(
        &mut self,
        tool: &str,
        args_json: &str,
        stderr: &str,
        diff_changed: bool,
    ) -> DoomLoopAction {
        let has_err = !stderr.trim().is_empty();
        let (stalled, repeats) = if diff_changed {
            self.zero_diff_turns = 0;
            (
                false,
                if has_err {
                    self.record_sig(canonical_tool_sig(tool, args_json, stderr))
                        .1
                } else {
                    0
                },
            )
        } else {
            let (seen, cnt) = self.record_sig(canonical_tool_sig(tool, args_json, stderr));
            let hit = has_err || seen;
            if hit {
                self.zero_diff_turns = self.zero_diff_turns.saturating_add(1);
            }
            (hit, if hit { cnt } else { 0 })
        };
        if repeats >= self.cfg.repeat_threshold
            || (stalled && self.zero_diff_turns >= self.cfg.zero_diff_stall_threshold)
        {
            if self.pivots_emitted == 0 {
                self.pivots_emitted = 1;
                let zdt = self.zero_diff_turns;
                self.zero_diff_turns = 0;
                return DoomLoopAction::Pivot(format!(
                    "[doom-loop-pivot] Repeated failing action on '{tool}' (repeats={repeats}, zero_diff_turns={zdt}). Change strategy; do not repeat the same call."
                ));
            }
            return DoomLoopAction::Halt(format!(
                "doom loop halted on '{tool}' after pivot (repeats={repeats}, zero_diff_turns={})",
                self.zero_diff_turns
            ));
        }
        DoomLoopAction::Continue
    }

    pub fn observe_codemode_failure(
        &mut self,
        inner_op: &str,
        err_sig: &str,
        diff_changed: bool,
    ) -> DoomLoopAction {
        let op = inner_op.trim();
        let label = if op.is_empty() {
            "codemode".to_owned()
        } else {
            format!("codemode:{op}")
        };
        let err = if err_sig.trim().is_empty() {
            "inner_error"
        } else {
            err_sig.trim()
        };
        self.observe(&label, op, err, diff_changed)
    }

    pub fn pivots_emitted(&self) -> usize {
        self.pivots_emitted
    }

    pub fn zero_diff_turns(&self) -> usize {
        self.zero_diff_turns
    }

    pub fn reset(&mut self) {
        self.recent.clear();
        self.zero_diff_turns = 0;
        self.pivots_emitted = 0;
    }
}

pub fn is_test_file_path(rel: &str) -> bool {
    let base = rel
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    const SUFFIXES: [&str; 9] = [
        "_test.go",
        "_test.rs",
        "_test.py",
        ".spec.ts",
        ".test.ts",
        ".spec.tsx",
        ".test.tsx",
        ".spec.js",
        ".test.js",
    ];
    (base.starts_with("test_") && base.ends_with(".py"))
        || SUFFIXES.iter().any(|s| base.ends_with(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_cap_rejects_nested_subagent_and_disjoint_swarm_rejects_overlap() -> Result<()> {
        let mk = |id: &str, d: u8, ps: &[&str]| SubagentRequest {
            id: id.into(),
            role: SubagentRole::Builder,
            depth: d,
            goal: "g".into(),
            write_paths: ps.iter().map(|s| (*s).into()).collect(),
            budget_tokens: 1_000,
            budget_usd: 1,
        };
        assert!(validate_subagent_batch(&[mk("a", 2, &["src/a.rs"])], 1, 4).is_err());
        assert!(
            validate_subagent_batch(
                &[mk("a", 1, &["src\\a.rs"]), mk("b", 1, &["src//A.rs"])],
                1,
                4
            )
            .is_err()
        );
        assert!(
            validate_subagent_batch(
                &[mk("a", 1, &["src/a.rs"]), mk("b", 1, &["src/b.rs"])],
                1,
                1
            )
            .is_err()
        );
        validate_subagent_batch(
            &[mk("a", 1, &["src/a.rs"]), mk("b", 1, &["src/b.rs"])],
            1,
            4,
        )?;
        Ok(())
    }

    #[test]
    fn subagent_report_caps_over_4000_tokens_to_head_and_tail_800_tokens() {
        let r = SubagentReport::from_raw(
            "r".into(),
            SubagentRole::Scout,
            true,
            &"a".repeat(24_000),
            vec![],
        );
        assert!(r.truncated && r.estimated_tokens < SUBAGENT_REPORT_MAX_TOKENS);
    }

    #[test]
    fn verifier_cannot_enter_stage_b_without_stage_a_exit_zero() -> Result<()> {
        let f = VerifierState::Idle.begin_stage_a()?.settle_stage_a(
            1,
            "".into(),
            "h".into(),
            vec!["t".into()],
            "err".into(),
        )?;
        assert!(f.begin_stage_b().is_err());
        Ok(())
    }

    #[test]
    fn doom_loop_guard_pivots_once_then_halts_and_normalizes_stderr() {
        assert_eq!(
            normalize_stderr_sig("  err at 0x7fff1234  line 42 "),
            "err at <N> line <N>"
        );
        assert_eq!(
            canonical_tool_sig("t", r#"{"b":1,"a":2}"#, "at 0x10 line 1"),
            canonical_tool_sig("t", r#"{"a": 2, "b": 1}"#, "at 0x20 line 99")
        );
        let mut g = DoomLoopGuard::new(DoomLoopConfig {
            window_size: 8,
            repeat_threshold: 3,
            zero_diff_stall_threshold: 4,
        });
        assert_eq!(
            g.observe("sh", "{}", "fail 1", false),
            DoomLoopAction::Continue
        );
        assert_eq!(
            g.observe("sh", "{}", "fail 2", false),
            DoomLoopAction::Continue
        );
        assert!(matches!(
            g.observe("sh", "{}", "fail 3", false),
            DoomLoopAction::Pivot(_)
        ));
        assert_eq!(g.pivots_emitted(), 1);
        assert!(matches!(
            g.observe("sh", "{}", "fail 4", false),
            DoomLoopAction::Halt(_)
        ));
        g.reset();
        assert_eq!(g.pivots_emitted(), 0);
        for i in 0..12 {
            assert_eq!(
                g.observe("codemode", &format!("{{\"step\":{i}}}"), "", false),
                DoomLoopAction::Continue
            );
        }
        assert_eq!(
            g.observe("codemode", "{\"same\":1}", "", false),
            DoomLoopAction::Continue
        );
        assert_eq!(
            g.observe("codemode", "{\"same\":1}", "", false),
            DoomLoopAction::Continue
        );
        assert!(matches!(
            g.observe("codemode", "{\"same\":1}", "", false),
            DoomLoopAction::Pivot(_)
        ));
        assert!(matches!(
            g.observe("codemode", "{\"same\":1}", "", false),
            DoomLoopAction::Halt(_)
        ));
    }

    #[test]
    fn doom_loop_guard_handles_unmasked_codemode_inner_failures_and_preserves_distinct_reads() {
        let mut g = DoomLoopGuard::new(DoomLoopConfig {
            window_size: 12,
            repeat_threshold: 3,
            zero_diff_stall_threshold: 4,
        });
        for i in 0..6 {
            assert_eq!(
                g.observe(
                    "codemode",
                    &format!("{{\"code\":\"read({i})\"}}"),
                    "   ",
                    false
                ),
                DoomLoopAction::Continue
            );
            assert_eq!(g.zero_diff_turns(), 0);
        }
        assert_eq!(
            g.observe_codemode_failure("tx_patch", "ANCHOR_MISMATCH at line 12", false),
            DoomLoopAction::Continue
        );
        assert_eq!(g.zero_diff_turns(), 1);
        assert_eq!(
            g.observe_codemode_failure("tx_patch", "ANCHOR_MISMATCH at line 44", false),
            DoomLoopAction::Continue
        );
        assert_eq!(g.zero_diff_turns(), 2);
        let pivot = g.observe_codemode_failure("tx_patch", "ANCHOR_MISMATCH at line 99", false);
        assert!(
            matches!(pivot, DoomLoopAction::Pivot(ref msg) if msg.contains("codemode:tx_patch"))
        );
        assert_eq!(g.pivots_emitted(), 1);
        assert_eq!(g.zero_diff_turns(), 0);

        assert_eq!(
            g.observe("codemode", r#"{"code":"read(other.go)"}"#, "", false),
            DoomLoopAction::Continue
        );
        assert!(matches!(
            g.observe_codemode_failure("tx_patch", "ANCHOR_MISMATCH at line 101", false),
            DoomLoopAction::Halt(ref msg) if msg.contains("codemode:tx_patch")
        ));

        g.reset();
        for (op, err) in [
            ("read_file", "ENOENT: a.go"),
            ("grep_batch", "BAD_REGEX"),
            ("run_cmd", ""),
        ] {
            assert_eq!(
                g.observe_codemode_failure(op, err, false),
                DoomLoopAction::Continue
            );
        }
        assert_eq!(g.zero_diff_turns(), 3);
        assert!(matches!(
            g.observe_codemode_failure("diagnostics", "EXIT_2", false),
            DoomLoopAction::Pivot(ref msg) if msg.contains("codemode:diagnostics")
        ));
    }

    #[test]
    fn test_glob_classifier_distinguishes_test_and_prod_paths() {
        for t in [
            "pkg/finder_test.go",
            r"pkg\sub\Server_Test.go",
            "crates/a/src/foo_test.rs",
            "tests/test_router.py",
            "pkg/router_test.py",
            "web/app.spec.ts",
            "web/app.test.ts",
            "web/app.spec.tsx",
            "web/app.test.tsx",
            "web/app.spec.js",
            "web/app.test.js",
        ] {
            assert!(is_test_file_path(t), "expected test path: {t}");
        }
        for p in [
            "pkg/finder.go",
            "pkg/test_helper.go",
            "crates/a/src/testing.rs",
            "pkg/testing.py",
            "web/app.ts",
            "web/test.tsx",
            "",
        ] {
            assert!(!is_test_file_path(p), "expected prod path: {p}");
        }
    }
}
