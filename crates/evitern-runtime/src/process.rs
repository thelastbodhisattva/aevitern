use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;

use evitern_core::{EviternError, Result};

/// Zero-dependency hard deadline cancellation signal (`tokio::sync::watch`) wired into
/// both in-flight SSE streams and OS child process trees.
#[derive(Debug, Clone)]
pub struct DeadlineWatch {
    tx: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
    deadline: Instant,
}

impl DeadlineWatch {
    pub fn with_timeout(timeout: Duration) -> Self {
        let (tx, rx) = watch::channel(false);
        let deadline = Instant::now() + timeout;
        let tx_bg = tx.clone();
        let mut rx_bg = rx.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(timeout) => {
                    let _ = tx_bg.send(true);
                }
                _ = rx_bg.changed() => {}
            }
        });
        Self { tx, rx, deadline }
    }

    pub fn cancel_now(&self) {
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow() || Instant::now() >= self.deadline
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn remaining_secs(&self) -> u64 {
        self.remaining().as_secs()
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
    pub root_pid: Option<u32>,
}

/// Runs a shell command in its own OS process group (`setpgid(0, 0)` on Unix) with a
/// model-specified `timeout_s` (`1..=86_400`, host-capped) and `DeadlineWatch` cancellation.
/// On timeout or deadline cancellation, kills the ENTIRE grandchild process tree (`killpg` SIGKILL
/// on Unix, `taskkill /F /T` on Windows) so teardown completes in `< 3 s` with `0` orphaned PIDs.
pub async fn run_isolated_command(
    command: &str,
    cwd: &Path,
    timeout_s: u64,
    host_cap_s: u64,
    deadline: Option<&DeadlineWatch>,
) -> Result<CommandOutput> {
    if timeout_s == 0 || timeout_s > 86_400 {
        return Err(EviternError::Config(format!(
            "timeout_s {timeout_s} out of valid range 1..=86400"
        )));
    }
    if host_cap_s == 0 {
        return Err(EviternError::Config("host_cap_s must be >= 1".to_owned()));
    }
    let effective_s = timeout_s.min(host_cap_s);
    let mut dur = Duration::from_secs(effective_s);
    if let Some(dl) = deadline {
        if dl.is_cancelled() {
            return Ok(CommandOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: "deadline already elapsed before spawn".to_owned(),
                wall_ms: 0,
                timed_out: false,
                cancelled: true,
                root_pid: None,
            });
        }
        dur = dur.min(dl.remaining().max(Duration::from_millis(1)));
    }

    let started = Instant::now();
    let mut cmd = build_shell_command(command, cwd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    {
        #[expect(
            unsafe_code,
            reason = "Unix process-group isolation via setpgid(0, 0) in pre_exec for grandchild cleanup"
        )]
        // SAFETY: `setpgid(0, 0)` is async-signal-safe per POSIX and places the child
        // into its own process group so all descendants can be reaped cleanly via killpg.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut dl_rx = deadline.map(DeadlineWatch::subscribe);
    let (exit_code, timed_out, cancelled) = tokio::select! {
        status = child.wait() => {
            let code = status?.code().unwrap_or(-1);
            (code, false, false)
        }
        () = tokio::time::sleep(dur) => {
            kill_process_tree(pid, &mut child).await;
            (-1, true, false)
        }
        _ = async {
            match dl_rx.as_mut() {
                Some(rx) => {
                    while !*rx.borrow() {
                        if rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                }
                None => std::future::pending::<()>().await,
            }
        } => {
            kill_process_tree(pid, &mut child).await;
            (-1, false, true)
        }
    };

    let stdout = tokio::time::timeout(Duration::from_millis(500), out_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let stderr = tokio::time::timeout(Duration::from_millis(500), err_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    Ok(CommandOutput {
        exit_code,
        stdout,
        stderr,
        wall_ms: started.elapsed().as_millis() as u64,
        timed_out,
        cancelled,
        root_pid: pid,
    })
}

fn build_shell_command(command: &str, cwd: &Path) -> Command {
    #[cfg(unix)]
    {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(command).current_dir(cwd);
        c
    }
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command).current_dir(cwd);
        c
    }
}

async fn kill_process_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(p) = pid
        && let Ok(pgid) = i32::try_from(p)
        && pgid > 0
    {
        #[expect(
            unsafe_code,
            reason = "Unix killpg(pgid, SIGKILL) terminates the entire grandchild process group"
        )]
        // SAFETY: `pgid` is the positive PID of the child that called `setpgid(0, 0)`.
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if let Some(p) = pid {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &p.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    Running,
    InProgress,
    Completed,
    Failed,
    DeadlineCancelled,
}

/// Per-turn atomic checkpoint (`solve.json.tmp -> solve.json` with `sync_all` + `rename`)
/// guaranteed to survive external `SIGKILL` without torn JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolveCheckpoint {
    pub session_id: String,
    pub turn: u32,
    pub epoch_id: u64,
    pub prefix_sha256: String,
    pub status: CheckpointStatus,
    pub cumulative_cost_usd: f64,
    pub warm_kv_hit_pct: f64,
    pub kv_efficiency_pct: f64,
    pub detected_gcd_page: Option<u64>,
    pub updated_at: String,
}

pub fn atomic_write_solve_checkpoint(path: &Path, checkpoint: &SolveCheckpoint) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let encoded = serde_json::to_vec_pretty(checkpoint)?;
    {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deadline_kills_grandchild_process_tree_under_3s_with_zero_orphans() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_tree_{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp)?;
        #[cfg(unix)]
        let pid_file = tmp.join("grandchild.pid");
        #[cfg(unix)]
        let cmd = format!("(sleep 60 & echo $! > {}; wait)", pid_file.display());
        #[cfg(windows)]
        let cmd = "ping -n 60 127.0.0.1 >nul".to_owned();
        let dl = DeadlineWatch::with_timeout(Duration::from_millis(400));
        let started = Instant::now();
        let out = run_isolated_command(&cmd, &tmp, 60, 60, Some(&dl)).await?;
        let elapsed = started.elapsed();
        assert!(out.cancelled || out.timed_out);
        assert!(
            elapsed < Duration::from_secs(3),
            "teardown took {elapsed:?}"
        );

        // Verify grandchild PID is dead
        #[cfg(unix)]
        if let Ok(raw_pid) = std::fs::read_to_string(&pid_file)
            && let Ok(gpid) = raw_pid.trim().parse::<i32>()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let alive = std::path::Path::new(&format!("/proc/{gpid}")).exists();
            assert!(!alive, "orphaned grandchild PID {gpid} still alive");
        }
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn atomic_checkpoint_writes_valid_json_without_leaving_tmp() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_ckpt_{}", uuid::Uuid::now_v7()));
        let path = tmp.join("solve.json");
        let ckpt = SolveCheckpoint {
            session_id: "s1".to_owned(),
            turn: 4,
            epoch_id: 1,
            prefix_sha256: "abc123".to_owned(),
            status: CheckpointStatus::InProgress,
            cumulative_cost_usd: 0.012,
            warm_kv_hit_pct: 98.7,
            kv_efficiency_pct: 99.1,
            detected_gcd_page: Some(128),
            updated_at: "2026-12-09T00:00:00Z".to_owned(),
        };
        atomic_write_solve_checkpoint(&path, &ckpt)?;
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
        let parsed: SolveCheckpoint = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(parsed, ckpt);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
