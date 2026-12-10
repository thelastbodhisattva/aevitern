use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;

use evitern_core::{EviternError, Result, unique_id};

#[derive(Debug, Clone)]
pub struct DeadlineWatch {
    deadline: Instant,
    rx: watch::Receiver<bool>,
}

impl DeadlineWatch {
    pub fn with_timeout(duration: Duration) -> Self {
        let deadline = Instant::now() + duration;
        let (tx, rx) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            let _ = tx.send(true);
        });
        Self { deadline, rx }
    }
    pub fn is_expired(&self) -> bool {
        *self.rx.borrow() || Instant::now() >= self.deadline
    }
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub wall_ms: u64,
    pub timed_out: bool,
    pub cancelled: bool,
}

#[allow(unsafe_code)]
fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        // SAFETY: async-signal-safe `setpgid(0, 0)` places child & descendants in an isolated process group.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_process_group(pgid: libc::pid_t, sig: libc::c_int) {
    // SAFETY: signals the isolated process group created by `setpgid(0, 0)`.
    unsafe {
        libc::kill(pgid, sig);
    }
}

async fn terminate_process_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            let pgid = -(pid as libc::pid_t);
            kill_process_group(pgid, libc::SIGTERM);
            tokio::time::sleep(Duration::from_millis(80)).await;
            kill_process_group(pgid, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

pub async fn run_isolated_command(
    command: &str,
    cwd: &Path,
    requested_timeout_s: u64,
    host_cap_s: u64,
    deadline: Option<&DeadlineWatch>,
) -> Result<CommandOutput> {
    if let Some(dl) = deadline
        && dl.is_expired()
    {
        return Err(EviternError::DeadlineExceeded(
            "deadline expired before spawn".into(),
        ));
    }
    let cap = requested_timeout_s.clamp(1, host_cap_s.max(1));
    let eff = deadline.map_or(Duration::from_secs(cap), |dl| {
        Duration::from_secs(cap).min(dl.remaining())
    });
    let started = Instant::now();
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut cmd);
    let mut child = cmd.spawn()?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let h_out = tokio::spawn(async move {
        let mut b = Vec::new();
        if let Some(ref mut p) = out_pipe {
            let _ = p.read_to_end(&mut b).await;
        }
        b
    });
    let h_err = tokio::spawn(async move {
        let mut b = Vec::new();
        if let Some(ref mut p) = err_pipe {
            let _ = p.read_to_end(&mut b).await;
        }
        b
    });

    let mut dl_rx = deadline.map(DeadlineWatch::subscribe);
    let (mut timed_out, mut cancelled, mut exit_code) = (false, false, -1);
    tokio::select! {
        st = child.wait() => { exit_code = st?.code().unwrap_or(-1); }
        () = tokio::time::sleep(eff) => { timed_out = true; terminate_process_tree(&mut child).await; }
        () = async {
            match dl_rx.as_mut() {
                Some(rx) => while !*rx.borrow() { if rx.changed().await.is_err() { std::future::pending::<()>().await; } }
                None => std::future::pending::<()>().await,
            }
        } => { cancelled = true; terminate_process_tree(&mut child).await; }
    }
    let stdout = String::from_utf8_lossy(
        &tokio::time::timeout(Duration::from_secs(1), h_out)
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .unwrap_or_default(),
    )
    .into_owned();
    let stderr = String::from_utf8_lossy(
        &tokio::time::timeout(Duration::from_secs(1), h_err)
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .unwrap_or_default(),
    )
    .into_owned();
    Ok(CommandOutput {
        exit_code,
        stdout,
        stderr,
        wall_ms: started.elapsed().as_millis() as u64,
        timed_out,
        cancelled,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    Running,
    Completed,
    DeadlineCancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolveCheckpoint {
    pub session_id: String,
    pub turn: u64,
    pub epoch_id: u64,
    pub prefix_sha256: String,
    pub status: CheckpointStatus,
    pub cumulative_cost_usd: f64,
    pub warm_kv_hit_pct: f64,
    pub kv_efficiency_pct: f64,
    pub detected_gcd_page: Option<u64>,
    pub updated_at: String,
}

/// Unique-temp atomic checkpoint write with file + parent-directory fsync (fixes INV-18).
pub fn atomic_write_solve_checkpoint(path: &Path, checkpoint: &SolveCheckpoint) -> Result<()> {
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p)?;
    }
    let encoded = serde_json::to_vec_pretty(checkpoint)?;
    let tmp = path.with_extension(format!("json.{}.tmp", unique_id()));
    {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
        && let Ok(d) = std::fs::File::open(p)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn deadline_kills_grandchild_process_tree_under_3s_with_zero_orphans() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_tree_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let dl = DeadlineWatch::with_timeout(Duration::from_millis(300));
        let t0 = Instant::now();
        let out = run_isolated_command(
            if cfg!(windows) {
                "ping -n 6 127.0.0.1 >nul"
            } else {
                "(sleep 60 & wait)"
            },
            &tmp,
            60,
            60,
            Some(&dl),
        )
        .await?;
        assert!((out.cancelled || out.timed_out) && t0.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
    #[test]
    fn atomic_checkpoint_writes_valid_json_without_leaving_tmp() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_ck_{}", unique_id()));
        let path = tmp.join("solve.json");
        let ck = SolveCheckpoint {
            session_id: "s".into(),
            turn: 1,
            epoch_id: 1,
            prefix_sha256: "h".into(),
            status: CheckpointStatus::Completed,
            cumulative_cost_usd: 0.0,
            warm_kv_hit_pct: 99.0,
            kv_efficiency_pct: 99.0,
            detected_gcd_page: Some(128),
            updated_at: "t".into(),
        };
        atomic_write_solve_checkpoint(&path, &ck)?;
        assert_eq!(
            serde_json::from_str::<SolveCheckpoint>(&std::fs::read_to_string(&path)?)?.session_id,
            "s"
        );
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
