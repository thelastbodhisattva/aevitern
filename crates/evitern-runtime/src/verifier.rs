use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

use evitern_core::{
    DurableStepLedger, EviternError, ProviderConfig, Result, RoleBinding, VerifierState,
    build_stage_b_reviewer_system_prompt, hex_lower,
};

use crate::process::{DeadlineWatch, run_isolated_command};
use crate::transport::{ChatMessage, LlmRequest, LlmTransport};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageAResult {
    pub passed: bool,
    pub exit_code: i32,
    pub diff_stat: String,
    pub touched_files: Vec<String>,
    pub failing_tests: Vec<String>,
    pub stderr_tail: String,
    pub output_hash: String,
    pub tree_hash: String,
    pub wall_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageBContext {
    pub problem_statement: String,
    pub working_ledger: String,
    pub git_diff: String,
    pub diff_truncated: bool,
    pub artifact_paths: Vec<String>,
    pub raw_stage_a_output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifierOutcome {
    pub state: VerifierState,
    pub stage_a: StageAResult,
    pub stage_b_called: bool,
    pub approved: bool,
}

async fn repo_tree_snapshot(
    repo_dir: &Path,
    dl: Option<&DeadlineWatch>,
) -> Result<(String, String, Vec<String>)> {
    let diff = run_isolated_command("git diff HEAD", repo_dir, 30, 60, dl).await?;
    if diff.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "git diff HEAD failed: {}",
            diff.stderr
        )));
    }
    let st = run_isolated_command("git status --porcelain", repo_dir, 30, 60, dl).await?;
    if st.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "git status failed: {}",
            st.stderr
        )));
    }
    let touched = st
        .stdout
        .lines()
        .filter_map(|l| {
            l.get(3..)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .collect();
    let mut h = blake3::Hasher::new();
    h.update(diff.stdout.as_bytes());
    h.update(b"\0");
    h.update(st.stdout.as_bytes());
    Ok((hex_lower(h.finalize().as_bytes()), diff.stdout, touched))
}

pub async fn run_stage_a_gate(
    repo_dir: &Path,
    test_command: &str,
    timeout_s: u64,
    deadline: Option<&DeadlineWatch>,
) -> Result<StageAResult> {
    let stat = run_isolated_command("git diff HEAD --stat", repo_dir, 30, 60, deadline).await?;
    if stat.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "git diff --stat failed: {}",
            stat.stderr
        )));
    }
    let (tree_hash, _, touched_files) = repo_tree_snapshot(repo_dir, deadline).await?;
    let out = run_isolated_command(test_command, repo_dir, timeout_s, timeout_s, deadline).await?;
    let comb = format!("{}\n{}", out.stdout, out.stderr);
    let failing_tests = comb
        .lines()
        .map(str::trim)
        .filter_map(|l| {
            l.strip_prefix("test ")
                .and_then(|r| r.strip_suffix(" ... FAILED"))
                .map(|n| n.trim().to_owned())
                .or_else(|| {
                    l.strip_prefix("FAILED ")
                        .and_then(|r| r.split_whitespace().next())
                        .map(ToOwned::to_owned)
                })
        })
        .collect();
    let lines: Vec<&str> = comb.lines().collect();
    let stderr_tail = lines[lines.len().saturating_sub(40)..].join("\n");
    let mut h = Sha256::new();
    h.update(comb.as_bytes());
    Ok(StageAResult {
        passed: out.exit_code == 0 && !out.timed_out && !out.cancelled,
        exit_code: out.exit_code,
        diff_stat: stat.stdout.trim().to_owned(),
        touched_files,
        failing_tests,
        stderr_tail,
        output_hash: hex_lower(&h.finalize()),
        tree_hash,
        wall_ms: out.wall_ms,
    })
}

pub async fn assemble_stage_b_context(
    repo_dir: &Path,
    ledger: &DurableStepLedger,
    session_id: &str,
    problem: &str,
    stage_a: &StageAResult,
    deadline: Option<&DeadlineWatch>,
) -> Result<StageBContext> {
    let (now_hash, git_diff, artifact_paths) = repo_tree_snapshot(repo_dir, deadline).await?;
    if now_hash != stage_a.tree_hash {
        return Err(EviternError::VerifierRejected(
            "repo drifted between Stage A and Stage B (TOCTOU rejected)".into(),
        ));
    }
    Ok(StageBContext {
        problem_statement: problem.into(),
        working_ledger: ledger.render_working_ledger(session_id)?,
        diff_truncated: git_diff.chars().count() > 12_000,
        git_diff,
        artifact_paths,
        raw_stage_a_output: stage_a.stderr_tail.clone(),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit stateless verifier dependencies"
)]
pub async fn run_two_stage_verifier(
    repo_dir: &Path,
    ledger: &DurableStepLedger,
    session_id: &str,
    problem: &str,
    test_cmd: &str,
    timeout_s: u64,
    reviewer: Option<(&LlmTransport, &ProviderConfig, &RoleBinding, Option<&str>)>,
    deadline: Option<&DeadlineWatch>,
) -> Result<VerifierOutcome> {
    let st = VerifierState::Idle.begin_stage_a()?;
    let stage_a = run_stage_a_gate(repo_dir, test_cmd, timeout_s, deadline).await?;
    let settled = st.settle_stage_a(
        if stage_a.passed {
            0
        } else {
            stage_a.exit_code.max(1)
        },
        stage_a.diff_stat.clone(),
        stage_a.output_hash.clone(),
        stage_a.failing_tests.clone(),
        stage_a.stderr_tail.clone(),
    )?;
    if !stage_a.passed {
        return Ok(VerifierOutcome {
            state: settled,
            stage_a,
            stage_b_called: false,
            approved: false,
        });
    }
    let running_b = settled.begin_stage_b()?;
    let ctx =
        assemble_stage_b_context(repo_dir, ledger, session_id, problem, &stage_a, deadline).await?;
    let (approved, reason) = if let Some((tr, pr, rl, ak)) = reviewer {
        let resp = tr
            .send(pr, rl, ak, &build_stage_b_request(&ctx), deadline)
            .await?;
        parse_verdict(&resp.text)?
    } else {
        let ok = !ctx.git_diff.trim().is_empty();
        (
            ok,
            if ok {
                "approved non-empty git diff"
            } else {
                "empty git diff rejected"
            }
            .into(),
        )
    };
    Ok(VerifierOutcome {
        state: running_b.settle_stage_b(approved, reason)?,
        stage_a,
        stage_b_called: true,
        approved,
    })
}

pub fn build_stage_b_request(ctx: &StageBContext) -> LlmRequest {
    let note = if ctx.diff_truncated {
        "\n[WARNING: diff truncated at 12,000 chars]"
    } else {
        ""
    };
    let mut req = LlmRequest::simple(
        vec![
            ChatMessage {
                role: "system".into(),
                content: build_stage_b_reviewer_system_prompt(),
            },
            ChatMessage {
                role: "user".into(),
                content: format!(
                    "Review strictly from stored artifacts. Respond JSON {{\"approved\": bool, \"reason\": str}}.\n<problem>{}</problem>\n{}\n<files>{}</files>\n<diff>{}{note}</diff>\n<stage_a>{}</stage_a>",
                    ctx.problem_statement,
                    ctx.working_ledger,
                    ctx.artifact_paths.join(", "),
                    ctx.git_diff.chars().take(12_000).collect::<String>(),
                    ctx.raw_stage_a_output
                        .chars()
                        .take(4_000)
                        .collect::<String>()
                ),
            },
        ],
        512,
        false,
    );
    req.temperature = Some(0.0);
    req
}

fn parse_verdict(raw: &str) -> Result<(bool, String)> {
    if let (Some(s), Some(e)) = (raw.find('{'), raw.rfind('}'))
        && e >= s
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw[s..=e])
        && let Some(ok) = v.get("approved").and_then(serde_json::Value::as_bool)
    {
        return Ok((
            ok,
            v.get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("verdict")
                .into(),
        ));
    }
    Err(EviternError::VerifierRejected(format!(
        "ambiguous verdict: {}",
        raw.chars().take(200).collect::<String>()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use evitern_core::{INTERNAL_STE80_HANDOFF_RULE, unique_id};

    #[tokio::test]
    async fn two_stage_verifier_deterministically_rejects_injected_failing_patch_with_zero_false_approvals()
    -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_ver_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let _ = run_isolated_command(
            "git init -q && git config user.email a@a && git config user.name a",
            &tmp,
            15,
            15,
            None,
        )
        .await?;
        std::fs::write(
            tmp.join("calc.py"),
            "def add(a, b): return a + b\nassert add(2, 3) == 5\n",
        )?;
        let _ =
            run_isolated_command("git add . && git commit -q -m init", &tmp, 15, 15, None).await?;
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.admit_session("v1", "r1", "h0")?;
        let cmd = if cfg!(windows) {
            "python calc.py"
        } else {
            "python3 calc.py"
        };
        std::fs::write(tmp.join("junk.txt"), "untracked\n")?;
        assert!(
            !run_two_stage_verifier(&tmp, &ledger, "v1", "fix", cmd, 15, None, None)
                .await?
                .approved
        );
        let _ = std::fs::remove_file(tmp.join("junk.txt"));
        std::fs::write(
            tmp.join("calc.py"),
            "def add(a, b): return a - b\nassert add(2, 3) == 5\n",
        )?;
        let out = run_two_stage_verifier(&tmp, &ledger, "v1", "fix", cmd, 15, None, None).await?;
        assert!(!out.approved && !out.stage_b_called);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn stage_b_reviewer_request_includes_internal_ste80_handoff_rule() {
        let req = build_stage_b_request(&StageBContext {
            problem_statement: "p".into(),
            working_ledger: "<wl/>".into(),
            git_diff: "+ok".into(),
            diff_truncated: false,
            artifact_paths: vec![],
            raw_stage_a_output: "ok".into(),
        });
        assert!(
            req.messages[0]
                .content
                .contains(INTERNAL_STE80_HANDOFF_RULE)
        );
    }
}
