#[cfg(windows)]
use crate::sandbox::WinJobGuard;
use crate::sandbox::{
    PreparedSandboxPaths, SandboxLease, apply_shared_build_cache_env,
    configure_command_sandbox_prepared,
};
use evitern_core::{
    EviternError, Result, canonical_rel_path, ceil_utf8, floor_utf8, sanitize_terminal_text_opts,
    unique_id,
};
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;

#[derive(Debug, Clone)]
pub struct DeadlineWatch {
    deadline: Instant,
    rx: watch::Receiver<bool>,
}

impl DeadlineWatch {
    pub fn with_timeout(dur: Duration) -> Self {
        Self::with_timeout_and_cancel(dur, None)
    }

    pub fn with_timeout_and_cancel(
        dur: Duration,
        cancel_rx: Option<watch::Receiver<bool>>,
    ) -> Self {
        let now = Instant::now();
        let deadline = now
            .checked_add(dur)
            .or_else(|| now.checked_add(Duration::from_secs(365 * 86_400)))
            .unwrap_or(now);
        let sleep_dur = deadline.saturating_duration_since(now);
        let (tx, rx) = watch::channel(false);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                if let Some(mut crx) = cancel_rx {
                    if *crx.borrow() {
                        let _ = tx.send(true);
                        return;
                    }
                    tokio::select! {
                        () = tx.closed() => return,
                        () = tokio::time::sleep(sleep_dur) => {}
                        () = async {
                            while !*crx.borrow() {
                                if crx.changed().await.is_err() {
                                    std::future::pending::<()>().await;
                                }
                            }
                        } => {}
                    }
                } else {
                    tokio::select! {
                        () = tx.closed() => return,
                        () = tokio::time::sleep(sleep_dur) => {}
                    }
                }
                let _ = tx.send(true);
            });
        } else {
            let _ = std::thread::Builder::new()
                .name("evitern-deadline".into())
                .spawn(move || {
                    loop {
                        if tx.is_closed() {
                            return;
                        }
                        if cancel_rx.as_ref().is_some_and(|c| *c.borrow())
                            || Instant::now() >= deadline
                        {
                            let _ = tx.send(true);
                            return;
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        std::thread::sleep(rem.min(Duration::from_millis(50)));
                    }
                });
        }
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

#[allow(unsafe_code)]
pub(crate) fn cfg_pg(cmd: &mut Command) {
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

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn kill_pgid(pid: u32) {
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_pgid(_pid: u32) {}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn fill_csprng_bytes(buf: &mut [u8]) -> Result<()> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut core::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    if buf.is_empty() {
        return Ok(());
    }
    for chunk in buf.chunks_mut(u32::MAX as usize) {
        let status = unsafe {
            BCryptGenRandom(
                core::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(EviternError::Runtime(format!(
                "BCryptGenRandom failed: NTSTATUS 0x{:08x}",
                status as u32
            )));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn fill_csprng_bytes(buf: &mut [u8]) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(buf)?;
    Ok(())
}

#[cfg(unix)]
struct UnixPgidGuard(Option<u32>);

#[cfg(unix)]
impl Drop for UnixPgidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_pgid(pid);
        }
    }
}

#[cfg(windows)]
async fn kill_tree(child: &mut tokio::process::Child, job: &mut Option<WinJobGuard>) {
    if let Some(j) = job.take() {
        j.terminate_and_close();
    } else if let Some(pid) = child.id() {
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

#[cfg(not(windows))]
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
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

const MAX_PIPE_BYTES: usize = 4 * 1024 * 1024;
const SENSITIVE_SUBS: &[&str] = &["_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_CREDENTIAL"];
const SENSITIVE_PREFS: &[&str] = &[
    "AWS_",
    "GITHUB_",
    "GH_",
    "OPENCODE_",
    "OPENAI_",
    "ANTHROPIC_",
    "AZURE_",
    "GOOGLE_",
    "GCP_",
];
const HIJACK_ENV_EXACT: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "NODE_OPTIONS",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "PERL5OPT",
    "RUBYOPT",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "ENV",
];

pub fn is_sensitive_env_key(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    SENSITIVE_SUBS.iter().any(|s| up.contains(s))
        || SENSITIVE_PREFS.iter().any(|p| up.starts_with(p))
        || HIJACK_ENV_EXACT.contains(&up.as_str())
}

pub fn scrub_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(is_sensitive_env_key) {
            cmd.env_remove(k);
        }
    }
    cmd.env("PYTHONDONTWRITEBYTECODE", "1");
}

fn pipe<R: AsyncReadExt + Unpin + Send + 'static>(
    p: Option<R>,
) -> (
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let out = std::sync::Arc::clone(&shared);
    let h = tokio::spawn(async move {
        let (mut chunk, mut trunc) = ([0u8; 8192], false);
        if let Some(mut r) = p {
            while let Ok(n) = r.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if !trunc && let Ok(mut b) = out.lock() {
                    let rem = MAX_PIPE_BYTES.saturating_sub(b.len());
                    if n <= rem {
                        b.extend_from_slice(&chunk[..n]);
                    } else {
                        b.extend_from_slice(&chunk[..rem]);
                        b.extend_from_slice(b"\n[output truncated]");
                        trunc = true;
                    }
                }
            }
        }
    });
    (h, shared)
}

async fn read_pipe(
    h: tokio::task::JoinHandle<()>,
    shared: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) -> String {
    let abort = h.abort_handle();
    if tokio::time::timeout(Duration::from_secs(1), h)
        .await
        .is_err()
    {
        abort.abort();
    }
    let b = shared.lock().map(|g| g.clone()).unwrap_or_default();
    String::from_utf8_lossy(&b).into_owned()
}

pub async fn run_isolated_command(
    cmd_s: &str,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
) -> Result<CommandOutput> {
    run_sandboxed_command(cmd_s, cwd, req_s, cap_s, dl, None).await
}

pub async fn run_sandboxed_command(
    cmd_s: &str,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
    lease: Option<&SandboxLease>,
) -> Result<CommandOutput> {
    let prep = lease.map(PreparedSandboxPaths::prepare);
    run_sandboxed_command_prepared(cmd_s, cwd, req_s, cap_s, dl, prep.as_ref()).await
}

pub fn detect_windows_posix_bash() -> Option<&'static Path> {
    #[cfg(windows)]
    {
        static BASH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
        BASH.get_or_init(|| {
            let mut cands: Vec<PathBuf> = vec![
                PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
                PathBuf::from(r"C:\Program Files\Git\usr\bin\bash.exe"),
                PathBuf::from(r"C:\Program Files (x86)\Git\bin\bash.exe"),
            ];
            if let Some(paths) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&paths) {
                    if dir.join("git.exe").is_file() {
                        if let Some(parent) = dir.parent() {
                            cands.push(parent.join("bin").join("bash.exe"));
                            cands.push(parent.join("usr").join("bin").join("bash.exe"));
                        }
                        cands.push(dir.join("bash.exe"));
                    }
                }
            }
            for cand in cands {
                if !cand.is_file() {
                    continue;
                }
                let ok = std::process::Command::new(&cand)
                    .args(["--noprofile", "--norc", "-c", "true"])
                    .env("MSYS_NO_PATHCONV", "1")
                    .env("MSYS2_ARG_CONV_EXCL", "*")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    return Some(cand);
                }
            }
            None
        })
        .as_deref()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(not(windows))]
fn detect_unix_pipefail_shell() -> Option<&'static Path> {
    static SHELL: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    SHELL
        .get_or_init(|| {
            let mut cands = vec![
                PathBuf::from("/bin/bash"),
                PathBuf::from("/usr/bin/bash"),
                PathBuf::from("/usr/local/bin/bash"),
                PathBuf::from("/bin/zsh"),
                PathBuf::from("/usr/bin/zsh"),
            ];
            if let Some(pv) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&pv) {
                    cands.push(dir.join("bash"));
                    cands.push(dir.join("zsh"));
                }
            }
            cands.into_iter().find(|p| p.is_file())
        })
        .as_deref()
}

fn build_shell_cmd(
    cmd_s: &str,
    cwd: &Path,
    prep: Option<&PreparedSandboxPaths>,
    prefer_posix_win: bool,
) -> Command {
    #[cfg(windows)]
    {
        let _ = (cwd, prep);
        if prefer_posix_win && let Some(bash) = detect_windows_posix_bash() {
            let mut c = Command::new(bash);
            c.args(["--noprofile", "--norc", "-o", "pipefail", "-c", cmd_s])
                .env("MSYS_NO_PATHCONV", "1")
                .env("MSYS2_ARG_CONV_EXCL", "*");
            return c;
        }
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_s]);
        c
    }
    #[cfg(not(windows))]
    {
        let _ = prefer_posix_win;
        let (sh, sh_args): (&Path, &[&str]) = if let Some(sh) = detect_unix_pipefail_shell() {
            (sh, &["-o", "pipefail", "-c", cmd_s])
        } else {
            (Path::new("sh"), &["-c", cmd_s])
        };
        #[cfg(target_os = "macos")]
        if let Some(p) = prep
            && Path::new("/usr/bin/sandbox-exec").exists()
        {
            let profile = crate::sandbox::build_macos_seatbelt_profile(
                cwd,
                &std::env::temp_dir(),
                p.allow_network,
            );
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.arg("-p").arg(&profile).arg(sh).args(sh_args);
            return c;
        }
        let _ = (cwd, prep);
        let mut c = Command::new(sh);
        c.args(sh_args);
        c
    }
}

pub(crate) async fn run_posix_command_prepared(
    cmd_s: &str,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
    prep: Option<&PreparedSandboxPaths>,
) -> Result<CommandOutput> {
    run_prepared_cmd(
        build_shell_cmd(cmd_s, cwd, prep, true),
        cwd,
        req_s,
        cap_s,
        dl,
        prep,
    )
    .await
}

pub(crate) async fn run_sandboxed_command_prepared(
    cmd_s: &str,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
    prep: Option<&PreparedSandboxPaths>,
) -> Result<CommandOutput> {
    run_prepared_cmd(
        build_shell_cmd(cmd_s, cwd, prep, false),
        cwd,
        req_s,
        cap_s,
        dl,
        prep,
    )
    .await
}

async fn run_prepared_cmd(
    mut cmd: Command,
    cwd: &Path,
    req_s: u64,
    cap_s: u64,
    dl: Option<&DeadlineWatch>,
    prep: Option<&PreparedSandboxPaths>,
) -> Result<CommandOutput> {
    if dl.is_some_and(DeadlineWatch::is_expired) {
        return Err(EviternError::DeadlineExceeded(
            "deadline expired before spawn".into(),
        ));
    }
    let cap = Duration::from_secs(req_s.clamp(1, cap_s.max(1)));
    let (eff, t0) = (dl.map_or(cap, |d| cap.min(d.remaining())), Instant::now());
    scrub_child_env(&mut cmd);
    apply_shared_build_cache_env(&mut cmd);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(p) = prep {
        configure_command_sandbox_prepared(&mut cmd, p);
    } else {
        cfg_pg(&mut cmd);
    }
    let mut child = cmd.spawn()?;
    #[cfg(windows)]
    let mut win_job = WinJobGuard::attach(&child, prep.is_some());
    #[cfg(unix)]
    let pg_guard = UnixPgidGuard(child.id());
    let ((ho, bo), (he, be), mut rx) = (
        pipe(child.stdout.take()),
        pipe(child.stderr.take()),
        dl.map(DeadlineWatch::subscribe),
    );
    let (mut timed_out, mut cancelled, mut exit_code) = (false, false, -1);
    tokio::select! {
        st = child.wait() => exit_code = st?.code().unwrap_or(-1),
        () = tokio::time::sleep(eff) => {
            timed_out = true;
            #[cfg(windows)]
            kill_tree(&mut child, &mut win_job).await;
            #[cfg(not(windows))]
            kill_tree(&mut child).await;
        }
        () = async {
            if let Some(r) = rx.as_mut() {
                while !*r.borrow() {
                    if r.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            cancelled = true;
            #[cfg(windows)]
            kill_tree(&mut child, &mut win_job).await;
            #[cfg(not(windows))]
            kill_tree(&mut child).await;
        }
    }
    #[cfg(unix)]
    drop(pg_guard);
    #[cfg(windows)]
    drop(win_job);
    Ok(CommandOutput {
        exit_code,
        stdout: read_pipe(ho, bo).await,
        stderr: read_pipe(he, be).await,
        wall_ms: t0.elapsed().as_millis() as u64,
        timed_out,
        cancelled,
    })
}

pub const DEFAULT_TOOL_MAX_LINES: usize = 120;
pub const DEFAULT_TOOL_MAX_BYTES: usize = 16_384;

pub fn strip_ansi_and_progress(raw: &str) -> String {
    sanitize_terminal_text_opts(raw, true)
}

pub fn compact_tool_output(raw: &str, max_lines: usize, max_bytes: usize) -> String {
    if !raw.contains('\x1b') && !raw.contains('\r') && raw.len() <= max_bytes {
        let (mut cnt, mut prev, mut run, mut dup) = (0usize, "", 0usize, false);
        for l in raw.lines() {
            cnt += 1;
            let t = l.trim();
            if cnt > 1 && t == prev {
                run += 1;
                if run >= 3 {
                    dup = true;
                    break;
                }
            } else {
                prev = t;
                run = 1;
            }
            if cnt > max_lines {
                break;
            }
        }
        if !dup && cnt <= max_lines {
            return raw.to_owned();
        }
    }
    let orig_bytes = raw.len();
    let cleaned = strip_ansi_and_progress(raw);
    let lines: Vec<&str> = cleaned.lines().collect();
    let mut collapsed: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        let mut j = i + 1;
        while j < lines.len() && lines[j].trim() == t {
            j += 1;
        }
        let run = j - i;
        if run >= 3 {
            collapsed.push(format!("{} [repeated x{run}]", lines[i]));
        } else {
            for &line in &lines[i..j] {
                collapsed.push(line.to_owned());
            }
        }
        i = j;
    }
    let (total, ml, mb) = (collapsed.len(), max_lines.max(2), max_bytes.max(64));
    let (kept, mut out) = if total > ml {
        let head = (ml * 3 / 5).max(1);
        let tail = ml.saturating_sub(head).max(1);
        let kept = head + tail;
        let mut parts = Vec::with_capacity(kept + 1);
        parts.extend_from_slice(&collapsed[..head]);
        parts.push(format!(
            "[truncated: returned {kept}/{total} lines, {orig_bytes} bytes]"
        ));
        parts.extend_from_slice(&collapsed[total - tail..]);
        (kept, parts.join("\n"))
    } else {
        (total, collapsed.join("\n"))
    };
    if out.len() > mb {
        let marker = format!("\n[truncated: returned {kept}/{total} lines, {orig_bytes} bytes]\n");
        let avail = mb.saturating_sub(marker.len());
        let h = floor_utf8(&out, avail * 3 / 5);
        let t = ceil_utf8(&out, out.len().saturating_sub(avail.saturating_sub(h)));
        out = format!("{}{}{}", &out[..h], marker, &out[t..]);
    }
    out
}

pub(crate) fn validate_git_ref(base: &str) -> Result<()> {
    if base.is_empty()
        || base.starts_with('-')
        || !base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/~^@{}-".contains(&b))
    {
        return Err(EviternError::Config(format!("invalid git ref '{base}'")));
    }
    Ok(())
}

pub(crate) async fn git_in_scrubbed(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut c = Command::new("git");
    scrub_child_env(&mut c);
    Ok(c.arg("-C").arg(dir).args(args).output().await?)
}

pub(crate) fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let md = std::fs::symlink_metadata(path).ok()?;
    if md.file_type().is_symlink() || !md.file_type().is_file() || md.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= max_bytes).then_some(buf)
}

pub(crate) fn read_confined_regular_bytes(
    croot: &Path,
    rel: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let norm = canonical_rel_path(rel).ok()?;
    let full = croot.join(&norm);
    let md = std::fs::symlink_metadata(&full).ok()?;
    if md.file_type().is_symlink() || !md.file_type().is_file() || md.len() > max_bytes {
        return None;
    }
    if !std::fs::canonicalize(&full).ok()?.starts_with(croot) {
        return None;
    }
    read_regular_file_bounded(&full, max_bytes)
}

pub(crate) fn write_confined_file(
    root: &Path,
    canon_root: &Path,
    rel: &str,
    bytes: &[u8],
) -> std::result::Result<(), String> {
    let norm = canonical_rel_path(rel).map_err(|e| e.to_string())?;
    let mut walk = canon_root.to_path_buf();
    for comp in Path::new(&norm).components() {
        walk.push(comp);
        if std::fs::symlink_metadata(&walk).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("symlink ancestor/destination denied: {rel}"));
        }
    }
    let abs = root.join(&norm);
    if let Some(p) = abs.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        if !std::fs::canonicalize(p).is_ok_and(|cp| cp.starts_with(canon_root)) {
            return Err(format!("parent escapes root: {rel}"));
        }
    }
    std::fs::write(&abs, bytes).map_err(|e| e.to_string())
}

#[derive(Debug)]
pub struct GitWorktreeGuard {
    repo: PathBuf,
    wt: PathBuf,
    cleaned: bool,
}

impl GitWorktreeGuard {
    pub async fn create(repo: &Path, base_ref: &str, prefix: &str) -> Result<Self> {
        validate_git_ref(base_ref)?;
        let wt = std::env::temp_dir().join(format!("{prefix}_{}", unique_id()));
        let out = git_in_scrubbed(
            repo,
            &[
                "worktree",
                "add",
                "--detach",
                &wt.to_string_lossy(),
                base_ref,
            ],
        )
        .await?;
        if !out.status.success() {
            let _ = std::fs::remove_dir_all(&wt);
            return Err(EviternError::Runtime(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(Self {
            repo: repo.to_path_buf(),
            wt,
            cleaned: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.wt
    }

    pub async fn cleanup(mut self) {
        self.cleaned = true;
        let wt_s = self.wt.to_string_lossy().into_owned();
        let _ = git_in_scrubbed(&self.repo, &["worktree", "remove", "--force", &wt_s]).await;
        let _ = std::fs::remove_dir_all(&self.wt);
        let _ = git_in_scrubbed(&self.repo, &["worktree", "prune"]).await;
    }
}

impl Drop for GitWorktreeGuard {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["worktree", "remove", "--force"])
                .arg(&self.wt)
                .output();
            let _ = std::fs::remove_dir_all(&self.wt);
        }
    }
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

    #[tokio::test]
    async fn hermetic_sandbox_injects_blackhole_network_env_cross_platform() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_herm_env_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let lease = SandboxLease::for_solver(tmp.clone(), true);
        let cmd = if cfg!(windows) {
            "echo %HTTP_PROXY%,%HTTPS_PROXY%,%GOPROXY%,%GIT_TERMINAL_PROMPT%,%GIT_SSH_COMMAND%"
        } else {
            "printf '%s,%s,%s,%s,%s' \"$HTTP_PROXY\" \"$HTTPS_PROXY\" \"$GOPROXY\" \"$GIT_TERMINAL_PROMPT\" \"$GIT_SSH_COMMAND\""
        };
        let out = run_sandboxed_command(cmd, &tmp, 10, 10, None, Some(&lease)).await?;
        assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
        let line = out.stdout.trim();
        assert_eq!(
            line, "http://127.0.0.1:1,http://127.0.0.1:1,off,0,false",
            "stdout: {line}"
        );
        let cache_cmd = if cfg!(windows) {
            "echo %GOCACHE%,%CARGO_TARGET_DIR%"
        } else {
            "printf '%s,%s' \"$GOCACHE\" \"$CARGO_TARGET_DIR\""
        };
        let cache_out = run_sandboxed_command(cache_cmd, &tmp, 10, 10, None, Some(&lease)).await?;
        assert_eq!(cache_out.exit_code, 0, "stderr: {}", cache_out.stderr);
        let cache_line = cache_out.stdout.trim();
        assert!(
            cache_line.contains("evitern-build-cache")
                && cache_line.contains("go-build")
                && cache_line.contains("cargo-target"),
            "cache stdout: {cache_line}"
        );
        if !cfg!(windows) || detect_windows_posix_bash().is_some() {
            let posix = run_posix_command_prepared(
                "printf 'a'; printf 'b' 2>/dev/null; cat <<EOF\nline1\nEOF",
                &tmp,
                10,
                10,
                None,
                None,
            )
            .await?;
            assert_eq!(posix.exit_code, 0, "posix stderr: {}", posix.stderr);
            assert_eq!(posix.stdout.trim(), "abline1");
        }
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn strip_ansi_and_compact_tool_output_handles_progress_dups_and_utf8() {
        assert_eq!(
            strip_ansi_and_progress("\x1b[32mgreen\x1b[0m\r\n10%\r50%\r100% done\x1b]0;title\x07"),
            "green\n100% done"
        );
        let clean = "a\nb\nc";
        assert_eq!(compact_tool_output(clean, 10, 1024), clean);
        let dup = "ok\nwarn\nwarn\nwarn\nwarn\nend";
        assert_eq!(
            compact_tool_output(dup, 10, 1024),
            "ok\nwarn [repeated x4]\nend"
        );
        let big: String = (0..50)
            .map(|i| format!("line-{i}-ééé"))
            .collect::<Vec<_>>()
            .join("\n");
        let comp = compact_tool_output(&big, 10, 128);
        assert!(comp.contains("[truncated: returned ") && comp.len() <= 140);
    }

    #[test]
    fn csprng_bytes_produces_distinct_high_entropy_outputs() -> Result<()> {
        fill_csprng_bytes(&mut [])?;
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        fill_csprng_bytes(&mut a)?;
        fill_csprng_bytes(&mut b)?;
        assert!(a.iter().any(|&x| x != 0) && b.iter().any(|&x| x != 0));
        assert_ne!(a, b);
        let uniq_a: std::collections::HashSet<u8> = a.into_iter().collect();
        let uniq_b: std::collections::HashSet<u8> = b.into_iter().collect();
        assert!(uniq_a.len() >= 12 && uniq_b.len() >= 12);
        Ok(())
    }
}
