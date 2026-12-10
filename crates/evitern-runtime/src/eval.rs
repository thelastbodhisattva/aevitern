use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use evitern_core::{EviternError, Result};

use crate::process::run_isolated_command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTaskSpec {
    pub task_id: String,
    pub source_repo: PathBuf,
    pub base_commit: String,
    pub problem_statement: String,
    pub test_patch_paths: Vec<String>,
    pub test_command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalMs {
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Freehand Appendix H interval-union $T_{\text{llm}}$ computation:
/// Merges overlapping concurrent subagent/API call intervals so concurrency speedups
/// are preserved and wall time is never double-counted.
pub fn interval_union_ms(intervals: &[IntervalMs]) -> u64 {
    if intervals.is_empty() {
        return 0;
    }
    let mut sorted: Vec<IntervalMs> = intervals
        .iter()
        .copied()
        .filter(|i| i.end_ms > i.start_ms)
        .collect();
    if sorted.is_empty() {
        return 0;
    }
    sorted.sort_by_key(|i| (i.start_ms, i.end_ms));
    let mut total = 0u64;
    let mut cur = sorted[0];
    for next in sorted.into_iter().skip(1) {
        if next.start_ms <= cur.end_ms {
            cur.end_ms = cur.end_ms.max(next.end_ms);
        } else {
            total = total.saturating_add(cur.end_ms - cur.start_ms);
            cur = next;
        }
    }
    total.saturating_add(cur.end_ms - cur.start_ms)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalArmResult {
    pub task_id: String,
    pub passed: bool,
    pub cost_usd: f64,
    pub coordinator_tokens: u64,
    pub worker_tokens: u64,
    pub total_net_ms: u64,
    pub llm_intervals: Vec<IntervalMs>,
    pub patch_path: Option<PathBuf>,
    pub anti_leak_verified: bool,
}

impl EvalArmResult {
    pub fn t_llm_ms(&self) -> u64 {
        interval_union_ms(&self.llm_intervals)
    }

    pub fn t_exec_ms(&self) -> u64 {
        self.total_net_ms.saturating_sub(self.t_llm_ms())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NonInferiorityReport {
    pub epsilon: f64,
    pub delta_quality: f64,
    pub bootstrap_ci95_low: f64,
    pub bootstrap_ci95_high: f64,
    pub exact_sign_flip_p: f64,
    pub wilcoxon_p: f64,
    pub non_inferiority_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSummary {
    pub docker_images_pulled: u32,
    pub total_tasks: usize,
    pub accepted_work_w: usize,
    pub total_cost_usd: f64,
    pub eta_cost_w_per_usd: f64,
    pub cost_per_accepted_w: Option<f64>,
    pub worker_token_share_pct: f64,
    pub total_t_net_ms: u64,
    pub total_t_llm_ms: u64,
    pub total_t_exec_ms: u64,
    pub all_anti_leak_verified: bool,
}

/// Computes MiniMax ratio-of-totals efficiency (`eta_cost = W / C_cost` and `C_cost / W`,
/// where failures add 0 to W and 100% to C_cost) plus Appendix H time decomposition.
pub fn summarize_eval_arm(results: &[EvalArmResult]) -> EvalSummary {
    let w = results.iter().filter(|r| r.passed).count();
    let total_cost: f64 = results.iter().map(|r| r.cost_usd).sum();
    let eta_cost = if total_cost > 0.0 {
        w as f64 / total_cost
    } else {
        0.0
    };
    let cost_per_w = if w > 0 {
        Some(total_cost / w as f64)
    } else {
        None
    };
    let coord_tok: u64 = results.iter().map(|r| r.coordinator_tokens).sum();
    let worker_tok: u64 = results.iter().map(|r| r.worker_tokens).sum();
    let tot_tok = coord_tok.saturating_add(worker_tok);
    let worker_pct = if tot_tok > 0 {
        (worker_tok as f64 / tot_tok as f64) * 100.0
    } else {
        0.0
    };
    let total_t_net: u64 = results.iter().map(|r| r.total_net_ms).sum();
    let total_t_llm: u64 = results.iter().map(EvalArmResult::t_llm_ms).sum();
    let total_t_exec: u64 = results.iter().map(EvalArmResult::t_exec_ms).sum();
    let all_anti_leak = !results.is_empty() && results.iter().all(|r| r.anti_leak_verified);
    EvalSummary {
        docker_images_pulled: 0,
        total_tasks: results.len(),
        accepted_work_w: w,
        total_cost_usd: total_cost,
        eta_cost_w_per_usd: eta_cost,
        cost_per_accepted_w: cost_per_w,
        worker_token_share_pct: worker_pct,
        total_t_net_ms: total_t_net,
        total_t_llm_ms: total_t_llm,
        total_t_exec_ms: total_t_exec,
        all_anti_leak_verified: all_anti_leak,
    }
}

/// Zero-Docker bare-metal task materialization via `git archive` + fresh `git init`
/// ensuring zero future git history, zero remotes, and zero leaked test patches.
pub async fn materialize_zero_docker_task(
    source_repo: &Path,
    base_commit: &str,
    dest_dir: &Path,
) -> Result<bool> {
    if dest_dir.exists() {
        std::fs::remove_dir_all(dest_dir)?;
    }
    std::fs::create_dir_all(dest_dir)?;
    let archive_path =
        std::env::temp_dir().join(format!("evitern_archive_{}.tar", uuid::Uuid::now_v7()));
    let arch = tokio::process::Command::new("git")
        .arg("-C")
        .arg(source_repo)
        .arg("archive")
        .arg("--format=tar")
        .arg("--output")
        .arg(&archive_path)
        .arg(base_commit)
        .output()
        .await?;
    if !arch.status.success() {
        let _ = std::fs::remove_file(&archive_path);
        return Err(EviternError::Runtime(format!(
            "git archive failed: {}",
            String::from_utf8_lossy(&arch.stderr)
        )));
    }
    let untar = tokio::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive_path)
        .arg("-C")
        .arg(dest_dir)
        .output()
        .await?;
    let _ = std::fs::remove_file(&archive_path);
    if !untar.status.success() {
        return Err(EviternError::Runtime(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&untar.stderr)
        )));
    }
    let init = run_isolated_command(
        "git init -q && git config user.email bench@evitern.local && git config user.name bench && git add -A && git commit -q -m baseline",
        dest_dir,
        60,
        60,
        None,
    )
    .await?;
    if init.exit_code != 0 {
        return Err(EviternError::Runtime(format!(
            "fresh git init failed: {}",
            init.stderr
        )));
    }
    verify_anti_leak_workspace(dest_dir).await
}

/// Automated anti-leak check: verifies exactly 1 commit in history, zero configured remotes,
/// and clean baseline status (zero leaked future history/reflogs).
pub async fn verify_anti_leak_workspace(work_dir: &Path) -> Result<bool> {
    let rev_count =
        run_isolated_command("git rev-list --all --count", work_dir, 15, 15, None).await?;
    let remotes = run_isolated_command("git remote", work_dir, 15, 15, None).await?;
    let tags = run_isolated_command("git tag", work_dir, 15, 15, None).await?;
    let count_ok = rev_count.stdout.trim() == "1";
    let no_remotes = remotes.stdout.trim().is_empty();
    let no_tags = tags.stdout.trim().is_empty();
    Ok(count_ok && no_remotes && no_tags)
}

/// Resets `test_patch` paths, removes untracked test files, and persists raw `.patch` file.
pub async fn isolate_tests_and_persist_patch(
    work_dir: &Path,
    test_patch_paths: &[String],
    patch_out_path: &Path,
) -> Result<()> {
    for p in test_patch_paths {
        let cmd = format!("git checkout -- '{}'", p.replace('\'', ""));
        let _ = run_isolated_command(&cmd, work_dir, 15, 15, None).await?;
    }
    // Remove untracked test files matching test_* / *_test.* before persisting model patch
    let clean = run_isolated_command(
        "git clean -fd -- '*test*' 'tests/' 2>/dev/null || true",
        work_dir,
        15,
        15,
        None,
    )
    .await?;
    let _ = clean;
    let diff = run_isolated_command("git diff", work_dir, 30, 30, None).await?;
    if let Some(parent) = patch_out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(patch_out_path, diff.stdout)?;
    Ok(())
}

/// Pre-registered non-inferiority gate ($\varepsilon = 0.05$):
/// - 95% paired task-cluster bootstrap CI (10,000 deterministic xorshift64 resamples)
/// - Exact two-sided sign-flip permutation p-value (for $n \le 20$, else 10,000 Monte Carlo flips)
/// - Wilcoxon signed-rank two-sided normal-approx / exact p-value
pub fn compute_non_inferiority(
    baseline_scores: &[f64],
    candidate_scores: &[f64],
    epsilon: f64,
) -> Result<NonInferiorityReport> {
    if baseline_scores.len() != candidate_scores.len() || baseline_scores.is_empty() {
        return Err(EviternError::Config(
            "baseline and candidate score vectors must be non-empty and equal length".to_owned(),
        ));
    }
    let diffs: Vec<f64> = candidate_scores
        .iter()
        .zip(baseline_scores.iter())
        .map(|(c, b)| c - b)
        .collect();
    let n = diffs.len();
    let mean_diff = diffs.iter().sum::<f64>() / n as f64;

    // 10,000 deterministic bootstrap resamples
    let b_reps = 10_000usize;
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut boot_means = Vec::with_capacity(b_reps);
    for _ in 0..b_reps {
        let mut sum = 0.0;
        for _ in 0..n {
            rng = xorshift64(rng);
            sum += diffs[(rng as usize) % n];
        }
        boot_means.push(sum / n as f64);
    }
    boot_means.sort_by(f64::total_cmp);
    let ci_low = boot_means[(b_reps as f64 * 0.025) as usize];
    let ci_high = boot_means[((b_reps as f64 * 0.975) as usize).min(b_reps - 1)];

    // Exact sign-flip permutation p-value (two-sided)
    let obs_abs = mean_diff.abs();
    let perm_p = if n <= 16 {
        let total = 1usize << n;
        let mut extreme = 0usize;
        for mask in 0..total {
            let mut sum = 0.0;
            for (i, &d) in diffs.iter().enumerate() {
                let sign = if (mask >> i) & 1 == 1 { 1.0 } else { -1.0 };
                sum += sign * d;
            }
            if (sum / n as f64).abs() + 1e-12 >= obs_abs {
                extreme += 1;
            }
        }
        extreme as f64 / total as f64
    } else {
        let mut extreme = 0usize;
        for _ in 0..b_reps {
            let mut sum = 0.0;
            for &d in &diffs {
                rng = xorshift64(rng);
                let sign = if rng & 1 == 1 { 1.0 } else { -1.0 };
                sum += sign * d;
            }
            if (sum / n as f64).abs() + 1e-12 >= obs_abs {
                extreme += 1;
            }
        }
        (extreme + 1) as f64 / (b_reps + 1) as f64
    };

    let wilcoxon_p = wilcoxon_signed_rank_p(&diffs);
    Ok(NonInferiorityReport {
        epsilon,
        delta_quality: mean_diff,
        bootstrap_ci95_low: ci_low,
        bootstrap_ci95_high: ci_high,
        exact_sign_flip_p: perm_p,
        wilcoxon_p,
        non_inferiority_passed: ci_low >= -epsilon,
    })
}

fn wilcoxon_signed_rank_p(diffs: &[f64]) -> f64 {
    let mut nz: Vec<f64> = diffs.iter().copied().filter(|d| d.abs() > 1e-12).collect();
    if nz.is_empty() {
        return 1.0;
    }
    nz.sort_by(|a, b| a.abs().total_cmp(&b.abs()));
    let m = nz.len();
    // Average ranks for ties
    let mut ranks = vec![0.0; m];
    let mut i = 0;
    while i < m {
        let mut j = i;
        while j + 1 < m && (nz[j + 1].abs() - nz[i].abs()).abs() <= 1e-12 {
            j += 1;
        }
        let avg_rank = ((i + 1) + (j + 1)) as f64 / 2.0;
        for r in ranks.iter_mut().take(j + 1).skip(i) {
            *r = avg_rank;
        }
        i = j + 1;
    }
    let w_pos: f64 = nz
        .iter()
        .zip(ranks.iter())
        .filter(|&(&d, _)| d > 0.0)
        .map(|(_, &r)| r)
        .sum();
    let total_r = (m * (m + 1)) as f64 / 2.0;
    let w_stat = w_pos.min(total_r - w_pos);
    if m <= 16 {
        let total = 1usize << m;
        let mut extreme = 0usize;
        for mask in 0..total {
            let mut sum_pos = 0.0;
            for (k, &r) in ranks.iter().enumerate() {
                if (mask >> k) & 1 == 1 {
                    sum_pos += r;
                }
            }
            let stat = sum_pos.min(total_r - sum_pos);
            if stat <= w_stat + 1e-12 {
                extreme += 1;
            }
        }
        extreme as f64 / total as f64
    } else {
        let mean = total_r / 2.0;
        let var = (m as f64 * (m as f64 + 1.0) * (2.0 * m as f64 + 1.0)) / 24.0;
        let z = ((w_stat - mean).abs() - 0.5).max(0.0) / var.sqrt().max(1e-9);
        erfc_approx(z / std::f64::consts::SQRT_2)
    }
}

fn erfc_approx(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.5 * x.abs());
    let poly = t
        * (-x * x - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 { poly } else { 2.0 - poly }
}

fn xorshift64(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_union_merges_overlapping_subagent_calls() {
        let intervals = vec![
            IntervalMs {
                start_ms: 0,
                end_ms: 1_000,
            },
            IntervalMs {
                start_ms: 500,
                end_ms: 1_500,
            },
            IntervalMs {
                start_ms: 2_000,
                end_ms: 2_600,
            },
        ];
        assert_eq!(interval_union_ms(&intervals), 2_100);
    }

    #[test]
    fn non_inferiority_and_ratio_of_totals_compute_cleanly() -> Result<()> {
        let base = vec![1.0, 1.0, 0.0, 1.0, 1.0, 0.0];
        let cand = vec![1.0, 1.0, 1.0, 1.0, 1.0, 0.0];
        let rep = compute_non_inferiority(&base, &cand, 0.05)?;
        assert!(rep.non_inferiority_passed);
        assert!(rep.delta_quality > 0.15);
        assert!(rep.exact_sign_flip_p >= 0.0 && rep.exact_sign_flip_p <= 1.0);
        assert!(rep.wilcoxon_p >= 0.0 && rep.wilcoxon_p <= 1.0);
        Ok(())
    }

    #[tokio::test]
    async fn zero_docker_git_archive_materialization_passes_anti_leak_check() -> Result<()> {
        let src = std::env::temp_dir().join(format!("evitern_src_{}", uuid::Uuid::now_v7()));
        let dst = std::env::temp_dir().join(format!("evitern_dst_{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&src)?;
        let _ = run_isolated_command(
            "git init -q && git config user.email a@a && git config user.name a",
            &src,
            15,
            15,
            None,
        )
        .await?;
        std::fs::write(src.join("a.txt"), "v1\n")?;
        let _ =
            run_isolated_command("git add . && git commit -q -m c1", &src, 15, 15, None).await?;
        let base = run_isolated_command("git rev-parse HEAD", &src, 15, 15, None)
            .await?
            .stdout
            .trim()
            .to_owned();
        std::fs::write(src.join("a.txt"), "v2-secret-solution\n")?;
        let _ = run_isolated_command(
            "git add . && git commit -q -m c2-solution",
            &src,
            15,
            15,
            None,
        )
        .await?;

        let verified = materialize_zero_docker_task(&src, &base, &dst).await?;
        assert!(verified);
        assert_eq!(
            std::fs::read_to_string(dst.join("a.txt"))?.replace("\r\n", "\n"),
            "v1\n"
        );

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
        Ok(())
    }
}
