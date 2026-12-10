use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::process::Command;

use crate::process::run_isolated_command;
use evitern_core::{EviternError, Result, unique_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalMs {
    pub start_ms: u64,
    pub end_ms: u64,
}

pub fn interval_union_ms(intervals: &[IntervalMs]) -> u64 {
    let mut s: Vec<(u64, u64)> = intervals
        .iter()
        .filter(|i| i.end_ms > i.start_ms)
        .map(|i| (i.start_ms, i.end_ms))
        .collect();
    if s.is_empty() {
        return 0;
    }
    s.sort_unstable();
    let (mut tot, mut cs, mut ce) = (0u64, s[0].0, s[0].1);
    for (a, b) in s.into_iter().skip(1) {
        if a <= ce {
            ce = ce.max(b);
        } else {
            tot = tot.saturating_add(ce - cs);
            cs = a;
            ce = b;
        }
    }
    tot.saturating_add(ce - cs)
}

pub async fn materialize_zero_docker_task(
    source_repo: &Path,
    base_commit: &str,
    dest_dir: &Path,
) -> Result<bool> {
    if dest_dir.exists() {
        std::fs::remove_dir_all(dest_dir)?;
    }
    std::fs::create_dir_all(dest_dir)?;
    let arch_path = std::env::temp_dir().join(format!("evitern_arch_{}.tar", unique_id()));
    let arch = Command::new("git")
        .arg("-C")
        .arg(source_repo)
        .args(["archive", "--format=tar", "--output"])
        .arg(&arch_path)
        .arg(base_commit)
        .output()
        .await?;
    if !arch.status.success() {
        let _ = std::fs::remove_file(&arch_path);
        return Err(EviternError::Runtime(format!(
            "git archive: {}",
            String::from_utf8_lossy(&arch.stderr)
        )));
    }
    let untar = Command::new("tar")
        .arg("-xf")
        .arg(&arch_path)
        .arg("-C")
        .arg(dest_dir)
        .output()
        .await?;
    let _ = std::fs::remove_file(&arch_path);
    if !untar.status.success() {
        return Err(EviternError::Runtime(format!(
            "tar: {}",
            String::from_utf8_lossy(&untar.stderr)
        )));
    }
    let init = run_isolated_command("git init -q && git config user.email b@e && git config user.name b && git add -A && git commit -q -m base", dest_dir, 60, 60, None).await?;
    if init.exit_code != 0 {
        return Err(EviternError::Runtime(format!("git init: {}", init.stderr)));
    }
    verify_anti_leak_workspace(dest_dir).await
}

pub async fn verify_anti_leak_workspace(work_dir: &Path) -> Result<bool> {
    let rev = Command::new("git")
        .arg("-C")
        .arg(work_dir)
        .args(["rev-list", "--all", "--count"])
        .output()
        .await?;
    let rem = Command::new("git")
        .arg("-C")
        .arg(work_dir)
        .arg("remote")
        .output()
        .await?;
    let tag = Command::new("git")
        .arg("-C")
        .arg(work_dir)
        .arg("tag")
        .output()
        .await?;
    Ok(String::from_utf8_lossy(&rev.stdout).trim() == "1"
        && String::from_utf8_lossy(&rem.stdout).trim().is_empty()
        && String::from_utf8_lossy(&tag.stdout).trim().is_empty())
}

pub async fn isolate_tests_and_persist_patch(
    work_dir: &Path,
    test_paths: &[String],
    patch_out: &Path,
) -> Result<()> {
    for p in test_paths {
        let _ = Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["checkout", "--", p])
            .output()
            .await?;
        let abs = work_dir.join(p);
        if abs.exists()
            && Command::new("git")
                .arg("-C")
                .arg(work_dir)
                .args(["ls-files", "--error-unmatch", "--", p])
                .output()
                .await
                .is_ok_and(|o| !o.status.success())
        {
            let _ = std::fs::remove_file(&abs);
        }
    }
    let _ = Command::new("git")
        .arg("-C")
        .arg(work_dir)
        .args(["add", "-N", "."])
        .output()
        .await?;
    let diff = Command::new("git")
        .arg("-C")
        .arg(work_dir)
        .arg("diff")
        .output()
        .await?;
    if !diff.status.success() {
        return Err(EviternError::Runtime(format!(
            "git diff: {}",
            String::from_utf8_lossy(&diff.stderr)
        )));
    }
    if let Some(p) = patch_out.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(patch_out, diff.stdout)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NonInferiorityReport {
    pub delta_mean: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub epsilon: f64,
    pub non_inferior: bool,
    pub paired_n: usize,
}

pub fn compute_non_inferiority(
    solo: &[f64],
    asym: &[f64],
    epsilon: f64,
    resamples: usize,
) -> Result<NonInferiorityReport> {
    if !epsilon.is_finite()
        || epsilon < 0.0
        || solo.len() != asym.len()
        || solo.is_empty()
        || solo.iter().chain(asym).any(|v| !v.is_finite())
    {
        return Err(EviternError::Config(
            "invalid paired bootstrap inputs".into(),
        ));
    }
    let n = solo.len();
    let diffs: Vec<f64> = asym.iter().zip(solo).map(|(a, s)| a - s).collect();
    let delta_mean = diffs.iter().sum::<f64>() / n as f64;
    let mut st: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut boots = Vec::with_capacity(resamples.max(1));
    for _ in 0..resamples.max(1) {
        let mut s = 0.0;
        for _ in 0..n {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            s += diffs[(st as usize) % n];
        }
        boots.push(s / n as f64);
    }
    boots.sort_by(f64::total_cmp);
    let ci95_low = boots[((boots.len() as f64 * 0.025) as usize).min(boots.len() - 1)];
    let ci95_high = boots[((boots.len() as f64 * 0.975) as usize).min(boots.len() - 1)];
    Ok(NonInferiorityReport {
        delta_mean,
        ci95_low,
        ci95_high,
        epsilon,
        non_inferior: ci95_low >= -epsilon,
        paired_n: n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interval_union_merges_overlapping_subagent_calls() {
        assert_eq!(
            interval_union_ms(&[
                IntervalMs {
                    start_ms: 0,
                    end_ms: 100
                },
                IntervalMs {
                    start_ms: 50,
                    end_ms: 200
                },
                IntervalMs {
                    start_ms: 300,
                    end_ms: 350
                }
            ]),
            250
        );
    }
    #[test]
    fn non_inferiority_and_ratio_of_totals_compute_cleanly() -> Result<()> {
        assert!(compute_non_inferiority(&[1.0, 1.0], &[1.0, 1.0], 0.05, 500)?.non_inferior);
        assert!(compute_non_inferiority(&[f64::NAN], &[1.0], 0.05, 100).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn zero_docker_git_archive_materialization_passes_anti_leak_check() -> Result<()> {
        let (src, dst) = (
            std::env::temp_dir().join(format!("ev_s_{}", unique_id())),
            std::env::temp_dir().join(format!("ev_d_{}", unique_id())),
        );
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
        std::fs::write(src.join("a.txt"), "v2\n")?;
        let _ =
            run_isolated_command("git add . && git commit -q -m c2", &src, 15, 15, None).await?;
        assert!(materialize_zero_docker_task(&src, &base, &dst).await?);
        assert_eq!(
            std::fs::read_to_string(dst.join("a.txt"))?.replace("\r\n", "\n"),
            "v1\n"
        );
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
        Ok(())
    }
}
