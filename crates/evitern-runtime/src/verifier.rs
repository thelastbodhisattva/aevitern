use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use evitern_core::{
    DurableStepLedger, EviternError, ProviderConfig, Result, RoleBinding, VerifierState,
    build_stage_b_reviewer_system_prompt,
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
    pub wall_ms: u64,
}

/// Stored-state-only Stage-B review bundle (NEVER includes builder prose).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageBContext {
    pub problem_statement: String,
    pub working_ledger: String,
    pub git_diff: String,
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

/// Stage A (Deterministic Host Execution Gate, $0.00):
/// Captures `git diff --stat`, runs host compile + touched-package test command clamped
/// to remaining deadline, extracts failing test names & stderr tail, and auto-rejects failures.
pub async fn run_stage_a_gate(
    repo_dir: &Path,
    test_command: &str,
    timeout_s: u64,
    deadline: Option<&DeadlineWatch>,
) -> Result<StageAResult> {
    let diff_out = run_isolated_command("git diff HEAD --stat", repo_dir, 30, 60, deadline).await?;
    if diff_out.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "Stage-A git diff HEAD --stat failed: {}",
            diff_out.stderr
        )));
    }
    let status_out =
        run_isolated_command("git status --porcelain", repo_dir, 30, 60, deadline).await?;
    if status_out.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "Stage-A git status --porcelain failed: {}",
            status_out.stderr
        )));
    }
    let touched_files: Vec<String> = status_out
        .stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.get(3..)?.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        })
        .collect();

    let test_out =
        run_isolated_command(test_command, repo_dir, timeout_s, timeout_s, deadline).await?;
    let combined = format!("{}\n{}", test_out.stdout, test_out.stderr);
    let failing_tests = extract_failing_test_names(&combined);
    let stderr_tail = tail_lines(&combined, 40);

    let mut hasher = Sha256::new();
    hasher.update(combined.as_bytes());
    let output_hash = format!("{:x}", hasher.finalize());

    let passed = test_out.exit_code == 0 && !test_out.timed_out && !test_out.cancelled;
    Ok(StageAResult {
        passed,
        exit_code: test_out.exit_code,
        diff_stat: diff_out.stdout.trim().to_owned(),
        touched_files,
        failing_tests,
        stderr_tail,
        output_hash,
        wall_ms: test_out.wall_ms,
    })
}

/// Assembles Stage-B reviewer input strictly from stored SQLite + git state (never builder prose).
pub async fn assemble_stage_b_context(
    repo_dir: &Path,
    ledger: &DurableStepLedger,
    session_id: &str,
    problem_statement: &str,
    stage_a: &StageAResult,
    deadline: Option<&DeadlineWatch>,
) -> Result<StageBContext> {
    let working_ledger = ledger.render_working_ledger(session_id)?;
    let diff_cmd = run_isolated_command("git diff HEAD", repo_dir, 30, 60, deadline).await?;
    if diff_cmd.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "Stage-B git diff HEAD failed: {}",
            diff_cmd.stderr
        )));
    }
    Ok(StageBContext {
        problem_statement: problem_statement.to_owned(),
        working_ledger,
        git_diff: diff_cmd.stdout,
        artifact_paths: stage_a.touched_files.clone(),
        raw_stage_a_output: stage_a.stderr_tail.clone(),
    })
}

/// Full Two-Stage Execution-Backed Verifier:
/// - Auto-rejects immediately if Stage A fails (`stage_b_called == false`, `$0.00`).
/// - If Stage A exits `0`, dispatches clean-context Stage-B reviewer strictly over stored state.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit stateless verifier dependencies"
)]
pub async fn run_two_stage_verifier(
    repo_dir: &Path,
    ledger: &DurableStepLedger,
    session_id: &str,
    problem_statement: &str,
    test_command: &str,
    timeout_s: u64,
    reviewer: Option<(&LlmTransport, &ProviderConfig, &RoleBinding, Option<&str>)>,
    deadline: Option<&DeadlineWatch>,
) -> Result<VerifierOutcome> {
    let state = VerifierState::Idle.begin_stage_a()?;
    let stage_a = run_stage_a_gate(repo_dir, test_command, timeout_s, deadline).await?;
    let settled_a = state.settle_stage_a(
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
            state: settled_a,
            stage_a,
            stage_b_called: false,
            approved: false,
        });
    }

    let stage_b_running = settled_a.begin_stage_b()?;
    let ctx = assemble_stage_b_context(
        repo_dir,
        ledger,
        session_id,
        problem_statement,
        &stage_a,
        deadline,
    )
    .await?;

    let Some((transport, provider, role, api_key)) = reviewer else {
        // Deterministic offline Stage-B sanity gate when no remote LLM reviewer is supplied:
        // approves iff diff is non-empty or artifacts exist and Stage A passed.
        let approved = !ctx.git_diff.trim().is_empty() || !ctx.artifact_paths.is_empty();
        let final_state = stage_b_running.settle_stage_b(
            approved,
            if approved {
                "Stage A passed; deterministic stored-state review approved non-empty patch"
                    .to_owned()
            } else {
                "Empty patch rejected by stored-state reviewer".to_owned()
            },
        )?;
        return Ok(VerifierOutcome {
            state: final_state,
            stage_a,
            stage_b_called: true,
            approved,
        });
    };

    let req = build_stage_b_request(&ctx);
    let resp = transport
        .send(provider, role, api_key, &req, deadline)
        .await?;
    let (approved, reason) = parse_reviewer_verdict(&resp.text)?;
    let final_state = stage_b_running.settle_stage_b(approved, reason)?;
    Ok(VerifierOutcome {
        state: final_state,
        stage_a,
        stage_b_called: true,
        approved,
    })
}

/// Builds the clean-context Stage-B reviewer request with the always-on 80% STE handoff rule.
pub fn build_stage_b_request(ctx: &StageBContext) -> LlmRequest {
    let review_prompt = format!(
        "You are a fresh, clean-context code reviewer. Review strictly from the stored artifacts below.\n\
         Respond with JSON: {{\"approved\": true|false, \"reason\": \"...\"}}.\n\n\
         <problem_statement>\n{}\n</problem_statement>\n\n\
         {}\n\n\
         <artifact_paths>{}</artifact_paths>\n\n\
         <git_diff>\n{}\n</git_diff>\n\n\
         <stage_a_raw_output>\n{}\n</stage_a_raw_output>",
        ctx.problem_statement,
        ctx.working_ledger,
        ctx.artifact_paths.join(", "),
        ctx.git_diff.chars().take(12_000).collect::<String>(),
        ctx.raw_stage_a_output
            .chars()
            .take(4_000)
            .collect::<String>()
    );
    LlmRequest {
        messages: vec![
            ChatMessage {
                role: "system".to_owned(),
                content: build_stage_b_reviewer_system_prompt(),
            },
            ChatMessage {
                role: "user".to_owned(),
                content: review_prompt,
            },
        ],
        tools: None,
        prompt_cache_key: None,
        max_tokens: 512,
        temperature: Some(0.0),
        top_p: None,
        stream: false,
        prior_reasoning: Vec::new(),
        retry_bump: false,
    }
}

fn parse_reviewer_verdict(raw: &str) -> Result<(bool, String)> {
    // Look for JSON object inside response
    if let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}'))
        && end >= start
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw[start..=end])
        && let Some(approved) = val.get("approved").and_then(serde_json::Value::as_bool)
    {
        let reason = val
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("reviewer verdict")
            .to_owned();
        return Ok((approved, reason));
    }
    // Fail-closed: ambiguous reviewer output NEVER produces a false approval.
    Err(EviternError::VerifierRejected(format!(
        "ambiguous Stage-B reviewer verdict rejected fail-closed: {}",
        raw.chars().take(200).collect::<String>()
    )))
}

fn extract_failing_test_names(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("test ")
            && let Some(name) = rest.strip_suffix(" ... FAILED")
        {
            names.push(name.trim().to_owned());
        } else if let Some(rest) = trimmed.strip_prefix("FAILED ")
            && let Some(first) = rest.split_whitespace().next()
        {
            names.push(first.to_owned());
        }
    }
    names
}

fn tail_lines(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn two_stage_verifier_deterministically_rejects_injected_failing_patch_with_zero_false_approvals()
    -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_ver_{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp)?;
        let _ = run_isolated_command(
            "git init -q && git config user.email t@t && git config user.name t",
            &tmp,
            10,
            10,
            None,
        )
        .await?;
        std::fs::write(tmp.join("calc.py"), "def add(a, b): return a + b\n")?;
        std::fs::write(
            tmp.join("test_calc.py"),
            "from calc import add\nassert add(2, 3) == 5\n",
        )?;
        let _ =
            run_isolated_command("git add . && git commit -q -m init", &tmp, 10, 10, None).await?;

        // Inject buggy patch
        std::fs::write(tmp.join("calc.py"), "def add(a, b): return a - b\n")?;
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.admit_session("s1", "r1", "h")?;

        #[cfg(windows)]
        let test_cmd = "python test_calc.py";
        #[cfg(not(windows))]
        let test_cmd = "python3 test_calc.py";

        let bad_outcome =
            run_two_stage_verifier(&tmp, &ledger, "s1", "Fix add()", test_cmd, 30, None, None)
                .await?;
        assert!(!bad_outcome.approved);
        assert!(!bad_outcome.stage_b_called);
        assert!(matches!(
            bad_outcome.state,
            VerifierState::StageARejected { .. }
        ));

        // Fix patch
        std::fs::write(tmp.join("calc.py"), "def add(a, b): return a + b # fixed\n")?;
        let good_outcome =
            run_two_stage_verifier(&tmp, &ledger, "s1", "Fix add()", test_cmd, 30, None, None)
                .await?;
        assert!(good_outcome.approved);
        assert!(good_outcome.stage_b_called);

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn stage_b_reviewer_request_includes_internal_ste80_handoff_rule() {
        let ctx = StageBContext {
            problem_statement: "Fix bug".to_owned(),
            working_ledger: "<working_ledger>\n- [constraint #1] No panics\n</working_ledger>"
                .to_owned(),
            git_diff: "diff --git a/a.rs b/a.rs".to_owned(),
            artifact_paths: vec!["a.rs".to_owned()],
            raw_stage_a_output: "ok".to_owned(),
        };
        let req = build_stage_b_request(&ctx);
        assert_eq!(req.messages[0].role, "system");
        assert!(
            req.messages[0]
                .content
                .contains(evitern_core::INTERNAL_STE80_HANDOFF_RULE)
        );
    }
}
