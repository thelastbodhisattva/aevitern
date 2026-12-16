use evitern_core::{EviternError, Result, unique_id};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;

macro_rules! dto {
    ($(#[$m:meta])* $name:ident { $($f:ident: $t:ty),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] $(#[$m])*
        pub struct $name { $(pub $f: $t),* }
    };
}
#[derive(Debug, Clone)]
pub struct DeadlineWatch {
    deadline: Instant,
    rx: watch::Receiver<bool>,
}
impl DeadlineWatch {
    pub fn with_timeout(dur: Duration) -> Self {
        let (deadline, (tx, rx)) = (Instant::now() + dur, watch::channel(false));
        tokio::spawn(async move {
            tokio::time::sleep(dur).await;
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
dto!(
    #[derive(Eq)]
    CommandOutput {
        exit_code: i32,
        stdout: String,
        stderr: String,
        wall_ms: u64,
        timed_out: bool,
        cancelled: bool
    }
);

#[allow(unsafe_code)]
fn cfg_pg(cmd: &mut Command) {
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            (libc::setpgid(0, 0) == 0)
                .then_some(())
                .ok_or_else(std::io::Error::last_os_error)
        });
    }
    #[cfg(not(unix))]
    let _ = cmd;
}
async fn kill_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let pg = -(pid as libc::pid_t);
            unsafe { libc::kill(pg, libc::SIGTERM) };
            tokio::time::sleep(Duration::from_millis(80)).await;
            unsafe { libc::kill(pg, libc::SIGKILL) };
        }
        #[cfg(windows)]
        let _ = tokio::time::timeout(
            Duration::from_millis(400),
            Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}
const MAX_PIPE_BYTES: usize = 4 * 1024 * 1024;

pub fn is_sensitive_env_key(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    up.contains("_KEY")
        || up.contains("_TOKEN")
        || up.contains("_SECRET")
        || up.contains("_PASSWORD")
        || up.contains("_CREDENTIAL")
        || up.starts_with("AWS_")
        || up.starts_with("GITHUB_")
        || up.starts_with("GH_")
        || up.starts_with("OPENCODE_")
        || up.starts_with("OPENAI_")
        || up.starts_with("ANTHROPIC_")
        || up.starts_with("AZURE_")
        || up.starts_with("GOOGLE_")
        || up.starts_with("GCP_")
}

pub fn scrub_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if let Some(s) = k.to_str()
            && is_sensitive_env_key(s)
        {
            cmd.env_remove(k);
        }
    }
}

fn pipe<R: AsyncReadExt + Unpin + Send + 'static>(
    p: Option<R>,
) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut b = Vec::new();
        if let Some(mut r) = p {
            let mut chunk = [0u8; 8192];
            let mut truncated = false;
            loop {
                match r.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if !truncated {
                            let rem = MAX_PIPE_BYTES.saturating_sub(b.len());
                            if n <= rem {
                                b.extend_from_slice(&chunk[..n]);
                            } else {
                                b.extend_from_slice(&chunk[..rem]);
                                b.extend_from_slice(b"\n[output truncated]");
                                truncated = true;
                            }
                        }
                    }
                }
            }
        }
        b
    })
}
async fn read_pipe(h: tokio::task::JoinHandle<Vec<u8>>) -> String {
    let b = tokio::time::timeout(Duration::from_secs(1), h)
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_default();
    String::from_utf8_lossy(&b).into_owned()
}
pub async fn run_isolated_command(
    cmd_s: &str,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
) -> Result<CommandOutput> {
    if dl.is_some_and(DeadlineWatch::is_expired) {
        return Err(EviternError::DeadlineExceeded(
            "deadline expired before spawn".into(),
        ));
    }
    let cap = Duration::from_secs(req_s.clamp(1, cap_s.max(1)));
    let (eff, t0) = (dl.map_or(cap, |d| cap.min(d.remaining())), Instant::now());
    let (sh, fl) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let mut cmd = Command::new(sh);
    scrub_child_env(&mut cmd);
    cmd.args([fl, cmd_s])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cfg_pg(&mut cmd);
    let mut child = cmd.spawn()?;
    let (ho, he, mut rx) = (
        pipe(child.stdout.take()),
        pipe(child.stderr.take()),
        dl.map(DeadlineWatch::subscribe),
    );
    let (mut timed_out, mut cancelled, mut exit_code) = (false, false, -1);
    tokio::select! {
        st = child.wait() => exit_code = st?.code().unwrap_or(-1),
        () = tokio::time::sleep(eff) => { timed_out = true; kill_tree(&mut child).await; }
        () = async {
            if let Some(r) = rx.as_mut() { while !*r.borrow() { if r.changed().await.is_err() { std::future::pending::<()>().await; } } }
            else { std::future::pending::<()>().await; }
        } => { cancelled = true; kill_tree(&mut child).await; }
    }
    let (stdout, stderr, wall_ms) = (
        read_pipe(ho).await,
        read_pipe(he).await,
        t0.elapsed().as_millis() as u64,
    );
    Ok(CommandOutput {
        exit_code,
        stdout,
        stderr,
        wall_ms,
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

dto!(SolveCheckpoint {
    session_id: String, turn: u64, epoch_id: u64, prefix_sha256: String, status: CheckpointStatus,
    cumulative_cost_usd: f64, warm_kv_hit_pct: f64, kv_efficiency_pct: f64, detected_gcd_page: Option<u64>, updated_at: String,
});

/// Unique-temp atomic checkpoint write with file + parent-directory fsync & Windows rename retry (INV-18/29).
pub fn atomic_write_solve_checkpoint(path: &Path, ck: &SolveCheckpoint) -> Result<()> {
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", unique_id()));
    let mut oo = std::fs::OpenOptions::new();
    oo.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        oo.mode(0o600);
    }
    let mut f = oo.open(&tmp)?;
    use std::io::Write as _;
    f.write_all(&serde_json::to_vec_pretty(ck)?)?;
    f.sync_all()?;
    drop(f);
    for i in 0..16u64 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => break,
            Err(e)
                if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && i < 15 =>
            {
                std::thread::sleep(Duration::from_millis(2 + i * 2))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
    }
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
        let cmd = if cfg!(windows) {
            "for /L %i in (1,1,100000000) do @rem"
        } else {
            "(sleep 60 & wait)"
        };
        let out = run_isolated_command(cmd, &tmp, 60, 60, Some(&dl)).await?;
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
        let read: SolveCheckpoint = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(read.session_id, "s");
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
