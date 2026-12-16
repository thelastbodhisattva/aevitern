use crate::process::run_isolated_command;
use evitern_core::{EviternError, Result, canonical_rel_path, unique_id};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalMs {
    pub start_ms: u64,
    pub end_ms: u64,
}

pub fn interval_union_ms(ivs: &[IntervalMs]) -> u64 {
    let mut s: Vec<_> = ivs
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
            (cs, ce) = (a, b);
        }
    }
    tot.saturating_add(ce - cs)
}
async fn git_in(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await?)
}
async fn git_out(dir: &Path, args: &[&str]) -> Result<String> {
    let o = git_in(dir, args).await?;
    if !o.status.success() {
        return Err(EviternError::Runtime(format!(
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&o.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}
fn validate_git_ref(base: &str) -> Result<()> {
    if base.is_empty()
        || base.starts_with('-')
        || !base.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'/' | b'~' | b'^' | b'@' | b'{' | b'}' | b'-'
                )
        })
    {
        return Err(EviternError::Config(format!("invalid git ref '{base}'")));
    }
    Ok(())
}

pub async fn materialize_zero_docker_task(src: &Path, base: &str, dst: &Path) -> Result<bool> {
    validate_git_ref(base)?;
    if dst.exists() {
        std::fs::remove_dir_all(dst)?;
    }
    std::fs::create_dir_all(dst)?;
    let arch = std::env::temp_dir().join(format!("evitern_arch_{}.tar", unique_id()));
    let a = arch.to_string_lossy().into_owned();
    let r = git_in(src, &["archive", "--format=tar", "--output", &a, base]).await?;
    if !r.status.success() {
        let _ = std::fs::remove_file(&arch);
        return Err(EviternError::Runtime(format!(
            "git archive: {}",
            String::from_utf8_lossy(&r.stderr)
        )));
    }
    let u = Command::new("tar")
        .args(["-xf", &a, "-C"])
        .arg(dst)
        .output()
        .await?;
    let _ = std::fs::remove_file(&arch);
    if !u.status.success() {
        return Err(EviternError::Runtime(format!(
            "tar: {}",
            String::from_utf8_lossy(&u.stderr)
        )));
    }
    let cmd = "git init -q && git config user.email b@e && git config user.name b && git add -A && git commit -q -m base";
    let init = run_isolated_command(cmd, dst, 60, 60, None).await?;
    if init.exit_code != 0 {
        return Err(EviternError::Runtime(format!("git init: {}", init.stderr)));
    }
    verify_anti_leak_workspace(dst).await
}
pub async fn verify_anti_leak_workspace(dir: &Path) -> Result<bool> {
    let rev = git_out(dir, &["rev-list", "--all", "--count"]).await?;
    let rem = git_out(dir, &["remote"]).await?;
    let tag = git_out(dir, &["tag"]).await?;
    Ok(rev.trim() == "1" && rem.trim().is_empty() && tag.trim().is_empty())
}
pub async fn isolate_tests_and_persist_patch(
    dir: &Path,
    tests: &[String],
    out: &Path,
) -> Result<()> {
    for p in tests {
        let norm = canonical_rel_path(p)?;
        let _ = git_in(dir, &["checkout", "--", &norm]).await?;
        let abs = dir.join(&norm);
        let untrk = git_in(dir, &["ls-files", "--error-unmatch", "--", &norm])
            .await
            .is_ok_and(|o| !o.status.success());
        if abs.exists() && untrk {
            let _ = std::fs::remove_file(&abs);
        }
    }
    let _ = git_in(dir, &["add", "-N", "."]).await?;
    let diff = git_out(dir, &["diff"]).await?;
    if let Some(p) = out.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p)?;
    }
    Ok(std::fs::write(out, diff)?)
}
macro_rules! dto { ($name:ident { $($f:ident: $t:ty),* $(,)? }) => { #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct $name { $(pub $f: $t),* } }; }
dto!(NonInferiorityReport {
    delta_mean: f64,
    ci95_low: f64,
    ci95_high: f64,
    epsilon: f64,
    non_inferior: bool,
    paired_n: usize
});

pub fn compute_non_inferiority(
    solo: &[f64],
    asym: &[f64],
    eps: f64,
    resamples: usize,
) -> Result<NonInferiorityReport> {
    if !eps.is_finite()
        || eps < 0.0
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
    let (mut st, m) = (0x9E37_79B9_7F4A_7C15u64, resamples.max(1));
    let mut boots = Vec::with_capacity(m);
    for _ in 0..m {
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
    let (ci95_low, ci95_high) = (
        boots[((m as f64 * 0.025) as usize).min(m - 1)],
        boots[((m as f64 * 0.975) as usize).min(m - 1)],
    );
    Ok(NonInferiorityReport {
        delta_mean,
        ci95_low,
        ci95_high,
        epsilon: eps,
        non_inferior: ci95_low >= -eps,
        paired_n: n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interval_union_merges_overlapping_subagent_calls() {
        let ivs = [
            IntervalMs {
                start_ms: 0,
                end_ms: 100,
            },
            IntervalMs {
                start_ms: 50,
                end_ms: 200,
            },
            IntervalMs {
                start_ms: 300,
                end_ms: 350,
            },
        ];
        assert_eq!(interval_union_ms(&ivs), 250);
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
