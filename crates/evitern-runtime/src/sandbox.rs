use evitern_core::canonical_rel_path;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::process::Command;

pub const HERMETIC_DENY_ENV: &[(&str, &str)] = &[
    ("HTTP_PROXY", "http://127.0.0.1:1"),
    ("HTTPS_PROXY", "http://127.0.0.1:1"),
    ("ALL_PROXY", "http://127.0.0.1:1"),
    ("http_proxy", "http://127.0.0.1:1"),
    ("https_proxy", "http://127.0.0.1:1"),
    ("all_proxy", "http://127.0.0.1:1"),
    ("NO_PROXY", ""),
    ("no_proxy", ""),
    ("GOPROXY", "off"),
    ("GOSUMDB", "off"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_SSH_COMMAND", "false"),
];

pub fn apply_hermetic_network_env(cmd: &mut Command) {
    for &(k, v) in HERMETIC_DENY_ENV {
        cmd.env(k, v);
    }
}

pub fn shared_build_cache_dir() -> PathBuf {
    std::env::temp_dir().join("evitern-build-cache")
}

pub fn apply_shared_build_cache_env(cmd: &mut Command) {
    let base = shared_build_cache_dir();
    let go_cache = base.join("go-build");
    let cargo_target = base.join("cargo-target");
    let _ = std::fs::create_dir_all(&go_cache);
    let _ = std::fs::create_dir_all(&cargo_target);
    cmd.env("GOCACHE", &go_cache)
        .env("CARGO_TARGET_DIR", &cargo_target);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLease {
    pub workspace_root: PathBuf,
    pub read_only_paths: Vec<PathBuf>,
    pub writable_paths: Vec<PathBuf>,
    pub allow_network: bool,
    pub enable_seccomp: bool,
    pub enable_landlock: bool,
}

impl SandboxLease {
    pub fn for_workspace(workspace_root: PathBuf, write_paths: &[String]) -> Self {
        let workspace_root = std::fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
        let mut read_only_paths: Vec<PathBuf> = [
            "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/proc", "/dev", "/run",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        for opt in ["/opt", "/nix"] {
            let p = PathBuf::from(opt);
            if p.exists() {
                read_only_paths.push(p);
            }
        }
        read_only_paths.push(workspace_root.clone());
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            for sub in [".rustup", ".cargo", ".local"]
                .into_iter()
                .chain(LINUX_USER_TOOLCHAIN_READ_ALLOWLIST.iter().copied())
            {
                let p = home.join(sub);
                if p.exists() && !read_only_paths.contains(&p) {
                    read_only_paths.push(p);
                }
            }
        }
        for env_key in ["CARGO_HOME", "RUSTUP_HOME"] {
            if let Some(p) = std::env::var_os(env_key).map(PathBuf::from)
                && p.exists()
                && !read_only_paths.contains(&p)
            {
                read_only_paths.push(p);
            }
        }
        let mut writable_paths = Vec::new();
        if write_paths.iter().any(|p| p.trim() == "*") {
            writable_paths.push(workspace_root.clone());
        } else {
            for p in write_paths {
                if let Ok(rel) = canonical_rel_path(p) {
                    writable_paths.push(workspace_root.join(rel));
                }
            }
        }
        writable_paths.push(PathBuf::from("/dev/null"));
        Self {
            workspace_root,
            read_only_paths,
            writable_paths,
            allow_network: true,
            enable_seccomp: true,
            enable_landlock: true,
        }
    }

    pub fn for_solver(workspace_root: PathBuf, hermetic: bool) -> Self {
        Self::for_workspace(workspace_root, &["*".into()]).with_hermetic(hermetic)
    }

    pub fn with_hermetic(mut self, hermetic: bool) -> Self {
        self.allow_network = !hermetic;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCapabilities {
    pub platform: &'static str,
    pub landlock_abi: i32,
    pub seccomp_supported: bool,
}

#[cfg(target_os = "linux")]
const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
#[cfg(target_os = "linux")]
const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
#[cfg(target_os = "linux")]
const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const AUDIT_ARCH_CURR: u32 = 0xc000_003e;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const AUDIT_ARCH_CURR: u32 = 0xc000_00b7;

pub fn probe_sandbox_capabilities() -> SandboxCapabilities {
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        let abi = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, 0usize, 0usize, 1u32) };
        let sc = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) } >= 0;
        SandboxCapabilities {
            platform: std::env::consts::OS,
            landlock_abi: if abi > 0 { abi as i32 } else { 0 },
            seccomp_supported: sc,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        SandboxCapabilities {
            platform: std::env::consts::OS,
            landlock_abi: 0,
            seccomp_supported: false,
        }
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

#[cfg(target_os = "linux")]
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct LandlockPathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

#[cfg(target_os = "linux")]
fn build_seccomp_bpf(allow_network: bool) -> Vec<SockFilter> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    let blocked: &[u32] = &[
        libc::SYS_ptrace as u32,
        libc::SYS_mount as u32,
        libc::SYS_umount2 as u32,
        libc::SYS_pivot_root as u32,
        libc::SYS_chroot as u32,
        libc::SYS_kexec_load as u32,
        libc::SYS_init_module as u32,
        libc::SYS_finit_module as u32,
        libc::SYS_delete_module as u32,
        libc::SYS_bpf as u32,
        libc::SYS_userfaultfd as u32,
        libc::SYS_perf_event_open as u32,
        libc::SYS_io_uring_setup as u32,
        libc::SYS_keyctl as u32,
        libc::SYS_add_key as u32,
        libc::SYS_request_key as u32,
        libc::SYS_process_vm_readv as u32,
        libc::SYS_process_vm_writev as u32,
        libc::SYS_unshare as u32,
        libc::SYS_setns as u32,
    ];
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let blocked: &[u32] = &[];
    let net_guard = cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) && !allow_network;
    let net_len: usize = if net_guard { 5 } else { 0 };
    let mut f = Vec::with_capacity(blocked.len() + net_len + 7);
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        f.push(SockFilter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 4,
        });
        f.push(SockFilter {
            code: 0x15,
            jt: 1,
            jf: 0,
            k: AUDIT_ARCH_CURR,
        });
        f.push(SockFilter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x8000_0000,
        });
    }
    f.push(SockFilter {
        code: 0x20,
        jt: 0,
        jf: 0,
        k: 0,
    });
    #[cfg(target_arch = "x86_64")]
    f.push(SockFilter {
        code: 0x35,
        jt: (blocked.len() + net_len + 1) as u8,
        jf: 0,
        k: 0x4000_0000,
    });
    for (i, &nr) in blocked.iter().enumerate() {
        f.push(SockFilter {
            code: 0x15,
            jt: (blocked.len() - i + net_len) as u8,
            jf: 0,
            k: nr,
        });
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if net_guard {
        // Deny AF_INET / AF_INET6 socket creation with EACCES when hermetic.
        f.push(SockFilter {
            code: 0x15,
            jt: 0,
            jf: 4,
            k: libc::SYS_socket as u32,
        });
        f.push(SockFilter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 16,
        });
        f.push(SockFilter {
            code: 0x15,
            jt: 1,
            jf: 0,
            k: libc::AF_INET as u32,
        });
        f.push(SockFilter {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: libc::AF_INET6 as u32,
        });
        f.push(SockFilter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x0005_0000 | (libc::EACCES as u32),
        });
    }
    f.push(SockFilter {
        code: 0x06,
        jt: 0,
        jf: 0,
        k: 0x7fff_0000,
    });
    f.push(SockFilter {
        code: 0x06,
        jt: 0,
        jf: 0,
        k: 0x0005_0000 | (libc::EPERM as u32),
    });
    f
}

#[cfg(target_os = "linux")]
fn prep_paths(
    paths: &[PathBuf],
    fallback_root: Option<&std::path::Path>,
) -> Vec<(std::ffi::CString, bool)> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in paths {
        let target = if std::fs::metadata(p).is_ok() {
            Some(p.clone())
        } else if let Some(root) = fallback_root {
            let mut cur = p.parent();
            let mut found = None;
            while let Some(anc) = cur {
                if !anc.starts_with(root) {
                    break;
                }
                if std::fs::metadata(anc).is_ok() {
                    found = Some(anc.to_path_buf());
                    break;
                }
                cur = anc.parent();
            }
            found
        } else {
            None
        };
        if let Some(t) = target
            && seen.insert(t.clone())
            && let Ok(m) = std::fs::metadata(&t)
            && let Ok(cs) = std::ffi::CString::new(t.as_os_str().as_bytes())
        {
            out.push((cs, m.is_dir()));
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct PreparedSandboxPaths {
    pub caps: SandboxCapabilities,
    pub allow_network: bool,
    #[cfg(target_os = "linux")]
    ro: Vec<(std::ffi::CString, bool)>,
    #[cfg(target_os = "linux")]
    rw: Vec<(std::ffi::CString, bool)>,
    #[cfg(target_os = "linux")]
    ws_tmp: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    bpf: Vec<SockFilter>,
    #[cfg(target_os = "linux")]
    use_ll: bool,
    #[cfg(target_os = "linux")]
    use_sc: bool,
}

impl PreparedSandboxPaths {
    pub fn prepare(lease: &SandboxLease) -> Self {
        let caps = probe_sandbox_capabilities();
        #[cfg(target_os = "linux")]
        {
            let use_ll = lease.enable_landlock && caps.landlock_abi > 0;
            let ro = if use_ll {
                prep_paths(&lease.read_only_paths, None)
            } else {
                Vec::new()
            };
            let mut rw = if use_ll {
                prep_paths(&lease.writable_paths, Some(&lease.workspace_root))
            } else {
                Vec::new()
            };
            let ws_tmp = if use_ll {
                let tmp = lease.workspace_root.join(".evitern/tmp");
                let _ = std::fs::create_dir_all(&tmp);
                rw.extend(prep_paths(std::slice::from_ref(&tmp), None));
                let cache = shared_build_cache_dir();
                let _ = std::fs::create_dir_all(&cache);
                rw.extend(prep_paths(std::slice::from_ref(&cache), None));
                Some(tmp)
            } else {
                None
            };
            let use_sc = lease.enable_seccomp && caps.seccomp_supported;
            let bpf = if use_sc {
                build_seccomp_bpf(lease.allow_network)
            } else {
                Vec::new()
            };
            Self {
                caps,
                allow_network: lease.allow_network,
                ro,
                rw,
                ws_tmp,
                bpf,
                use_ll,
                use_sc,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {
                caps,
                allow_network: lease.allow_network,
            }
        }
    }
}

pub(crate) fn configure_command_sandbox_prepared(cmd: &mut Command, prep: &PreparedSandboxPaths) {
    if !prep.allow_network {
        apply_hermetic_network_env(cmd);
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        let (use_ll, abi, allow_net, use_sc) = (
            prep.use_ll,
            prep.caps.landlock_abi,
            prep.allow_network,
            prep.use_sc,
        );
        let (ro, rw, bpf) = (prep.ro.clone(), prep.rw.clone(), prep.bpf.clone());
        if let Some(ref ws_tmp) = prep.ws_tmp {
            cmd.env("TMPDIR", ws_tmp)
                .env("TMP", ws_tmp)
                .env("TEMP", ws_tmp);
        }
        unsafe {
            cmd.pre_exec(move || {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if (use_ll || use_sc) && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if use_ll {
                    let handled_fs: u64 = match abi {
                        1 => 0x1FFF,
                        2 => 0x3FFF,
                        _ => 0x7FFF,
                    };
                    let file_mask: u64 = 0x0007 | if abi >= 3 { 0x4000 } else { 0 };
                    let use_net = abi >= 4 && !allow_net;
                    let net_mask = LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP;
                    let attr = LandlockRulesetAttr {
                        handled_access_fs: handled_fs,
                        handled_access_net: if use_net { net_mask } else { 0 },
                    };
                    let sz = if use_net {
                        std::mem::size_of::<LandlockRulesetAttr>()
                    } else {
                        std::mem::size_of::<u64>()
                    };
                    let fd = libc::syscall(
                        SYS_LANDLOCK_CREATE_RULESET,
                        (&raw const attr) as usize,
                        sz,
                        0u32,
                    ) as i32;
                    if fd >= 0 {
                        for (cs, is_dir) in &ro {
                            let pfd = libc::open(cs.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
                            if pfd >= 0 {
                                let acc = if *is_dir { 0x000D } else { 0x000D & file_mask };
                                let rule = LandlockPathBeneathAttr {
                                    allowed_access: acc,
                                    parent_fd: pfd,
                                };
                                let _ = libc::syscall(
                                    SYS_LANDLOCK_ADD_RULE,
                                    fd as usize,
                                    1usize,
                                    (&raw const rule) as usize,
                                    0u32,
                                );
                                libc::close(pfd);
                            }
                        }
                        for (cs, is_dir) in &rw {
                            let pfd = libc::open(cs.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
                            if pfd >= 0 {
                                let acc = if *is_dir {
                                    handled_fs
                                } else {
                                    handled_fs & file_mask
                                };
                                let rule = LandlockPathBeneathAttr {
                                    allowed_access: acc,
                                    parent_fd: pfd,
                                };
                                let _ = libc::syscall(
                                    SYS_LANDLOCK_ADD_RULE,
                                    fd as usize,
                                    1usize,
                                    (&raw const rule) as usize,
                                    0u32,
                                );
                                libc::close(pfd);
                            }
                        }
                        let r = libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, fd as usize, 0u32);
                        let err = std::io::Error::last_os_error();
                        libc::close(fd);
                        if r != 0 {
                            return Err(err);
                        }
                    } else {
                        let err = std::io::Error::last_os_error();
                        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) {
                            return Err(err);
                        }
                    }
                }
                if use_sc && !bpf.is_empty() {
                    let prog = SockFprog {
                        len: bpf.len() as u16,
                        filter: bpf.as_ptr(),
                    };
                    if libc::prctl(
                        libc::PR_SET_SECCOMP,
                        libc::SECCOMP_MODE_FILTER,
                        (&raw const prog) as usize,
                        0,
                        0,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    #[allow(unsafe_code)]
    {
        unsafe {
            cmd.pre_exec(|| {
                (libc::setpgid(0, 0) == 0)
                    .then_some(())
                    .ok_or_else(std::io::Error::last_os_error)
            });
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_job {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        r_op: u64,
        w_op: u64,
        o_op: u64,
        r_tr: u64,
        w_tr: u64,
        o_tr: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_proc_time: i64,
        per_job_time: i64,
        limit_flags: u32,
        min_ws: usize,
        max_ws: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic: JobObjectBasicLimitInformation,
        io: IoCounters,
        proc_mem: usize,
        job_mem: usize,
        peak_proc_mem: usize,
        peak_job_mem: usize,
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_LIMIT_KILL_ONLY: u32 = 0x0000_2000;
    const JOB_LIMIT_ENFORCED: u32 = 0x0000_0008 | 0x0000_0400 | 0x0000_2000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: u32,
            info: *const c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, proc_handle: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub(crate) struct WinJobGuard {
        handle: *mut c_void,
    }

    unsafe impl Send for WinJobGuard {}

    impl std::fmt::Debug for WinJobGuard {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WinJobGuard")
                .field("active", &(!self.handle.is_null()))
                .finish()
        }
    }

    impl WinJobGuard {
        pub(crate) fn attach(child: &tokio::process::Child, enforced: bool) -> Option<Self> {
            let proc_handle = child.raw_handle()?;
            if proc_handle.is_null() {
                return None;
            }
            let job = unsafe { CreateJobObjectW(core::ptr::null(), core::ptr::null()) };
            if job.is_null() {
                return None;
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic.limit_flags = if enforced {
                JOB_LIMIT_ENFORCED
            } else {
                JOB_LIMIT_KILL_ONLY
            };
            if enforced {
                info.basic.active_process_limit = 512;
            }
            let ok = unsafe {
                SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&raw const info).cast::<c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                ) != 0
                    && AssignProcessToJobObject(job, proc_handle) != 0
            };
            if !ok {
                unsafe {
                    CloseHandle(job);
                }
                return None;
            }
            Some(Self { handle: job })
        }

        pub(crate) fn terminate_and_close(mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                    let _ = CloseHandle(self.handle);
                }
                self.handle = core::ptr::null_mut();
            }
        }
    }

    impl Drop for WinJobGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                    let _ = CloseHandle(self.handle);
                }
                self.handle = core::ptr::null_mut();
            }
        }
    }
}

/// Credential store path segments denied by default in `WorkspaceWrite` mode.
pub const CREDENTIAL_DENY_PATTERNS: &[&str] =
    &[".ssh", ".aws", ".config/gh", ".kube", ".gnupg", ".env"];

/// Read-only user-home toolchain directories allowlisted for Linux Landlock polyglot builds.
pub const LINUX_USER_TOOLCHAIN_READ_ALLOWLIST: &[&str] = &[
    "go",
    ".nvm",
    ".fnm",
    ".bun",
    ".npm",
    ".pyenv",
    ".conda",
    ".cache/uv",
    ".mise",
    ".asdf",
    ".m2",
    ".gradle",
    ".sdkman",
];

/// Returns `true` if `path` targets a credential store or secret file denied by default
/// (`.env`, `.env.*` except `.env.example`/`.env.sample`/`.env.template`, `id_rsa`, `id_ed25519`,
/// `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, or `CREDENTIAL_DENY_PATTERNS` directories).
pub fn is_credential_denied_path(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let trimmed = norm.trim_start_matches("./").trim_start_matches('/');
    if trimmed.contains(".config/gh/") || trimmed == ".config/gh" {
        return true;
    }
    let file_name = trimmed.rsplit('/').next().unwrap_or("");
    if (file_name == ".env" || file_name.starts_with(".env."))
        && !matches!(file_name, ".env.example" | ".env.sample" | ".env.template")
    {
        return true;
    }
    if matches!(
        file_name,
        "id_rsa" | "id_ed25519" | ".npmrc" | ".pypirc" | ".netrc" | ".git-credentials"
    ) {
        return true;
    }
    trimmed
        .split('/')
        .any(|seg| matches!(seg, ".ssh" | ".aws" | ".kube" | ".gnupg"))
}

/// Classifies commands that require in-band escalation justification in `WorkspaceWrite` mode.
pub fn classify_command_escalation(cmd: &str) -> Option<&'static str> {
    let low = cmd.to_ascii_lowercase();
    if CREDENTIAL_DENY_PATTERNS.iter().any(|p| low.contains(p)) {
        return Some("command references a credential store or .env secret file");
    }
    if low.contains("rm -rf /")
        || low.contains("git push --force")
        || low.contains("git reset --hard")
        || low.contains("sudo ")
        || low.contains("chmod 777")
    {
        return Some("destructive or privileged command requires explicit escalation");
    }
    if low.contains("curl ") || low.contains("wget ") || low.contains("nc ") || low.contains("ssh ")
    {
        return Some("outbound network or remote access command requires explicit escalation");
    }
    None
}

/// Builds a macOS Seatbelt (`sandbox-exec -p`) profile confining writes to `workspace` and
/// `tmpdir` while denying reads of user credential stores (`~/.ssh`, `~/.aws`, `~/.config/gh`, etc.).
pub fn build_macos_seatbelt_profile(
    workspace: &std::path::Path,
    tmpdir: &std::path::Path,
    allow_network: bool,
) -> String {
    let esc = |p: &std::path::Path| p.to_string_lossy().replace('\\', "/").replace('"', "\\\"");
    let net_rule = if allow_network {
        "(allow network*)"
    } else {
        "(deny network*)"
    };
    format!(
        "(version 1)\n(deny default)\n(allow process*)\n(allow sysctl-read)\n(allow file-read*)\n(deny file-read* (regex #\"/\\.ssh(/|$)\") (regex #\"/\\.aws(/|$)\") (regex #\"/\\.config/gh(/|$)\") (regex #\"/\\.kube(/|$)\") (regex #\"/\\.gnupg(/|$)\"))\n(allow file-write* (subpath \"{}\") (subpath \"{}\") (literal \"/dev/null\"))\n{net_rule}\n",
        esc(workspace),
        esc(tmpdir)
    )
}

#[cfg(windows)]
pub(crate) use win_job::WinJobGuard;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_lease_and_capabilities_are_well_formed() {
        let caps = probe_sandbox_capabilities();
        assert_eq!(caps.platform, std::env::consts::OS);
        let lease = SandboxLease::for_workspace(PathBuf::from("/tmp/ws"), &["src/a.rs".into()]);
        assert!(lease.allow_network && lease.enable_seccomp && lease.enable_landlock);
        assert!(
            !lease
                .writable_paths
                .iter()
                .any(|p| p == &PathBuf::from("/tmp"))
        );
        assert!(
            lease
                .writable_paths
                .iter()
                .any(|p| p == &PathBuf::from("/dev/null"))
        );
        let wild = SandboxLease::for_workspace(PathBuf::from("/tmp/ws"), &["*".into()]);
        assert!(
            wild.writable_paths
                .iter()
                .any(|p| p == &wild.workspace_root)
        );
        let solver_hermetic = SandboxLease::for_solver(PathBuf::from("/tmp/ws"), true);
        assert!(!solver_hermetic.allow_network);
        let prep = PreparedSandboxPaths::prepare(&solver_hermetic);
        assert!(!prep.allow_network);
        let solver_open = SandboxLease::for_solver(PathBuf::from("/tmp/ws"), false);
        assert!(solver_open.allow_network);
        assert!(shared_build_cache_dir().ends_with("evitern-build-cache"));
    }

    #[test]
    fn wave3_workspace_write_credential_denies_classifier_seatbelt_and_linux_toolchains() {
        assert!(classify_command_escalation("cat ~/.ssh/id_rsa").is_some());
        assert!(classify_command_escalation("cat ~/.aws/credentials").is_some());
        assert!(classify_command_escalation("cat .env.local").is_some());
        assert!(classify_command_escalation("git push --force origin main").is_some());
        assert!(classify_command_escalation("curl https://example.com").is_some());
        assert!(classify_command_escalation("cargo test -p evitern-runtime").is_none());

        let sb = build_macos_seatbelt_profile(
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/s1"),
            false,
        );
        assert!(sb.contains("(deny default)"));
        assert!(sb.contains(".ssh") && sb.contains(".aws") && sb.contains(".kube"));
        assert!(sb.contains("(allow file-write* (subpath \"/tmp/ws\") (subpath \"/tmp/s1\")"));
        assert!(sb.contains("(deny network*)"));

        for tc in ["go", ".nvm", ".pyenv", ".cache/uv", ".m2", ".gradle"] {
            assert!(LINUX_USER_TOOLCHAIN_READ_ALLOWLIST.contains(&tc));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn seccomp_bpf_hermetic_blocks_inet_sockets_with_valid_jump_targets() {
        let open = build_seccomp_bpf(true);
        let herm = build_seccomp_bpf(false);
        assert_eq!(herm.len(), open.len() + 5);
        for (i, ins) in herm.iter().enumerate() {
            if matches!(ins.code, 0x15 | 0x35) {
                assert!(i + 1 + usize::from(ins.jt) < herm.len());
                assert!(i + 1 + usize::from(ins.jf) < herm.len());
            }
        }
        assert!(
            herm.iter()
                .any(|ins| ins.code == 0x06 && ins.k == (0x0005_0000 | (libc::EACCES as u32)))
        );
    }
}
